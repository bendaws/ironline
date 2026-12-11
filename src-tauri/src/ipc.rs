//! The Electron-compatible IPC surface.
//!
//! The renderer keeps upstream's `window.electronAPI` (src/relined/bridge),
//! whose `ipcRenderer.invoke(channel, ...args)` calls land here as one Tauri
//! command. Binary arguments travel as a raw request body (no JSON number
//! arrays), and binary results go back as raw `ArrayBuffer`s.

use crate::account_crypto as ac;
use crate::e2ee::{validate_conversation_id, ChannelDecryptParams, DevicePub};
use crate::identity::RotationOptions;
use crate::primitives::b64;
use crate::shell;
use crate::Core;
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tauri::ipc::{InvokeBody, Request, Response};
use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_notification::NotificationExt;

/// Positional arguments of one call. A single binary argument (if any) sits at
/// `bin_at` and its bytes in `bin`.
pub struct Args {
    v: Vec<Value>,
    bin: Option<Vec<u8>>,
    bin_at: Option<usize>,
}

impl Args {
    fn val(&self, i: usize) -> &Value {
        self.v.get(i).unwrap_or(&Value::Null)
    }
    fn str(&self, i: usize) -> String {
        self.val(i).as_str().unwrap_or_default().to_string()
    }
    fn opt_str(&self, i: usize) -> Option<String> {
        self.val(i).as_str().map(String::from)
    }
    fn num(&self, i: usize) -> Option<f64> {
        self.val(i).as_f64()
    }
    fn bool(&self, i: usize) -> Option<bool> {
        self.val(i).as_bool()
    }
    fn bytes(&mut self, i: usize) -> Vec<u8> {
        if self.bin_at == Some(i) {
            return self.bin.take().unwrap_or_default();
        }
        // Fallback: a JSON number array.
        self.val(i)
            .as_array()
            .map(|a| a.iter().filter_map(|n| n.as_u64().map(|n| n as u8)).collect())
            .unwrap_or_default()
    }
}

pub enum Out {
    Json(Value),
    Bytes(Vec<u8>),
}

impl From<Value> for Out {
    fn from(v: Value) -> Self {
        Out::Json(v)
    }
}

type R = Result<Out, String>;

fn ok(v: impl serde::Serialize) -> R {
    Ok(Out::Json(serde_json::to_value(v).map_err(|e| e.to_string())?))
}

const UNPORTED: &str = "RELINED_UNPORTED";

/// Rate limit for progress events. Each event is a script evaluation in the
/// WebView plus a React render; encryption runs at ~2 GB/s in 4 MB chunks, so
/// unthrottled it would send hundreds per second. Lets one through every
/// `PROGRESS_EVERY`, plus the first and the final (done == total) one.
struct ProgressGate {
    last: parking_lot::Mutex<Option<std::time::Instant>>,
}

const PROGRESS_EVERY: std::time::Duration = std::time::Duration::from_millis(50);

impl ProgressGate {
    fn new() -> Self {
        ProgressGate { last: parking_lot::Mutex::new(None) }
    }

    fn due(&self, done: u64, total: u64) -> bool {
        let mut last = self.last.lock();
        let now = std::time::Instant::now();
        if done >= total || last.map_or(true, |t| now.duration_since(t) >= PROGRESS_EVERY) {
            *last = Some(now);
            return true;
        }
        false
    }
}

/// Renderer-writable app prefs (upstream `secure-store-policy.ts`).
const RENDERER_SECURE_KEYS: &[&str] =
    &["minimizeToTray", "startMinimized", "gameCustomGames", "gameIgnoredProcesses", "drive_backup_password"];

fn parse_request(req: &Request<'_>) -> Result<(String, Args), String> {
    let header = |k: &str| req.headers().get(k).and_then(|v| v.to_str().ok()).map(String::from);
    match req.body() {
        InvokeBody::Json(v) => {
            let channel = v.get("channel").and_then(Value::as_str).ok_or("missing channel")?.to_string();
            let args = v.get("args").and_then(Value::as_array).cloned().unwrap_or_default();
            Ok((channel, Args { v: args, bin: None, bin_at: None }))
        }
        InvokeBody::Raw(bytes) => {
            let channel = header("x-relined-channel").ok_or("missing channel header")?;
            let args_json = header("x-relined-args").map(|s| percent_decode(&s)).unwrap_or_else(|| "[]".into());
            let args: Vec<Value> = serde_json::from_str(&args_json).map_err(|e| e.to_string())?;
            let bin_at = header("x-relined-bin-index").and_then(|s| s.parse().ok());
            Ok((channel, Args { v: args, bin: Some(bytes.clone()), bin_at }))
        }
    }
}

