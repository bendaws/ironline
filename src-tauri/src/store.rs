//! Secure store: an encrypted key/value vault on disk.
//!
//! Replaces upstream `electron/storage.ts` + `record-binding.ts`.
//!
//! * The 32-byte master key lives in the OS keystore (Keychain / DPAPI-backed
//!   Credential Manager / Secret Service). If no keystore is reachable we fall
//!   back to a 0600 key file and *say so* through `key_protection()`.
//! * Every entry is AES-256-GCM sealed with the entry name bound as AAD
//!   (`["cl-securestore/v2", name]`), the same construction upstream uses.
//! * Performance: values are held decrypted in memory, writes seal only the
//!   changed entry, and the file is flushed by a debounced background thread
//!   (atomic tmp+rename). `when_durable()` forces a synchronous flush for the
//!   call sites upstream awaited `secureStore.whenDurable()` on.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use indexmap::IndexMap;
use parking_lot::{Condvar, Mutex};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use zeroize::Zeroizing;

const KEYRING_SERVICE: &str = "chat.relined.desktop";
/// Where builds named Ironline kept the key; read once and moved (migrate.rs).
const LEGACY_KEYRING_SERVICE: &str = crate::migrate::LEGACY_ID;
const KEYRING_USER: &str = "vault-master-key";
const FLUSH_DEBOUNCE: Duration = Duration::from_millis(250);

#[derive(Clone, Serialize, Deserialize)]
struct EncryptedEntry {
    iv: String,
    #[serde(rename = "authTag")]
    auth_tag: String,
    ciphertext: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    a: Option<u8>,
}

#[derive(Serialize, Deserialize, Default)]
struct VaultFile {
    v: u32,
    entries: IndexMap<String, EncryptedEntry>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StoreStatus {
    Ok,
    Locked,
}

#[derive(Clone, Debug, Serialize)]
pub struct KeyProtection {
    pub level: &'static str,
    pub reason: Option<&'static str>,
    pub backend: &'static str,
    pub platform: &'static str,
}

struct Inner {
    master: Option<Zeroizing<[u8; 32]>>,
    plain: IndexMap<String, String>,
    sealed: IndexMap<String, EncryptedEntry>,
    undecryptable: Vec<String>,
    /// File name the unreadable vault was moved to at startup (upstream's
    /// `_corruptBackupFile`); drives the "storage looks corrupted" screen.
    corrupt_backup: Option<String>,
    dirty: bool,
    protection: KeyProtection,
}

pub struct SecureStore {
    dir: PathBuf,
    inner: Mutex<Inner>,
    flush_signal: Condvar,
    flush_lock: Mutex<()>,
}

fn entry_aad(name: &str) -> Vec<u8> {
    serde_json::to_vec(&("cl-securestore/v2", name)).expect("aad")
}

fn platform_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "mac"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    }
}

fn seal_entry(key: &[u8; 32], name: &str, plaintext: &str) -> EncryptedEntry {
    let cipher = Aes256Gcm::new(key.into());
    let mut iv = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut iv);
    let aad = entry_aad(name);
    let mut out = cipher
        .encrypt(Nonce::from_slice(&iv), Payload { msg: plaintext.as_bytes(), aad: &aad })
        .expect("aes-gcm encrypt");
    let tag = out.split_off(out.len() - 16);
    EncryptedEntry {
        iv: B64.encode(iv),
        auth_tag: B64.encode(tag),
        ciphertext: B64.encode(out),
        a: Some(1),
    }
}

fn open_entry(key: &[u8; 32], name: &str, e: &EncryptedEntry) -> Option<String> {
    let iv = B64.decode(&e.iv).ok()?;
    let tag = B64.decode(&e.auth_tag).ok()?;
    if iv.len() != 12 || tag.len() != 16 {
        return None;
    }
    let mut ct = B64.decode(&e.ciphertext).ok()?;
    ct.extend_from_slice(&tag);
    let cipher = Aes256Gcm::new(key.into());
    let aad = if e.a == Some(1) { entry_aad(name) } else { Vec::new() };
    let pt = cipher
        .decrypt(Nonce::from_slice(&iv), Payload { msg: &ct, aad: &aad })
        .ok()?;
    String::from_utf8(pt).ok()
}

