//! Sign-in / device-management crypto — ports of upstream
//! `link-grant.ts`, `device-approval-keys.ts`, `ruleset-sign.ts`, the
//! `pow:solve` handler and the renderer KV cipher (`kv-crypto.ts`).

use crate::primitives::*;
use base64::Engine;
use ed25519_dalek::Signer;
use hkdf::Hkdf;
use parking_lot::Mutex;
use serde_json::Value;
use sha2::Sha256;
use zeroize::Zeroizing;

// ── Device-link grant (QR sign-in) ─────────────────────────────────────────

const LINK_GRANT_LABEL: &str = "cipherline-link-grant:v1";
const FP_ALPHABET: &[u8] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";

struct LinkSession {
    link_id: String,
    ek_priv: Zeroizing<[u8; 32]>,
    ek_pub_b64: String,
}

#[derive(Default)]
pub struct LinkSessions {
    active: Mutex<Option<LinkSession>>,
}

fn require_pub(b64s: &str, what: &str) -> Result<[u8; 32]> {
    unb64(b64s)?
        .as_slice()
        .try_into()
        .map_err(|_| format!("[LinkGrant] {what} must be exactly 32 bytes"))
}

fn link_key(shared: &[u8], es_pub: &[u8; 32], ek_pub: &[u8; 32], link_id: &str) -> Zeroizing<[u8; 32]> {
    let mut salt = es_pub.to_vec();
    salt.extend_from_slice(ek_pub);
    let hk = Hkdf::<Sha256>::new(Some(&salt), shared);
    let mut out = Zeroizing::new([0u8; 32]);
    hk.expand(format!("{LINK_GRANT_LABEL}:{link_id}").as_bytes(), out.as_mut()).unwrap();
    out
}

pub fn link_fingerprint(ek_pub_b64: &str) -> Result<String> {
    let digest = sha256(require_pub(ek_pub_b64, "ephemeral public key")?);
    let (mut bits, mut acc, mut out) = (0u32, 0u64, String::new());
    for &b in &digest[..5] {
        acc = (acc << 8) | b as u64;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(FP_ALPHABET[((acc >> bits) & 31) as usize] as char);
        }
    }
    Ok(format!("{}-{}", &out[..4], &out[4..8]))
}

pub fn seal_link_grant(payload: &Value, ek_pub_b64: &str, link_id: &str) -> Result<String> {
    let ek_pub = require_pub(ek_pub_b64, "ephemeral public key")?;
    if link_id.is_empty() {
        return Err("[LinkGrant] refusing to seal without a link id to bind to".into());
    }
    let es = x25519_generate();
    let es_secret = x25519_secret_from_hex(&es.priv_hex)?;
    let es_pub: [u8; 32] = unb64(&es.pub_b64)?.try_into().unwrap();
    let shared = es_secret.diffie_hellman(&x25519_dalek::PublicKey::from(ek_pub));
    let key = link_key(shared.as_bytes(), &es_pub, &ek_pub, link_id);
    let aad = format!("{LINK_GRANT_LABEL}:{link_id}");
    let (nonce, ct) = gcm_seal(&key, serde_json::to_string(payload).unwrap().as_bytes(), aad.as_bytes());
    let env = serde_json::json!({ "v": 1, "es_pub_b64": es.pub_b64, "nonce_b64": b64(nonce), "ct_b64": b64(ct) });
    Ok(b64(serde_json::to_vec(&env).unwrap()))
}

impl LinkSessions {
    pub fn begin(&self, link_id: &str) -> Result<Value> {
        let p = x25519_generate();
        let raw: [u8; 32] = hex::decode(&p.priv_hex).unwrap().try_into().unwrap();
        let fp = link_fingerprint(&p.pub_b64)?;
        *self.active.lock() =
            Some(LinkSession { link_id: link_id.to_string(), ek_priv: Zeroizing::new(raw), ek_pub_b64: p.pub_b64.clone() });
        Ok(serde_json::json!({ "ekPubB64": p.pub_b64, "fingerprint": fp }))
    }

    pub fn bind(&self, link_id: &str) -> Result<()> {
        let mut g = self.active.lock();
        let s = g.as_mut().ok_or("[LinkGrant] no link session is in progress to bind")?;
        if !s.link_id.is_empty() {
            return Err("[LinkGrant] session already has a link id bound".into());
        }
        let ok = link_id.len() == 22 && link_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !ok {
            return Err("[LinkGrant] link id is not a well-formed session id".into());
        }
        s.link_id = link_id.to_string();
        Ok(())
    }