fn percent_decode(s: &str) -> String {
    url::form_urlencoded::parse(format!("x={s}").as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default()
}

#[tauri::command]
pub async fn ipc_invoke(app: AppHandle, core: State<'_, Arc<Core>>, request: Request<'_>) -> Result<Response, String> {
    let (channel, args) = parse_request(&request)?;
    let core = Arc::clone(&core);
    match dispatch(&app, &core, &channel, args).await {
        Ok(Out::Json(v)) => Ok(Response::new(serde_json::to_string(&v).unwrap())),
        Ok(Out::Bytes(b)) => Ok(Response::new(b)),
        Err(e) => Err(e),
    }
}

/// Fire-and-forget (`ipcRenderer.send`).
#[tauri::command]
pub async fn ipc_send(app: AppHandle, core: State<'_, Arc<Core>>, channel: String, args: Vec<Value>) -> Result<(), String> {
    let core = Arc::clone(&core);
    let _ = dispatch(&app, &core, &channel, Args { v: args, bin: None, bin_at: None }).await;
    Ok(())
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(|e| e.to_string())
}

pub async fn dispatch(app: &AppHandle, core: &Arc<Core>, channel: &str, mut a: Args) -> R {
    let c = Arc::clone(core);
    match channel {
        // ── Identity / prekeys ─────────────────────────────────────────────
        "crypto:get-local-identity" => ok(core.identity.local_identity_pub()),
        "crypto:ensure-identity-bundle" => {
            let device_id = a.str(0);
            let unclaimed = ids(a.val(1).get("unclaimedPrekeyIds"));
            let (is_new, bundle) = blocking(move || c.identity.ensure(unclaimed)).await??;
            let mut v = serde_json::to_value(bundle).unwrap();
            v["device_id"] = json!(device_id);
            v["is_new"] = json!(is_new);
            ok(v)
        }
        "keys:lowest-held-otp-id" => ok(core.identity.lowest_held_otp_id()),
        "keys:get-rotation-bundle" => {
            let o = a.val(0).clone();
            let opts = RotationOptions {
                rotate_spk: o.get("rotateSpk").and_then(Value::as_bool),
                unclaimed: ids(o.get("unclaimedPrekeyIds")),
                retired: ids(o.get("retiredPrekeyIds")),
                otp_pool_low: o.get("otpPoolLow").and_then(Value::as_bool),
            };
            ok(blocking(move || c.identity.rotation_bundle(opts)).await??)
        }
        "crypto:identity-pub" => {
            let _ = blocking(move || c.identity.ensure(None)).await;
            ok(core.identity.local_identity_pub())
        }
        "crypto:device-register-proof" => {
            let (user_id, ts) = (a.str(0), a.val(1).clone());
            let _ = blocking(move || c.identity.ensure(None)).await;
            let Some(pubk) = core.identity.local_identity_pub() else { return ok(Value::Null) };
            let sig = core.identity.sign_message(&ac::device_register_message(&user_id, &pubk, &ts));
            ok(sig.map(|s| json!({ "identityPub": pubk, "sig": s })))
        }

        // ── Message crypto ─────────────────────────────────────────────────
        "crypto:encrypt-message" | "crypto:encrypt-message-v2" => {
            let content = a.str(0);
            let sender = a.str(1);
            let devices: Vec<DevicePub> = serde_json::from_value(a.val(2).clone())
                .map_err(|_| format!("{channel}: devices must be an array"))?;
            let sender_device = a.opt_str(3);
            let conv = validate_conversation_id(a.v.get(4))?;
            let res = blocking(move || {
                c.e2ee.encrypt_for_devices(&content, &sender, &devices, sender_device.as_deref(), conv.as_deref())
            })
            .await??;
            if channel == "crypto:encrypt-message" { ok(res.envelope_b64) } else { ok(res) }
        }
        "crypto:decrypt-message" => {
            let (ct, dev) = (a.str(0), a.str(1));
            let res = blocking(move || c.e2ee.decrypt_with_retained_spks(&ct, &dev)).await??;
            ok(res)
        }
        "channel:encrypt-message" => {
            let content = a.str(0);
            let cid = a.str(1);
            let sender = a.val(2).clone();
            let id = |k: &str| sender.get(k).and_then(Value::as_str).filter(|s| !s.is_empty() && s.len() <= 128).map(String::from);
            let (u, d) = (id("user_id"), id("device_id"));
            Ok(Out::Json(core.e2ee.encrypt_channel_message(&content, &cid, u.as_deref(), d.as_deref())?))
        }
        "channel:decrypt-message" => {
            let mut p: ChannelDecryptParams = serde_json::from_value(a.val(0).clone()).map_err(|e| e.to_string())?;
            for f in [&mut p.message_id, &mut p.sender_user_id, &mut p.sender_device_id] {
                if f.as_ref().is_some_and(|s| s.is_empty() || s.len() > 128) {
                    *f = None;
                }
            }
            if p.created_at.as_ref().is_some_and(|s| s.len() > 64) {
                p.created_at = None;
            }
            let out = core.e2ee.decrypt_channel_message(&p)?;
            ok(out)
        }

        // ── Channel keys ───────────────────────────────────────────────────
        "channel:set-key" => {
            let epoch = a.num(1).unwrap_or(0.0) as u32;
            let r = core.channels.set_key(&a.str(0), epoch, &a.str(2), &a.str(3), a.opt_str(4).as_deref())?;
            core.store.when_durable();
            ok(r)
        }
        "channel:get-latest-epoch" => ok(core.channels.latest_epoch(&a.str(0))),
        "channel:get-latest-rotates-at" => ok(core.channels.latest_rotates_at(&a.str(0))),
        "channel:list-epochs" => ok(core.channels.list_epochs(&a.str(0))),
        "channel:set-protected-epochs" => {
            let epochs: Vec<i64> = a.val(1).as_array().ok_or("channel:set-protected-epochs: epochs must be an array")?
                .iter().filter_map(Value::as_i64).collect();
            core.channels.set_protected_epochs(&a.str(0), &epochs);
            core.store.when_durable();
            ok(Value::Null)
        }
        "channel:rotate-key" => {
            let (epoch, key_b64, rotates_at) = core.channels.rotate(&a.str(0), a.num(1).map(|n| n as u32))?;
            core.store.when_durable();
            ok(json!({ "epoch": epoch, "keyB64": key_b64, "rotatesAt": rotates_at }))
        }
        "channel:get-fingerprint" => ok(core.channels.fingerprint(&a.str(0), a.num(1).unwrap_or(0.0) as u32)),
        "channel:list-fingerprints" => ok(core.channels.list_fingerprints(&a.str(0))),
        "channel:discard-key" => {
            core.channels.discard(&a.str(0), a.num(1).unwrap_or(0.0) as u32);
            core.store.when_durable();
            ok(Value::Null)
        }
        "channel:discard-key-if-fingerprint" => {
            let (cid, fp) = (a.str(0), a.str(2));
            let epoch = a.num(1).unwrap_or(0.0);
            if !crate::channel_keys::is_valid_channel_id(&cid) || epoch < 1.0 || epoch.fract() != 0.0 || fp.is_empty() || fp.len() > 128 {
                return ok(false);
            }
            let d = core.channels.discard_if_fingerprint(&cid, epoch as u32, &fp);
            if d {
                core.store.when_durable();
            }
            ok(d)
        }
        "channel:get-key" => ok(core.channels.get_key(&a.str(0), a.num(1).unwrap_or(0.0) as u32).map(b64)),

        // ── Approvals / recovery / signing ─────────────────────────────────
        "crypto:device-approval-sign" => {
            let (u, ad, pd, pk, decision) = (a.str(0), a.str(1), a.str(2), a.str(3), a.str(4));
            let ts = a.val(5).as_i64().filter(|t| *t > 0);
            let valid = [&u, &ad, &pd].iter().all(|s| ac::is_approval_id(s))
                && ac::is_approval_key(&pk)
                && matches!(decision.as_str(), "approve" | "deny");
            let Some(ts) = ts.filter(|_| valid) else { return ok(Value::Null) };
            let display = a.val(6).clone();
            let name = display.get("deviceName").and_then(Value::as_str).map(sanitize_display);
            let platform = display.get("platform").and_then(Value::as_str).unwrap_or("unknown platform").to_string();
            let question = match &name {
                Some(n) if !n.is_empty() => format!("Approve {n} ({platform}) to access your encrypted messages?"),
                _ => "Approve a new device to access your encrypted messages?".into(),
            };
            if decision == "approve" && !confirm(app, &question).await {
                return ok(Value::Null);
            }
            let msg = ac::approval_decision_message(&u, &ad, &pd, &pk, &decision, ts);
            let pubk = core.identity.local_identity_pub();
            ok(pubk.zip(core.identity.sign_message(&msg)).map(|(p, s)| json!({ "identityPub": p, "sig": s })))
        }
        "crypto:link-approval-sign" => {
            let (u, ad, lid) = (a.str(0), a.str(1), a.str(2));
            let nk = a.opt_str(3);
            let ts = a.val(4).as_i64().filter(|t| *t > 0);
            let valid = [&u, &ad, &lid].iter().all(|s| ac::is_approval_id(s)) && nk.as_deref().map_or(true, ac::is_approval_key);
            let Some(ts) = ts.filter(|_| valid) else { return ok(Value::Null) };
            if !confirm(app, "Approve a new device to access your encrypted messages?").await {
                return ok(Value::Null);
            }
            let msg = ac::link_approve_message(&u, &ad, &lid, nk.as_deref(), ts);
            let pubk = core.identity.local_identity_pub();
            ok(pubk.zip(core.identity.sign_message(&msg)).map(|(p, s)| json!({ "identityPub": p, "sig": s })))
        }
        "crypto:ruleset-sign" => {
            let _ = blocking(move || c.identity.ensure(None)).await;
            let Some(text) = ac::ruleset_text(&a.str(0)) else { return ok(Value::Null) };
            let pubk = core.identity.local_identity_pub();
            ok(pubk.zip(core.identity.sign_message(&text)).map(|(p, s)| json!({ "identityPub": p, "sig": s })))
        }
        "crypto:recovery-commitment" => {
            let Some(master) = core.store.reveal_recovery_key() else { return ok(Value::Null) };
            let Some(kp) = ac::derive_recovery_keypair(&master) else { return ok(Value::Null) };
            let _ = blocking(move || c.identity.ensure(None)).await;
            let Some(pubk) = core.identity.local_identity_pub() else { return ok(Value::Null) };
            let msg = ac::recovery_commit_message(&a.str(0), &a.str(1), &kp.pub_b64, a.val(2));
            ok(core.identity.sign_message(&msg).map(|s| json!({ "recoveryPub": kp.pub_b64, "identityPub": pubk, "sig": s })))
        }
        "crypto:recovery-proof" => {
            let Some(kp) = ac::derive_recovery_keypair(&a.str(0)) else { return ok(Value::Null) };
            let msg = ac::recovery_proof_message(&a.str(1), &a.str(2), &a.str(3), &kp.pub_b64, a.val(4));
            ok(json!({ "recoveryPub": kp.pub_b64, "sig": kp.sign(&msg) }))
        }
        "attest:sign" => ok(Value::Null), // official-build attestation secret; Relined has none
        "pow:solve" => {
            let token = a.str(0);
            let Some(d) = a.num(1).filter(|d| *d > 0.0) else { return ok(Value::Null) };
            if token.is_empty() {
                return ok(Value::Null);
            }
            ok(blocking(move || ac::solve_pow(&token, d as u32)).await?)
        }
        "link:begin" => Ok(Out::Json(core.links.begin(&a.str(0))?)),
        "link:bind" => core.links.bind(&a.str(0)).map(|_| Out::Json(Value::Null)),
        "link:open" => Ok(Out::Json(core.links.open(&a.str(0), &a.str(1))?)),
        "link:end" => {
            core.links.end();
            ok(Value::Null)
        }
        "link:seal" => {
            let payload = a.val(0).clone();
            let (ek, lid) = (a.str(1), a.str(2));
            let v2 = payload.get("type").and_then(Value::as_str) == Some("link_grant")
                && payload.get("v").and_then(Value::as_i64) == Some(2)
                && payload.get("claim_secret").is_some_and(Value::is_string);
            if !v2 {
                return Err("[LinkGrant] only a v2 (claim-secret) grant may be sealed from this desktop".into());
            }
            if payload.get("link_id").and_then(Value::as_str) != Some(lid.as_str()) {
                return Err("[LinkGrant] refusing to seal a grant for a different link session".into());
            }
            ok(ac::seal_link_grant(&payload, &ek, &lid)?)
        }

        // ── Secure store ───────────────────────────────────────────────────
        "secure:get-avatar-key" => ok(core.store.get(&format!("avatar_key:{}", a.str(0))).and_then(|s| serde_json::from_str::<Value>(&s).ok())),
        "secure:set-avatar-key" => ok(set_avatar_key(core, &a.str(0), &a.str(1), &a.str(2))),
        "secure:list-avatar-keys" => {
            let mut out = serde_json::Map::new();
            for k in core.store.keys_with_prefix("avatar_key:") {
                if let Some(v) = core.store.get(&k).and_then(|s| serde_json::from_str(&s).ok()) {
                    out.insert(k["avatar_key:".len()..].to_string(), v);
                }
            }
            ok(out)
        }
        "secure:replace-many" => {
            let Some(obj) = a.val(0).as_object() else { return ok(false) };
            let filtered: Vec<(String, String)> = obj
                .iter()
                .filter(|(k, _)| RENDERER_SECURE_KEYS.contains(&k.as_str()))
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect();
            core.store.set_many(filtered);
            core.store.when_durable();
            ok(true)
        }
        "secure:get-many" => {
            let mut out = serde_json::Map::new();
            for k in a.val(0).as_array().into_iter().flatten().filter_map(Value::as_str) {
                if RENDERER_SECURE_KEYS.contains(&k) {
                    out.insert(k.into(), json!(core.store.get(k)));
                }
            }
            ok(out)
        }
        "secure:delete-many" => {
            let keys: Vec<String> = a.val(0).as_array().into_iter().flatten().filter_map(Value::as_str)
                .filter(|k| RENDERER_SECURE_KEYS.contains(k)).map(String::from).collect();
            core.store.delete_many(keys.iter().map(String::as_str));
            core.store.when_durable();
            ok(true)
        }
        "secure:get-local-master-key-status" => ok(json!({ "status": if core.store.is_locked() { "locked" } else { "ok" } })),
        "securekv:open" => {
            let Some(master) = core.store.master_key_bytes() else {
                return ok(a.val(0).as_array().into_iter().flatten().map(|r| json!({ "k": r.get("k"), "v": null })).collect::<Vec<_>>());
            };
            let recs = kv_records(&mut a);
            let out = blocking(move || {
                recs.into_iter()
                    .map(|(k, o, b)| match ac::kv_open(&master, o.as_deref(), &k, &b) {
                        Ok(v) => json!({ "k": k, "v": v }),
                        Err(_) => json!({ "k": k, "v": null }),
                    })
                    .collect::<Vec<_>>()
            })
            .await?;
            ok(out)
        }
        "securekv:seal" => {
            let recs: Vec<(String, Option<String>, String)> = a.val(0).as_array().into_iter().flatten().filter_map(|r| {
                Some((r.get("k")?.as_str()?.to_string(), r.get("o").and_then(Value::as_str).map(String::from), r.get("v")?.as_str()?.to_string()))
            }).collect();
            let Some(master) = core.store.master_key_bytes() else {
                return ok(recs.iter().map(|(k, _, _)| json!({ "k": k, "b": null })).collect::<Vec<_>>());
            };
            // Sealed bytes go back as a compact binary frame (see bridge/kv.ts)
            // instead of JSON number arrays — large IndexedDB flushes were the
            // single biggest IPC payload in the Electron build.
            let frame = blocking(move || {
                let mut out = Vec::new();
                for (k, o, v) in recs {
                    let b = ac::kv_seal(&master, o.as_deref(), &k, &v);
                    out.extend_from_slice(&(k.len() as u32).to_le_bytes());
                    out.extend_from_slice(k.as_bytes());
                    out.extend_from_slice(&(b.len() as u32).to_le_bytes());
                    out.extend_from_slice(&b);
                }
                out
            })
            .await?;
            Ok(Out::Bytes(frame))
        }
        "secure:get-blob-cache-key" => match core.store.master_key_bytes() {
            Some(m) => ok(json!({ "status": "ok", "keyB64": b64(ac::blob_cache_key(&m).as_ref()) })),
            None => ok(json!({ "status": "locked" })),
        },
        "secure:get-corruption-status" => ok(core.store.corruption_info()),
        "secure:get-key-protection" => {
            let p = core.store.key_protection();
            let acked = core.store.get("keyprot_notice_ack");
            let token = format!("{}:{}", p.level, p.backend);
            // Upstream's notice says "No system keyring found", which is wrong for an
            // unsigned macOS build: Settings → Relined explains that case instead.
            let show = p.level != "os_keystore" && p.reason != Some(crate::store::UNSIGNED_REASON) && acked.as_deref() != Some(token.as_str());
            ok(json!({ "level": p.level, "reason": p.reason, "backend": p.backend, "platform": p.platform, "showNotice": show }))
        }
        "secure:ack-key-protection-notice" => {
            let p = core.store.key_protection();
            core.store.set("keyprot_notice_ack", &format!("{}:{}", p.level, p.backend));
            ok(true)
        }
        // Upstream reports what the Linux wallet did at startup; elsewhere it is "not-applicable".
        "secure:get-keyring-status" => {
            let weak = core.store.key_protection().level != "os_keystore";
            let state = if !cfg!(target_os = "linux") { "not-applicable" } else if weak { "no-service" } else { "unlocked" };
            ok(json!({ "state": state, "walletName": null, "firstRun": false, "degraded": cfg!(target_os = "linux") && weak }))
        }
        "secure:keyring-action" => ok(json!({ "ok": !core.store.is_locked() })),
        "secure:reveal-recovery-key" => {
            if !confirm(app, "Show your recovery key? Anyone who sees it can read your encrypted history.").await {
                return ok(Value::Null);
            }
            ok(core.store.reveal_recovery_key())
        }
        "secure:recover-with-key" => ok(core.store.recover_with_key(&a.str(0))),
        "secure:factory-reset" => ok(core.store.factory_reset()),

        // ── Files ──────────────────────────────────────────────────────────
        "fs:list-gif-files" => {
            let mut out = vec![];
            if let Ok(mut rd) = tokio::fs::read_dir(core.files.gif_dir()).await {
                while let Ok(Some(e)) = rd.next_entry().await {
                    if let Some(n) = e.file_name().to_str().and_then(|n| n.strip_suffix(".enc")) {
                        out.push(n.to_string());
                    }
                }
            }
            ok(out)
        }
        "fs:read-gif-file" => Ok(Out::Bytes(tokio::fs::read(core.files.safe_gif_path(&a.str(0))?).await.map_err(|e| e.to_string())?)),
        "fs:write-gif-file" => {
            let p = core.files.safe_gif_path(&a.str(0))?;
            let data = a.bytes(1);
            tokio::fs::create_dir_all(core.files.gif_dir()).await.map_err(|e| e.to_string())?;
            tokio::fs::write(p, data).await.map_err(|e| e.to_string())?;
            ok(Value::Null)
        }
        "fs:upload-custom-sound" => {
            let name: String = std::path::Path::new(&a.str(0)).file_name().and_then(|n| n.to_str()).unwrap_or("")
                .chars().map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '_' }).collect();
            let lower = name.to_lowercase();
            if !(lower.ends_with(".wav") || lower.ends_with(".mp3") || lower.ends_with(".ogg")) {
                return Err("Only .wav/.mp3/.ogg sounds are allowed".into());
            }
            let dir = core.files.sounds_dir();
            tokio::fs::create_dir_all(&dir).await.map_err(|e| e.to_string())?;
            let dest = dir.join(&name);
            tokio::fs::write(&dest, a.bytes(1)).await.map_err(|e| e.to_string())?;
            ok(json!({ "name": name, "file": format!("file://{}", dest.display()) }))
        }
        "fs:list-custom-sounds" => {
            let dir = core.files.sounds_dir();
            let mut out = vec![];
            if let Ok(mut rd) = tokio::fs::read_dir(&dir).await {
                while let Ok(Some(e)) = rd.next_entry().await {
                    let n = e.file_name().to_string_lossy().to_string();
                    let l = n.to_lowercase();
                    if l.ends_with(".wav") || l.ends_with(".mp3") || l.ends_with(".ogg") {
                        out.push(json!({ "name": n, "file": format!("file://{}", dir.join(&n).display()) }));
                    }
                }
            }
            ok(out)
        }
        "fs:read-custom-sound" | "fs:delete-custom-sound" => {
            let raw = a.str(0);
            let p = std::path::PathBuf::from(raw.strip_prefix("file://").unwrap_or(&raw));
            let dir = std::fs::canonicalize(core.files.sounds_dir()).unwrap_or_default();
            let inside = std::fs::canonicalize(&p).map(|c| c.starts_with(&dir)).unwrap_or(false);
            if channel == "fs:read-custom-sound" {
                if !inside {
                    return Err("Invalid sound path".into());
                }
                Ok(Out::Bytes(tokio::fs::read(p).await.map_err(|e| e.to_string())?))
            } else {
                ok(json!({ "ok": inside && tokio::fs::remove_file(p).await.is_ok() }))
            }
        }
        "dialog:open" => {
            let opts = a.val(0).clone();
            let dir_mode = opts.get("properties").and_then(Value::as_array).is_some_and(|p| p.iter().any(|v| v == "openDirectory"));
            let multi = opts.get("properties").and_then(Value::as_array).is_some_and(|p| p.iter().any(|v| v == "multiSelections"));
            let mut d = app.dialog().file();
            if let Some(t) = opts.get("title").and_then(Value::as_str) {
                d = d.set_title(t);
            }
            for f in opts.get("filters").and_then(Value::as_array).into_iter().flatten() {
                let name = f.get("name").and_then(Value::as_str).unwrap_or("Files");
                let exts: Vec<&str> = f.get("extensions").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
                d = d.add_filter(name, &exts);
            }
            let (tx, rx) = tokio::sync::oneshot::channel();
            if dir_mode {
                d.pick_folder(move |p| { let _ = tx.send(p.into_iter().collect::<Vec<_>>()); });
            } else if multi {
                d.pick_files(move |p| { let _ = tx.send(p.unwrap_or_default()); });
            } else {
                d.pick_file(move |p| { let _ = tx.send(p.into_iter().collect::<Vec<_>>()); });
            }
            let picked: Vec<std::path::PathBuf> = rx.await.unwrap_or_default().into_iter().filter_map(|p| p.into_path().ok()).collect();
            for p in &picked {
                if dir_mode { core.files.admit_dir(p) } else { core.files.admit_file(p) }
            }
            ok(json!({ "canceled": picked.is_empty(), "filePaths": picked }))
        }
        "dialog:save" | "fs:save-file-as" => {
            let opts = a.val(0).clone();
            let mut d = app.dialog().file();
            if let Some(n) = opts.get("defaultPath").and_then(Value::as_str) {
                d = d.set_file_name(std::path::Path::new(n).file_name().and_then(|s| s.to_str()).unwrap_or(n));
            }
            let (tx, rx) = tokio::sync::oneshot::channel();
            d.save_file(move |p| { let _ = tx.send(p); });
            let Some(path) = rx.await.ok().flatten().and_then(|p| p.into_path().ok()) else {
                return ok(json!({ "canceled": true }));
            };
            core.files.admit_file(&path);
            if channel == "dialog:save" {
                return ok(json!({ "canceled": false, "filePath": path }));
            }
            if let Some(dir) = path.parent() {
                let _ = tokio::fs::create_dir_all(dir).await;
            }
            let data = a.bytes(1);
            tokio::fs::write(&path, &data).await.map_err(|e| e.to_string())?;
            ok(json!({ "canceled": false, "filePath": path, "size": data.len() }))
        }
        "fs:register-dir" => ok(json!({ "ok": core.files.is_picked_dir(std::path::Path::new(&a.str(0))) })),
        "fs:register-resolved-path" => ok(Value::Null),
        "fs:write-file" => {
            let p = core.files.confine(&a.str(0))?;
            let data = a.bytes(1);
            if let Some(d) = p.parent() {
                tokio::fs::create_dir_all(d).await.map_err(|e| e.to_string())?;
            }
            tokio::fs::write(&p, &data).await.map_err(|e| e.to_string())?;
            ok(json!({ "ok": true, "size": data.len() }))
        }
        "fs:read-file" => Ok(Out::Bytes(tokio::fs::read(core.files.confine(&a.str(0))?).await.map_err(|e| e.to_string())?)),
        "fs:read-dir" => {
            let mut out = vec![];
            let mut rd = tokio::fs::read_dir(core.files.confine(&a.str(0))?).await.map_err(|e| e.to_string())?;
            while let Ok(Some(e)) = rd.next_entry().await {
                out.push(e.file_name().to_string_lossy().to_string());
            }
            ok(out)
        }
        "fs:unlink" => {
            tokio::fs::remove_file(core.files.confine(&a.str(0))?).await.map_err(|e| e.to_string())?;
            ok(json!({ "ok": true }))
        }
        "fs:write-backup-file" => {
            let name = a.str(1);
            if name.contains(['/', '\\']) || name.contains("..") || !name.ends_with(".enc") {
                return Err("Invalid backup filename — must end in .enc with no path separators".into());
            }
            let dir = core.files.confine(&a.str(0))?;
            let full = dir.join(&name);
            let data = a.bytes(2);
            tokio::fs::write(&full, &data).await.map_err(|e| e.to_string())?;
            ok(json!({ "ok": true, "path": full, "size": data.len() }))
        }
        "backup:begin-write" => Ok(Out::Json(core.files.backup_begin(&a.str(0), &a.str(1), a.opt_str(2).as_deref().unwrap_or("fresh")).await?)),
        "backup:append" => {
            let data = a.bytes(1);
            core.files.backup_append(&a.str(0), &data).await.map(|_| Out::Json(Value::Null))
        }
        "backup:write-at" => {
            let data = a.bytes(2);
            core.files.backup_write_at(&a.str(0), a.num(1).unwrap_or(-1.0).max(0.0) as u64, &data).await.map(|_| Out::Json(Value::Null))
        }
        "backup:commit" => Ok(Out::Json(core.files.backup_commit(&a.str(0)).await?)),
        "backup:abort" => {
            core.files.backup_abort(&a.str(0)).await;
            ok(Value::Null)
        }
        "backup:stat" => {
            let p = core.files.confine(&a.str(0))?;
            match tokio::fs::metadata(&p).await {
                Ok(m) if m.is_file() => {
                    let mtime = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as f64);
                    ok(json!({ "size": m.len(), "mtimeMs": mtime }))
                }
                _ => ok(Value::Null),
            }
        }
        "backup:read-range" => {
            let (off, len) = (a.num(1).unwrap_or(-1.0), a.num(2).unwrap_or(-1.0));
            if off < 0.0 || len < 0.0 {
                return Err("Invalid read range".into());
            }
            Ok(Out::Bytes(core.files.read_range(&a.str(0), off as u64, len as u64).await?))
        }
        "backup:staging-dir" => {
            let d = core.files.backup_staging_dir();
            tokio::fs::create_dir_all(&d).await.map_err(|e| e.to_string())?;
            ok(d)
        }
        "fs:encrypt-to-temp" => {
            let app2 = app.clone();
            let gate = ProgressGate::new();
            Ok(Out::Json(core.files.encrypt_to_temp(&a.str(0), move |done, total| {
                if gate.due(done, total) {
                    shell::send(&app2, "net:encrypt-progress", json!([{ "encrypted": done, "total": total }]));
                }
            }).await?))
        }
        "crypto:chunk-encrypt-begin" => ok(json!({ "sessionId": core.files.chunk_begin().await? })),
        "crypto:chunk-encrypt-write" => {
            let data = a.bytes(1);
            core.files.chunk_write(&a.str(0), data).await.map(|_| Out::Json(Value::Null))
        }
        "crypto:chunk-encrypt-end" => Ok(Out::Json(core.files.chunk_end(&a.str(0)).await?)),
        "crypto:chunk-encrypt-abort" => {
            core.files.chunk_abort(&a.str(0)).await;
            ok(Value::Null)
        }
        "net:stream-upload" => {
            let p = a.val(0).clone();
            let s = |k: &str| p.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            let size = p.get("size").and_then(Value::as_u64).ok_or("Invalid upload request")?;
            let ctype = s("contentType");
            if ctype.len() > 200 {
                return Err("Invalid upload request".into());
            }
            let app2 = app.clone();
            let gate = ProgressGate::new();
            core.files
                .stream_upload(&s("url"), &s("filePath"), &ctype, size, move |up, total| {
                    if gate.due(up, total) {
                        shell::send(&app2, "net:upload-progress", json!([{ "uploaded": up, "total": total }]));
                    }
                })
                .await
                .map(|_| Out::Json(Value::Null))
        }
        "net:fetch-binary" => Ok(Out::Bytes(core.files.fetch_binary(&a.str(0)).await?)),

        // ── Notifications / tray / window ──────────────────────────────────
        "notif:show" => {
            let p = a.val(0).clone();
            if core.relined_setting_bool("notifications.enabled", true) {
                let s = |k: &str| p.get(k).and_then(Value::as_str).unwrap_or("").to_string();
                let _ = app.notification().builder().title(s("title")).body(s("body")).show();
            }
            ok(Value::Null)
        }
        "notif:set-badge" => {
            shell::set_badge(app, a.num(0).unwrap_or(0.0) as i64);
            ok(Value::Null)
        }
        "notif:flash-taskbar" => {
            shell::flash(app);
            ok(Value::Null)
        }
        "notif:close-all" => ok(Value::Null),
        "notif:reply-ready" => ok(json!({ "pending": 0 })),
        "tray:update-state" => {
            let st = a.val(0).clone();
            shell::update_tray(app, &st);
            if let Some(n) = st.get("unreadCount").and_then(Value::as_i64) {
                shell::set_badge(app, n);
            }
            ok(Value::Null)
        }
        "tray:call-speaking" => ok(Value::Null),
        "win:minimize" => {
            if let Some(w) = shell::main_window(app) { let _ = w.minimize(); }
            ok(Value::Null)
        }
        "win:maximize" => {
            if let Some(w) = shell::main_window(app) {
                let _ = if w.is_maximized().unwrap_or(false) { w.unmaximize() } else { w.maximize() };
            }
            ok(Value::Null)
        }
        "win:close" => {
            if let Some(w) = shell::main_window(app) { let _ = w.close(); }
            ok(Value::Null)
        }
        "win:is-maximized" => ok(shell::main_window(app).and_then(|w| w.is_maximized().ok()).unwrap_or(false)),
        "win:set-content-protection" => {
            if let Some(w) = shell::main_window(app) { let _ = w.set_content_protected(a.bool(0).unwrap_or(false)); }
            ok(Value::Null)
        }
        "app:relaunch" => {
            core.quitting.store(true, Ordering::SeqCst);
            app.restart();
        }
        "app:get-user-data-path" => ok(&core.files.user_data),
        "app:get-device-name" => ok(hostname::get().ok().and_then(|h| h.into_string().ok()).filter(|h| !h.is_empty()).unwrap_or_else(|| "Desktop".into())),
        "app:get-start-minimized" => ok(core.store.get("startMinimized").map_or(false, |v| v == "true")),
        "app:set-start-minimized" => {
            core.store.set("startMinimized", if a.bool(0).ok_or("app:set-start-minimized expects a boolean")? { "true" } else { "false" });
            ok(Value::Null)
        }
        "app:get-minimize-to-tray" => ok(core.store.get("minimizeToTray").map_or(true, |v| v == "true")),
        "app:set-minimize-to-tray" => {
            core.store.set("minimizeToTray", if a.bool(0).ok_or("app:set-minimize-to-tray expects a boolean")? { "true" } else { "false" });
            ok(Value::Null)
        }
        "app:get-start-with-windows" | "app:get-login-item-state" | "app:set-start-with-windows" => {
            use tauri_plugin_autostart::ManagerExt;
            let al = app.autolaunch();
            if channel == "app:set-start-with-windows" {
                let on = a.bool(0).ok_or("app:set-start-with-windows expects a boolean")?;
                let _ = if on { al.enable() } else { al.disable() };
            }
            let enabled = al.is_enabled().unwrap_or(false);
            if channel == "app:get-start-with-windows" {
                ok(enabled)
            } else {
                ok(json!({ "supported": true, "enabled": enabled, "needsApproval": false }))
            }
        }
        "app:get-startup-flags" | "app:set-startup-flags" => ok(json!({
            "platform": std::env::consts::OS, "saved": {}, "active": {}, "envOverride": {},
        })),
        "system:get-idle-time" => ok(0),
        "ui-scale:get" | "ui-scale:set" => {
            const STEPS: [i64; 8] = [80, 90, 100, 110, 125, 150, 175, 200];
            if channel == "ui-scale:set" {
                let p = a.val(0).as_i64().filter(|p| STEPS.contains(p)).ok_or("ui-scale:set expects a UI scale step")?;
                core.store.set("ui_scale", &p.to_string());
            }
            let p = core.store.get("ui_scale").and_then(|s| s.parse().ok()).filter(|p| STEPS.contains(p)).unwrap_or(100);
            if let Some(w) = shell::main_window(app) {
                let _ = w.set_zoom(p as f64 / 100.0);
            }
            let st = json!({ "percent": p, "effective": p, "max": 200, "source": if channel == "ui-scale:set" { "set" } else { "init" } });
            if channel == "ui-scale:set" {
                shell::send(app, "ui-scale:changed", json!([st.clone()]));
            }
            ok(st)
        }
        "theme:get" | "theme:get-sync" => ok(shell::theme_state(core, app)),
        "theme:set" => {
            let pref = a.str(0);
            if pref != "system" && !shell::THEME_IDS.contains(&pref.as_str()) {
                return Err("theme:set expects a built-in theme id or system".into());
            }
            core.store.set("theme_pref", &pref);
            let st = shell::theme_state(core, app);
            shell::paint_theme(app, &st);
            ok(st)
        }
        "theme:set-custom" => {
            let custom = a.val(0).clone();
            if !custom.is_object() || serde_json::to_string(&custom).map_or(true, |s| s.len() > 16 * 1024) {
                return Err("theme:set-custom expects a valid custom theme".into());
            }
            core.store.set_many([("theme_custom".into(), custom.to_string()), ("theme_pref".into(), "custom".into())]);
            let st = shell::theme_state(core, app);
            shell::paint_theme(app, &st);
            ok(st)
        }
        "theme:preview" => ok(true),
        "theme:preview-end" => ok(true),
        "window:night-dive" => ok(Value::Null),
        "clipboard:read" => {
            use tauri_plugin_clipboard_manager::ClipboardExt;
            ok(app.clipboard().read_text().unwrap_or_default())
        }
        "clipboard:write" => {
            use tauri_plugin_clipboard_manager::ClipboardExt;
            let _ = app.clipboard().write_text(a.str(0));
            ok(Value::Null)
        }
        "clipboard:write-image" => {
            use tauri_plugin_clipboard_manager::ClipboardExt;
            let png = a.bytes(0);
            let img = tauri::image::Image::from_bytes(&png).map_err(|_| "clipboard:write-image: image could not be decoded".to_string())?;
            app.clipboard().write_image(&img).map_err(|e| e.to_string())?;
            ok(Value::Null)
        }
        "shell:open-external" => {
            let u = a.str(0);
            if let Ok(parsed) = url::Url::parse(&u) {
                if matches!(parsed.scheme(), "https" | "http" | "mailto") {
                    use tauri_plugin_opener::OpenerExt;
                    let _ = app.opener().open_url(parsed.as_str(), None::<&str>);
                }
            }
            ok(Value::Null)
        }
        "deep-link:get-pending" => ok(core.pending_invite.lock().take()),
        "deep-link:get-pending-ref" => ok(core.pending_ref.lock().take()),
        "deep-link:get-pending-theme" => ok(core.pending_theme.lock().take()),
        "attribution:peek-clipboard" => ok(Value::Null),

        // ── Relined ───────────────────────────────────────────────────────
        "relined:settings:get" => ok(core.relined_settings()),
        "relined:settings:set" => {
            let patch = a.val(0).clone();
            Ok(Out::Json(core.set_relined_settings(app, &patch)?))
        }
        "relined:about" => ok(json!({
            "version": env!("CARGO_PKG_VERSION"),
            "tauri": tauri::VERSION,
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "keyProtection": core.store.key_protection(),
            "userData": core.files.user_data,
        })),
        "relined:plugins:list" => ok(core.plugins.list()),
        "relined:plugins:dir" => ok(core.plugins.dir()),
        "relined:plugins:open-dir" => {
            use tauri_plugin_opener::OpenerExt;
            let _ = app.opener().open_path(core.plugins.dir().to_string_lossy(), None::<&str>);
            ok(Value::Null)
        }
        "relined:plugins:install" => {
            let (tx, rx) = tokio::sync::oneshot::channel();
            app.dialog().file().set_title("Choose a plugin folder (with manifest.json)").pick_folder(move |p| { let _ = tx.send(p); });
            let Some(dir) = rx.await.ok().flatten().and_then(|p| p.into_path().ok()) else { return ok(Value::Null) };
            ok(core.plugins.install_from_dir(&dir)?)
        }
        "relined:plugins:uninstall" => core.plugins.uninstall(&a.str(0)).map(|_| Out::Json(Value::Null)),
        "relined:plugins:set-enabled" => {
            let grant = a.val(2).as_object().map(|g| {
                let list = |k: &str| g.get(k).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(String::from).collect::<Vec<_>>();
                (list("permissions"), list("network"))
            });
            let st = core.plugins.set_enabled(&a.str(0), a.bool(1).unwrap_or(false), grant)?;
            ok(st)
        }
        "relined:plugins:load" => Ok(Out::Json(core.plugins.load(&a.str(0))?)),
        "relined:plugins:storage-get" => ok(core.plugins.storage_get(&a.str(0), &a.str(1))?),
        "relined:plugins:storage-set" => core.plugins.storage_set(&a.str(0), &a.str(1), a.opt_str(2).as_deref()).map(|_| Out::Json(Value::Null)),
        "relined:plugins:settings-get" => ok(core.plugins.settings_get(&a.str(0))?),
        "relined:plugins:settings-set" => core.plugins.settings_set(&a.str(0), &a.str(1)).map(|_| Out::Json(Value::Null)),
        "relined:plugins:fetch" => {
            let o = a.val(1).clone();
            let method = o.get("method").and_then(Value::as_str).unwrap_or("GET").to_string();
            let body = o.get("body").and_then(Value::as_str).map(String::from);
            Ok(Out::Json(core.plugins.net_fetch(&a.str(0), &a.str(2), &method, body).await?))
        }
        "relined:plugins:notify" => {
            let id = a.str(0);
            if !core.plugins.has_permission(&id, "notifications") {
                return Err(format!("plugin '{id}' does not have the 'notifications' permission"));
            }
            let _ = app.notification().builder().title(a.str(1)).body(a.str(2)).show();
            ok(Value::Null)
        }
        // Sampling scans the process table, so it runs off the async workers.
        "relined:perf" => {
            let core = core.clone();
            ok(tokio::task::spawn_blocking(move || core.perf_snapshot()).await.map_err(|e| e.to_string())?)
        }
        "relined:profiler:save" => {
            use tauri::Manager;
            let downloads = app.path().download_dir().ok();
            let path = crate::profiler::save_export(downloads, core.files.user_data.join("profiles"), &a.str(0))?;
            ok(path)
        }
        "relined:profiler:reveal" => {
            use tauri_plugin_opener::OpenerExt;
            let _ = app.opener().reveal_item_in_dir(a.str(0));
            ok(Value::Null)
        }
        // Debug builds, or release builds made with VITE_RELINED_DEVLOG=1 (README): renderer errors / boot
        // milestones to the terminal. Read at compile time, the same switch the renderer side uses.
        "relined:devlog" => {
            if cfg!(debug_assertions) || option_env!("VITE_RELINED_DEVLOG") == Some("1") {
                eprintln!("[renderer] {}", a.str(0));
            }
            ok(Value::Null)
        }

        // Everything else is an Electron-only or not-yet-ported feature.
        _ => {
            log::debug!("[ipc] unported channel {channel}");
            Err(UNPORTED.into())
        }
    }
}

