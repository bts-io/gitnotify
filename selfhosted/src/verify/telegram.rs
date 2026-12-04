pub use super::same_secret;
use super::{VerifyError, VerifyResult};

pub const MAX_BODY_BYTES: usize = 64 * 1024;

pub fn verify_telegram_secret(expected: Option<&str>, given: Option<&str>) -> VerifyResult {
    let expected = expected
        .filter(|s| !s.is_empty())
        .ok_or(VerifyError::MissingValue)?;
    let given = given
        .filter(|s| !s.is_empty())
        .ok_or(VerifyError::MissingValue)?;
    if same_secret(expected, given) {
        Ok(())
    } else {
        Err(VerifyError::InvalidSignature)
    }
}

/// Enforce the webhook body limit and authenticate before any JSON parsing.
pub fn verify_webhook(expected: Option<&str>, given: Option<&str>, body: &[u8]) -> VerifyResult {
    if body.len() > MAX_BODY_BYTES {
        return Err(VerifyError::BodyTooLarge);
    }
    verify_telegram_secret(expected, given)
}

#[cfg(test)]
mod tests {
    use super::*;
    const SECRET: &str = "test-telegram-webhook-secret";
    #[test]
    fn exact_secret() {
        assert_eq!(verify_telegram_secret(Some(SECRET), Some(SECRET)), Ok(()));
    }
    #[test]
    fn different_secret_last_character_and_length() {
        for given in [
            "nope".to_string(),
            format!("{}X", &SECRET[..SECRET.len() - 1]),
            format!("{SECRET}x"),
        ] {
            assert!(verify_telegram_secret(Some(SECRET), Some(&given)).is_err());
        }
    }
    #[test]
    fn missing_or_empty_header() {
        for given in [None, None, Some("")] {
            assert!(verify_telegram_secret(Some(SECRET), given).is_err());
        }
    }
    #[test]
    fn unconfigured() {
        assert!(verify_telegram_secret(Some(""), Some("")).is_err());
        assert!(verify_telegram_secret(None, Some("anything")).is_err());
    }
    #[test]
    fn shared_constant_time_helper() {
        let src = include_str!("telegram.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        assert!(src.contains("if same_secret(expected, given)"));
        assert!(!src.contains("expected == given"));
    }
    #[test]
    fn body_limit() {
        let oversized = format!("{{\"update_id\":1,\"pad\":\"{}\"}}", "x".repeat(70 * 1024));
        assert_eq!(
            verify_webhook(Some(SECRET), Some(SECRET), oversized.as_bytes()),
            Err(VerifyError::BodyTooLarge)
        );
        assert_eq!(
            verify_webhook(Some(SECRET), Some(SECRET), &vec![0; MAX_BODY_BYTES]),
            Ok(())
        );
        assert_eq!(
            verify_webhook(Some(SECRET), Some(SECRET), &vec![0; MAX_BODY_BYTES + 1]),
            Err(VerifyError::BodyTooLarge)
        );
    }
}
