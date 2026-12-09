//! Channel epoch keys — port of upstream `electron/channel-keys.ts`.
//! Same store layout: `channel_keys:<id>` → `{"<epoch>": {keyHex, rotatesAt}}`.

use crate::primitives::*;
use crate::store::SecureStore;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

pub const MAX_CHANNEL_EPOCH: u32 = 1_000_000;
const PRUNE_AFTER_MS: i64 = 30 * 24 * 60 * 60 * 1000;
const WEEK_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const RETAIN_NEWEST_COUNT: usize = 50;

#[derive(Clone, Serialize, Deserialize, PartialEq)]
struct Entry {
    #[serde(rename = "keyHex")]
    key_hex: String,
    #[serde(rename = "rotatesAt")]
    rotates_at: String,
}

pub struct ChannelKeys {
    store: Arc<SecureStore>,
    cache: Mutex<HashMap<String, BTreeMap<u32, Entry>>>,
}

pub fn is_valid_channel_id(s: &str) -> bool {
    static RE: once_cell::sync::Lazy<regex::Regex> = once_cell::sync::Lazy::new(|| {
        regex::Regex::new(r"(?i)^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$").unwrap()
    });
    RE.is_match(s)
}

fn valid_epoch(e: u32) -> bool {
    (1..=MAX_CHANNEL_EPOCH).contains(&e)
}

fn store_key(cid: &str) -> String {
    format!("channel_keys:{cid}")
}

fn fingerprint(key_hex: &str) -> String {
    b64(sha256(hex::decode(key_hex).unwrap_or_default()))
}

fn iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .unwrap_or_default()
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn parse_iso_ms(s: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s).ok().map(|d| d.timestamp_millis())
}

impl ChannelKeys {
    pub fn new(store: Arc<SecureStore>) -> Self {
        ChannelKeys { store, cache: Mutex::new(HashMap::new()) }
    }

    fn with<R>(&self, cid: &str, f: impl FnOnce(&mut BTreeMap<u32, Entry>) -> R) -> R {
        let mut cache = self.cache.lock();
        let m = cache.entry(cid.to_string()).or_insert_with(|| self.load(cid));
        f(m)
    }

    fn load(&self, cid: &str) -> BTreeMap<u32, Entry> {
        let mut m = BTreeMap::new();
        let Some(raw) = self.store.get(&store_key(cid)) else { return m };
        let Ok(parsed) = serde_json::from_str::<BTreeMap<String, Entry>>(&raw) else { return m };
        for (k, e) in parsed {
            let Ok(epoch) = k.parse::<u32>() else { continue };
            if valid_epoch(epoch) && e.key_hex.len() == 64 && hex::decode(&e.key_hex).is_ok() && !e.rotates_at.is_empty() {
                m.insert(epoch, e);
            }
        }
        m
    }

    fn serialize(m: &BTreeMap<u32, Entry>) -> String {
        let obj: BTreeMap<String, &Entry> = m.iter().map(|(k, v)| (k.to_string(), v)).collect();
        serde_json::to_string(&obj).unwrap()
    }

    fn save(&self, cid: &str, m: &BTreeMap<u32, Entry>) {
        self.store.set(&store_key(cid), &Self::serialize(m));
    }

