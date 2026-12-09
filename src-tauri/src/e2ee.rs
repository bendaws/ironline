//! Message encryption — a byte-compatible port of upstream `electron/e2ee-engine.ts`
//! plus `channel-replay.ts` and `spk-candidates.ts`.
//!
//! DM envelopes (v3): X25519 ECDH (SPK [+ OTP]) → HKDF-SHA256 wrap key → AES-256-GCM
//! wrapped content key; content sealed with AES-256-GCM, AAD = eph || sorted ids;
//! transcript signed with the sender's Ed25519 identity key.
//!
//! Channel messages: AES-256-GCM under the channel epoch key, ciphertext signed
//! with Ed25519, plaintext carries a `_cb` binding (v2).

use crate::channel_keys::ChannelKeys;
use crate::primitives::*;
use crate::store::SecureStore;
use indexmap::{IndexMap, IndexSet};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::sync::Arc;

const REPLAY_CACHE_MAX: usize = 50_000;
const REPLAY_PERSIST_KEY: &str = "__eph_replay__";
const CHAN_LEDGER_KEY: &str = "__chan_replay__";
const CHAN_LEDGER_MAX: usize = 30_000;
pub const CHANNEL_BINDING_VERSION: i64 = 2;
const MAX_BOUND_MSG_ID_LEN: usize = 128;

#[derive(Debug, Deserialize)]
pub struct DevicePub {
    pub device_id: String,
    #[serde(default)]
    pub spk_pub_b64: Option<String>,
    #[serde(default)]
    pub sig_b64: Option<String>,
    #[serde(default)]
    pub identity_pub_b64: Option<String>,
    #[serde(default)]
    pub otp_pub_b64: Option<String>,
    #[serde(default)]
    pub otp_id: Option<u32>,
}

#[derive(Serialize)]
pub struct EncryptForDevicesResult {
    pub envelope_b64: String,
    pub wrapped_device_ids: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DecryptResult {
    pub content_json: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sender_pub: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sender_user_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sender_device_id: Option<String>,
    pub used_one_time_prekey: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bound_conversation_id: Option<String>,
}

#[derive(Default)]
struct ReplayState {
    loaded: Option<bool>, // None = pending, Some(true) = loaded, Some(false) = failed
    eph: IndexSet<String>,
    eph_dirty: bool,
    chan_loaded: Option<bool>,
    chan: IndexMap<String, String>,
    chan_dirty: bool,
    spk_recent: Vec<u32>,
}

pub struct E2ee {
    store: Arc<SecureStore>,
    channels: Arc<ChannelKeys>,
    state: Mutex<ReplayState>,
}

fn is_uuid(s: &str) -> bool {
    static RE: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r"(?i)^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$").unwrap()
    });
    RE.is_match(s)
}

fn non_empty(v: Option<&Value>, max: usize) -> Option<String> {
    match v {
        Some(Value::String(s)) if !s.is_empty() && s.encode_utf16().count() <= max => Some(s.clone()),
        _ => None,
    }
}

fn b64_nopad(bytes: &[u8]) -> String {
    b64(bytes).trim_end_matches('=').to_string()
}

pub fn validate_conversation_id(v: Option<&Value>) -> Result<Option<String>> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if is_uuid(s) => Ok(Some(s.clone())),
        _ => Err("[E2EE] conversationId must be a UUID string or undefined".into()),
    }
}

impl E2ee {
    pub fn new(store: Arc<SecureStore>, channels: Arc<ChannelKeys>) -> Self {
        E2ee { store, channels, state: Mutex::new(ReplayState::default()) }
    }

    fn identity_priv(&self) -> Result<String> {
        self.store
            .get("identity_priv")
            .ok_or_else(|| "[E2EE] Identity key not initialised — run ensureSignalIdentity first".to_string())
    }

    // ── Replay persistence (debounced by the caller's periodic flush) ──────────

    fn ensure_replay_loaded(&self, st: &mut ReplayState) {
        if st.loaded.is_some() {
            return;
        }
        match self.store.get(REPLAY_PERSIST_KEY) {
            None if self.store.contains_raw(REPLAY_PERSIST_KEY) => st.loaded = Some(false),
            None => st.loaded = Some(true),
            Some(raw) => match serde_json::from_str::<Vec<String>>(&raw) {
                Ok(list) => {
                    let skip = list.len().saturating_sub(REPLAY_CACHE_MAX);
                    st.eph.extend(list.into_iter().skip(skip));
                    st.loaded = Some(true);
                }
                Err(_) => {
                    log::error!("[E2EE:REPLAY] persisted replay set unreadable — session-only protection");
                    st.loaded = Some(false);
                }
            },
        }
    }

