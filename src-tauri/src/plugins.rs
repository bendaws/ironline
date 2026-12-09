//! Plugin registry: discovery, manifests, permission grants, per-plugin
//! storage and the network proxy. Plugin *code* runs in the webview inside an
//! isolated Web Worker (see `src/ironline/plugins/`); everything a plugin can
//! touch outside that worker goes through a permission check here or in the
//! host broker.
//!
//! Layout: `<app data>/plugins/<id>/manifest.json` + the compiled `main` file.

use crate::primitives::Result;
use crate::store::SecureStore;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Every permission a plugin may request. Anything else in a manifest is rejected.
pub const KNOWN_PERMISSIONS: &[&str] = &[
    "messages:read",      // see decrypted incoming + outgoing messages
    "messages:transform", // rewrite your outgoing messages before they are encrypted
    "ui:css",             // inject stylesheets
    "ui:settings",        // add a settings panel under Ironline → Plugins
    "ui:commands",        // register slash commands
    "ui:toast",           // show in-app toasts
    "notifications",      // show OS notifications
    "storage",            // private key/value storage
];

const MAX_CODE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_STORAGE_VALUE: usize = 256 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub author: String,
    #[serde(default = "default_main")]
    pub main: String,
    #[serde(default)]
    pub permissions: Vec<String>,
    /// Hosts the plugin may reach with `ironline.net.fetch` (https only).
    #[serde(default)]
    pub network: Vec<String>,
    /// Minimum Ironline version (semver).
    #[serde(default)]
    pub ironline: Option<String>,
}

