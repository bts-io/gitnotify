use super::{VerifyError, VerifyResult, timestamp_in_window};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};

pub fn verify_interaction(
    public_key_hex: &str,
    signature_hex: Option<&str>,
    timestamp: Option<&str>,
    body: &[u8],
    now_ms: i64,
) -> VerifyResult {
    let timestamp = timestamp_in_window(timestamp, now_ms)?;
    let key = hex::decode(public_key_hex).map_err(|_| VerifyError::MalformedValue)?;
    let key: [u8; 32] = key.try_into().map_err(|_| VerifyError::MalformedValue)?;
    let key = VerifyingKey::from_bytes(&key).map_err(|_| VerifyError::MalformedValue)?;
    let signature = hex::decode(signature_hex.ok_or(VerifyError::MissingValue)?)
        .map_err(|_| VerifyError::MalformedValue)?;
    let signature = Signature::from_slice(&signature).map_err(|_| VerifyError::MalformedValue)?;
    let mut signed = Vec::with_capacity(timestamp.len() + body.len());
    signed.extend_from_slice(timestamp.as_bytes());
    signed.extend_from_slice(body);
    key.verify(&signed, &signature)
        .map_err(|_| VerifyError::InvalidSignature)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    const NOW: i64 = 1_700_000_000_000;
    const TS: &str = "1700000000";
    const BODY: &[u8] = b"{\"type\":1}";
    fn signature(ts: &str) -> String {
        hex::encode(
            SigningKey::from_bytes(&[1; 32])
                .sign(&[ts.as_bytes(), BODY].concat())
                .to_bytes(),
        )
    }
    fn key() -> String {
        hex::encode(SigningKey::from_bytes(&[1; 32]).verifying_key().to_bytes())
    }
    #[test]
    fn timestamp_body_key_and_replay() {
        let sig = signature(TS);
        assert_eq!(
            verify_interaction(&key(), Some(&sig), Some(TS), BODY, NOW),
            Ok(())
        );
        assert!(verify_interaction(&key(), Some(&sig), Some("1700000001"), BODY, NOW).is_err());
        let other = hex::encode(SigningKey::from_bytes(&[2; 32]).verifying_key().to_bytes());
        assert!(verify_interaction(&other, Some(&sig), Some(TS), BODY, NOW).is_err());
        assert!(
            verify_interaction(
                &key(),
                Some(&signature("1699999699")),
                Some("1699999699"),
                BODY,
                NOW
            )
            .is_err()
        );
    }
    #[test]
    fn exact_window_boundaries() {
        for skew in [-300_001, -300_000, 300_000, 300_001] {
            assert_eq!(
                verify_interaction(&key(), Some(&signature(TS)), Some(TS), BODY, NOW + skew)
                    .is_ok(),
                skew.abs() <= 300_000
            );
        }
    }
    #[test]
    fn malformed_values_and_changed_body() {
        for ts in [
            None,
            Some(""),
            Some("abc"),
            Some("1700000000.5"),
            Some(" 1700000000"),
            Some("-1700000000"),
        ] {
            assert!(verify_interaction(&key(), Some(&signature(TS)), ts, BODY, NOW).is_err());
        }
        for sig in [None, Some(""), Some("zz"), Some("a"), Some("00")] {
            assert!(verify_interaction(&key(), sig, Some(TS), BODY, NOW).is_err());
        }
        for key in ["zz", "a", "00"] {
            assert!(verify_interaction(key, Some(&signature(TS)), Some(TS), BODY, NOW).is_err());
        }
        assert!(verify_interaction(&key(), Some(&signature(TS)), Some(TS), b"{}", NOW).is_err());
    }
}