    fn ensure_chan_loaded(&self, st: &mut ReplayState) {
        if st.chan_loaded.is_some() {
            return;
        }
        match self.store.get(CHAN_LEDGER_KEY) {
            None if self.store.contains_raw(CHAN_LEDGER_KEY) => st.chan_loaded = Some(false),
            None => st.chan_loaded = Some(true),
            Some(raw) => match serde_json::from_str::<Vec<(String, String)>>(&raw) {
                Ok(list) => {
                    let session: Vec<_> = st.chan.drain(..).collect();
                    let skip = list.len().saturating_sub(CHAN_LEDGER_MAX);
                    st.chan.extend(list.into_iter().skip(skip));
                    for (k, v) in session {
                        st.chan.shift_remove(&k);
                        st.chan.insert(k, v);
                    }
                    while st.chan.len() > CHAN_LEDGER_MAX {
                        st.chan.shift_remove_index(0);
                    }
                    st.chan_loaded = Some(true);
                }
                Err(_) => st.chan_loaded = Some(false),
            },
        }
    }

    /// Persist replay state if it changed. Called on a timer and at shutdown,
    /// so a burst of decrypts costs one serialization instead of one per message.
    pub fn flush_replay(&self) {
        let mut st = self.state.lock();
        let mut writes = Vec::new();
        if st.eph_dirty && st.loaded == Some(true) {
            writes.push((REPLAY_PERSIST_KEY.to_string(), serde_json::to_string(&st.eph).unwrap()));
            st.eph_dirty = false;
        }
        if st.chan_dirty && st.chan_loaded == Some(true) {
            let pairs: Vec<(&String, &String)> = st.chan.iter().collect();
            writes.push((CHAN_LEDGER_KEY.to_string(), serde_json::to_string(&pairs).unwrap()));
            st.chan_dirty = false;
        }
        drop(st);
        if !writes.is_empty() {
            self.store.set_many(writes);
        }
    }

    // ── DM envelopes ───────────────────────────────────────────────────────────

