//! Worker-compatible AES-256-GCM encryption for stored integration secrets.
use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, AeadCore, OsRng},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Sealed {
    pub ciphertext: String,
    pub iv: String,
    pub version: u64,
}
#[derive(Debug, PartialEq, Eq)]
pub enum CryptoError {
    MissingKey,
    MalformedKey,
    KeyLength,
    UnknownVersion(u64),
    InvalidSealed,
    Authentication,
}
impl std::fmt::Display for CryptoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingKey => f.write_str("GITNOTIFY_MASTER_KEY is not set"),
            Self::MalformedKey => f.write_str("GITNOTIFY_MASTER_KEY is malformed"),
            Self::KeyLength => f.write_str("GITNOTIFY_MASTER_KEY keys must be 32 bytes"),
            Self::UnknownVersion(v) => write!(f, "no master key version {v}"),
            Self::InvalidSealed => f.write_str("invalid sealed value"),
            Self::Authentication => f.write_str("AES-GCM authentication failed"),
        }
    }
}
impl std::error::Error for CryptoError {}
// Match atob's whitespace, optional padding and unused trailing bits.
fn unb64(text: &str) -> Result<Vec<u8>, base64::DecodeError> {
    let text: String = text
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\u{c}' | '\r' | ' '))
        .collect();
    base64::engine::GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        base64::engine::GeneralPurposeConfig::new()
            .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent)
            .with_decode_allow_trailing_bits(true),
    )
    .decode(text)
}
fn keys(secret: Option<&str>) -> Result<BTreeMap<u64, Aes256Gcm>, CryptoError> {
    let secret = secret
        .filter(|s| !s.is_empty())
        .ok_or(CryptoError::MissingKey)?;
    let mut keys = BTreeMap::new();
    for part in secret.split(',') {
        let (version, encoded) = part
            .trim()
            .split_once(':')
            .ok_or(CryptoError::MalformedKey)?;
        let digits = version.strip_prefix('v').ok_or(CryptoError::MalformedKey)?;
        if digits.is_empty()
            || !digits.bytes().all(|b| b.is_ascii_digit())
            || encoded.is_empty()
            || !encoded
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
        {
            return Err(CryptoError::MalformedKey);
        }
        let version = digits.parse().map_err(|_| CryptoError::MalformedKey)?;
        let raw = unb64(encoded).map_err(|_| CryptoError::MalformedKey)?;
        let key = Aes256Gcm::new_from_slice(&raw).map_err(|_| CryptoError::KeyLength)?;
        keys.insert(version, key);
    }
    Ok(keys)
}
pub fn seal(secret: Option<&str>, plaintext: &str) -> Result<Sealed, CryptoError> {
    let keys = keys(secret)?;
    let (&version, key) = keys.last_key_value().ok_or(CryptoError::MissingKey)?;
    let iv = Aes256Gcm::generate_nonce(&mut OsRng);
    let ciphertext = key
        .encrypt(&iv, plaintext.as_bytes())
        .map_err(|_| CryptoError::Authentication)?;
    Ok(Sealed {
        ciphertext: STANDARD.encode(ciphertext),
        iv: STANDARD.encode(iv),
        version,
    })
}
pub fn open(secret: Option<&str>, sealed: &Sealed) -> Result<String, CryptoError> {
    let keys = keys(secret)?;
    let key = keys
        .get(&sealed.version)
        .ok_or(CryptoError::UnknownVersion(sealed.version))?;
    let iv = unb64(&sealed.iv).map_err(|_| CryptoError::InvalidSealed)?;
    if iv.len() != 12 {
        return Err(CryptoError::InvalidSealed);
    }
    let ciphertext = unb64(&sealed.ciphertext).map_err(|_| CryptoError::InvalidSealed)?;
    let plaintext = key
        .decrypt(Nonce::from_slice(&iv), ciphertext.as_slice())
        .map_err(|_| CryptoError::Authentication)?;
    let text = String::from_utf8_lossy(&plaintext);
    Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    const HOOK: &str = "https://discord.com/api/webhooks/1/token";
    fn key(version: u64, byte: u8) -> String {
        format!("v{version}:{}", STANDARD.encode([byte; 32]))
    }

    #[test]
    fn round_trips_with_a_fresh_iv_each_time() {
        let k1 = key(1, 1);
        let a = seal(Some(&k1), HOOK).unwrap();
        let b = seal(Some(&k1), HOOK).unwrap();
        assert_ne!(a.ciphertext, b.ciphertext);
        assert_ne!(a.iv, b.iv);
        assert_eq!(a.version, 1);
        assert_eq!(open(Some(&k1), &a).unwrap(), HOOK);
    }
    #[test]
    fn rotation_newest_encrypts_older_still_decrypts() {
        let k1 = key(1, 1);
        let k2 = key(2, 2);
        let old = seal(Some(&k1), HOOK).unwrap();
        let both = format!("{k1},{k2}");
        assert_eq!(seal(Some(&both), HOOK).unwrap().version, 2);
        assert_eq!(open(Some(&both), &old).unwrap(), HOOK);
        assert_eq!(
            open(Some(&k2), &old).unwrap_err().to_string(),
            "no master key version 1"
        );
    }
    #[test]
    fn refuses_missing_or_malformed_key() {
        assert!(seal(None, "x").unwrap_err().to_string().contains("not set"));
        assert!(
            seal(Some("nope"), "x")
                .unwrap_err()
                .to_string()
                .contains("malformed")
        );
    }
    #[derive(Deserialize)]
    struct Vector {
        secret: String,
        plaintext: String,
        sealed: Sealed,
    }
    #[test]
    fn worker_vectors_open_and_match_rust_encryption_bytes() {
        let vectors: Vec<Vector> =
            serde_json::from_str(include_str!("../tests/vectors/crypto.json")).unwrap();
        assert_eq!(vectors.len(), 12);
        for v in vectors {
            assert_eq!(open(Some(&v.secret), &v.sealed).unwrap(), v.plaintext);
            let round_trip = seal(Some(&v.secret), &v.plaintext).unwrap();
            assert_eq!(open(Some(&v.secret), &round_trip).unwrap(), v.plaintext);
            // Identical key, IV and plaintext must produce the Worker's exact bytes,
            // including its appended 16-byte tag. This checks the reverse direction.
            let keys = keys(Some(&v.secret)).unwrap();
            let iv = unb64(&v.sealed.iv).unwrap();
            let ciphertext = keys[&v.sealed.version]
                .encrypt(Nonce::from_slice(&iv), v.plaintext.as_bytes())
                .unwrap();
            assert_eq!(STANDARD.encode(ciphertext), v.sealed.ciphertext);
        }
    }
    #[test]
    fn wrong_key_and_tampering_fail() {
        let secret = key(1, 1);
        let sealed = seal(Some(&secret), HOOK).unwrap();
        assert_eq!(
            open(Some(&key(1, 2)), &sealed),
            Err(CryptoError::Authentication)
        );
        let mut changed = sealed.clone();
        let mut ct = unb64(&changed.ciphertext).unwrap();
        ct[0] ^= 1;
        changed.ciphertext = STANDARD.encode(ct);
        assert_eq!(
            open(Some(&secret), &changed),
            Err(CryptoError::Authentication)
        );
        let mut changed = sealed.clone();
        let mut iv = unb64(&changed.iv).unwrap();
        iv[0] ^= 1;
        changed.iv = STANDARD.encode(iv);
        assert_eq!(
            open(Some(&secret), &changed),
            Err(CryptoError::Authentication)
        );
        let mut changed = sealed;
        changed.version = 99;
        assert_eq!(
            open(Some(&secret), &changed),
            Err(CryptoError::UnknownVersion(99))
        );
    }
    #[test]
    fn invalid_inputs_return_errors_without_exposing_values() {
        let secret = key(1, 1);
        assert_eq!(seal(Some(""), "x"), Err(CryptoError::MissingKey));
        assert_eq!(seal(Some("v1:AQ=="), "x"), Err(CryptoError::KeyLength));
        for bad in ["v:a", "v-1:AA==", "v1:", "v1:???", "v1:A", "v1:AA==,"] {
            assert!(seal(Some(bad), "x").is_err());
        }
        let mut sealed = seal(Some(&secret), "").unwrap();
        for iv in ["", "AA==", "???"] {
            sealed.iv = iv.to_owned();
            assert_eq!(
                open(Some(&secret), &sealed),
                Err(CryptoError::InvalidSealed)
            );
        }
        let mut sealed = seal(Some(&secret), "x").unwrap();
        sealed.ciphertext = "???".to_owned();
        assert_eq!(
            open(Some(&secret), &sealed),
            Err(CryptoError::InvalidSealed)
        );
    }
    #[test]
    fn duplicate_versions_and_unpadded_keys_match_worker() {
        let secret = format!(" {}, {} ", key(1, 2), key(1, 1).trim_end_matches('='));
        let sealed = seal(Some(&secret), "test").unwrap();
        assert_eq!(open(Some(&key(1, 1)), &sealed).unwrap(), "test");
    }
}
