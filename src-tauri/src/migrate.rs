//! One-time move from the app's old identity (`chat.ironline.desktop`, named
//! Ironline) to Relined's (`chat.relined.desktop`).
//!
//! Runs at startup before the vault opens and before the webview exists:
//!
//! * [`move_dirs`] renames the old data folders (vault, master key file,
//!   plugins, attachments, and on Windows/Linux the webview's storage) and, on
//!   macOS, WebKit's per-app website data (localStorage, IndexedDB, cookies);
//! * [`rename_vault_keys`] renames vault entries named `ironline…` (settings,
//!   plugin states) once the vault is open;
//! * the OS keystore entry holding the vault's master key is handed over in
//!   `store.rs` (`LEGACY_KEYRING_SERVICE`) the first time the key is read;
//! * [`move_login_item`] swaps the old "open at login" entry for Relined's.
//!
//! Every step only acts when the old item exists and the new one does not, so
//! it is a no-op after the first launch and never overwrites Relined's data.

use std::path::{Path, PathBuf};
use tauri::{AppHandle, Manager};

pub const LEGACY_ID: &str = "chat.ironline.desktop";
const LEGACY_NAME: &str = "ironline";
const NEW_NAME: &str = "relined";

/// Folders named after the identifier: the app's own data dirs plus, on
/// macOS, the ones WebKit keeps per bundle id.
fn id_dirs(app: &AppHandle) -> Vec<PathBuf> {
    let p = app.path();
    let mut dirs: Vec<PathBuf> = [p.app_data_dir(), p.app_local_data_dir(), p.app_config_dir()]
        .into_iter()
        .flatten()
        .collect();
    #[cfg(target_os = "macos")]
    if let Ok(home) = p.home_dir() {
        let id = &app.config().identifier;
        dirs.push(home.join("Library/WebKit").join(id));
        dirs.push(home.join("Library/HTTPStorages").join(id));
    }
    dirs.sort();
    dirs.dedup();
    dirs
}

pub fn move_dirs(app: &AppHandle) {
    let id = app.config().identifier.clone();
    for new in id_dirs(app) {
        if new.file_name().and_then(|n| n.to_str()) != Some(id.as_str()) {
            continue;
        }
        let Some(parent) = new.parent() else { continue };
        move_dir(&parent.join(LEGACY_ID), &new);
    }
}

/// Renames `old` to `new` when `old` exists and `new` is missing or empty.
/// Returns whether it moved.
pub fn move_dir(old: &Path, new: &Path) -> bool {
    if !old.is_dir() {
        return false;
    }
    if new.exists() {
        let empty = std::fs::read_dir(new).map(|mut d| d.next().is_none()).unwrap_or(false);
        if !empty || std::fs::remove_dir(new).is_err() {
            return false;
        }
    }
    match std::fs::rename(old, new) {
        Ok(()) => {
            log::info!("migrated {} -> {}", old.display(), new.display());
            true
        }
        Err(e) => {
            log::warn!("could not move {} to {}: {e}", old.display(), new.display());
            false
        }
    }
}

/// `ironline:settings` → `relined:settings`, `ironline:plugin_states` → …
pub fn rename_vault_keys(store: &crate::store::SecureStore) {
    let old: Vec<String> = store.keys().into_iter().filter(|k| k.contains(LEGACY_NAME)).collect();
    if old.is_empty() {
        return;
    }
    for k in &old {
        let new = k.replace(LEGACY_NAME, NEW_NAME);
        if store.get(&new).is_none() {
            if let Some(v) = store.get(k) {
                store.set(&new, &v);
            }
        }
    }
    store.delete_many(old.iter().map(String::as_str));
    store.when_durable();
}

/// macOS: the old app registered `~/Library/LaunchAgents/Ironline.plist`,
/// which would keep opening the old app at login. Replace it with Relined's.
pub fn move_login_item(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    {
        let Ok(home) = app.path().home_dir() else { return };
        let old = home.join("Library/LaunchAgents/Ironline.plist");
        if !old.exists() {
            return;
        }
        let _ = std::fs::remove_file(&old);
        use tauri_plugin_autostart::ManagerExt;
        if let Err(e) = app.autolaunch().enable() {
            log::warn!("could not move the login item: {e}");
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = app;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> PathBuf {
        let d = std::env::temp_dir().join(format!("relined-migrate-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn moves_old_dir_when_new_is_missing_or_empty() {
        let root = tmp();
        let (old, new) = (root.join(LEGACY_ID), root.join("chat.relined.desktop"));
        std::fs::create_dir_all(old.join("secure")).unwrap();
        std::fs::write(old.join("secure/vault.json"), "{}").unwrap();
        std::fs::create_dir_all(&new).unwrap(); // empty: created by an earlier launch
        assert!(move_dir(&old, &new));
        assert!(new.join("secure/vault.json").exists());
        assert!(!old.exists());
        // Second launch: nothing left to move.
        assert!(!move_dir(&old, &new));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn never_overwrites_existing_data() {
        let root = tmp();
        let (old, new) = (root.join(LEGACY_ID), root.join("chat.relined.desktop"));
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("a"), "old").unwrap();
        std::fs::create_dir_all(&new).unwrap();
        std::fs::write(new.join("a"), "new").unwrap();
        assert!(!move_dir(&old, &new));
        assert_eq!(std::fs::read_to_string(new.join("a")).unwrap(), "new");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn renames_vault_keys() {
        let s = crate::store::SecureStore::open_in_memory_for_tests();
        s.set("ironline:settings", "{\"a\":1}");
        s.set("ironline:plugin_states", "{}");
        s.set("relined:plugin_states", "{\"kept\":true}");
        s.set("other", "x");
        rename_vault_keys(&s);
        assert_eq!(s.get("relined:settings").as_deref(), Some("{\"a\":1}"));
        assert_eq!(s.get("relined:plugin_states").as_deref(), Some("{\"kept\":true}"));
        assert!(s.get("ironline:settings").is_none());
        assert_eq!(s.get("other").as_deref(), Some("x"));
    }
}
