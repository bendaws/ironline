//! Identity key, signed prekeys and one-time prekeys — port of upstream
//! `electron/signal-identity.ts`. Store key names are identical.

use crate::primitives::*;
use crate::store::SecureStore;
use parking_lot::Mutex;
use rand::Rng;
use serde::Serialize;
use std::collections::HashSet;
use std::sync::Arc;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
pub const SPK_RETENTION_MS: i64 = 35 * DAY_MS;
pub const SERVER_ENVELOPE_RETENTION_MS: i64 = 30 * DAY_MS;
pub const SPK_ROTATE_AFTER_MS: i64 = 25 * DAY_MS;
const OTP_UPLOAD_CAP: usize = 200;
const OTP_BATCH: u32 = 100;

#[derive(Serialize, Clone)]
pub struct SignedPrekey {
    pub id: u32,
    pub pub_b64: String,
    pub sig_b64: String,
}

#[derive(Serialize, Clone)]
pub struct OneTimePrekey {
    pub prekey_id: u32,
    pub prekey_pub_b64: String,
}

#[derive(Serialize, Clone)]
pub struct IdentityBundle {
    pub identity_key_pub_b64: String,
    pub registration_id: u32,
    pub signed_prekey: SignedPrekey,
    pub one_time_prekeys: Vec<OneTimePrekey>,
}

#[derive(Default)]
pub struct RotationOptions {
    pub rotate_spk: Option<bool>,
    pub unclaimed: Option<Vec<u32>>,
    pub retired: Option<Vec<u32>>,
    pub otp_pool_low: Option<bool>,
}

pub struct Identity {
    store: Arc<SecureStore>,
    /// Upstream `serializedKeyOp`: key mutations never interleave.
    op: Mutex<()>,
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

impl Identity {
    pub fn new(store: Arc<SecureStore>) -> Self {
        Identity { store, op: Mutex::new(()) }
    }

    fn s(&self, k: &str) -> Option<String> {
        self.store.get(k)
    }

    fn held_otp_ids(&self) -> Vec<u32> {
        self.store
            .keys_with_prefix("otp_priv_")
            .iter()
            .filter_map(|k| {
                let d = k.strip_prefix("otp_priv_")?;
                let id: u32 = d.parse().ok()?;
                (id > 0 && id.to_string() == d).then_some(id)
            })
            .collect()
    }

    pub fn local_identity_pub(&self) -> Option<String> {
        self.s("identity_pub")
    }

    pub fn sign_message(&self, message: &str) -> Option<String> {
        let priv_hex = self.s("identity_priv")?;
        ed25519_sign(&priv_hex, message.as_bytes()).ok()
    }

    pub fn lowest_held_otp_id(&self) -> Option<u32> {
        self.held_otp_ids().into_iter().min()
    }

    /// Generate on first run; otherwise rebuild the bundle from the store.
    pub fn ensure(&self, unclaimed: Option<Vec<u32>>) -> Result<(bool, IdentityBundle)> {
        let _g = self.op.lock();
        if self.s("identity_priv").is_some() && self.s("registration_id").is_some() {
            let gate = unclaimed.map(|v| v.into_iter().collect::<HashSet<_>>());
            return Ok((false, self.bundle_from_store(gate.as_ref())?));
        }
        log::info!("[E2EE] Generating new identity");
        let now = now_ms();
        let identity = ed25519_generate();
        let registration_id: u32 = rand::thread_rng().gen_range(1..16380);
        let spk = x25519_generate();
        let sig = ed25519_sign(&identity.priv_hex, &unb64(&spk.pub_b64)?)?;
        let mut w: Vec<(String, String)> = vec![
            ("identity_priv".into(), identity.priv_hex.clone()),
            ("identity_pub".into(), identity.pub_b64.clone()),
            ("registration_id".into(), registration_id.to_string()),
            ("signed_prekey_priv_1".into(), spk.priv_hex),
            ("signed_prekey_pub_1".into(), spk.pub_b64.clone()),
            ("signed_prekey_sig_1".into(), sig.clone()),
            ("signed_prekey_created_1".into(), now.to_string()),
            ("signed_prekey_active_id".into(), "1".into()),
        ];
        let mut otps = Vec::with_capacity(OTP_BATCH as usize);
        for i in 1..=OTP_BATCH {
            let p = x25519_generate();
            w.push((format!("otp_priv_{i}"), p.priv_hex));
            w.push((format!("otp_pub_{i}"), p.pub_b64.clone()));
            otps.push(OneTimePrekey { prekey_id: i, prekey_pub_b64: p.pub_b64 });
        }
        w.push(("otp_max_id".into(), OTP_BATCH.to_string()));
        w.push(("otp_mint_1".into(), now.to_string()));
        self.store.set_many(w);
        self.store.when_durable();
        Ok((
            true,
            IdentityBundle {
                identity_key_pub_b64: identity.pub_b64,
                registration_id,
                signed_prekey: SignedPrekey { id: 1, pub_b64: spk.pub_b64, sig_b64: sig },
                one_time_prekeys: otps,
            },
        ))
    }

