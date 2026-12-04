use super::{VerifyError, VerifyResult, hmac_verify, timestamp_in_window};

pub fn verify_slack_request(
    secret: &str,
    signature: Option<&str>,
    timestamp: Option<&str>,
    body: &[u8],
    now_ms: i64,
) -> VerifyResult {
    if secret.is_empty() {
        return Err(VerifyError::MissingValue);
    }
    let timestamp = timestamp_in_window(timestamp, now_ms)?;
    let signature = signature
        .and_then(|s| s.strip_prefix("v0="))
        .ok_or(VerifyError::MalformedValue)?;
    if signature.len() != 64 {
        return Err(VerifyError::MalformedValue);
    }
    let signature = hex::decode(signature).map_err(|_| VerifyError::MalformedValue)?;
    hmac_verify(
        secret,
        &[b"v0:", timestamp.as_bytes(), b":", body],
        &signature,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    const DOC_SECRET: &str = "8f742231b10e8888abcd99yyyzzz85a5";
    const DOC_TS: &str = "1531420618";
    const DOC_BODY: &str = "token=xyzz0WbapA4vBCDEFasx0q6G&team_id=T1DC2JH3J&team_domain=testteamnow&channel_id=G8PSS9T3V&channel_name=foobar&user_id=U2CERLKJA&user_name=roadrunner&command=%2Fwebhook-collect&text=&response_url=https%3A%2F%2Fhooks.slack.com%2Fcommands%2FT1DC2JH3J%2F397700885554%2F96rGlfmibIGlgcZRskXaIFfN&trigger_id=398738663015.47445629121.803a0bc887a14d10d2c447fce8b6703c";
    const DOC_SIG: &str = "v0=a2114d57b48eac39b9ad189dd8316235a7b4a8d21a10bd27519666489c69b503";
    const NOW: i64 = 1531420618000;
    fn check(secret: &str, sig: Option<&str>, ts: Option<&str>, body: &[u8], now: i64) -> bool {
        verify_slack_request(secret, sig, ts, body, now).is_ok()
    }
    fn sign(secret: &str, ts: &str, body: &[u8]) -> String {
        format!(
            "v0={}",
            crate::verify::sign(secret, &[b"v0:", ts.as_bytes(), b":", body])
        )
    }
    #[test]
    fn documented_example() {
        assert_eq!(sign(DOC_SECRET, DOC_TS, DOC_BODY.as_bytes()), DOC_SIG);
        assert!(check(
            DOC_SECRET,
            Some(DOC_SIG),
            Some(DOC_TS),
            DOC_BODY.as_bytes(),
            NOW
        ));
    }
    #[test]
    fn replay_window() {
        for skew in [-299, 0, 299, -300, 300] {
            assert!(check(
                DOC_SECRET,
                Some(DOC_SIG),
                Some(DOC_TS),
                DOC_BODY.as_bytes(),
                NOW + skew * 1000
            ));
        }
        for skew in [-301, 301, 3600] {
            assert!(!check(
                DOC_SECRET,
                Some(DOC_SIG),
                Some(DOC_TS),
                DOC_BODY.as_bytes(),
                NOW + skew * 1000
            ));
        }
        for skew in [-300001, 300001] {
            assert!(!check(
                DOC_SECRET,
                Some(DOC_SIG),
                Some(DOC_TS),
                DOC_BODY.as_bytes(),
                NOW + skew
            ));
        }
    }
    #[test]
    fn malformed_signature() {
        let v1 = format!("v1={}", &DOC_SIG[3..]);
        let sha = format!("sha256={}", &DOC_SIG[3..]);
        let long = format!("{DOC_SIG}00");
        for sig in [
            None,
            None,
            Some(""),
            Some("v0="),
            Some("v0=zz"),
            Some(&DOC_SIG[3..]),
            Some(&v1),
            Some(&sha),
            Some(&long),
        ] {
            assert!(!check(
                DOC_SECRET,
                sig,
                Some(DOC_TS),
                DOC_BODY.as_bytes(),
                NOW
            ));
        }
    }
    #[test]
    fn malformed_timestamp() {
        for ts in [
            None,
            None,
            Some(""),
            Some("abc"),
            Some("1531420618.5"),
            Some(" 1531420618"),
            Some("-1531420618"),
        ] {
            assert!(!check(
                DOC_SECRET,
                Some(DOC_SIG),
                ts,
                DOC_BODY.as_bytes(),
                NOW
            ));
        }
    }
    #[test]
    fn timestamp_is_signed() {
        assert!(!check(
            DOC_SECRET,
            Some(DOC_SIG),
            Some("1531420619"),
            DOC_BODY.as_bytes(),
            NOW
        ));
    }
    #[test]
    fn wrong_or_empty_secret() {
        assert!(!check(
            "another secret",
            Some(DOC_SIG),
            Some(DOC_TS),
            DOC_BODY.as_bytes(),
            NOW
        ));
        assert!(!check(
            "",
            Some(&sign("", DOC_TS, DOC_BODY.as_bytes())),
            Some(DOC_TS),
            DOC_BODY.as_bytes(),
            NOW
        ));
    }
    #[test]
    fn flipped_byte() {
        let mut body = DOC_BODY.as_bytes().to_vec();
        body[5] ^= 1;
        assert!(!check(DOC_SECRET, Some(DOC_SIG), Some(DOC_TS), &body, NOW));
    }
    #[test]
    fn raw_non_ascii_bytes() {
        let body = "{\"type\":\"url_verification\",\"challenge\":\"émoji ✓\"}".as_bytes();
        assert!(check(
            DOC_SECRET,
            Some(&sign(DOC_SECRET, DOC_TS, body)),
            Some(DOC_TS),
            body,
            NOW
        ));
    }
}