    pub fn encrypt_for_devices(
        &self,
        content_json: &str,
        sender_user_id: &str,
        devices: &[DevicePub],
        sender_device_id: Option<&str>,
        conversation_id: Option<&str>,
    ) -> Result<EncryptForDevicesResult> {
        let eligible: Vec<&DevicePub> =
            devices.iter().filter(|d| d.spk_pub_b64.as_deref().is_some_and(|s| !s.is_empty())).collect();
        if eligible.is_empty() {
            return Err("[E2EE:NO_ELIGIBLE_DEVICES] No eligible recipient devices (missing SPK public keys)".into());
        }
        let eph_secret = x25519_secret_from_hex(&hex::encode(random::<32>()))?;
        let eph_pub = x25519_dalek::PublicKey::from(&eph_secret);
        let eph_pub_bytes = *eph_pub.as_bytes();
        let content_key = zeroize::Zeroizing::new(random::<32>());

        let mut recipients: IndexMap<String, Value> = IndexMap::new();
        for device in eligible {
            let (Some(sig), Some(ident)) = (device.sig_b64.as_deref(), device.identity_pub_b64.as_deref()) else {
                log::warn!("[E2EE] Device {} missing SPK sig or identity key — skipping", device.device_id);
                continue;
            };
            let spk_b64 = device.spk_pub_b64.as_deref().unwrap();
            let Ok(spk_bytes) = unb64(spk_b64) else { continue };
            if !ed25519_verify(ident, &spk_bytes, sig) {
                log::warn!("[E2EE] SPK signature invalid for device {} — skipping", device.device_id);
                continue;
            }
            let Ok(recip_pub) = x25519_pub_from_b64(spk_b64) else { continue };
            let Some(shared_spk) = x25519_dh(&eph_secret, &recip_pub) else {
                log::warn!("[E2EE] Skipping device {}: all-zero ECDH", device.device_id);
                continue;
            };
            let mut ikm = zeroize::Zeroizing::new(shared_spk.to_vec());
            let mut otp_used = None;
            if let (Some(otp_b64), Some(otp_id)) = (device.otp_pub_b64.as_deref(), device.otp_id) {
                if let Ok(otp_pub) = x25519_pub_from_b64(otp_b64) {
                    if let Some(shared_otp) = x25519_dh(&eph_secret, &otp_pub) {
                        ikm.extend_from_slice(shared_otp.as_ref());
                        otp_used = Some(otp_id);
                    } else {
                        log::warn!("[E2EE] Degenerate OTP for device {} — SPK-only", device.device_id);
                    }
                }
            }
            let wrap_key = derive_wrap_key_v2(&ikm, &eph_pub_bytes, &device.device_id, otp_used);
            let wrap = b64(aes_bundle_seal(&wrap_key, content_key.as_ref()));
            let mut entry = Map::new();
            entry.insert("wrap".into(), Value::String(wrap));
            if let Some(id) = otp_used {
                entry.insert("otp_id".into(), json!(id));
            }
            recipients.insert(device.device_id.clone(), Value::Object(entry));
        }
        if recipients.is_empty() {
            return Err("[E2EE:WRAP_NONE] Failed to wrap key for any recipient device".into());
        }

        let mut ids: Vec<&String> = recipients.keys().collect();
        ids.sort();
        let sorted_ids = ids.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(",");
        let mut aad = eph_pub_bytes.to_vec();
        aad.extend_from_slice(sorted_ids.as_bytes());

        let sender_pub = self.store.get("identity_pub").unwrap_or_default();
        let content: Value = serde_json::from_str(content_json).map_err(|e| e.to_string())?;
        let mut wrapper = Map::new();
        wrapper.insert("sp".into(), Value::String(sender_pub));
        wrapper.insert("su".into(), Value::String(sender_user_id.to_string()));
        if let Some(sd) = sender_device_id {
            wrapper.insert("sd".into(), Value::String(sd.to_string()));
        }
        if let Some(cv) = conversation_id {
            wrapper.insert("cv".into(), Value::String(cv.to_string()));
        }
        wrapper.insert("c".into(), content);
        let plaintext = serde_json::to_vec(&Value::Object(wrapper)).unwrap();
        let (iv, ct) = gcm_seal(&content_key, &plaintext, &aad);

        let mut transcript = Vec::with_capacity(32 + 12 + ct.len() + sorted_ids.len());
        transcript.extend_from_slice(&eph_pub_bytes);
        transcript.extend_from_slice(&iv);
        transcript.extend_from_slice(&ct);
        transcript.extend_from_slice(sorted_ids.as_bytes());
        let sig = ed25519_sign(&self.identity_priv()?, &sha256(&transcript))?;

        let wrapped: Vec<String> = recipients.keys().cloned().collect();
        let envelope = json!({
            "v": 3,
            "eph": b64(eph_pub_bytes),
            "recipients": recipients,
            "iv": b64(iv),
            "ct": b64(&ct),
            "sig": sig,
        });
        Ok(EncryptForDevicesResult {
            envelope_b64: b64(serde_json::to_vec(&envelope).unwrap()),
            wrapped_device_ids: wrapped,
        })
    }

    fn spk_order(&self, ids: &[u32], active: Option<u32>) -> Vec<u32> {
        let st = self.state.lock();
        let present: std::collections::HashSet<u32> = ids.iter().copied().collect();
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        let mut push = |id: u32| {
            if present.contains(&id) && seen.insert(id) {
                out.push(id);
            }
        };
        if let Some(a) = active {
            push(a);
        }
        for &id in &st.spk_recent {
            push(id);
        }
        let mut sorted = ids.to_vec();
        sorted.sort_unstable_by(|a, b| b.cmp(a));
        for id in sorted {
            push(id);
        }
        out
    }

    fn note_spk_success(&self, id: u32) {
        let mut st = self.state.lock();
        st.spk_recent.retain(|&x| x != id);
        st.spk_recent.insert(0, id);
        st.spk_recent.truncate(4);
    }

    pub fn decrypt_with_retained_spks(&self, ciphertext_b64: &str, my_device_id: &str) -> Result<DecryptResult> {
        let envelope: Value = unb64(ciphertext_b64)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .ok_or_else(|| "LEGACY".to_string())?;
        if envelope.get("v").and_then(Value::as_i64) != Some(3) {
            return Err("LEGACY".into());
        }
        let active = self.store.get("signed_prekey_active_id").and_then(|s| s.parse::<u32>().ok());
        let ids: Vec<u32> = self
            .store
            .keys_with_prefix("signed_prekey_priv_")
            .iter()
            .filter_map(|k| k.strip_prefix("signed_prekey_priv_")?.parse().ok())
            .collect();
        let ordered = self.spk_order(&ids, active);
        if ordered.is_empty() {
            return Err("[E2EE:NO_SPK] No signed prekeys found in secure store".into());
        }
        let mut last_err = None;
        for id in ordered {
            let (Some(priv_hex), Some(_pub)) = (
                self.store.get(&format!("signed_prekey_priv_{id}")),
                self.store.get(&format!("signed_prekey_pub_{id}")),
            ) else {
                continue;
            };
            match self.decrypt_v3(&envelope, my_device_id, &priv_hex) {
                Ok(r) => {
                    self.note_spk_success(id);
                    return Ok(r);
                }
                Err(e) if e.contains("[E2EE:WRAP_AUTH_FAILED]") => last_err = Some(e),
                Err(e) => return Err(e),
            }
        }
        Err(last_err.unwrap_or_else(|| "[E2EE:NO_SPK] No signed prekeys found in secure store".into()))
    }

