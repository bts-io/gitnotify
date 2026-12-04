//! The bot's Slack Web API calls, as cloud/src/slack/api.ts. Never reads messages. Waits out short 429s in place,
//! anything longer is `RetryLater` so the caller retries later.
use std::time::Duration;

use serde_json::Value;

use super::client::Slack;

/// api.ts:18 `maxWait = 5`.
pub const DEFAULT_MAX_WAIT: f64 = 5.0;
/// api.ts:22 `waits < 3`.
pub const MAX_WAITS: u32 = 3;

/// api.ts:5: Slack asked to wait `after` seconds, or the call failed (30).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RetryLater {
    pub after: f64,
}

/// api.ts:12 SlackResult: `ok`, `error` when a string, and the whole answer.
#[derive(Debug, Clone, PartialEq)]
pub struct SlackResult {
    pub ok: bool,
    pub error: Option<String>,
    pub body: Value,
}

/// api.ts:14 slackApi: `POST {api_base}/{method}`, a form body of `args` without any `token` key, the bot token as
/// a Bearer header.
pub async fn slack_api(
    slack: &Slack,
    token: &str,
    method: &str,
    args: &[(&str, String)],
    max_wait: f64,
) -> Result<SlackResult, RetryLater> {
    let body = {
        let mut form = url::form_urlencoded::Serializer::new(String::new());
        for (key, value) in args {
            if *key != "token" {
                form.append_pair(key, value);
            }
        }
        form.finish()
    };
    let mut waits = 0;
    loop {
        let response = slack
            .http
            .post(format!("{}/{method}", slack.config.api_base))
            .bearer_auth(token)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body.clone())
            .send()
            .await
            .map_err(|_| RetryLater { after: 30.0 })?;
        if response.status().as_u16() == 429 {
            let after = response
                .headers()
                .get("retry-after")
                .and_then(|h| h.to_str().ok())
                .and_then(|s| s.trim().parse::<f64>().ok())
                .filter(|v| v.is_finite() && *v >= 0.0)
                .unwrap_or(5.0);
            if after <= max_wait && waits < MAX_WAITS {
                tokio::time::sleep(Duration::from_secs_f64(after)).await;
                waits += 1;
                continue;
            }
            return Err(RetryLater { after });
        }
        if response.status().as_u16() >= 500 {
            return Err(RetryLater { after: 30.0 });
        }
        let body = response
            .bytes()
            .await
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .unwrap_or_else(|| serde_json::json!({"ok": false, "error": "bad_response"}));
        return Ok(SlackResult {
            ok: body["ok"] == Value::Bool(true),
            error: body["error"].as_str().map(str::to_owned),
            body,
        });
    }
}