fn ids(v: Option<&Value>) -> Option<Vec<u32>> {
    v.and_then(Value::as_array).map(|a| a.iter().filter_map(|n| n.as_u64().filter(|n| *n > 0 && *n <= u32::MAX as u64).map(|n| n as u32)).collect())
}

fn sanitize_display(s: &str) -> String {
    let cleaned: String = s.chars().map(|c| if c.is_control() || ('\u{200b}'..='\u{200f}').contains(&c) || ('\u{2028}'..='\u{202e}').contains(&c) || ('\u{2060}'..='\u{2069}').contains(&c) || c == '\u{feff}' || c == '\u{ad}' { ' ' } else { c }).collect();
    let t = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() > 64 { format!("{}…", t.chars().take(63).collect::<String>()) } else { t }
}

async fn confirm(app: &AppHandle, question: &str) -> bool {
    use tauri_plugin_dialog::{MessageDialogButtons, MessageDialogKind};
    let (tx, rx) = tokio::sync::oneshot::channel();
    let mut d = app
        .dialog()
        .message(question)
        .title("Relined")
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom("Approve".into(), "Cancel".into()));
    if let Some(w) = shell::main_window(app) {
        d = d.parent(&w);
    }
    d.show(move |ok| {
        let _ = tx.send(ok);
    });
    rx.await.unwrap_or(false)
}

