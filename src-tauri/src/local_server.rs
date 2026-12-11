//! Serves the bundled UI on `http://127.0.0.1:42917`, the origin Cipherline's
//! API allows for desktop clients (its CORS allowlist is exact: the official
//! Electron app serves its renderer from this same loopback port). Loading the
//! UI from Tauri's own `tauri://` / `http://tauri.localhost` origin would make
//! every API request fail CORS.
//!
//! Mirrors upstream's static server: GET/HEAD only, embedded assets only (no
//! filesystem access, so no path traversal), SPA fallback to index.html, and
//! the CSP sent as a header on every response.
//!
//! Performance:
//! - async (hyper on Tauri's tokio runtime) with HTTP/1.1 keep-alive, so the
//!   burst of module/chunk requests at boot reuses a few connections instead
//!   of a thread + TCP handshake per file;
//! - Vite's content-hashed files (`/assets/*-<hash>.*`) are sent as
//!   `immutable` for a year: after the first launch the WebView takes them from
//!   its disk cache (along with any compiled-code cache it keeps for them)
//!   without asking us at all. A new build has new hashes, so this never
//!   serves stale code;
//! - everything else (index.html, sounds, models) carries an ETag and is
//!   revalidated, answered with `304` when unchanged;
//! - embedded assets are brotli-compressed by Tauri and decompressed on every
//!   lookup; that runs on the blocking pool, off the async workers. Responses
//!   are not re-compressed: on loopback it would only cost CPU on both ends.

use bytes::Bytes;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::header::{self, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use sha2::{Digest, Sha256};
use std::convert::Infallible;
use std::sync::Arc;
use tauri::{AppHandle, Runtime};

pub const PORT: u16 = 42917;
pub const ORIGIN: &str = "http://127.0.0.1:42917";

const IMMUTABLE: &str = "public, max-age=31536000, immutable";
const REVALIDATE: &str = "no-cache";

/// One embedded file, as the server needs it.
struct Asset {
    bytes: Vec<u8>,
    mime: String,
    /// Tauri's per-asset CSP (carries the hashes it computed for inline scripts).
    csp: Option<String>,
}

type Lookup = Arc<dyn Fn(&str) -> Option<Asset> + Send + Sync>;

/// Binds the port now (so a conflict is reported before the window opens) and
/// serves on Tauri's async runtime.
pub fn start<R: Runtime>(app: &AppHandle<R>) -> std::io::Result<()> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", PORT))?;
    let csp: Arc<str> = app.config().app.security.csp.as_ref().map(|c| c.to_string()).unwrap_or_default().into();
    let app = app.clone();
    let lookup: Lookup = Arc::new(move |path: &str| {
        let a = app.asset_resolver().get(path.to_string())?;
        Some(Asset { bytes: a.bytes, mime: a.mime_type, csp: a.csp_header })
    });
    serve(listener, lookup, csp)
}

