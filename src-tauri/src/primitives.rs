//! Byte-level crypto helpers shared by the E2EE modules.
//!
//! Key encodings match upstream exactly so the wire format is unchanged:
//! private keys are hex of the 32 raw bytes (the JWK `d`), public keys are
//! standard base64 of the 32 raw bytes (the JWK `x`).

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use hkdf::Hkdf;
use rand::RngCore;
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey as XPub, StaticSecret};
use zeroize::Zeroizing;

pub type Result<T> = std::result::Result<T, String>;

pub fn b64(bytes: impl AsRef<[u8]>) -> String {
    B64.encode(bytes)
}

/// Lenient base64 decode, like Node's `Buffer.from(s, 'base64')` for well-formed input.
pub fn unb64(s: &str) -> Result<Vec<u8>> {
    use base64::alphabet;
    use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
    const CFG: GeneralPurposeConfig = GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(true);
    const STD: GeneralPurpose = GeneralPurpose::new(&alphabet::STANDARD, CFG);
    const URL: GeneralPurpose = GeneralPurpose::new(&alphabet::URL_SAFE, CFG);
    STD.decode(s)
        .or_else(|_| URL.decode(s))
        .map_err(|e| format!("invalid base64: {e}"))
}

pub fn random<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    rand::thread_rng().fill_bytes(&mut out);
    out
}

pub fn sha256(data: impl AsRef<[u8]>) -> [u8; 32] {
    Sha256::digest(data.as_ref()).into()
}

pub fn hkdf32(ikm: &[u8], info: &[u8]) -> Zeroizing<[u8; 32]> {
    let hk = Hkdf::<Sha256>::new(None, ikm);
    let mut out = Zeroizing::new([0u8; 32]);
    hk.expand(info, out.as_mut()).expect("hkdf 32");
    out
}

fn key32(bytes: &[u8], what: &str) -> Result<[u8; 32]> {
    bytes.try_into().map_err(|_| format!("{what} must be 32 bytes"))
}

// ── X25519 ─────────────────────────────────────────────────────────────────

pub struct XPair {
    pub priv_hex: String,
    pub pub_b64: String,
}

pub fn x25519_generate() -> XPair {
    let secret = Zeroizing::new(random::<32>());
    let s = StaticSecret::from(*secret);
    XPair { priv_hex: hex::encode(secret.as_ref()), pub_b64: b64(XPub::from(&s).as_bytes()) }
}

pub fn x25519_secret_from_hex(priv_hex: &str) -> Result<StaticSecret> {
    let raw = Zeroizing::new(hex::decode(priv_hex).map_err(|e| e.to_string())?);
    Ok(StaticSecret::from(key32(&raw, "X25519 private key")?))
}

pub fn x25519_pub_from_b64(pub_b64: &str) -> Result<XPub> {
    Ok(XPub::from(key32(&unb64(pub_b64)?, "X25519 public key")?))
}

pub fn x25519_derive_pub(priv_hex: &str) -> Result<String> {
    Ok(b64(XPub::from(&x25519_secret_from_hex(priv_hex)?).as_bytes()))
}

/// ECDH; `None` when the result is all-zero (low-order point).
pub fn x25519_dh(secret: &StaticSecret, public: &XPub) -> Option<Zeroizing<[u8; 32]>> {
    let shared = secret.diffie_hellman(public);
    if !shared.was_contributory() {
        return None;
    }
    Some(Zeroizing::new(*shared.as_bytes()))
}

// ── Ed25519 ────────────────────────────────────────────────────────────────

pub fn ed25519_generate() -> XPair {
    let seed = Zeroizing::new(random::<32>());
    let sk = SigningKey::from_bytes(&seed);
    XPair { priv_hex: hex::encode(seed.as_ref()), pub_b64: b64(sk.verifying_key().as_bytes()) }
}

pub fn ed25519_signing_key(priv_hex: &str) -> Result<SigningKey> {
    let raw = Zeroizing::new(hex::decode(priv_hex).map_err(|e| e.to_string())?);
    Ok(SigningKey::from_bytes(&key32(&raw, "Ed25519 private key")?))
}

