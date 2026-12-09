//! Desktop shell: main window, tray, badges, theme painting and deep links.

use crate::Core;
use serde_json::{json, Value};
use std::sync::Arc;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

pub const THEME_IDS: &[&str] = &["dark", "light", "midnight", "hc-dark", "hc-light"];

pub fn main_window(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window("main")
}

/// Send an event to the renderer the way Electron's `webContents.send` did:
/// the payload is the positional argument list.
pub fn send(app: &AppHandle, channel: &str, args: Value) {
    let _ = app.emit_to("main", channel, args);
}

pub fn show_main(app: &AppHandle) {
    if let Some(w) = main_window(app) {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

// ── Theme ──────────────────────────────────────────────────────────────────

pub fn system_dark(app: &AppHandle) -> bool {
    main_window(app).and_then(|w| w.theme().ok()).map_or(true, |t| t == tauri::Theme::Dark)
}

/// Upstream `deviceThemeState()` → `{ id, pref, custom? }`.
pub fn theme_state(core: &Core, app: &AppHandle) -> Value {
    let pref = core.store.get("theme_pref").unwrap_or_else(|| "system".into());
    if pref == "custom" {
        if let Some(custom) = core.store.get("theme_custom").and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
            let base = custom.get("base").and_then(Value::as_str).filter(|b| THEME_IDS.contains(b)).unwrap_or("dark");
            return json!({ "id": base, "pref": "custom", "custom": custom });
        }
    }
    let id = if pref == "system" || !THEME_IDS.contains(&pref.as_str()) {
        if system_dark(app) { "dark" } else { "light" }
    } else {
        pref.as_str()
    };
    json!({ "id": id, "pref": if THEME_IDS.contains(&pref.as_str()) { pref.as_str() } else { "system" } })
}

pub fn paint_theme(app: &AppHandle, state: &Value) {
    let id = state.get("id").and_then(Value::as_str).unwrap_or("dark");
    let (r, g, b) = match id {
        "light" | "hc-light" => (0xf5, 0xf7, 0xfa),
        "midnight" => (0x05, 0x07, 0x0d),
        _ => (0x0b, 0x10, 0x1a),
    };
    if let Some(w) = main_window(app) {
        let _ = w.set_background_color(Some(tauri::window::Color(r, g, b, 255)));
    }
    send(app, "theme:changed", json!([state]));
}

// ── Badge / attention ──────────────────────────────────────────────────────

pub fn set_badge(app: &AppHandle, count: i64) {
    if let Some(w) = main_window(app) {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let _ = w.set_badge_count(if count > 0 { Some(count) } else { None });
        }
        #[cfg(target_os = "windows")]
        {
            let _ = &w;
            let _ = count;
        }
    }
}

pub fn flash(app: &AppHandle) {
    if let Some(w) = main_window(app) {
        if !w.is_focused().unwrap_or(false) {
            let _ = w.request_user_attention(Some(tauri::UserAttentionType::Informational));
        }
    }
}

// ── Tray ───────────────────────────────────────────────────────────────────

pub fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open Ironline", true, None::<&str>)?;
    let online = MenuItem::with_id(app, "status:online", "Online", true, None::<&str>)?;
    let away = MenuItem::with_id(app, "status:away", "Away", true, None::<&str>)?;
    let dnd_status = MenuItem::with_id(app, "status:dnd", "Do Not Disturb", true, None::<&str>)?;
    let offline = MenuItem::with_id(app, "status:offline", "Invisible", true, None::<&str>)?;
    let status = Submenu::with_items(app, "Status", true, &[&online, &away, &dnd_status, &offline])?;
    let pause = CheckMenuItem::with_id(app, "dnd", "Pause notifications", true, false, None::<&str>)?;
    let lock = MenuItem::with_id(app, "lock", "Lock", true, None::<&str>)?;
    let sign_out = MenuItem::with_id(app, "sign-out", "Sign out", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit Ironline", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&open, &sep, &status, &pause, &lock, &sep2, &sign_out, &quit])?;

    TrayIconBuilder::with_id("ironline")
        .icon(app.default_window_icon().cloned().expect("window icon"))
        .tooltip("Ironline")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => show_main(app),
            "dnd" => send(app, "tray:toggle-dnd", json!([])),
            "lock" => send(app, "tray:lock", json!([])),
            "sign-out" => {
                show_main(app);
                send(app, "tray:sign-out", json!([]));
            }
            "quit" => {
                if let Some(core) = app.try_state::<Arc<Core>>() {
                    core.quitting.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                send(app, "app:before-quit", json!([]));
                app.exit(0);
            }
            id if id.starts_with("status:") => send(app, "tray:set-status", json!([&id[7..]])),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
                show_main(tray.app_handle());
            }
        })
        .build(app)?;
    Ok(())
}

pub fn update_tray(app: &AppHandle, state: &Value) {
    if let Some(tray) = app.tray_by_id("ironline") {
        let unread = state.get("unreadCount").and_then(Value::as_i64).unwrap_or(0);
        let tip = if unread > 0 { format!("Ironline — {unread} unread") } else { "Ironline".into() };
        let _ = tray.set_tooltip(Some(tip));
    }
}

// ── Deep links ─────────────────────────────────────────────────────────────

/// Accepts `ironline://` and `cipherline://` links (invite/ref/theme).
pub fn handle_deep_link(app: &AppHandle, core: &Core, url: &str) {
    if url.len() > 2048 || url.contains(char::is_whitespace) {
        return;
    }
    let rest = url
        .strip_prefix("ironline://")
        .or_else(|| url.strip_prefix("cipherline://"))
        .unwrap_or("");
    let code_ok = |c: &str| !c.is_empty() && c.len() <= 64 && c.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    show_main(app);
    if let Some(code) = rest.strip_prefix("invite/").map(|c| c.trim_end_matches('/')) {
        if code_ok(code) {
            *core.pending_invite.lock() = Some(code.to_string());
            send(app, "deep-link:invite", json!([code]));
        }
    } else if let Some(code) = rest.strip_prefix("ref/").map(|c| c.trim_end_matches('/')) {
        if code_ok(code) {
            let code = code.to_uppercase();
            *core.pending_ref.lock() = Some(code.clone());
            send(app, "deep-link:ref", json!([code]));
        }
    } else if let Some(idx) = rest.find("#clth1.") {
        if rest.starts_with("theme") {
            let code = &rest[idx + 1..];
            if code.len() <= 1024 && code[6..].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
                *core.pending_theme.lock() = Some(code.to_string());
                send(app, "deep-link:theme", json!([code]));
            }
        }
    }
}