fn set_avatar_key(core: &Core, id: &str, key_b64: &str, nonce_b64: &str) -> bool {
    let uuid_ok = crate::channel_keys::is_valid_channel_id(id);
    if !uuid_ok {
        return false;
    }
    let name = format!("avatar_key:{id}");
    if key_b64.is_empty() && nonce_b64.is_empty() {
        core.store.delete(&name);
        return true;
    }
    let b64ish = |s: &str| s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/');
    let key_ok = (key_b64.len() == 43 || (key_b64.len() == 44 && key_b64.ends_with('='))) && b64ish(key_b64.trim_end_matches('='));
    let nonce_ok = nonce_b64.len() == 16 && b64ish(nonce_b64);
    if !key_ok || !nonce_ok {
        return false;
    }
    let value = json!({ "keyB64": key_b64, "nonceB64": nonce_b64 }).to_string();
    if core.store.get(&name).as_deref() == Some(value.as_str()) {
        return true;
    }
    if core.store.get(&name).is_none() && core.store.keys_with_prefix("avatar_key:").len() >= 5_000 {
        return false;
    }
    core.store.set(&name, &value);
    core.store.when_durable();
    true
}

/// `securekv:open` records: `{k, o, b}`. The bridge sends all `b` buffers
/// concatenated in the raw body with their lengths in the JSON args.
fn kv_records(a: &mut Args) -> Vec<(String, Option<String>, Vec<u8>)> {
    let blob = a.bytes(1);
    let mut off = 0usize;
    let mut out = Vec::new();
    for r in a.val(0).as_array().cloned().unwrap_or_default() {
        let k = r.get("k").and_then(Value::as_str).unwrap_or_default().to_string();
        let o = r.get("o").and_then(Value::as_str).map(String::from);
        let len = r.get("len").and_then(Value::as_u64).unwrap_or(0) as usize;
        let b = blob.get(off..off + len).map(<[u8]>::to_vec).unwrap_or_default();
        off += len;
        out.push((k, o, b));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::ProgressGate;

    #[test]
    fn progress_gate_limits_but_keeps_first_and_last() {
        let g = ProgressGate::new();
        let sent: Vec<u64> = (1..=1000u64).filter(|&d| g.due(d, 1000)).collect();
        // A tight loop finishes well within 50 ms: only the first and the final event go out.
        assert_eq!(sent, vec![1, 1000]);
        std::thread::sleep(super::PROGRESS_EVERY);
        assert!(g.due(1, 1000));
    }
}