    fn active_spk(&self, identity_priv: &str) -> Result<SignedPrekey> {
        let id: u32 = self.s("signed_prekey_active_id").and_then(|s| s.parse().ok()).unwrap_or(1);
        let pub_b64 = match self.s(&format!("signed_prekey_pub_{id}")) {
            Some(p) => p,
            None => x25519_derive_pub(&self.s(&format!("signed_prekey_priv_{id}")).ok_or("no active SPK")?)?,
        };
        let sig = match self.s(&format!("signed_prekey_sig_{id}")) {
            Some(s) => s,
            None => {
                let s = ed25519_sign(identity_priv, &unb64(&pub_b64)?)?;
                self.store.set(&format!("signed_prekey_sig_{id}"), &s);
                s
            }
        };
        Ok(SignedPrekey { id, pub_b64, sig_b64: sig })
    }

    fn otp_pub(&self, id: u32, persist: bool) -> Option<String> {
        if let Some(p) = self.s(&format!("otp_pub_{id}")) {
            return Some(p);
        }
        let p = x25519_derive_pub(&self.s(&format!("otp_priv_{id}"))?).ok()?;
        if persist {
            self.store.set(&format!("otp_pub_{id}"), &p);
        }
        Some(p)
    }

    fn bundle_from_store(&self, gate: Option<&HashSet<u32>>) -> Result<IdentityBundle> {
        let identity_priv = self.s("identity_priv").ok_or("Identity not generated")?;
        let spk = self.active_spk(&identity_priv)?;
        let mut otps = Vec::new();
        if let Some(max) = self.s("otp_max_id").and_then(|s| s.parse::<u32>().ok()) {
            let mut ids: Vec<u32> =
                self.held_otp_ids().into_iter().filter(|id| *id <= max && gate.map_or(true, |g| g.contains(id))).collect();
            ids.sort_unstable_by(|a, b| b.cmp(a));
            for id in ids {
                if otps.len() >= OTP_UPLOAD_CAP {
                    break;
                }
                if let Some(p) = self.otp_pub(id, true) {
                    otps.push(OneTimePrekey { prekey_id: id, prekey_pub_b64: p });
                }
            }
        }
        Ok(IdentityBundle {
            identity_key_pub_b64: self.s("identity_pub").ok_or("Identity not generated")?,
            registration_id: self.s("registration_id").and_then(|s| s.parse().ok()).unwrap_or(0),
            signed_prekey: spk,
            one_time_prekeys: otps,
        })
    }

    fn spk_rotation_due(&self, spk_id: u32, now: i64) -> bool {
        let key = format!("signed_prekey_created_{spk_id}");
        match self.s(&key).and_then(|s| s.parse::<i64>().ok()) {
            Some(created) if created <= now => now - created >= SPK_ROTATE_AFTER_MS,
            _ => {
                self.store.set(&key, &now.to_string());
                false
            }
        }
    }

    fn mint_table(&self) -> Vec<(u32, i64)> {
        let mut rows: Vec<(u32, i64)> = self
            .store
            .keys_with_prefix("otp_mint_")
            .iter()
            .filter_map(|k| {
                let start = k.strip_prefix("otp_mint_")?.parse().ok()?;
                let ts = self.s(k)?.parse().ok()?;
                Some((start, ts))
            })
            .collect();
        rows.sort_unstable();
        rows
    }

