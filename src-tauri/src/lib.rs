//! Relined — Tauri backend.
//!
//! Replaces Cipherline Desktop's Electron main process. The React UI is
//! unchanged upstream code talking to `window.electronAPI`; that API is
//! provided by `src/relined/bridge` and lands in [`ipc::dispatch`].

mod account_crypto;
mod channel_keys;
mod e2ee;
mod files;
mod identity;
mod ipc;
mod local_server;
mod migrate;
mod plugins;
mod primitives;
mod profiler;
mod shell;
mod store;

use parking_lot::Mutex;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};

pub struct Core {
    pub store: Arc<store::SecureStore>,
    pub identity: identity::Identity,
    pub channels: Arc<channel_keys::ChannelKeys>,
    pub e2ee: e2ee::E2ee,
    pub links: account_crypto::LinkSessions,
    pub files: files::Files,
    pub plugins: plugins::Plugins,
    pub pending_invite: Mutex<Option<String>>,
    pub pending_ref: Mutex<Option<String>>,
    pub pending_theme: Mutex<Option<String>>,
    pub quitting: AtomicBool,
    started: Instant,
    pub proc_stats: profiler::ProcStats,
}

fn default_settings() -> Value {
    json!({
        "closeToTray": true,
        "notifications": { "enabled": true },
        "performance": {
            "backgroundThrottling": true,
            "reduceMotion": false,
            "lazyMedia": true,
            "spellcheck": true
        },
        "plugins": { "safeMode": false },
        "developer": { "devtools": false, "profiler": false, "profilerOverlay": true }
    })
}

