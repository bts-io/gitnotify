//! The bot's Telegram Bot API calls, as cloud/src/telegram/api.ts. The token is part of the URL, so a failed call
//! never surfaces its error (it can hold the URL), and every string in an answer has the token replaced.

use serde_json::Value;

use super::client::Telegram;

/// api.ts:1 TelegramResult: `ok`, `result`, `description` and `error_code` as sent, and `parameters.retry_after`.
#[derive(Debug, Clone, PartialEq)]
pub struct TelegramResult {
    pub ok: bool,
    pub result: Option<Value>,
    pub description: Option<String>,
    pub error_code: Option<i64>,
    pub retry_after: Option<f64>,
}

/// api.ts:11 botUserId: the number before the colon of the token, None for any other shape.
pub fn bot_user_id(token: &str) -> Option<i64> {
    let (digits, _) = token.split_once(':')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// api.ts:24 telegramApi: `POST {api_base}/bot{token}/{method}` with `params` as JSON. A failed call is
/// `network error`, an answer that is not JSON `bad response`, never the underlying error.
pub async fn telegram_api(
    telegram: &Telegram,
    token: &str,
    method: &str,
    params: &Value,
) -> TelegramResult {
    let response = match telegram
        .http
        .post(format!("{}/bot{token}/{method}", telegram.config.api_base))
        .header("content-type", "application/json")
        .body(params.to_string())
        .send()
        .await
    {
        Ok(response) => response,
        Err(_) => return failed("network error"),
    };
    let text = match response.text().await {
        Ok(text) => text,
        Err(_) => return failed("bad response"),
    };
    let mut value: Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(_) => return failed("bad response"),
    };
    if !token.is_empty() {
        scrub(&mut value, token);
    }
    TelegramResult {
        ok: value.get("ok") == Some(&Value::Bool(true)),
        result: value.get("result").cloned(),
        description: value
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_owned),
        error_code: value.get("error_code").and_then(Value::as_i64),
        retry_after: value
            .get("parameters")
            .and_then(|p| p.get("retry_after"))
            .and_then(Value::as_f64),
    }
}

fn failed(description: &str) -> TelegramResult {
    TelegramResult {
        ok: false,
        result: None,
        description: Some(description.into()),
        error_code: None,
        retry_after: None,
    }
}

fn scrub(value: &mut Value, token: &str) {
    match value {
        Value::String(s) => *s = s.replace(token, "<token>"),
        Value::Array(values) => values.iter_mut().for_each(|v| scrub(v, token)),
        Value::Object(values) => values.values_mut().for_each(|v| scrub(v, token)),
        _ => {}
    }
}

/// `telegram_api` with the configured bot token. Without one no request is made and the answer is a refusal
/// without `error_code` (the Worker would call `/botundefined/` and be refused).
pub async fn bot_api(telegram: &Telegram, method: &str, params: &Value) -> TelegramResult {
    match telegram.config.bot_token.as_deref() {
        Some(token) => telegram_api(telegram, token, method, params).await,
        None => failed("not configured"),
    }
}