    fn decrypt_v3(&self, envelope: &Value, my_device_id: &str, spk_priv_hex: &str) -> Result<DecryptResult> {
        let eph_str = envelope
            .get("eph")
            .and_then(Value::as_str)
            .ok_or("[E2EE:MALFORMED] v:3 envelope eph is not a string")?;
        let eph_bytes = unb64(eph_str)?;
        let eph_arr: [u8; 32] = eph_bytes
            .as_slice()
            .try_into()
            .map_err(|_| "[E2EE:MALFORMED] v:3 envelope eph is not a 32-byte X25519 key".to_string())?;
        let eph_key = b64(eph_arr);
        {
            let mut st = self.state.lock();
            self.ensure_replay_loaded(&mut st);
            if st.eph.contains(&eph_key) {
                return Err("[E2EE:REPLAY] Replay detected — duplicate ephemeral key".into());
            }
        }
        let recipients = envelope.get("recipients").and_then(Value::as_object);
        let my_entry = recipients.and_then(|r| r.get(my_device_id));
        let wrap = my_entry
            .and_then(|e| e.get("wrap"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("[E2EE:NO_RECIPIENT_ENTRY] No recipient entry for device {my_device_id}"))?;
        let otp_id = my_entry.and_then(|e| e.get("otp_id")).and_then(Value::as_u64).map(|v| v as u32);

        let spk = x25519_secret_from_hex(spk_priv_hex)?;
        let eph_pub = x25519_dalek::PublicKey::from(eph_arr);
        let shared_spk = x25519_dh(&spk, &eph_pub)
            .ok_or_else(|| format!("[E2EE] All-zero ECDH result — possible low-order point attack (SPK for {my_device_id})"))?;
        let mut ikm = zeroize::Zeroizing::new(shared_spk.to_vec());
        let mut otp_to_consume = None;
        if let Some(id) = otp_id {
            if let Some(otp_priv) = self.store.get(&format!("otp_priv_{id}")) {
                let otp = x25519_secret_from_hex(&otp_priv)?;
                let shared = otp.diffie_hellman(&eph_pub);
                ikm.extend_from_slice(shared.as_bytes());
                otp_to_consume = Some(id);
            } else {
                log::warn!("[E2EE] OTP {id} not in local store — SPK-only for {my_device_id}");
            }
        }
        let wrap_key = derive_wrap_key_v2(&ikm, &eph_arr, my_device_id, otp_to_consume);
        let content_key_vec = aes_bundle_open(&wrap_key, &unb64(wrap)?)
            .map_err(|e| format!("[E2EE:WRAP_AUTH_FAILED] {e}"))?;
        let content_key: [u8; 32] =
            content_key_vec.as_slice().try_into().map_err(|_| "[E2EE:WRAP_AUTH_FAILED] bad key length")?;
        let content_key = zeroize::Zeroizing::new(content_key);

        let mut ids: Vec<&String> = recipients.map(|r| r.keys().collect()).unwrap_or_default();
        ids.sort();
        let sorted_ids = ids.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(",");
        let mut aad = eph_arr.to_vec();
        aad.extend_from_slice(sorted_ids.as_bytes());

        let iv = unb64(envelope.get("iv").and_then(Value::as_str).unwrap_or(""))?;
        let ct = unb64(envelope.get("ct").and_then(Value::as_str).unwrap_or(""))?;
        if iv.len() != 12 {
            return Err("[E2EE:MALFORMED] v:3 envelope iv is not 12 bytes".into());
        }
        if ct.len() < 16 {
            return Err("[E2EE:MALFORMED] v:3 envelope ct is shorter than the GCM tag".into());
        }
        let plaintext =
            gcm_open(&content_key, &iv, &ct, &aad).map_err(|e| format!("[E2EE:CONTENT_AUTH_FAILED] {e}"))?;
        let wrapper: Map<String, Value> = serde_json::from_slice(&plaintext).map_err(|e| e.to_string())?;
        let str_field = |k: &str| wrapper.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from);
        let sp = str_field("sp").ok_or("[E2EE:SIG_INVALID] v:3 envelope missing sender identity pub — rejecting")?;
        let su = str_field("su").ok_or("[E2EE:SIG_INVALID] v:3 envelope missing sender user id — rejecting")?;
        let sig = envelope.get("sig").and_then(Value::as_str).filter(|s| !s.is_empty()).ok_or_else(|| {
            format!("[E2EE:SIG_INVALID] v:3 envelope missing sig — possible server tampering for device {my_device_id}")
        })?;
        let mut transcript = eph_arr.to_vec();
        transcript.extend_from_slice(&iv);
        transcript.extend_from_slice(&ct);
        transcript.extend_from_slice(sorted_ids.as_bytes());
        if !ed25519_verify(&sp, &sha256(&transcript), sig) {
            return Err(format!("[E2EE:SIG_INVALID] v:3 envelope signature invalid for device {my_device_id}"));
        }
        if let Some(id) = otp_to_consume {
            self.store.delete_many([format!("otp_priv_{id}").as_str(), format!("otp_pub_{id}").as_str()]);
        }
        {
            let mut st = self.state.lock();
            if st.eph.len() >= REPLAY_CACHE_MAX {
                st.eph.shift_remove_index(0);
            }
            st.eph.insert(eph_key);
            st.eph_dirty = true;
        }
        let c = wrapper.get("c").cloned().unwrap_or(Value::Null);
        Ok(DecryptResult {
            content_json: serde_json::to_string(&c).unwrap(),
            sender_pub: Some(sp),
            sender_user_id: Some(su),
            sender_device_id: wrapper.get("sd").and_then(Value::as_str).map(String::from),
            used_one_time_prekey: otp_to_consume.is_some(),
            bound_conversation_id: str_field("cv"),
        })
    }