fn merge(base: &mut Value, patch: &Value) {
    match (base, patch) {
        (Value::Object(b), Value::Object(p)) => {
            for (k, v) in p {
                match b.get_mut(k) {
                    Some(slot) if slot.is_object() && v.is_object() => merge(slot, v),
                    // Only keys that exist in the defaults, with the same type, are accepted.
                    Some(slot) if std::mem::discriminant(slot) == std::mem::discriminant(v) => *slot = v.clone(),
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

impl Core {
    pub fn relined_settings(&self) -> Value {
        let mut s = default_settings();
        if let Some(saved) = self.store.get("relined:settings").and_then(|r| serde_json::from_str::<Value>(&r).ok()) {
            merge(&mut s, &saved);
        }
        s
    }

    pub fn relined_setting_bool(&self, path: &str, default: bool) -> bool {
        let s = self.relined_settings();
        path.split('.').try_fold(&s, |v, k| v.get(k)).and_then(Value::as_bool).unwrap_or(default)
    }

    pub fn set_relined_settings(&self, app: &AppHandle, patch: &Value) -> Result<Value, String> {
        if !patch.is_object() {
            return Err("settings patch must be an object".into());
        }
        let mut s = self.relined_settings();
        merge(&mut s, patch);
        self.store.set("relined:settings", &s.to_string());
        if let Some(close_to_tray) = s.get("closeToTray").and_then(Value::as_bool) {
            self.store.set("minimizeToTray", if close_to_tray { "true" } else { "false" });
        }
        apply_live_settings(app, &s);
        shell::send(app, "relined:settings-changed", json!([s.clone()]));
        Ok(s)
    }

    pub fn perf_snapshot(&self) -> Value {
        json!({
            "uptimeMs": self.started.elapsed().as_millis() as u64,
            "storeEntries": self.store.keys().len(),
            "process": self.proc_stats.sample(),
        })
    }
}

fn apply_live_settings(app: &AppHandle, s: &Value) {
    let Some(w) = shell::main_window(app) else { return };
    #[cfg(debug_assertions)]
    let _ = &w;
    #[cfg(not(debug_assertions))]
    {
        let dev = s.pointer("/developer/devtools").and_then(Value::as_bool).unwrap_or(false);
        if !dev && w.is_devtools_open() {
            w.close_devtools();
        }
    }
    let _ = (w, s);
}

fn macos_major() -> Option<u32> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    tauri_plugin_os::version().to_string().split('.').next()?.parse().ok()
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            shell::show_main(app);
            if let (Some(core), Some(url)) = (
                app.try_state::<Arc<Core>>(),
                argv.iter().find(|a| a.starts_with("relined://") || a.starts_with("cipherline://")),
            ) {
                shell::handle_deep_link(app, &core, url);
            }
        }))
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_os::init())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_autostart::init(tauri_plugin_autostart::MacosLauncher::LaunchAgent, Some(vec!["--minimized"])))
        .invoke_handler(tauri::generate_handler![ipc::ipc_invoke, ipc::ipc_send])
        .setup(|app| {
            let handle = app.handle().clone();
            // Before anything opens the data folder or the webview (migrate.rs).
            migrate::move_dirs(&handle);
            let data_dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&data_dir)?;
            let store = store::SecureStore::open(data_dir.join("secure"));
            migrate::rename_vault_keys(&store);
            let channels = Arc::new(channel_keys::ChannelKeys::new(store.clone()));
            let core = Arc::new(Core {
                identity: identity::Identity::new(store.clone()),
                e2ee: e2ee::E2ee::new(store.clone(), channels.clone()),
                channels,
                links: Default::default(),
                files: files::Files::new(data_dir.clone()),
                plugins: plugins::Plugins::new(data_dir.join("plugins"), store.clone()),
                store,
                pending_invite: Mutex::new(None),
                pending_ref: Mutex::new(None),
                pending_theme: Mutex::new(None),
                quitting: AtomicBool::new(false),
                started: Instant::now(),
                proc_stats: profiler::ProcStats::new(),
            });
            app.manage(core.clone());

            // Boot data the renderer needs synchronously (upstream used sendSync).
            let theme = shell::theme_state(&core, &handle);
            let settings = core.relined_settings();
            let boot = json!({
                "platform": if cfg!(target_os = "macos") { "mac" } else if cfg!(target_os = "windows") { "windows" } else { "linux" },
                "macOSMajor": macos_major(),
                "theme": theme,
                "settings": settings,
                "version": env!("CARGO_PKG_VERSION"),
            });
            let start_minimized = std::env::args().any(|a| a == "--minimized")
                && core.store.get("startMinimized").is_some_and(|v| v == "true");
            let throttle = settings.pointer("/performance/backgroundThrottling").and_then(Value::as_bool).unwrap_or(true);

            // The UI must load from the loopback origin Cipherline's API allows
            // (see local_server.rs). In dev, devUrl is that same origin (vite).
            let url = if tauri::is_dev() {
                WebviewUrl::App("index.html".into())
            } else {
                if let Err(e) = local_server::start(&handle) {
                    use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
                    handle
                        .dialog()
                        .message(format!(
                            "Relined couldn't open 127.0.0.1:{} ({e}).\n\nCipherline only accepts desktop clients served from that address, \
                             and another app is using it — usually the official Cipherline app. Quit it and start Relined again.",
                            local_server::PORT
                        ))
                        .kind(MessageDialogKind::Error)
                        .title("Relined")
                        .blocking_show();
                    std::process::exit(1);
                }
                WebviewUrl::External(local_server::ORIGIN.parse().expect("valid origin"))
            };
            let mut builder = WebviewWindowBuilder::new(app, "main", url)
                .title("Relined")
                .inner_size(1280.0, 820.0)
                .min_inner_size(940.0, 560.0)
                .visible(!start_minimized)
                .disable_drag_drop_handler() // keep HTML5 drag-and-drop for attachments
                .initialization_script(&format!("window.__RELINED_BOOT__ = {boot};"))
                // Release builds offer the inspector only when Settings → Relined →
                // Developer turns it on (read at window creation, so after a restart).
                .devtools(cfg!(debug_assertions) || settings.pointer("/developer/devtools").and_then(Value::as_bool).unwrap_or(false));
            if !throttle {
                builder = builder.background_throttling(tauri::utils::config::BackgroundThrottlingPolicy::Disabled);
            }
            #[cfg(target_os = "macos")]
            {
                builder = builder.title_bar_style(tauri::TitleBarStyle::Overlay).hidden_title(true);
            }
            #[cfg(not(target_os = "macos"))]
            {
                builder = builder.decorations(false);
            }
            let window = builder.build()?;
            shell::paint_theme(&handle, &theme);

            shell::build_tray(&handle)?;
            migrate::move_login_item(&handle);

            // Deep links delivered at launch / while running.
            {
                use tauri_plugin_deep_link::DeepLinkExt;
                #[cfg(any(windows, target_os = "linux"))]
                let _ = app.deep_link().register_all();
                let (h, c) = (handle.clone(), core.clone());
                app.deep_link().on_open_url(move |event| {
                    for url in event.urls() {
                        shell::handle_deep_link(&h, &c, url.as_str());
                    }
                });
                if let Ok(Some(urls)) = app.deep_link().get_current() {
                    for url in urls {
                        shell::handle_deep_link(&handle, &core, url.as_str());
                    }
                }
            }

            // Close → hide to tray (upstream "minimize to tray").
            {
                let (h, c) = (handle.clone(), core.clone());
                window.on_window_event(move |ev| match ev {
                    WindowEvent::CloseRequested { api, .. } => {
                        let to_tray = c.store.get("minimizeToTray").map_or(true, |v| v == "true");
                        if to_tray && !c.quitting.load(Ordering::SeqCst) {
                            api.prevent_close();
                            if let Some(w) = shell::main_window(&h) {
                                let _ = w.hide();
                            }
                            shell::send(&h, "window:hide", json!([]));
                        }
                    }
                    WindowEvent::Focused(true) => shell::send(&h, "window:focus", json!([])),
                    WindowEvent::Focused(false) => shell::send(&h, "window:blur", json!([])),
                    WindowEvent::Resized(_) => {
                        if let Some(w) = shell::main_window(&h) {
                            if w.is_minimized().unwrap_or(false) {
                                shell::send(&h, "window:minimize", json!([]));
                            }
                            shell::send(&h, "win:maximized", json!([w.is_maximized().unwrap_or(false)]));
                        }
                    }
                    WindowEvent::ThemeChanged(_) => {
                        let st = shell::theme_state(&c, &h);
                        if c.store.get("theme_pref").map_or(true, |p| p == "system") {
                            shell::paint_theme(&h, &st);
                        }
                    }
                    _ => {}
                });
            }

            // Background housekeeping: batched replay-set persistence (every 2 s
            // instead of per message) and daily key pruning.
            {
                let c = core.clone();
                std::thread::Builder::new().name("relined-housekeeping".into()).spawn(move || {
                    let mut last_prune = Instant::now() - Duration::from_secs(24 * 3600);
                    loop {
                        std::thread::sleep(Duration::from_secs(2));
                        c.e2ee.flush_replay();
                        if last_prune.elapsed() > Duration::from_secs(6 * 3600) {
                            c.channels.prune_old_keys();
                            c.identity.prune_superseded_spks(chrono::Utc::now().timestamp_millis());
                            last_prune = Instant::now();
                        }
                    }
                })?;
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building Relined")
        .run(|app, event| match event {
            tauri::RunEvent::ExitRequested { .. } | tauri::RunEvent::Exit => {
                if let Some(core) = app.try_state::<Arc<Core>>() {
                    core.e2ee.flush_replay();
                    core.store.when_durable();
                }
            }
            #[cfg(target_os = "macos")]
            tauri::RunEvent::Reopen { .. } => shell::show_main(app),
            _ => {}
        });
}