    fn may_retire_otp(id: u32, table: &[(u32, i64)], now: i64) -> bool {
        let idx = table.partition_point(|(start, _)| *start <= id);
        idx > 0 && now - table[idx - 1].1 > SERVER_ENVELOPE_RETENTION_MS
    }

    fn prune_mint_stamps(&self) {
        let mut starts: Vec<u32> =
            self.store.keys_with_prefix("otp_mint_").iter().filter_map(|k| k.strip_prefix("otp_mint_")?.parse().ok()).collect();
        starts.sort_unstable();
        let mut held = self.held_otp_ids();
        held.sort_unstable();
        for (i, &from) in starts.iter().enumerate() {
            let to = starts.get(i + 1).map_or(u32::MAX, |n| n - 1);
            let lo = held.partition_point(|h| *h < from);
            if !(lo < held.len() && held[lo] <= to) {
                self.store.delete(&format!("otp_mint_{from}"));
            }
        }
    }

    pub fn prune_superseded_spks(&self, now: i64) -> Vec<u32> {
        let Some(active) = self.s("signed_prekey_active_id").and_then(|s| s.parse::<u32>().ok()) else { return vec![] };
        let ids: Vec<u32> = self
            .store
            .keys_with_prefix("signed_prekey_priv_")
            .iter()
            .filter_map(|k| k.strip_prefix("signed_prekey_priv_")?.parse().ok())
            .collect();
        let mut deleted = vec![];
        let now_iso = chrono::DateTime::from_timestamp_millis(now)
            .unwrap_or_default()
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        for id in ids {
            let stamp_key = format!("signed_prekey_superseded_{id}");
            if id == active {
                self.store.delete(&stamp_key);
                continue;
            }
            let stamp = self
                .s(&stamp_key)
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(&s).ok())
                .map(|d| d.timestamp_millis());
            match stamp {
                Some(t) if t <= now => {
                    if now - t > SPK_RETENTION_MS {
                        for k in ["priv", "pub", "sig", "superseded", "created"] {
                            self.store.delete(&format!("signed_prekey_{k}_{id}"));
                        }
                        deleted.push(id);
                    }
                }
                _ => self.store.set(&stamp_key, &now_iso),
            }
        }
        deleted
    }