    // ── Channel messages ───────────────────────────────────────────────────────

    pub fn encrypt_channel_message(
        &self,
        content_json: &str,
        channel_id: &str,
        sender_user: Option<&str>,
        sender_device: Option<&str>,
    ) -> Result<Value> {
        let epoch = self.channels.latest_epoch(channel_id).ok_or_else(|| {
            format!("[E2EE] No channel key found for channel {channel_id}. Await key distribution before sending.")
        })?;
        let key = self
            .channels
            .get_key(channel_id, epoch)
            .ok_or_else(|| format!("[E2EE] Channel key for epoch {epoch} missing"))?;
        let nonce = random::<12>();
        let nonce_b64 = b64(nonce);
        let mut plaintext = content_json.to_string();
        if let Ok(Value::Object(mut obj)) = serde_json::from_str::<Value>(content_json) {
            let m = non_empty(obj.get("client_msg_id"), MAX_BOUND_MSG_ID_LEN)
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            let mut cb = Map::new();
            cb.insert("v".into(), json!(CHANNEL_BINDING_VERSION));
            cb.insert("c".into(), json!(channel_id));
            cb.insert("e".into(), json!(epoch));
            cb.insert("n".into(), json!(nonce_b64));
            cb.insert("m".into(), json!(m));
            if let Some(d) = sender_device.filter(|s| !s.is_empty() && s.len() <= 256) {
                cb.insert("d".into(), json!(d));
            }
            if let Some(u) = sender_user.filter(|s| !s.is_empty() && s.len() <= 256) {
                cb.insert("u".into(), json!(u));
            }
            obj.insert("_cb".into(), Value::Object(cb));
            plaintext = serde_json::to_string(&Value::Object(obj)).unwrap();
        }
        let ct = gcm_seal_with_iv(&key, &nonce, plaintext.as_bytes(), &[]);
        let sig = ed25519_sign(&self.identity_priv()?, &ct)?;
        Ok(json!({
            "epoch": epoch,
            "nonce_b64": nonce_b64,
            "ciphertext_b64": b64(&ct),
            "signature_b64": sig,
        }))
    }

