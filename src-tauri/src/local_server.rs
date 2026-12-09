//! Serves the bundled UI on `http://127.0.0.1:42917`, the origin Cipherline's
//! API allows for desktop clients (its CORS allowlist is exact: the official
//! Electron app serves its renderer from this same loopback port). Loading the
//! UI from Tauri's own `tauri://` / `http://tauri.localhost` origin would make
//! every API request fail CORS.
//!
//! Mirrors upstream's static server: GET/HEAD only, embedded assets only (no
//! filesystem access, so no path traversal), SPA fallback to index.html, and
//! the CSP sent as a header on every response.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;
use tauri::{AppHandle, Runtime};

pub const PORT: u16 = 42917;
pub const ORIGIN: &str = "http://127.0.0.1:42917";

/// Binds the port now (so a conflict is reported before the window opens) and
/// serves on a background thread.
pub fn start<R: Runtime>(app: &AppHandle<R>) -> std::io::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", PORT))?;
    let csp = app.config().app.security.csp.as_ref().map(|c| c.to_string()).unwrap_or_default();
    let app = app.clone();
    std::thread::Builder::new().name("ironline-ui-server".into()).spawn(move || {
        for stream in listener.incoming().flatten() {
            let (app, csp) = (app.clone(), csp.clone());
            std::thread::spawn(move || {
                let _ = handle(&app, &csp, stream);
            });
        }
    })?;
    Ok(())
}

fn handle<R: Runtime>(app: &AppHandle<R>, csp: &str, mut stream: TcpStream) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    // At most 64 KB of request is read: this only ever serves our own webview.
    let mut reader = BufReader::new(stream.try_clone()?.take(64 * 1024));
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    // Drain headers (bounded) so the client sees a clean response.
    let mut line = String::new();
    for _ in 0..100 {
        line.clear();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" || line == "\n" {
            break;
        }
    }
    let mut parts = request_line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or("/"));
    if method != "GET" && method != "HEAD" {
        return stream.write_all(b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    }
    let path = target.split(['?', '#']).next().unwrap_or("/");
    let resolver = app.asset_resolver();
    let asset = resolver
        .get(path.to_string())
        .or_else(|| resolver.get("index.html".to_string()));
    let Some(asset) = asset else {
        return stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    };
    // Tauri's per-asset CSP carries the hashes it computed for inline scripts.
    let csp = asset.csp_header.clone().unwrap_or_else(|| csp.to_string());
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nContent-Security-Policy: {}\r\n\
         X-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n",
        asset.mime_type,
        asset.bytes.len(),
        csp
    );
    stream.write_all(head.as_bytes())?;
    if method == "GET" {
        stream.write_all(&asset.bytes)?;
    }
    stream.flush()
}
