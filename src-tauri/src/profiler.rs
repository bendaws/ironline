//! Backend half of the profiler (Settings → Performance → Profiler).
//!
//! The renderer measures frames, stalls, input latency, render and IPC timings
//! itself; what it cannot see is the native side: this process's memory and CPU,
//! and on Windows/Linux the webview's own processes (WebView2 and WebKitGTK run
//! them as children of this one). On macOS WKWebView's WebContent process is an
//! XPC service owned by launchd, so it is not attributable here and is reported
//! as absent rather than guessed.

use parking_lot::Mutex;
use serde_json::{json, Value};
use std::path::PathBuf;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

pub struct ProcStats {
    /// None when the platform refused process access; sampling then reports null.
    sys: Mutex<Option<System>>,
    pid: Pid,
}

impl ProcStats {
    pub fn new() -> Self {
        ProcStats { sys: Mutex::new(System::new().ok()), pid: Pid::from_u32(std::process::id()) }
    }

    /// Memory (bytes) and CPU (% of one core since the previous call) for this
    /// process and, where the platform allows, its child processes.
    pub fn sample(&self) -> Value {
        let mut guard = self.sys.lock();
        let Some(sys) = guard.as_mut() else { return Value::Null };
        // Children are only found by scanning every process; that is a few ms on
        // a busy machine, which is why the renderer samples every 2 s, not faster.
        let kind = ProcessRefreshKind::nothing().with_memory().with_cpu().with_exe(UpdateKind::OnlyIfNotSet);
        sys.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
        let Some(me) = sys.process(self.pid) else { return Value::Null };
        let mut children = Vec::new();
        let mut stack = vec![self.pid];
        while let Some(parent) = stack.pop() {
            for (pid, p) in sys.processes() {
                if p.parent() == Some(parent) && *pid != self.pid {
                    stack.push(*pid);
                    children.push(json!({
                        "name": p.name().to_string_lossy(),
                        "rss": p.memory(),
                        "cpu": round1(p.cpu_usage()),
                    }));
                }
            }
            if children.len() > 64 {
                break;
            }
        }
        json!({
            "rss": me.memory(),
            "virtual": me.virtual_memory(),
            "cpu": round1(me.cpu_usage()),
            "children": children,
            "webviewAttributable": !cfg!(target_os = "macos"),
        })
    }
}

fn round1(v: f32) -> f64 {
    (v as f64 * 10.0).round() / 10.0
}

/// Writes a profiler export to the Downloads folder (falls back to the app data
/// folder) and returns its path. The renderer builds the JSON; this only checks
/// that it parses, so a broken export fails here and not when someone opens it.
pub fn save_export(dir: Option<PathBuf>, fallback: PathBuf, json_text: &str) -> Result<PathBuf, String> {
    serde_json::from_str::<Value>(json_text).map_err(|e| format!("profile is not valid JSON: {e}"))?;
    let dir = dir.filter(|d| d.is_dir()).unwrap_or(fallback);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let path = dir.join(format!("relined-profile-{stamp}.json"));
    std::fs::write(&path, json_text).map_err(|e| e.to_string())?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_own_process() {
        let s = ProcStats::new();
        let v = s.sample();
        assert!(v["rss"].as_u64().unwrap() > 0);
        let v2 = s.sample();
        assert!(v2["cpu"].as_f64().is_some());
    }

    #[test]
    fn save_rejects_bad_json_and_writes_good() {
        let dir = std::env::temp_dir().join(format!("relined-prof-{}", std::process::id()));
        assert!(save_export(None, dir.clone(), "{nope").is_err());
        let p = save_export(None, dir.clone(), r#"{"schema":"x"}"#).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), r#"{"schema":"x"}"#);
        let _ = std::fs::remove_dir_all(dir);
    }
}