/// `KeyProtection.reason` for an unsigned macOS build (see build.rs).
pub const UNSIGNED_REASON: &str = "unsigned_build";

/// Whether this build keeps the master key in the OS keystore at all.
fn use_keystore() -> bool {
    !cfg!(relined_unsigned_mac)
}

/// Resolve (or create) the master key. Returns the key and how it is protected.
fn resolve_master_key(dir: &Path, create: bool) -> (Option<Zeroizing<[u8; 32]>>, KeyProtection) {
    let decode = |s: &str| -> Option<Zeroizing<[u8; 32]>> {
        let raw = B64.decode(s.trim()).ok()?;
        let arr: [u8; 32] = raw.as_slice().try_into().ok()?;
        Some(Zeroizing::new(arr))
    };
    let keystore_prot = KeyProtection {
        level: "os_keystore", // upstream vocabulary: os_keystore | obfuscated | plaintext
        reason: None,
        backend: if cfg!(target_os = "macos") {
            "keychain"
        } else if cfg!(target_os = "windows") {
            "credential-manager"
        } else {
            "secret-service"
        },
        platform: platform_name(),
    };
    let path = dir.join("master.key");
    if !use_keystore() {
        // Unsigned macOS build: a private key file, no keychain prompt. Reported
        // as "plaintext" with its own reason so Settings → Relined explains it.
        let prot = KeyProtection { level: "plaintext", reason: Some(UNSIGNED_REASON), backend: "file", platform: platform_name() };
        if let Ok(s) = std::fs::read_to_string(&path) {
            if let Some(k) = decode(&s) {
                return (Some(k), prot);
            }
        }
        // One-time move: a vault made by an earlier build keeps its key in the
        // keychain. Read it once (macOS may ask one last time) and save it here.
        if std::env::var_os("RELINED_NO_KEYRING").is_none() && !create {
            for service in [KEYRING_SERVICE, LEGACY_KEYRING_SERVICE] {
                let Ok(entry) = keyring::Entry::new(service, KEYRING_USER) else { continue };
                if let Some(k) = entry.get_password().ok().as_deref().and_then(decode) {
                    if write_private(&path, B64.encode(k.as_ref()).as_bytes()).is_ok() {
                        return (Some(k), prot);
                    }
                }
            }
        }
        if !create {
            return (None, prot);
        }
        let mut k = Zeroizing::new([0u8; 32]);
        rand::thread_rng().fill_bytes(k.as_mut());
        return if write_private(&path, B64.encode(k.as_ref()).as_bytes()).is_ok() { (Some(k), prot) } else { (None, prot) };
    }
    if std::env::var_os("RELINED_NO_KEYRING").is_none() {
        if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER) {
            match entry.get_password() {
                Ok(s) => {
                    if let Some(k) = decode(&s) {
                        return (Some(k), keystore_prot);
                    }
                }
                Err(keyring::Error::NoEntry) => {
                    if let Some(k) = take_legacy_key(&entry, &decode) {
                        return (Some(k), keystore_prot);
                    }
                    if create {
                        let mut k = Zeroizing::new([0u8; 32]);
                        rand::thread_rng().fill_bytes(k.as_mut());
                        if entry.set_password(&B64.encode(k.as_ref())).is_ok() {
                            return (Some(k), keystore_prot);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    // Fallback: a key file readable only by this user. Weaker than the OS
    // keystore (any process running as you can read it) — surfaced in the UI.
    let fallback = KeyProtection {
        // The key sits unwrapped in a 0600 file: upstream calls this "plaintext"
        // and shows its "No system keyring found" notice for it.
        level: "plaintext",
        reason: Some("no_keystore"),
        backend: "file",
        platform: platform_name(),
    };
    if let Ok(s) = std::fs::read_to_string(&path) {
        if let Some(k) = decode(&s) {
            return (Some(k), fallback);
        }
    }
    if !create {
        return (None, fallback);
    }
    let mut k = Zeroizing::new([0u8; 32]);
    rand::thread_rng().fill_bytes(k.as_mut());
    if write_private(&path, B64.encode(k.as_ref()).as_bytes()).is_ok() {
        (Some(k), fallback)
    } else {
        (None, fallback)
    }
}

/// Moves the master key from the old keystore entry (named after the app's
/// identifier before the rename) to the current one. macOS may ask once.
fn take_legacy_key(
    entry: &keyring::Entry,
    decode: &dyn Fn(&str) -> Option<Zeroizing<[u8; 32]>>,
) -> Option<Zeroizing<[u8; 32]>> {
    let legacy = keyring::Entry::new(LEGACY_KEYRING_SERVICE, KEYRING_USER).ok()?;
    let s = legacy.get_password().ok()?;
    let k = decode(&s)?;
    entry.set_password(s.trim()).ok()?;
    let _ = legacy.delete_credential();
    Some(k)
}

fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

/// Missing file → fresh install (not corruption). Present but unreadable or
/// unparseable → move it aside as `vault.json.corrupt-<ms>` and report it,
/// rather than starting empty and overwriting the user's identity on the next
/// flush (mirrors upstream's loadEnvelope).
fn load_vault(dir: &std::path::Path) -> (VaultFile, Option<String>) {
    let path = dir.join("vault.json");
    let parsed = match std::fs::read(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (VaultFile::default(), None),
        Err(e) => Err(e.to_string()),
        Ok(b) => serde_json::from_slice::<VaultFile>(&b).map_err(|e| e.to_string()),
    };
    match parsed {
        Ok(v) => (v, None),
        Err(why) => {
            let name = format!("vault.json.corrupt-{}", chrono::Utc::now().timestamp_millis());
            let _ = std::fs::rename(&path, dir.join(&name));
            log::warn!("secure store unreadable ({why}); moved to {name}, starting fresh");
            (VaultFile::default(), Some(name))
        }
    }
}

impl SecureStore {
    pub fn open(dir: PathBuf) -> Arc<Self> {
        let _ = std::fs::create_dir_all(&dir);
        let (vault, corrupt_backup) = load_vault(&dir);
        let has_data = !vault.entries.is_empty();
        let (master, protection) = resolve_master_key(&dir, !has_data);
        let mut plain = IndexMap::new();
        let mut undecryptable = Vec::new();
        if let Some(k) = &master {
            for (name, e) in &vault.entries {
                match open_entry(k, name, e) {
                    Some(v) => {
                        plain.insert(name.clone(), v);
                    }
                    None => undecryptable.push(name.clone()),
                }
            }
        }
        let store = Arc::new(SecureStore {
            dir,
            inner: Mutex::new(Inner {
                master,
                plain,
                sealed: vault.entries,
                undecryptable,
                corrupt_backup,
                dirty: false,
                protection,
            }),
            flush_signal: Condvar::new(),
            flush_lock: Mutex::new(()),
        });
        let bg = Arc::clone(&store);
        std::thread::Builder::new()
            .name("relined-store-flush".into())
            .spawn(move || bg.flush_loop())
            .expect("spawn flush thread");
        store
    }

    #[cfg(test)]
    pub fn open_in_memory_for_tests() -> Arc<Self> {
        let mut k = Zeroizing::new([0u8; 32]);
        rand::thread_rng().fill_bytes(k.as_mut());
        let dir = std::env::temp_dir().join(format!("relined-test-{}", uuid::Uuid::new_v4()));
        let _ = std::fs::create_dir_all(&dir);
        Arc::new(SecureStore {
            dir,
            inner: Mutex::new(Inner {
                master: Some(k),
                plain: IndexMap::new(),
                sealed: IndexMap::new(),
                undecryptable: vec![],
                corrupt_backup: None,
                dirty: false,
                protection: KeyProtection { level: "test", reason: None, backend: "memory", platform: platform_name() },
            }),
            flush_signal: Condvar::new(),
            flush_lock: Mutex::new(()),
        })
    }

    fn flush_loop(self: Arc<Self>) {
        loop {
            {
                let mut g = self.inner.lock();
                while !g.dirty {
                    self.flush_signal.wait(&mut g);
                }
            }
            std::thread::sleep(FLUSH_DEBOUNCE);
            if let Err(e) = self.flush() {
                log::error!("[store] flush failed: {e}");
            }
        }
    }

    /// Write the vault to disk now if anything changed.
    pub fn flush(&self) -> std::io::Result<()> {
        let _serial = self.flush_lock.lock();
        let bytes = {
            let mut g = self.inner.lock();
            if !g.dirty {
                return Ok(());
            }
            g.dirty = false;
            serde_json::to_vec(&VaultFile { v: 1, entries: g.sealed.clone() })?
        };
        write_private(&self.dir.join("vault.json"), &bytes)
    }

    /// Upstream `whenDurable()`: everything written so far is on disk.
    pub fn when_durable(&self) {
        if let Err(e) = self.flush() {
            log::error!("[store] durable flush failed: {e}");
        }
    }

    pub fn status(&self) -> StoreStatus {
        if self.inner.lock().master.is_some() {
            StoreStatus::Ok
        } else {
            StoreStatus::Locked
        }
    }

    pub fn is_locked(&self) -> bool {
        self.status() == StoreStatus::Locked
    }

    pub fn key_protection(&self) -> KeyProtection {
        self.inner.lock().protection.clone()
    }

    /// Same contract as upstream: `null` when healthy, `{ backupFileName }`
    /// when the vault was unreadable at startup and has been moved aside.
    pub fn corruption_info(&self) -> serde_json::Value {
        match &self.inner.lock().corrupt_backup {
            Some(name) => serde_json::json!({ "backupFileName": name }),
            None => serde_json::Value::Null,
        }
    }

    pub fn master_key_bytes(&self) -> Option<Zeroizing<[u8; 32]>> {
        self.inner.lock().master.clone()
    }

    pub fn get(&self, name: &str) -> Option<String> {
        self.inner.lock().plain.get(name).cloned()
    }

    pub fn contains_raw(&self, name: &str) -> bool {
        self.inner.lock().sealed.contains_key(name)
    }

    pub fn set(&self, name: &str, value: &str) {
        self.set_many([(name.to_string(), value.to_string())]);
    }

    pub fn set_many(&self, entries: impl IntoIterator<Item = (String, String)>) {
        let mut g = self.inner.lock();
        let Some(key) = g.master.clone() else {
            log::warn!("[store] write while locked — dropped");
            return;
        };
        for (name, value) in entries {
            if g.plain.get(&name) == Some(&value) {
                continue;
            }
            let sealed = seal_entry(&key, &name, &value);
            g.sealed.insert(name.clone(), sealed);
            g.plain.insert(name, value);
            g.dirty = true;
        }
        if g.dirty {
            self.flush_signal.notify_one();
        }
    }

    pub fn delete(&self, name: &str) {
        self.delete_many([name]);
    }

    pub fn delete_many<'a>(&self, names: impl IntoIterator<Item = &'a str>) {
        let mut g = self.inner.lock();
        for name in names {
            let a = g.plain.shift_remove(name).is_some();
            let b = g.sealed.shift_remove(name).is_some();
            if a || b {
                g.dirty = true;
            }
        }
        if g.dirty {
            self.flush_signal.notify_one();
        }
    }

    pub fn keys(&self) -> Vec<String> {
        self.inner.lock().sealed.keys().cloned().collect()
    }

    pub fn keys_with_prefix(&self, prefix: &str) -> Vec<String> {
        self.inner
            .lock()
            .plain
            .keys()
            .filter(|k| k.starts_with(prefix))
            .cloned()
            .collect()
    }

    /// The recovery key is the vault master key, base64 encoded (upstream format).
    pub fn reveal_recovery_key(&self) -> Option<String> {
        self.inner.lock().master.as_ref().map(|k| B64.encode(k.as_ref()))
    }

    /// Adopt a typed recovery key if it opens the vault. Re-saves it to the keystore.
    pub fn recover_with_key(&self, key_b64: &str) -> bool {
        let Ok(raw) = B64.decode(key_b64.trim()) else { return false };
        let Ok(arr) = <[u8; 32]>::try_from(raw.as_slice()) else { return false };
        let key = Zeroizing::new(arr);
        let mut g = self.inner.lock();
        let mut plain = IndexMap::new();
        for (name, e) in &g.sealed {
            match open_entry(&key, name, e) {
                Some(v) => {
                    plain.insert(name.clone(), v);
                }
                None => return false,
            }
        }
        // Save it wherever this build keeps the key (keystore or key file).
        if g.protection.backend == "file" {
            let _ = write_private(&self.dir.join("master.key"), B64.encode(key.as_ref()).as_bytes());
        } else if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER) {
            let _ = entry.set_password(key_b64.trim());
        }
        g.plain = plain;
        g.undecryptable.clear();
        g.corrupt_backup = None;
        g.master = Some(key);
        true
    }

    /// Wipe the vault and start over with a fresh master key.
    pub fn factory_reset(&self) -> bool {
        let mut g = self.inner.lock();
        g.plain.clear();
        g.sealed.clear();
        g.undecryptable.clear();
        g.corrupt_backup = None;
        if use_keystore() {
            if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER) {
                let _ = entry.delete_credential();
            }
        }
        let _ = std::fs::remove_file(self.dir.join("master.key"));
        let (master, prot) = resolve_master_key(&self.dir, true);
        g.master = master;
        g.protection = prot;
        g.dirty = true;
        drop(g);
        self.when_durable();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_roundtrip_binds_name() {
        let key = [7u8; 32];
        let e = seal_entry(&key, "identity_priv", "secret");
        assert_eq!(open_entry(&key, "identity_priv", &e).as_deref(), Some("secret"));
        assert!(open_entry(&key, "other_name", &e).is_none(), "AAD must bind the entry name");
    }

    #[test]
    fn set_get_delete() {
        let s = SecureStore::open_in_memory_for_tests();
        s.set("a", "1");
        s.set_many([("b".into(), "2".into()), ("c".into(), "3".into())]);
        assert_eq!(s.get("b").as_deref(), Some("2"));
        assert_eq!(s.keys_with_prefix("").len(), 3);
        s.delete("a");
        assert!(s.get("a").is_none());
    }

    #[test]
    fn key_file_survives_reopen_and_recovery() {
        std::env::set_var("RELINED_NO_KEYRING", "1");
        let dir = tempfile::tempdir().unwrap();
        let st = SecureStore::open(dir.path().to_path_buf());
        st.set("identity_priv", "secret");
        st.when_durable();
        assert_eq!(st.key_protection().backend, "file");
        let key = st.reveal_recovery_key().unwrap();
        drop(st);
        let again = SecureStore::open(dir.path().to_path_buf());
        assert_eq!(again.get("identity_priv").as_deref(), Some("secret"), "same key file reopens the vault");
        drop(again);
        // Lose the key file: the vault opens locked, and the recovery key both
        // unlocks it and is saved back, so the next start needs nothing typed.
        std::fs::remove_file(dir.path().join("master.key")).unwrap();
        let locked = SecureStore::open(dir.path().to_path_buf());
        assert!(locked.is_locked());
        assert!(locked.recover_with_key(&key));
        drop(locked);
        let back = SecureStore::open(dir.path().to_path_buf());
        assert_eq!(back.get("identity_priv").as_deref(), Some("secret"));
    }

    #[test]
    fn unreadable_vault_is_moved_aside_not_overwritten() {
        std::env::set_var("RELINED_NO_KEYRING", "1");
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("vault.json"), b"{ not json").unwrap();
        let st = SecureStore::open(dir.path().to_path_buf());
        let info = st.corruption_info();
        let name = info["backupFileName"].as_str().expect("reports the backup").to_string();
        assert!(name.starts_with("vault.json.corrupt-"));
        assert_eq!(std::fs::read(dir.path().join(&name)).unwrap(), b"{ not json");

        let fresh = tempfile::tempdir().unwrap();
        assert!(SecureStore::open(fresh.path().to_path_buf()).corruption_info().is_null(), "a fresh install is not corruption");
    }
}