fn default_main() -> String {
    "index.js".into()
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PluginState {
    pub enabled: bool,
    /// Permissions the user approved. A plugin only gets the intersection of
    /// what its manifest asks for and what is granted here.
    pub granted: BTreeSet<String>,
    pub granted_network: BTreeSet<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginInfo {
    pub manifest: Manifest,
    pub state: PluginState,
    pub dir: PathBuf,
    /// Requested but not yet approved — the UI asks before enabling.
    pub pending_permissions: Vec<String>,
    pub pending_network: Vec<String>,
    pub error: Option<String>,
}

pub struct Plugins {
    dir: PathBuf,
    store: Arc<SecureStore>,
    states: Mutex<BTreeMap<String, PluginState>>,
    http: reqwest::Client,
}

fn valid_id(id: &str) -> bool {
    (3..=64).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
        && !id.starts_with(['.', '-'])
}

pub fn validate_manifest(m: &Manifest) -> Result<()> {
    if !valid_id(&m.id) {
        return Err(format!("invalid plugin id '{}': use 3–64 chars of a-z, 0-9, '-', '.'", m.id));
    }
    if m.name.trim().is_empty() || m.name.len() > 80 {
        return Err("plugin name must be 1–80 characters".into());
    }
    semver::Version::parse(&m.version).map_err(|e| format!("version is not semver: {e}"))?;
    if m.main.contains("..") || m.main.starts_with(['/', '\\']) || !m.main.ends_with(".js") {
        return Err("main must be a relative .js file inside the plugin folder".into());
    }
    for p in &m.permissions {
        if !KNOWN_PERMISSIONS.contains(&p.as_str()) {
            return Err(format!("unknown permission '{p}'"));
        }
    }
    for h in &m.network {
        if h.is_empty() || h.contains(['/', ':', '*']) || h.len() > 253 {
            return Err(format!("network entries must be bare host names, got '{h}'"));
        }
    }
    if let Some(req) = &m.ironline {
        let req = semver::VersionReq::parse(req).map_err(|e| format!("bad ironline version range: {e}"))?;
        let ours = semver::Version::parse(env!("CARGO_PKG_VERSION")).unwrap();
        if !req.matches(&ours) {
            return Err(format!("needs Ironline {req}, this is {ours}"));
        }
    }
    Ok(())
}

impl Plugins {
    pub fn new(dir: PathBuf, store: Arc<SecureStore>) -> Self {
        let _ = std::fs::create_dir_all(&dir);
        let states = store
            .get("ironline:plugin_states")
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        Plugins {
            dir,
            store,
            states: Mutex::new(states),
            http: reqwest::Client::builder()
                .user_agent(concat!("Ironline-Plugin/", env!("CARGO_PKG_VERSION")))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn save_states(&self, states: &BTreeMap<String, PluginState>) {
        self.store.set("ironline:plugin_states", &serde_json::to_string(states).unwrap());
    }

    fn read_manifest(dir: &Path) -> Result<Manifest> {
        let raw = std::fs::read(dir.join("manifest.json")).map_err(|e| format!("manifest.json: {e}"))?;
        let m: Manifest = serde_json::from_slice(&raw).map_err(|e| format!("manifest.json: {e}"))?;
        validate_manifest(&m)?;
        Ok(m)
    }

    pub fn list(&self) -> Vec<PluginInfo> {
        let states = self.states.lock().clone();
        let mut out = Vec::new();
        let Ok(rd) = std::fs::read_dir(&self.dir) else { return out };
        for entry in rd.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            match Self::read_manifest(&path) {
                Ok(m) => {
                    let state = states.get(&m.id).cloned().unwrap_or_default();
                    let pending_permissions =
                        m.permissions.iter().filter(|p| !state.granted.contains(*p)).cloned().collect();
                    let pending_network = m.network.iter().filter(|h| !state.granted_network.contains(*h)).cloned().collect();
                    let error = (path.file_name().and_then(|n| n.to_str()) != Some(m.id.as_str()))
                        .then(|| format!("folder name must match the plugin id '{}'", m.id));
                    out.push(PluginInfo { manifest: m, state, dir: path, pending_permissions, pending_network, error });
                }
                Err(e) => out.push(PluginInfo {
                    manifest: Manifest {
                        id: path.file_name().and_then(|n| n.to_str()).unwrap_or("?").to_string(),
                        name: path.file_name().and_then(|n| n.to_str()).unwrap_or("?").to_string(),
                        version: "0.0.0".into(),
                        description: String::new(),
                        author: String::new(),
                        main: default_main(),
                        permissions: vec![],
                        network: vec![],
                        ironline: None,
                    },
                    state: PluginState::default(),
                    dir: path,
                    pending_permissions: vec![],
                    pending_network: vec![],
                    error: Some(e),
                }),
            }
        }
        out.sort_by(|a, b| a.manifest.name.to_lowercase().cmp(&b.manifest.name.to_lowercase()));
        out
    }

    fn find(&self, id: &str) -> Result<PluginInfo> {
        self.list()
            .into_iter()
            .find(|p| p.manifest.id == id && p.error.is_none())
            .ok_or_else(|| format!("plugin '{id}' is not installed or is invalid"))
    }

    /// Enable with the given grants. Grants are clipped to what the manifest asks for.
    pub fn set_enabled(&self, id: &str, enabled: bool, grant: Option<(Vec<String>, Vec<String>)>) -> Result<PluginState> {
        let info = self.find(id)?;
        let mut states = self.states.lock();
        let st = states.entry(id.to_string()).or_default();
        if let Some((perms, hosts)) = grant {
            st.granted = perms.into_iter().filter(|p| info.manifest.permissions.contains(p)).collect();
            st.granted_network = hosts.into_iter().filter(|h| info.manifest.network.contains(h)).collect();
        }
        st.enabled = enabled;
        let out = st.clone();
        self.save_states(&states);
        Ok(out)
    }

    /// Code + effective permissions for an enabled plugin.
    pub fn load(&self, id: &str) -> Result<serde_json::Value> {
        let info = self.find(id)?;
        if !info.state.enabled {
            return Err(format!("plugin '{id}' is disabled"));
        }
        let main = info.dir.join(&info.manifest.main);
        let main = std::fs::canonicalize(&main).map_err(|e| e.to_string())?;
        if !main.starts_with(std::fs::canonicalize(&info.dir).map_err(|e| e.to_string())?) {
            return Err("plugin main escapes its folder".into());
        }
        if std::fs::metadata(&main).map_err(|e| e.to_string())?.len() > MAX_CODE_BYTES {
            return Err("plugin code is larger than 4 MB".into());
        }
        let code = std::fs::read_to_string(&main).map_err(|e| e.to_string())?;
        let perms: Vec<&String> = info.manifest.permissions.iter().filter(|p| info.state.granted.contains(*p)).collect();
        let hosts: Vec<&String> = info.manifest.network.iter().filter(|h| info.state.granted_network.contains(*h)).collect();
        Ok(serde_json::json!({ "manifest": info.manifest, "code": code, "permissions": perms, "network": hosts }))
    }

    /// Copy a plugin folder the user picked into the plugins directory.
    pub fn install_from_dir(&self, src: &Path) -> Result<Manifest> {
        let m = Self::read_manifest(src)?;
        let dest = self.dir.join(&m.id);
        if dest.exists() {
            std::fs::remove_dir_all(&dest).map_err(|e| e.to_string())?;
        }
        copy_dir(src, &dest, 0).map_err(|e| e.to_string())?;
        // An updated plugin must be re-approved if it asks for anything new.
        let mut states = self.states.lock();
        if let Some(st) = states.get_mut(&m.id) {
            if m.permissions.iter().any(|p| !st.granted.contains(p)) || m.network.iter().any(|h| !st.granted_network.contains(h)) {
                st.enabled = false;
            }
        }
        self.save_states(&states);
        Ok(m)
    }

    pub fn uninstall(&self, id: &str) -> Result<()> {
        if !valid_id(id) {
            return Err("invalid id".into());
        }
        let dest = self.dir.join(id);
        if dest.exists() {
            std::fs::remove_dir_all(&dest).map_err(|e| e.to_string())?;
        }
        let mut states = self.states.lock();
        states.remove(id);
        self.save_states(&states);
        drop(states);
        let keys = self.store.keys_with_prefix(&format!("plugin:{id}:"));
        self.store.delete_many(keys.iter().map(String::as_str));
        Ok(())
    }

    pub fn has_permission(&self, id: &str, perm: &str) -> bool {
        self.require(id, perm).is_ok()
    }

    fn require(&self, id: &str, perm: &str) -> Result<PluginState> {
        let st = self.states.lock().get(id).cloned().unwrap_or_default();
        if !st.enabled || !st.granted.contains(perm) {
            return Err(format!("plugin '{id}' does not have the '{perm}' permission"));
        }
        Ok(st)
    }

    pub fn storage_get(&self, id: &str, key: &str) -> Result<Option<String>> {
        self.require(id, "storage")?;
        Ok(self.store.get(&format!("plugin:{id}:{key}")))
    }

    pub fn storage_set(&self, id: &str, key: &str, value: Option<&str>) -> Result<()> {
        self.require(id, "storage")?;
        if key.is_empty() || key.len() > 128 || key.starts_with("__") {
            return Err("storage key must be 1–128 chars".into());
        }
        let k = format!("plugin:{id}:{key}");
        match value {
            Some(v) if v.len() > MAX_STORAGE_VALUE => Err("storage value larger than 256 KB".into()),
            Some(v) => {
                self.store.set(&k, v);
                Ok(())
            }
            None => {
                self.store.delete(&k);
                Ok(())
            }
        }
    }

    /// Values for a plugin's declared settings panel (needs `ui:settings`).
    pub fn settings_get(&self, id: &str) -> Result<Option<String>> {
        self.require(id, "ui:settings")?;
        Ok(self.store.get(&format!("plugin:{id}:__settings")))
    }

    pub fn settings_set(&self, id: &str, json: &str) -> Result<()> {
        self.require(id, "ui:settings")?;
        if json.len() > MAX_STORAGE_VALUE || serde_json::from_str::<serde_json::Value>(json).map_or(true, |v| !v.is_object()) {
            return Err("plugin settings must be a JSON object under 256 KB".into());
        }
        self.store.set(&format!("plugin:{id}:__settings"), json);
        Ok(())
    }

    /// `ironline.net.fetch` — https only, to hosts the user approved for this plugin.
    pub async fn net_fetch(&self, id: &str, url: &str, method: &str, body: Option<String>) -> Result<serde_json::Value> {
        let st = self.states.lock().get(id).cloned().unwrap_or_default();
        let parsed = url::Url::parse(url).map_err(|_| "invalid URL".to_string())?;
        let host = parsed.host_str().unwrap_or_default().to_string();
        if !st.enabled || parsed.scheme() != "https" || !st.granted_network.contains(&host) {
            return Err(format!("plugin '{id}' may not reach {host}"));
        }
        let m = reqwest::Method::from_bytes(method.as_bytes()).map_err(|_| "bad method".to_string())?;
        let mut req = self.http.request(m, parsed);
        if let Some(b) = body {
            req = req.body(b);
        }
        const MAX: usize = 8 * 1024 * 1024;
        let mut res = req.send().await.map_err(|e| e.to_string())?;
        let status = res.status().as_u16();
        let ctype = res.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        if res.content_length().is_some_and(|n| n > MAX as u64) {
            return Err("response larger than 8 MB".into());
        }
        // Read incrementally so a server that lies about (or omits) its length
        // cannot make us buffer more than the cap.
        let mut bytes = Vec::new();
        while let Some(chunk) = res.chunk().await.map_err(|e| e.to_string())? {
            if bytes.len() + chunk.len() > MAX {
                return Err("response larger than 8 MB".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(serde_json::json!({ "status": status, "contentType": ctype, "body": String::from_utf8_lossy(&bytes) }))
    }
}

fn copy_dir(src: &Path, dst: &Path, depth: u32) -> std::io::Result<()> {
    if depth > 8 {
        return Ok(());
    }
    std::fs::create_dir_all(dst)?;
    for e in std::fs::read_dir(src)? {
        let e = e?;
        let ft = e.file_type()?;
        let name = e.file_name();
        if name == "node_modules" || name == ".git" {
            continue;
        }
        if ft.is_dir() {
            copy_dir(&e.path(), &dst.join(&name), depth + 1)?;
        } else if ft.is_file() {
            std::fs::copy(e.path(), dst.join(&name))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> Manifest {
        Manifest {
            id: "word-filter".into(),
            name: "Word filter".into(),
            version: "1.0.0".into(),
            description: String::new(),
            author: String::new(),
            main: "index.js".into(),
            permissions: vec!["messages:transform".into()],
            network: vec![],
            ironline: Some(">=0.1.0".into()),
        }
    }

    #[test]
    fn manifest_validation() {
        assert!(validate_manifest(&manifest()).is_ok());
        let mut m = manifest();
        m.permissions.push("keys:read".into());
        assert!(validate_manifest(&m).is_err(), "unknown permissions are rejected");
        let mut m = manifest();
        m.main = "../evil.js".into();
        assert!(validate_manifest(&m).is_err());
        let mut m = manifest();
        m.network = vec!["https://x.com".into()];
        assert!(validate_manifest(&m).is_err());
    }

    #[test]
    fn grants_are_clipped_and_required() {
        let store = SecureStore::open_in_memory_for_tests();
        let dir = std::env::temp_dir().join(format!("ironline-plugins-{}", uuid::Uuid::new_v4()));
        let pdir = dir.join("word-filter");
        std::fs::create_dir_all(&pdir).unwrap();
        std::fs::write(pdir.join("manifest.json"), serde_json::to_vec(&manifest()).unwrap()).unwrap();
        std::fs::write(pdir.join("index.js"), "/* */").unwrap();
        let p = Plugins::new(dir, store);
        let st = p
            .set_enabled("word-filter", true, Some((vec!["messages:transform".into(), "storage".into()], vec![])))
            .unwrap();
        assert!(st.granted.contains("messages:transform"));
        assert!(!st.granted.contains("storage"), "cannot grant what the manifest did not ask for");
        assert!(p.storage_get("word-filter", "k").is_err());
        assert!(p.load("word-filter").is_ok());
    }
}
