use super::{VerifyError, VerifyResult, hmac_verify};

/// Verify X-Hub-Signature-256 before parsing the body.
pub fn verify_signature(secret: &str, body: &[u8], header: Option<&str>) -> VerifyResult {
    if secret.is_empty() {
        return Err(VerifyError::MissingValue);
    }
    let signature = header
        .and_then(|h| h.strip_prefix("sha256="))
        .ok_or(VerifyError::MalformedValue)?;
    let signature = hex::decode(signature).map_err(|_| VerifyError::MalformedValue)?;
    if signature.len() != 32 {
        return Err(VerifyError::MalformedValue);
    }
    hmac_verify(secret, &[body], &signature)
}

#[cfg(test)]
mod tests {
    use super::*;
    const SECRET: &str = "It's a Secret to Everybody";
    const BODY: &[u8] = b"Hello, World!";
    const HEADER: &str = "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17";
    #[test]
    fn documented_example() {
        assert_eq!(verify_signature(SECRET, BODY, Some(HEADER)), Ok(()));
        assert_eq!(
            format!("sha256={}", crate::verify::sign(SECRET, &[BODY])),
            HEADER
        );
    }
    #[test]
    fn missing_malformed_or_wrong_prefix() {
        for header in [
            None,
            None,
            Some(""),
            Some("sha256="),
            Some("sha256=zz"),
            Some("sha1=abc"),
            Some(&HEADER[7..]),
        ] {
            assert!(verify_signature(SECRET, BODY, header).is_err());
        }
    }
    #[test]
    fn empty_secret() {
        let header = format!("sha256={}", crate::verify::sign("", &[BODY]));
        assert_eq!(
            verify_signature("", BODY, Some(&header)),
            Err(VerifyError::MissingValue)
        );
        assert_eq!(
            verify_signature("", BODY, None),
            Err(VerifyError::MissingValue)
        );
    }
    #[test]
    fn wrong_secret() {
        let header = format!("sha256={}", crate::verify::sign("another secret", &[BODY]));
        assert!(verify_signature(SECRET, BODY, Some(&header)).is_err());
    }
    #[test]
    fn flipped_byte() {
        let mut body = BODY.to_vec();
        body[0] ^= 1;
        assert!(verify_signature(SECRET, &body, Some(HEADER)).is_err());
    }
}
