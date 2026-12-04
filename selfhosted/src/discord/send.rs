//! Channel webhook posts, edits and deletes, and bot DMs, as cloud/src/discord/send.ts. Reads only Discord's
//! status, error code and `retry_after`. A response body is never logged.

use reqwest::Client;
use serde_json::{Value, json};
use url::Url;

use super::client::HttpError;
use super::message::DiscordMessage;
use crate::runtime::SendResult;

/// send.ts:5. Discord requires this shape for bot requests and may block others.
pub const USER_AGENT: &str = "DiscordBot (https://api.gitnotify.app, 0.2.0)";
/// send.ts:8 "Cannot send messages to this user". Permanent for that person.
pub const CANNOT_DM: i64 = 50007;
/// send.ts:10 "Unknown Message": the card was deleted in Discord, post a fresh one.
pub const UNKNOWN_MESSAGE: i64 = 10008;
/// send.ts:12 "Unknown Webhook": the webhook was deleted or replaced.
pub const UNKNOWN_WEBHOOK: i64 = 10015;

/// send.ts:22 postWebhook's answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Posted {
    pub result: SendResult,
    pub message_id: Option<String>,
}

/// send.ts:64 describeWebhook's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookInfo {
    pub id: String,
    pub guild_id: String,
    pub channel_id: String,
    pub application_id: Option<String>,
    pub avatar: Option<String>,
}

/// send.ts:22 postWebhook: `POST {url}` with `with_components=true` and `wait=true` set, the message as the body.
pub async fn post_webhook(
    http: &Client,
    webhook_url: &str,
    body: &DiscordMessage,
) -> Result<Posted, HttpError> {
    let mut url = Url::parse(webhook_url)?;
    set_param(&mut url, "with_components", "true");
    set_param(&mut url, "wait", "true");
    let res = http
        .post(url)
        .header("content-type", "application/json")
        .body(serde_json::to_vec(body).expect("Discord messages serialize"))
        .send()
        .await?;
    let status = res.status().as_u16();
    if !res.status().is_success() {
        return Ok(Posted {
            result: classify(res).await,
            message_id: None,
        });
    }
    let data = res.json::<Value>().await.unwrap_or(Value::Null);
    Ok(Posted {
        result: SendResult::Sent { status },
        message_id: data.get("id").and_then(Value::as_str).map(str::to_owned),
    })
}

/// send.ts:44 editWebhookMessage: `PATCH {message url}?with_components=true` with only `components` and
/// `allowed_mentions`. An edit never notifies anyone.
pub async fn edit_webhook_message(
    http: &Client,
    webhook_url: &str,
    message_id: &str,
    body: &DiscordMessage,
) -> Result<SendResult, HttpError> {
    let mut url = message_url(webhook_url, message_id)?;
    set_param(&mut url, "with_components", "true");
    let res = http
        .patch(url)
        .json(&json!({"components": body.components, "allowed_mentions": body.allowed_mentions}))
        .send()
        .await?;
    Ok(classify(res).await)
}

/// send.ts:59 deleteWebhookMessage: `DELETE {message url}`.
pub async fn delete_webhook_message(
    http: &Client,
    webhook_url: &str,
    message_id: &str,
) -> Result<SendResult, HttpError> {
    Ok(classify(
        http.delete(message_url(webhook_url, message_id)?)
            .send()
            .await?,
    )
    .await)
}