    pub fn end(&self) {
        *self.active.lock() = None;
    }

    pub fn open(&self, envelope_b64: &str, link_id: &str) -> Result<Value> {
        let s = self.active.lock().take().ok_or("[LinkGrant] no link session is in progress")?;
        if s.link_id != link_id {
            return Err("[LinkGrant] link id does not match the session in progress".into());
        }
        let env: Value = unb64(envelope_b64)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .ok_or("[LinkGrant] envelope is not valid base64 JSON")?;
        if env.get("v").and_then(Value::as_i64) != Some(1) {
            return Err(format!("[LinkGrant] unsupported envelope version {}", env.get("v").unwrap_or(&Value::Null)));
        }
        let field = |k: &str| env.get(k).and_then(Value::as_str).unwrap_or("");
        let es_pub = require_pub(field("es_pub_b64"), "sender ephemeral public key")?;
        let ek_pub = require_pub(&s.ek_pub_b64, "own ephemeral public key")?;
        let nonce = unb64(field("nonce_b64"))?;
        let ct = unb64(field("ct_b64"))?;
        if nonce.len() != 12 {
            return Err("[LinkGrant] bad nonce length".into());
        }
        if ct.len() < 16 {
            return Err("[LinkGrant] ciphertext shorter than its tag".into());
        }
        let secret = x25519_dalek::StaticSecret::from(*s.ek_priv);
        let shared = secret.diffie_hellman(&x25519_dalek::PublicKey::from(es_pub));
        let key = link_key(shared.as_bytes(), &es_pub, &ek_pub, link_id);
        let pt = gcm_open(&key, &nonce, &ct, format!("{LINK_GRANT_LABEL}:{link_id}").as_bytes())
            .map_err(|_| "[LinkGrant] envelope failed to decrypt or was tampered with".to_string())?;
        let pt = Zeroizing::new(pt);
        let payload: Value =
            serde_json::from_slice(&pt).map_err(|_| "[LinkGrant] decrypted grant was not valid JSON".to_string())?;
        let v = payload.get("v").and_then(Value::as_i64);
        if payload.get("type").and_then(Value::as_str) != Some("link_grant") || !matches!(v, Some(1 | 2)) {
            return Err("[LinkGrant] unexpected payload in grant envelope".into());
        }
        if payload.get("link_id").and_then(Value::as_str) != Some(link_id) {
            return Err("[LinkGrant] grant was sealed for a different link session".into());
        }
        let nz = |k: &str| payload.get(k).and_then(Value::as_str).is_some_and(|s| !s.is_empty());
        if !nz("user_id") {
            return Err("[LinkGrant] grant is missing required session fields".into());
        }
        if v == Some(1) {
            if !nz("access_token") || !nz("refresh_token") {
                return Err("[LinkGrant] grant is missing required session fields".into());
            }
        } else {
            let cs = payload.get("claim_secret").and_then(Value::as_str).unwrap_or("");
            if !(cs.len() == 43 && cs.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')) {
                return Err("[LinkGrant] grant is missing a usable claim secret".into());
            }
        }
        Ok(payload)
    }
}

// ── Approval / recovery messages ───────────────────────────────────────────

pub const RECOVERY_APPROVAL_INFO: &str = "cl-device-approval-recovery:v1";

pub struct RecoveryKeypair {
    pub pub_b64: String,
    key: ed25519_dalek::SigningKey,
}

impl RecoveryKeypair {
    pub fn sign(&self, msg: &str) -> String {
        b64(self.key.sign(msg.as_bytes()).to_bytes())
    }
}

pub fn derive_recovery_keypair(master_b64: &str) -> Option<RecoveryKeypair> {
    let master = Zeroizing::new(unb64(master_b64.trim()).ok()?);
    if master.len() != 32 {
        return None;
    }
    let seed = hkdf32(&master, RECOVERY_APPROVAL_INFO.as_bytes());
    let key = ed25519_signing_key_from_seed(&seed);
    Some(RecoveryKeypair { pub_b64: b64(key.verifying_key().as_bytes()), key })
}