    /// Upstream `generateRotationBundle`. Returns `None` when status-aware and nothing is due.
    pub fn rotation_bundle(&self, opts: RotationOptions) -> Result<Option<IdentityBundle>> {
        let _g = self.op.lock();
        let identity_priv = self.s("identity_priv").ok_or("[E2EE] Identity not initialized — cannot generate rotation bundle")?;
        let identity_pub = self.s("identity_pub").ok_or("[E2EE] Identity not initialized — cannot generate rotation bundle")?;
        let registration_id: u32 = self
            .s("registration_id")
            .and_then(|s| s.parse().ok())
            .ok_or("[E2EE] Identity not initialized — cannot generate rotation bundle")?;
        let status_aware = opts.otp_pool_low.is_some();
        let otp_pool_low = opts.otp_pool_low == Some(true);
        let rotate_spk = opts.rotate_spk != Some(false);
        let now = now_ms();
        let current_spk: u32 = self.s("signed_prekey_active_id").and_then(|s| s.parse().ok()).unwrap_or(1);
        let spk_due = if status_aware { rotate_spk && self.spk_rotation_due(current_spk, now) } else { rotate_spk };
        if status_aware && !otp_pool_low && !spk_due {
            self.store.when_durable();
            return Ok(None);
        }
        let mint_otps = !status_aware || otp_pool_low;
        let current_max: u32 = self.s("otp_max_id").and_then(|s| s.parse().ok()).unwrap_or(100);
        let mut new_otps = Vec::new();
        let mint_batch = |new_otps: &mut Vec<OneTimePrekey>| {
            let mut w = Vec::with_capacity(2 * OTP_BATCH as usize + 2);
            for n in 0..OTP_BATCH {
                let i = current_max + 1 + n;
                let p = x25519_generate();
                w.push((format!("otp_priv_{i}"), p.priv_hex));
                w.push((format!("otp_pub_{i}"), p.pub_b64.clone()));
                new_otps.push(OneTimePrekey { prekey_id: i, prekey_pub_b64: p.pub_b64 });
            }
            w.push((format!("otp_mint_{}", current_max + 1), now.to_string()));
            w.push(("otp_max_id".into(), (current_max + OTP_BATCH).to_string()));
            self.store.set_many(w);
        };
        if mint_otps {
            mint_batch(&mut new_otps);
        }
        let unclaimed: Option<HashSet<u32>> = opts.unclaimed.map(|v| v.into_iter().collect());
        if let Some(retired) = opts.retired.filter(|r| !r.is_empty()) {
            let table = self.mint_table();
            for id in retired {
                if unclaimed.as_ref().is_some_and(|u| u.contains(&id)) || !Self::may_retire_otp(id, &table, now) {
                    continue;
                }
                self.store.delete_many([format!("otp_priv_{id}").as_str(), format!("otp_pub_{id}").as_str()]);
            }
        }
        self.prune_mint_stamps();
        let mut carry_ids: Vec<u32> = self
            .held_otp_ids()
            .into_iter()
            .filter(|i| *i <= current_max && unclaimed.as_ref().map_or(true, |u| u.contains(i)))
            .collect();
        carry_ids.sort_unstable_by(|a, b| b.cmp(a));
        let mut carried = Vec::new();
        for i in carry_ids {
            if carried.len() >= OTP_UPLOAD_CAP {
                break;
            }
            if let Some(p) = self.otp_pub(i, false) {
                carried.push(OneTimePrekey { prekey_id: i, prekey_pub_b64: p });
            }
        }
        if !mint_otps && carried.is_empty() {
            mint_batch(&mut new_otps);
        }
        let mut all = new_otps;
        all.extend(carried);
        all.truncate(OTP_UPLOAD_CAP);

        let signed_prekey = if spk_due {
            let new_id = current_spk + 1;
            let spk = x25519_generate();
            let sig = ed25519_sign(&identity_priv, &unb64(&spk.pub_b64)?)?;
            let now_iso = chrono::DateTime::from_timestamp_millis(now)
                .unwrap_or_default()
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
            self.store.set_many([
                (format!("signed_prekey_superseded_{current_spk}"), now_iso),
                (format!("signed_prekey_priv_{new_id}"), spk.priv_hex),
                (format!("signed_prekey_pub_{new_id}"), spk.pub_b64.clone()),
                (format!("signed_prekey_sig_{new_id}"), sig.clone()),
                (format!("signed_prekey_created_{new_id}"), now.to_string()),
                ("signed_prekey_active_id".into(), new_id.to_string()),
            ]);
            self.prune_superseded_spks(now);
            SignedPrekey { id: new_id, pub_b64: spk.pub_b64, sig_b64: sig }
        } else {
            self.active_spk(&identity_priv)?
        };
        self.store.when_durable();
        Ok(Some(IdentityBundle {
            identity_key_pub_b64: identity_pub,
            registration_id,
            signed_prekey,
            one_time_prekeys: all,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ensure_is_idempotent_and_rotation_tops_up() {
        let s = SecureStore::open_in_memory_for_tests();
        let id = Identity::new(s.clone());
        let (new1, b1) = id.ensure(None).unwrap();
        let (new2, b2) = id.ensure(None).unwrap();
        assert!(new1 && !new2);
        assert_eq!(b1.identity_key_pub_b64, b2.identity_key_pub_b64);
        assert!(ed25519_verify(&b1.identity_key_pub_b64, &unb64(&b1.signed_prekey.pub_b64).unwrap(), &b1.signed_prekey.sig_b64));
        let r = id.rotation_bundle(RotationOptions::default()).unwrap().unwrap();
        assert_eq!(r.signed_prekey.id, 2);
        assert_eq!(r.one_time_prekeys.len(), 200);
        assert_eq!(r.one_time_prekeys[0].prekey_id, 101);
        // Status-aware with nothing due → None.
        let none = id
            .rotation_bundle(RotationOptions { otp_pool_low: Some(false), ..Default::default() })
            .unwrap();
        assert!(none.is_none());
    }
}
