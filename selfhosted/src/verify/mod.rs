//! Pure request authentication over raw bytes. Clocks are Unix milliseconds.
pub mod discord;
pub mod github;
pub mod slack;
pub mod telegram;

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyError {
    MissingValue,
    MalformedValue,
    TimestampOutsideWindow,
    InvalidSignature,
    BodyTooLarge,
}

pub type VerifyResult = Result<(), VerifyError>;

/// Hash both values to fixed lengths before the constant-time comparison.
pub fn same_secret(a: &str, b: &str) -> bool {
    bool::from(Sha256::digest(a.as_bytes()).ct_eq(&Sha256::digest(b.as_bytes())))
}

fn timestamp_in_window(timestamp: Option<&str>, now_ms: i64) -> Result<&str, VerifyError> {
    let timestamp = timestamp
        .filter(|s| !s.is_empty())
        .ok_or(VerifyError::MissingValue)?;
    if !timestamp.bytes().all(|b| b.is_ascii_digit()) {
        return Err(VerifyError::MalformedValue);
    }
    // Match the Worker's Number conversion and fractional-second clock check.
    let seconds = timestamp
        .parse::<f64>()
        .map_err(|_| VerifyError::MalformedValue)?;
    if (now_ms as f64 / 1000.0 - seconds).abs() > 300.0 {
        return Err(VerifyError::TimestampOutsideWindow);
    }
    Ok(timestamp)
}

fn hmac_verify(secret: &str, parts: &[&[u8]], signature: &[u8]) -> VerifyResult {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes())
        .map_err(|_| VerifyError::MalformedValue)?;
    for part in parts {
        mac.update(part);
    }
    let digest = mac.finalize().into_bytes();
    if bool::from(digest.as_slice().ct_eq(signature)) {
        Ok(())
    } else {
        Err(VerifyError::InvalidSignature)
    }
}

#[cfg(test)]
fn sign(secret: &str, parts: &[&[u8]]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    for part in parts {
        mac.update(part);
    }
    hex::encode(mac.finalize().into_bytes())
}