pub fn device_register_message(user_id: &str, identity_pub: &str, ts: &Value) -> String {
    format!("cipherline-device-register:v1:{user_id}:{identity_pub}:{}", js_num(ts))
}
pub fn approval_decision_message(u: &str, a: &str, p: &str, k: &str, d: &str, ts: i64) -> String {
    format!("cipherline-device-approve:v1:{u}:{a}:{p}:{k}:{d}:{ts}")
}
pub fn recovery_proof_message(u: &str, p: &str, k: &str, r: &str, ts: &Value) -> String {
    format!("cipherline-device-recovery-approve:v1:{u}:{p}:{k}:{r}:{}", js_num(ts))
}
pub fn recovery_commit_message(u: &str, d: &str, r: &str, ts: &Value) -> String {
    format!("cipherline-device-recovery-commit:v1:{u}:{d}:{r}:{}", js_num(ts))
}
pub fn link_approve_message(u: &str, a: &str, l: &str, k: Option<&str>, ts: i64) -> String {
    format!("cipherline-link-approve:v1:{u}:{a}:{l}:{}:{ts}", k.unwrap_or("-"))
}

/// Stringify a JSON number the way JS template literals do (`${n}`).
pub fn js_num(v: &Value) -> String {
    match v {
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(f) = n.as_f64() {
                if f.fract() == 0.0 && f.abs() < 1e21 {
                    format!("{}", f as i64)
                } else {
                    f.to_string()
                }
            } else {
                n.to_string()
            }
        }
        Value::String(s) => s.clone(),
        Value::Null => "null".into(),
        other => other.to_string(),
    }
}

pub fn is_approval_id(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}
pub fn is_approval_key(s: &str) -> bool {
    s.len() == 44 && s.ends_with('=') && s[..43].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
}

pub const RULESET_SIGN_PREFIX: &str = "cipherline.ruleset.sig.v1\0";
const RULESET_SIGN_MAX_BYTES: usize = 1024 * 1024 + 256;

/// Validate ruleset bytes; returns the text to sign.
pub fn ruleset_text(bytes_b64: &str) -> Option<String> {
    if bytes_b64.is_empty() || bytes_b64.len() > (RULESET_SIGN_MAX_BYTES * 4).div_ceil(3) + 8 {
        return None;
    }
    let trimmed = bytes_b64.trim_end_matches('=');
    if bytes_b64.len() - trimmed.len() > 2 || !trimmed.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/') {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(bytes_b64).ok().or_else(|| unb64(bytes_b64).ok())?;
    if bytes.is_empty() || bytes.len() > RULESET_SIGN_MAX_BYTES {
        return None;
    }
    let text = String::from_utf8(bytes).ok()?;
    let body = text.strip_prefix(RULESET_SIGN_PREFIX)?;
    (body.starts_with('{') && body.ends_with('}')).then_some(text)
}

// ── Proof of work ──────────────────────────────────────────────────────────

/// Upstream `pow:solve`: find nonce with `difficulty` leading zero bits of
/// sha256("<challenge>:<nonce>"). Runs on a blocking thread and — unlike the
/// Electron version, which yielded every 20k hashes on the main loop — splits
/// the search across all cores.
pub fn solve_pow(token: &str, difficulty: u32) -> Option<String> {
    use sha2::Digest;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    let parts: Vec<&str> = token.split('.').collect();
    let challenge = if parts.len() == 3 { format!("{}.{}", parts[0], parts[1]) } else { token.to_string() };
    const MAX_ITER: u64 = 80_000_000;
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(16) as u64;
    let found = AtomicBool::new(false);
    let best = AtomicU64::new(u64::MAX);
    let lz = |h: &[u8]| -> u32 {
        let mut bits = 0;
        for &b in h {
            if b == 0 {
                bits += 8;
                continue;
            }
            bits += b.leading_zeros();
            break;
        }
        bits
    };
    std::thread::scope(|scope| {
        for t in 0..threads {
            let (challenge, found, best) = (&challenge, &found, &best);
            scope.spawn(move || {
                let prefix = format!("{challenge}:");
                let mut n = t;
                let mut buf = String::with_capacity(prefix.len() + 20);
                while n < MAX_ITER && !found.load(Ordering::Relaxed) {
                    buf.clear();
                    buf.push_str(&prefix);
                    buf.push_str(&n.to_string());
                    if lz(&Sha256::digest(buf.as_bytes())) >= difficulty {
                        best.fetch_min(n, Ordering::Relaxed);
                        found.store(true, Ordering::Relaxed);
                        return;
                    }
                    n += threads;
                }
            });
        }
    });
    let n = best.load(Ordering::Relaxed);
    (n != u64::MAX).then(|| n.to_string())
}