fn serve(listener: std::net::TcpListener, lookup: Lookup, csp: Arc<str>) -> std::io::Result<()> {
    listener.set_nonblocking(true)?;
    tauri::async_runtime::spawn(async move {
        let listener = match tokio::net::TcpListener::from_std(listener) {
            Ok(l) => l,
            Err(e) => return log::error!("ui server: {e}"),
        };
        loop {
            let Ok((stream, _)) = listener.accept().await else { continue };
            let _ = stream.set_nodelay(true);
            let (lookup, csp) = (lookup.clone(), csp.clone());
            tauri::async_runtime::spawn(async move {
                let service = service_fn(move |req| {
                    let (lookup, csp) = (lookup.clone(), csp.clone());
                    async move { Ok::<_, Infallible>(handle(lookup, csp, req).await) }
                });
                let _ = http1::Builder::new()
                    // A slow or idle client must not hold a connection forever.
                    .timer(hyper_util::rt::TokioTimer::new())
                    .header_read_timeout(std::time::Duration::from_secs(10))
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    Ok(())
}

fn empty(status: StatusCode) -> Response<Full<Bytes>> {
    let mut res = Response::new(Full::new(Bytes::new()));
    *res.status_mut() = status;
    res
}

/// Vite's build output: `assets/<name>-<8+ char hash>.<ext>`.
fn is_hashed(path: &str) -> bool {
    let Some(file) = path.strip_prefix("/assets/") else { return false };
    let stem = file.rsplit_once('.').map_or(file, |(s, _)| s);
    stem.rsplit_once('-').is_some_and(|(_, h)| h.len() >= 8 && h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
}

async fn handle(lookup: Lookup, csp: Arc<str>, req: Request<Incoming>) -> Response<Full<Bytes>> {
    let head = req.method() == Method::HEAD;
    if req.method() != Method::GET && !head {
        return empty(StatusCode::METHOD_NOT_ALLOWED);
    }
    let path = req.uri().path().to_string();
    let if_none_match = req.headers().get(header::IF_NONE_MATCH).cloned();

    // Tauri decompresses (brotli) on every lookup: keep that off the async workers.
    let lookup = tauri::async_runtime::spawn_blocking(move || {
        let (asset, fallback) = match lookup(&path) {
            Some(a) => (a, false),
            None => (lookup("index.html")?, true),
        };
        let hashed = !fallback && is_hashed(&path);
        // Hashed files never change under their name, so they need no ETag. Nor does HTML: Tauri puts a
        // fresh CSP nonce into index.html on every lookup, so its ETag could never match.
        let etag = (!hashed && !asset.mime.starts_with("text/html"))
            .then(|| format!("\"{}\"", hex::encode(&Sha256::digest(&asset.bytes)[..12])));
        Some((asset, hashed, etag))
    })
    .await;
    let Ok(Some((asset, hashed, etag))) = lookup else {
        return empty(StatusCode::NOT_FOUND);
    };

    let csp = asset.csp.clone().unwrap_or_else(|| csp.to_string());
    let not_modified = matches!((&etag, &if_none_match), (Some(e), Some(inm)) if inm.as_bytes() == e.as_bytes());

    let len = asset.bytes.len();
    let body = if head || not_modified { Bytes::new() } else { Bytes::from(asset.bytes) };
    let mut res = Response::new(Full::new(body));
    if not_modified {
        *res.status_mut() = StatusCode::NOT_MODIFIED;
    }
    let h = res.headers_mut();
    let hv = |s: &str| HeaderValue::from_str(s).unwrap_or_else(|_| HeaderValue::from_static(""));
    h.insert(header::CONTENT_TYPE, hv(&asset.mime));
    if !not_modified {
        h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    }
    h.insert(header::CONTENT_SECURITY_POLICY, hv(&csp));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(if hashed { IMMUTABLE } else { REVALIDATE }));
    if let Some(e) = etag {
        h.insert(header::ETAG, hv(&e));
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    /// Serves a fake asset set on a random port; returns its address.
    fn fake_server() -> std::net::SocketAddr {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let lookup: Lookup = Arc::new(|path: &str| {
            let (bytes, mime) = match path.trim_start_matches('/') {
                "index.html" | "" => (b"<html>app</html>".to_vec(), "text/html"),
                "assets/index-BOSJetMD.js" => (b"console.log(1)".to_vec(), "text/javascript"),
                "assets/cl_rules-DfvwcsEV.wasm" => (b"\0asm\x01\0\0\0".to_vec(), "application/wasm"),
                "icon.png" => (vec![1, 2, 3], "image/png"),
                _ => return None,
            };
            Some(Asset { bytes, mime: mime.into(), csp: None })
        });
        serve(listener, lookup, "default-src 'self'".into()).unwrap();
        addr
    }

    /// Sends raw HTTP/1.1 requests over ONE connection, returning each response's head and body.
    fn exchange(addr: std::net::SocketAddr, reqs: &[&str]) -> Vec<(String, Vec<u8>)> {
        let mut s = std::net::TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
        let mut out = Vec::new();
        for r in reqs {
            s.write_all(r.as_bytes()).unwrap();
            let mut buf = Vec::new();
            let mut b = [0u8; 1];
            while !buf.ends_with(b"\r\n\r\n") {
                s.read_exact(&mut b).unwrap();
                buf.push(b[0]);
            }
            let head = String::from_utf8(buf).unwrap();
            let len = if head.contains(" 304 ") || r.starts_with("HEAD") {
                0
            } else {
                head.lines()
                    .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length: ").map(|v| v.trim().parse::<usize>().unwrap()))
                    .unwrap_or(0)
            };
            let mut body = vec![0u8; len];
            s.read_exact(&mut body).unwrap();
            out.push((head.to_ascii_lowercase(), body));
        }
        out
    }

    fn etag_of(head: &str) -> String {
        head.lines().find_map(|l| l.strip_prefix("etag: ")).unwrap().trim().to_string()
    }

    #[test]
    fn serves_caches_and_keeps_alive() {
        let addr = tauri::async_runtime::block_on(async { fake_server() });
        let get = |p: &str| format!("GET {p} HTTP/1.1\r\nHost: x\r\n\r\n");
        // Four requests on one connection: keep-alive works.
        let r = exchange(addr, &[&get("/assets/index-BOSJetMD.js"), &get("/"), &get("/channels/123"), &get("/assets/cl_rules-DfvwcsEV.wasm")]);

        let (js, body) = &r[0];
        assert!(js.starts_with("http/1.1 200"));
        assert!(js.contains("cache-control: public, max-age=31536000, immutable"));
        assert!(!js.contains("etag:"));
        assert!(js.contains("content-security-policy: default-src 'self'"));
        assert_eq!(body, b"console.log(1)");

        let (html, body) = &r[1];
        assert!(html.contains("cache-control: no-cache") && !html.contains("etag:"));
        assert_eq!(body, b"<html>app</html>");

        // SPA fallback: index.html, never cached as immutable.
        let (spa, body) = &r[2];
        assert!(spa.starts_with("http/1.1 200") && spa.contains("cache-control: no-cache"));
        assert_eq!(body, b"<html>app</html>");

        assert!(r[3].0.contains("content-type: application/wasm"));

        // Revalidation: matching ETag -> 304 with no body; HEAD has no body; POST refused.
        let etag = etag_of(&exchange(addr, &[&get("/icon.png")])[0].0);
        let r = exchange(addr, &[
            &format!("GET /icon.png HTTP/1.1\r\nHost: x\r\nIf-None-Match: {etag}\r\n\r\n"),
            &format!("GET /icon.png HTTP/1.1\r\nHost: x\r\nIf-None-Match: \"stale\"\r\n\r\n"),
            "HEAD /icon.png HTTP/1.1\r\nHost: x\r\n\r\n",
            "POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\n\r\n",
        ]);
        assert!(r[0].0.starts_with("http/1.1 304") && r[0].1.is_empty());
        assert!(r[1].0.starts_with("http/1.1 200"));
        assert!(r[2].0.starts_with("http/1.1 200") && r[2].0.contains("content-length: 3") && r[2].1.is_empty());
        assert!(r[3].0.starts_with("http/1.1 405"));
    }

    #[test]
    fn hashed_asset_names() {
        assert!(is_hashed("/assets/index-BOSJetMD.js"));
        assert!(is_hashed("/assets/cl_rules-DfvwcsEV.wasm"));
        assert!(is_hashed("/assets/zh-TW-D12a6ilk.js"));
        assert!(is_hashed("/assets/clAudioStrong.worker-Bp_CpEWX.js"));
        assert!(!is_hashed("/index.html"));
        assert!(!is_hashed("/icon.png"));
        assert!(!is_hashed("/sounds/ping.mp3"));
        assert!(!is_hashed("/assets/logo.png"));
        assert!(!is_hashed("/assets/a-b.js"));
    }
}