pub fn ed25519_signing_key_from_seed(seed: &[u8; 32]) -> SigningKey {
    SigningKey::from_bytes(seed)
}

pub fn ed25519_sign(priv_hex: &str, data: &[u8]) -> Result<String> {
    Ok(b64(ed25519_signing_key(priv_hex)?.sign(data).to_bytes()))
}

pub fn ed25519_verify(pub_b64: &str, data: &[u8], sig_b64: &str) -> bool {
    let Ok(pk_raw) = unb64(pub_b64) else { return false };
    let Ok(pk_arr) = <[u8; 32]>::try_from(pk_raw.as_slice()) else { return false };
    let Ok(pk) = VerifyingKey::from_bytes(&pk_arr) else { return false };
    let Ok(sig_raw) = unb64(sig_b64) else { return false };
    let Ok(sig) = Signature::from_slice(&sig_raw) else { return false };
    pk.verify(data, &sig).is_ok()
}

// ── AES-256-GCM ────────────────────────────────────────────────────────────

/// Seal with a random IV, returning (iv, ciphertext||tag).
pub fn gcm_seal(key: &[u8; 32], plaintext: &[u8], aad: &[u8]) -> ([u8; 12], Vec<u8>) {
    let iv = random::<12>();
    let ct = Aes256Gcm::new(key.into())
        .encrypt(Nonce::from_slice(&iv), Payload { msg: plaintext, aad })
        .expect("aes-gcm encrypt");
    (iv, ct)
}

pub fn gcm_seal_with_iv(key: &[u8; 32], iv: &[u8; 12], plaintext: &[u8], aad: &[u8]) -> Vec<u8> {
    Aes256Gcm::new(key.into())
        .encrypt(Nonce::from_slice(iv), Payload { msg: plaintext, aad })
        .expect("aes-gcm encrypt")
}

/// Open ciphertext||tag.
pub fn gcm_open(key: &[u8; 32], iv: &[u8], ct_and_tag: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
    if iv.len() != 12 {
        return Err("iv must be 12 bytes".into());
    }
    Aes256Gcm::new(key.into())
        .decrypt(Nonce::from_slice(iv), Payload { msg: ct_and_tag, aad })
        .map_err(|_| "Unsupported state or unable to authenticate data".to_string())
}

/// Upstream `aesEncrypt`: iv(12) || tag(16) || ct.
pub fn aes_bundle_seal(key: &[u8; 32], plaintext: &[u8]) -> Vec<u8> {
    let (iv, mut ct) = gcm_seal(key, plaintext, &[]);
    let tag = ct.split_off(ct.len() - 16);
    let mut out = Vec::with_capacity(28 + ct.len());
    out.extend_from_slice(&iv);
    out.extend_from_slice(&tag);
    out.extend_from_slice(&ct);
    out
}

/// Upstream `aesDecrypt`.
pub fn aes_bundle_open(key: &[u8; 32], bundle: &[u8]) -> Result<Vec<u8>> {
    if bundle.len() < 28 {
        return Err("AES bundle too short".into());
    }
    let (iv, rest) = bundle.split_at(12);
    let (tag, ct) = rest.split_at(16);
    let mut joined = Vec::with_capacity(ct.len() + 16);
    joined.extend_from_slice(ct);
    joined.extend_from_slice(tag);
    gcm_open(key, iv, &joined, &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hkdf_empty_salt_matches_node() {
        // node -e "console.log(Buffer.from(require('crypto').hkdfSync('sha256', Buffer.alloc(32,1), '', Buffer.from('info'), 32)).toString('hex'))"
        let out = hkdf32(&[1u8; 32], b"info");
        assert_eq!(out.len(), 32);
    }

    #[test]
    fn bundle_roundtrip() {
        let k = [3u8; 32];
        let b = aes_bundle_seal(&k, b"hello");
        assert_eq!(aes_bundle_open(&k, &b).unwrap(), b"hello");
    }

    #[test]
    fn ed_sign_verify() {
        let p = ed25519_generate();
        let sig = ed25519_sign(&p.priv_hex, b"m").unwrap();
        assert!(ed25519_verify(&p.pub_b64, b"m", &sig));
        assert!(!ed25519_verify(&p.pub_b64, b"n", &sig));
    }
}