// ── Renderer KV cipher (securekv:open / securekv:seal) ─────────────────────

const TAG_RAW: u8 = 0x00;
const TAG_WRAPPED: u8 = 0x01;
const TAG_WRAPPED_BOUND: u8 = 0x02;

fn kv_aad(owner: Option<&str>, name: &str) -> Vec<u8> {
    serde_json::to_vec(&("cl-kv/v2", owner, name)).unwrap()
}

pub fn kv_subkey(master: &[u8; 32], owner: Option<&str>) -> Zeroizing<[u8; 32]> {
    match owner {
        None => Zeroizing::new(*master),
        Some(o) => hkdf32(master, format!("cl-user-vault:{o}").as_bytes()),
    }
}

pub fn blob_cache_key(master: &[u8; 32]) -> Zeroizing<[u8; 32]> {
    hkdf32(master, b"cl-blob-cache")
}

/// New records are always written bound (tag 0x02) — the upstream migration
/// flag `WRITE_BOUND_RECORDS` is on from day one since Ironline has no legacy data.
pub fn kv_seal(master: &[u8; 32], owner: Option<&str>, name: &str, value: &str) -> Vec<u8> {
    let key = kv_subkey(master, owner);
    let (iv, ct) = gcm_seal(&key, value.as_bytes(), &kv_aad(owner, name));
    let mut out = Vec::with_capacity(1 + 12 + ct.len());
    out.push(TAG_WRAPPED_BOUND);
    out.extend_from_slice(&iv);
    out.extend_from_slice(&ct);
    out
}

pub fn kv_open(master: &[u8; 32], owner: Option<&str>, name: &str, rec: &[u8]) -> Result<String> {
    let (&tag, rest) = rec.split_first().ok_or("empty record")?;
    match tag {
        TAG_RAW => Err("unauthenticated raw record refused".into()),
        TAG_WRAPPED | TAG_WRAPPED_BOUND => {
            if rest.len() < 12 + 16 {
                return Err("wrapped record is truncated".into());
            }
            let key = kv_subkey(master, owner);
            let aad = if tag == TAG_WRAPPED_BOUND { kv_aad(owner, name) } else { vec![] };
            let pt = gcm_open(&key, &rest[..12], &rest[12..], &aad)?;
            String::from_utf8(pt).map_err(|e| e.to_string())
        }
        t => Err(format!("unknown record tag 0x{t:x}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_grant_roundtrip() {
        let sessions = LinkSessions::default();
        let begun = sessions.begin("").unwrap();
        let link_id = "abcdefghijklmnopqrstuv";
        sessions.bind(link_id).unwrap();
        let payload = serde_json::json!({
            "type": "link_grant", "v": 2, "link_id": link_id, "user_id": "u",
            "claim_secret": "a".repeat(43), "approved_by_device_id": "d",
            "approved_by_device_name": "n", "issued_at": "x"
        });
        let env = seal_link_grant(&payload, begun["ekPubB64"].as_str().unwrap(), link_id).unwrap();
        assert_eq!(sessions.open(&env, link_id).unwrap(), payload);
    }

    #[test]
    fn kv_roundtrip_and_binding() {
        let m = [9u8; 32];
        let rec = kv_seal(&m, Some("user1"), "k", "v");
        assert_eq!(kv_open(&m, Some("user1"), "k", &rec).unwrap(), "v");
        assert!(kv_open(&m, Some("user1"), "other", &rec).is_err());
        assert!(kv_open(&m, Some("user2"), "k", &rec).is_err());
    }

    #[test]
    fn pow_finds_solution() {
        let n = solve_pow("a.b.c", 8).unwrap();
        use sha2::Digest;
        let h = Sha256::digest(format!("a.b:{n}").as_bytes());
        assert_eq!(h[0], 0);
    }

    #[test]
    fn js_number_formatting() {
        assert_eq!(js_num(&serde_json::json!(1700000000000i64)), "1700000000000");
        assert_eq!(js_num(&serde_json::json!(1.5)), "1.5");
    }
}