    pub fn decrypt_channel_message(&self, p: &ChannelDecryptParams) -> Result<String> {
        let ct = unb64(&p.ciphertext_b64)?;
        let nonce = unb64(&p.nonce_b64)?;
        let cid = &p.channel_id;
        if nonce.len() != 12 {
            return Err(format!("[E2EE:CHANNEL_MALFORMED] nonce must be 12 bytes (channel={cid})"));
        }
        if ct.len() < 16 {
            return Err(format!("[E2EE:CHANNEL_MALFORMED] ciphertext shorter than the GCM tag (channel={cid})"));
        }
        let nonce_canon = b64(&nonce);
        if !ed25519_verify(&p.sender_identity_pub_b64, &ct, &p.signature_b64) {
            return Err(format!(
                "[E2EE] Channel message signature verification failed (channel={cid} epoch={})",
                p.epoch
            ));
        }
        let key = self
            .channels
            .get_key(cid, p.epoch)
            .ok_or_else(|| format!("[E2EE] Channel key for channel {cid} epoch {} not in local store", p.epoch))?;
        let pt = gcm_open(&key, &nonce, &ct, &[])?;
        let plaintext = String::from_utf8(pt).map_err(|e| e.to_string())?;
        let mut result = plaintext.clone();
        if let Ok(Value::Object(mut obj)) = serde_json::from_str::<Value>(&plaintext) {
            if let Some(cb) = obj.get("_cb") {
                if let Value::Object(cb) = cb {
                    if cb.get("v").and_then(Value::as_i64) == Some(CHANNEL_BINDING_VERSION)
                        && cb.get("n").and_then(Value::as_str) == Some(nonce_canon.as_str())
                    {
                        let fail = |what: &str| {
                            Err(format!(
                                "[E2EE:CHANNEL_BINDING] {what} mismatch (arrived channel={cid} epoch={})",
                                p.epoch
                            ))
                        };
                        if cb.get("c").and_then(Value::as_str) != Some(cid.as_str()) {
                            return fail("channel");
                        }
                        if cb.get("e").and_then(Value::as_f64) != Some(p.epoch as f64) {
                            return fail("epoch");
                        }
                        if non_empty(cb.get("m"), MAX_BOUND_MSG_ID_LEN).is_none() {
                            return fail("message id");
                        }
                        if let (Some(d), Some(sd)) = (cb.get("d"), p.sender_device_id.as_deref()) {
                            if d.as_str() != Some(sd) {
                                return fail("sender device");
                            }
                        }
                        if let (Some(u), Some(su)) = (cb.get("u"), p.sender_user_id.as_deref()) {
                            if u.as_str() != Some(su) {
                                return fail("sender user");
                            }
                        }
                    }
                }
                obj.shift_remove("_cb");
                result = serde_json::to_string(&Value::Object(obj)).unwrap();
            }
        }
        if let Some(mid) = p.message_id.as_deref().filter(|s| !s.is_empty()) {
            let digest = b64(sha256(&ct));
            let tag = b64_nopad(&sha256(format!("cl-chan-msgid-v1\0{mid}"))[..12]);
            let k_ct = b64_nopad(&sha256(format!("cl-chan-replay-v2\0{cid}\0{nonce_canon}\0{digest}"))[..16]);
            let mut st = self.state.lock();
            self.ensure_chan_loaded(&mut st);
            if let Some(seen) = st.chan.get(&k_ct) {
                if seen != &tag {
                    return Err(format!(
                        "[E2EE:CHANNEL_REPLAY] ciphertext already accepted under another message id (channel={cid})"
                    ));
                }
            } else {
                let k_v1 = b64_nopad(&sha256(format!("cl-chan-replay-v1\0{cid}\0{nonce_canon}"))[..16]);
                if st.chan.get(&k_v1).is_some_and(|seen| seen != &tag) {
                    return Err(format!(
                        "[E2EE:CHANNEL_REPLAY] ciphertext already accepted under another message id (channel={cid})"
                    ));
                }
                st.chan.insert(k_ct, tag);
                while st.chan.len() > CHAN_LEDGER_MAX {
                    st.chan.shift_remove_index(0);
                }
                st.chan_dirty = true;
            }
        }
        Ok(result)
    }
}

#[derive(Debug, Deserialize)]
pub struct ChannelDecryptParams {
    pub channel_id: String,
    pub epoch: u32,
    pub nonce_b64: String,
    pub ciphertext_b64: String,
    pub signature_b64: String,
    pub sender_identity_pub_b64: String,
    #[serde(default)]
    pub message_id: Option<String>,
    #[serde(default)]
    pub sender_user_id: Option<String>,
    #[serde(default)]
    pub sender_device_id: Option<String>,
    #[serde(default)]
    pub created_at: Option<String>,
}