/// send.ts:64 describeWebhook: `GET {url}`, the webhook's token authorises the read.
pub async fn describe_webhook(
    http: &Client,
    webhook_url: &str,
) -> Result<Option<WebhookInfo>, HttpError> {
    let res = http.get(webhook_url).send().await?;
    if !res.status().is_success() {
        return Ok(None);
    }
    let data = res.json::<Value>().await?;
    let text = |key: &str| {
        data.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let (Some(id), Some(guild_id), Some(channel_id)) =
        (text("id"), text("guild_id"), text("channel_id"))
    else {
        return Ok(None);
    };
    Ok(Some(WebhookInfo {
        id,
        guild_id,
        channel_id,
        application_id: text("application_id"),
        avatar: text("avatar"),
    }))
}

/// send.ts:89 sendDm: opens (or reuses) the DM channel with a user and sends, as the bot.
pub async fn send_dm(
    http: &Client,
    api_base: &str,
    bot_token: Option<&str>,
    user_id: &str,
    body: &DiscordMessage,
) -> Result<SendResult, HttpError> {
    let Some(token) = bot_token.filter(|s| !s.is_empty()) else {
        return Ok(SendResult::Drop {
            status: 0,
            reason: "missing-secret".into(),
        });
    };
    let request = |url: String| {
        http.post(url)
            .header("authorization", format!("Bot {token}"))
            .header("content-type", "application/json")
            .header("user-agent", USER_AGENT)
    };
    let open = request(format!("{api_base}/users/@me/channels"))
        .json(&json!({"recipient_id": user_id}))
        .send()
        .await?;
    if !open.status().is_success() {
        return Ok(classify(open).await);
    }
    let status = open.status().as_u16();
    let channel = open.json::<Value>().await.unwrap_or(Value::Null);
    let Some(id) = channel.get("id").and_then(Value::as_str) else {
        return Ok(SendResult::Retry {
            status,
            after: None,
        });
    };
    Ok(classify(
        request(format!("{api_base}/channels/{id}/messages"))
            .json(body)
            .send()
            .await?,
    )
    .await)
}

/// send.ts:125 classify.
pub async fn classify(res: reqwest::Response) -> SendResult {
    let status = res.status().as_u16();
    if res.status().is_success() {
        return SendResult::Sent { status };
    }
    let header = res
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let data = res.json::<Value>().await.unwrap_or(Value::Null);
    if status == 429 {
        let after = number(&data, "retry_after").or_else(|| {
            header.and_then(|s| {
                let s = s.trim();
                if s.is_empty() {
                    Some(0.0)
                } else {
                    s.parse::<f64>().ok().filter(|n| n.is_finite())
                }
            })
        });
        return SendResult::Retry { status, after };
    }
    if status >= 500 {
        return SendResult::Retry {
            status,
            after: None,
        };
    }
    let reason = match number(&data, "code") {
        Some(n) if n == CANNOT_DM as f64 => "cannot-dm",
        Some(n) if n == UNKNOWN_MESSAGE as f64 => "unknown-message",
        Some(n) if n == UNKNOWN_WEBHOOK as f64 => "unknown-webhook",
        _ => "rejected",
    };
    SendResult::Drop {
        status,
        reason: reason.into(),
    }
}

fn set_param(url: &mut Url, key: &str, value: &str) {
    let mut found = false;
    let mut pairs = Vec::new();
    for (k, v) in url.query_pairs().into_owned() {
        if k == key {
            if !found {
                pairs.push((k, value.to_owned()));
                found = true;
            }
        } else {
            pairs.push((k, v));
        }
    }
    if !found {
        pairs.push((key.into(), value.into()));
    }
    url.query_pairs_mut().clear().extend_pairs(pairs);
}

fn remove_param(url: &mut Url, key: &str) {
    let pairs: Vec<_> = url
        .query_pairs()
        .into_owned()
        .filter(|(k, _)| k != key)
        .collect();
    if pairs.is_empty() {
        url.set_query(None);
    } else {
        url.query_pairs_mut().clear().extend_pairs(pairs);
    }
}

fn encode_uri_component(s: &str) -> String {
    use std::fmt::Write;
    let mut out = String::new();
    for byte in s.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(byte as char);
        } else {
            write!(out, "%{byte:02X}").expect("writing to a string succeeds");
        }
    }
    out
}

fn message_url(webhook_url: &str, message_id: &str) -> Result<Url, HttpError> {
    let mut url = Url::parse(webhook_url)?;
    let path = url.path().strip_suffix('/').unwrap_or(url.path());
    url.set_path(&format!(
        "{path}/messages/{}",
        encode_uri_component(message_id)
    ));
    remove_param(&mut url, "wait");
    Ok(url)
}

fn number(data: &Value, key: &str) -> Option<f64> {
    data.get(key)?.as_f64()
}