    pub fn set_key(
        &self,
        cid: &str,
        epoch: u32,
        key_b64: &str,
        rotates_at: &str,
        replace_if_fp: Option<&str>,
    ) -> Result<&'static str> {
        if !is_valid_channel_id(cid) {
            return Err("[ChannelKeys] invalid channel id".into());
        }
        if !valid_epoch(epoch) {
            return Err(format!("[ChannelKeys] invalid epoch for channel {cid}"));
        }
        let key = unb64(key_b64).ok().filter(|k| k.len() == 32).ok_or_else(|| {
            format!("[ChannelKeys] channel key for {cid} epoch {epoch} is not a 32-byte key")
        })?;
        let rot_ms = parse_iso_ms(rotates_at)
            .or_else(|| chrono::NaiveDateTime::parse_from_str(rotates_at, "%Y-%m-%dT%H:%M:%S%.f").ok().map(|d| d.and_utc().timestamp_millis()))
            .ok_or_else(|| format!("[ChannelKeys] invalid rotatesAt for channel {cid}"))?;
        let incoming = hex::encode(&key);
        let entry = Entry { key_hex: incoming.clone(), rotates_at: iso(rot_ms) };
        self.with(cid, |m| match m.get(&epoch) {
            Some(existing) if existing.key_hex == incoming => Ok("duplicate"),
            Some(_) => {
                if replace_if_fp.is_some_and(|fp| fp == fingerprint(&incoming)) {
                    m.insert(epoch, entry);
                    self.save(cid, m);
                    Ok("stored")
                } else {
                    log::warn!("[ChannelKeys] Epoch {epoch} conflict on channel {cid}: refusing overwrite");
                    Ok("conflict")
                }
            }
            None => {
                m.insert(epoch, entry);
                self.save(cid, m);
                Ok("stored")
            }
        })
    }

    pub fn get_key(&self, cid: &str, epoch: u32) -> Option<[u8; 32]> {
        self.with(cid, |m| {
            m.get(&epoch).and_then(|e| hex::decode(&e.key_hex).ok()).and_then(|v| v.try_into().ok())
        })
    }

    pub fn latest_epoch(&self, cid: &str) -> Option<u32> {
        self.with(cid, |m| m.keys().next_back().copied())
    }

    pub fn latest_rotates_at(&self, cid: &str) -> Option<String> {
        self.with(cid, |m| m.values().next_back().map(|e| e.rotates_at.clone()))
    }

    pub fn list_epochs(&self, cid: &str) -> Vec<u32> {
        self.with(cid, |m| m.keys().copied().collect())
    }

    pub fn fingerprint(&self, cid: &str, epoch: u32) -> Option<String> {
        self.with(cid, |m| m.get(&epoch).map(|e| fingerprint(&e.key_hex)))
    }

    pub fn list_fingerprints(&self, cid: &str) -> BTreeMap<String, String> {
        self.with(cid, |m| m.iter().map(|(k, e)| (k.to_string(), fingerprint(&e.key_hex))).collect())
    }

    pub fn discard(&self, cid: &str, epoch: u32) {
        self.with(cid, |m| {
            if m.remove(&epoch).is_some() {
                self.save(cid, m);
            }
        })
    }

    pub fn discard_if_fingerprint(&self, cid: &str, epoch: u32, fp: &str) -> bool {
        self.with(cid, |m| {
            if m.get(&epoch).is_some_and(|e| fingerprint(&e.key_hex) == fp) {
                m.remove(&epoch);
                self.save(cid, m);
                true
            } else {
                false
            }
        })
    }

    pub fn rotate(&self, cid: &str, at_epoch: Option<u32>) -> Result<(u32, String, String)> {
        let next = at_epoch.unwrap_or_else(|| self.latest_epoch(cid).unwrap_or(0) + 1);
        let key_b64 = b64(random::<32>());
        let rotates_at = iso(chrono::Utc::now().timestamp_millis() + WEEK_MS);
        match self.set_key(cid, next, &key_b64, &rotates_at, None)? {
            "conflict" => self.with(cid, |m| {
                let e = &m[&next];
                Ok((next, b64(hex::decode(&e.key_hex).unwrap()), e.rotates_at.clone()))
            }),
            _ => Ok((next, key_b64, rotates_at)),
        }
    }

    pub fn set_protected_epochs(&self, cid: &str, epochs: &[i64]) {
        let mut clean: Vec<i64> = epochs.iter().copied().collect::<HashSet<_>>().into_iter().collect();
        clean.sort_unstable();
        self.store.set(&format!("protected_epochs:{cid}"), &serde_json::to_string(&clean).unwrap());
    }

    /// Drop epochs older than 30 days, keeping the newest 50 and pinned epochs.
    pub fn prune_old_keys(&self) {
        let cutoff = chrono::Utc::now().timestamp_millis() - PRUNE_AFTER_MS;
        let mut writes = Vec::new();
        for sk in self.store.keys_with_prefix("channel_keys:") {
            let cid = sk.trim_start_matches("channel_keys:").to_string();
            let protected: HashSet<u32> = self
                .store
                .get(&format!("protected_epochs:{cid}"))
                .and_then(|r| serde_json::from_str::<Vec<u32>>(&r).ok())
                .unwrap_or_default()
                .into_iter()
                .collect();
            let changed = self.with(&cid, |m| {
                let Some(&highest) = m.keys().next_back() else { return false };
                let recent: HashSet<u32> = m.keys().rev().take(RETAIN_NEWEST_COUNT).copied().collect();
                let before = m.len();
                m.retain(|epoch, e| {
                    *epoch == highest
                        || recent.contains(epoch)
                        || protected.contains(epoch)
                        || parse_iso_ms(&e.rotates_at).map_or(true, |r| r - WEEK_MS >= cutoff)
                });
                m.len() != before
            });
            if changed {
                let s = self.with(&cid, |m| Self::serialize(m));
                writes.push((sk, s));
            }
        }
        if !writes.is_empty() {
            self.store.set_many(writes);
        }
    }
}