fn derive_wrap_key_v2(ikm: &[u8], eph_pub: &[u8; 32], device_id: &str, otp_id: Option<u32>) -> zeroize::Zeroizing<[u8; 32]> {
    let mut info = eph_pub.to_vec();
    info.extend_from_slice(device_id.as_bytes());
    info.extend_from_slice(b"v2");
    if let Some(id) = otp_id {
        info.extend_from_slice(&id.to_be_bytes());
    }
    hkdf32(ikm, &info)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::Identity;

    #[test]
    fn dm_roundtrip_with_otp_and_replay_rejection() {
        let alice_store = SecureStore::open_in_memory_for_tests();
        let bob_store = SecureStore::open_in_memory_for_tests();
        let alice_id = Identity::new(alice_store.clone());
        let bob_id = Identity::new(bob_store.clone());
        alice_id.ensure(None).unwrap();
        let (_, bob_bundle) = bob_id.ensure(None).unwrap();
        let alice = E2ee::new(alice_store.clone(), Arc::new(ChannelKeys::new(alice_store.clone())));
        let bob = E2ee::new(bob_store.clone(), Arc::new(ChannelKeys::new(bob_store.clone())));

        let otp = &bob_bundle.one_time_prekeys[0];
        let dev = DevicePub {
            device_id: "bob-dev".into(),
            spk_pub_b64: Some(bob_bundle.signed_prekey.pub_b64.clone()),
            sig_b64: Some(bob_bundle.signed_prekey.sig_b64.clone()),
            identity_pub_b64: Some(bob_bundle.identity_key_pub_b64.clone()),
            otp_pub_b64: Some(otp.prekey_pub_b64.clone()),
            otp_id: Some(otp.prekey_id),
        };
        let env = alice
            .encrypt_for_devices(r#"{"text":"hi","n":1}"#, "alice", &[dev], Some("alice-dev"), None)
            .unwrap();
        let out = bob.decrypt_with_retained_spks(&env.envelope_b64, "bob-dev").unwrap();
        assert_eq!(out.content_json, r#"{"text":"hi","n":1}"#);
        assert!(out.used_one_time_prekey);
        assert_eq!(out.sender_user_id.as_deref(), Some("alice"));
        assert!(bob_store.get(&format!("otp_priv_{}", otp.prekey_id)).is_none(), "OTP consumed");
        let again = bob.decrypt_with_retained_spks(&env.envelope_b64, "bob-dev").unwrap_err();
        assert!(again.contains("[E2EE:REPLAY]"));
    }

    #[test]
    fn channel_roundtrip_and_binding() {
        let s = SecureStore::open_in_memory_for_tests();
        Identity::new(s.clone()).ensure(None).unwrap();
        let ck = Arc::new(ChannelKeys::new(s.clone()));
        let cid = "11111111-2222-3333-4444-555555555555";
        ck.rotate(cid, None).unwrap();
        let e = E2ee::new(s.clone(), ck);
        let enc = e
            .encrypt_channel_message(r#"{"text":"yo","client_msg_id":"m1"}"#, cid, Some("u1"), Some("d1"))
            .unwrap();
        let params = ChannelDecryptParams {
            channel_id: cid.into(),
            epoch: enc["epoch"].as_u64().unwrap() as u32,
            nonce_b64: enc["nonce_b64"].as_str().unwrap().into(),
            ciphertext_b64: enc["ciphertext_b64"].as_str().unwrap().into(),
            signature_b64: enc["signature_b64"].as_str().unwrap().into(),
            sender_identity_pub_b64: s.get("identity_pub").unwrap(),
            message_id: Some("srv-1".into()),
            sender_user_id: Some("u1".into()),
            sender_device_id: Some("d1".into()),
            created_at: None,
        };
        assert_eq!(e.decrypt_channel_message(&params).unwrap(), r#"{"text":"yo","client_msg_id":"m1"}"#);
        // Same ciphertext under another server message id is a replay.
        let replay = ChannelDecryptParams { message_id: Some("srv-2".into()), ..params };
        assert!(e.decrypt_channel_message(&replay).unwrap_err().contains("CHANNEL_REPLAY"));
    }
}

/// Cross-implementation check against upstream's TypeScript engine, run by
/// `scripts/compat-check.sh` (needs Node + the upstream sources). Skipped
/// unless IRONLINE_COMPAT=1 (see `npm run test:compat`).
#[cfg(test)]
mod compat_tests {
    use super::*;
    use crate::identity::Identity;
    use std::process::Command;

    fn node(harness: &str, cmd: &str, state: &str, input: &Value) -> Value {
        let dir = std::env::temp_dir().join(format!("ironline-compat-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let (inp, out) = (dir.join("in.json"), dir.join("out.json"));
        std::fs::write(&inp, input.to_string()).unwrap();
        // `harness` is the project root: runs upstream's TypeScript engine (electron/) via scripts/compat.
        let st = Command::new(format!("{harness}/node_modules/.bin/tsx"))
            .current_dir(harness)
            .env("COMPAT_STATE", state)
            .args(["--require", "./scripts/compat/redirect.cjs", "scripts/compat/compat.ts", cmd, inp.to_str().unwrap(), out.to_str().unwrap()])
            .status()
            .unwrap();
        assert!(st.success(), "node harness failed");
        serde_json::from_slice(&std::fs::read(out).unwrap()).unwrap()
    }

    #[test]
    fn interop_with_upstream_typescript() {
        // Opt-in (needs `npm install`): IRONLINE_COMPAT=1 cargo test, or `npm run test:compat`.
        if std::env::var("IRONLINE_COMPAT").as_deref() != Ok("1") {
            return;
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_path_buf();
        let harness = root.to_str().unwrap();
        let node_state = std::env::temp_dir().join(format!("node-state-{}.json", uuid::Uuid::new_v4()));
        let node_state = node_state.to_str().unwrap();
        let store = SecureStore::open_in_memory_for_tests();
        let (_, bundle) = Identity::new(store.clone()).ensure(None).unwrap();
        let ck = Arc::new(ChannelKeys::new(store.clone()));
        let cid = "0c0ffee0-1111-4222-8333-944444444444";
        let (_, key_b64, _) = ck.rotate(cid, Some(1)).unwrap();
        let e = E2ee::new(store.clone(), ck);
        let content = json!({ "text": "héllo from node ✓", "n": 42, "nested": { "a": [1, 2, 3] } });
        let conv = "a0a0a0a0-b1b1-4c2c-8d3d-e4e4e4e4e4e4";

        // Node (upstream code) → Rust
        let n = node(&harness, "encrypt", node_state, &json!({
            "bundle": bundle, "content": content, "channel_id": cid, "channel_key": key_b64, "conversation": conv,
        }));
        let dm = e.decrypt_with_retained_spks(n["envelope"].as_str().unwrap(), "rust-dev").unwrap();
        assert_eq!(serde_json::from_str::<Value>(&dm.content_json).unwrap(), content);
        assert!(dm.used_one_time_prekey);
        assert_eq!(dm.bound_conversation_id.as_deref(), Some(conv));
        let ch = &n["channel"];
        let p = ChannelDecryptParams {
            channel_id: cid.into(),
            epoch: ch["epoch"].as_u64().unwrap() as u32,
            nonce_b64: ch["nonce_b64"].as_str().unwrap().into(),
            ciphertext_b64: ch["ciphertext_b64"].as_str().unwrap().into(),
            signature_b64: ch["signature_b64"].as_str().unwrap().into(),
            sender_identity_pub_b64: n["bundle"]["identity_key_pub_b64"].as_str().unwrap().into(),
            message_id: Some("srv-1".into()),
            sender_user_id: Some("node-user".into()),
            sender_device_id: Some("node-dev".into()),
            created_at: None,
        };
        assert_eq!(serde_json::from_str::<Value>(&e.decrypt_channel_message(&p).unwrap()).unwrap(), content);

        // Rust → Node (upstream code)
        let nb = &n["bundle"];
        let otp = &nb["one_time_prekeys"][0];
        let dev = DevicePub {
            device_id: "node-dev".into(),
            spk_pub_b64: nb["signed_prekey"]["pub_b64"].as_str().map(String::from),
            sig_b64: nb["signed_prekey"]["sig_b64"].as_str().map(String::from),
            identity_pub_b64: nb["identity_key_pub_b64"].as_str().map(String::from),
            otp_pub_b64: otp["prekey_pub_b64"].as_str().map(String::from),
            otp_id: otp["prekey_id"].as_u64().map(|v| v as u32),
        };
        let env = e.encrypt_for_devices(&content.to_string(), "rust-user", &[dev], Some("rust-dev"), Some(conv)).unwrap();
        let chan = e.encrypt_channel_message(&content.to_string(), cid, Some("rust-user"), Some("rust-dev")).unwrap();
        let back = node(&harness, "decrypt", node_state, &json!({
            "envelope": env.envelope_b64, "channel": chan, "channel_id": cid, "sender_pub": bundle.identity_key_pub_b64,
        }));
        assert_eq!(serde_json::from_str::<Value>(back["dm"]["contentJson"].as_str().unwrap()).unwrap(), content);
        assert_eq!(back["dm"]["usedOneTimePrekey"], json!(true));
        assert_eq!(back["dm"]["senderUserId"], json!("rust-user"));
        assert_eq!(serde_json::from_str::<Value>(back["channel"].as_str().unwrap()).unwrap(), content);
    }
}
