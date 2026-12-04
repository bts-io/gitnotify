//! The bot's own REST calls (never reads messages), as cloud/src/discord/rest.ts. Waits out short 429s in place,
//! anything longer is `RetryLater` so the caller stops and tries again later.

use reqwest::Method;
use serde_json::{Map, Value};

use super::client::{Discord, HttpError};

/// rest.ts:7.
pub const USER_AGENT: &str = "DiscordBot (https://api.gitnotify.app, 0.3.0)";

pub const VIEW_CHANNEL: u128 = 1 << 10;
pub const SEND_MESSAGES: u128 = 1 << 11;
pub const EMBED_LINKS: u128 = 1 << 14;
pub const READ_MESSAGE_HISTORY: u128 = 1 << 16;
pub const MANAGE_CHANNELS: u128 = 1 << 4;
pub const MANAGE_ROLES: u128 = 1 << 28;
pub const MANAGE_WEBHOOKS: u128 = 1 << 29;
pub const ADMINISTRATOR: u128 = 1 << 3;

/// rest.ts:19. Everything /setup and repair need: 805391376.
pub const SETUP_PERMISSIONS: u128 = MANAGE_CHANNELS
    | MANAGE_ROLES
    | MANAGE_WEBHOOKS
    | VIEW_CHANNEL
    | SEND_MESSAGES
    | EMBED_LINKS
    | READ_MESSAGE_HISTORY;

/// rest.ts:28. Discord asked to wait `after` seconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RetryLater {
    pub after: f64,
}

/// What made `bot` throw in the Worker.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RestError {
    RetryLater(RetryLater),
    Http(HttpError),
}

impl From<HttpError> for RestError {
    fn from(e: HttpError) -> Self {
        Self::Http(e)
    }
}

/// rest.ts:35. `data` is the body when it parsed as a JSON object.
#[derive(Debug, Clone, PartialEq)]
pub struct Rest {
    pub ok: bool,
    pub status: u16,
    pub data: Option<Map<String, Value>>,
}

/// rest.ts:37 bot.
pub async fn bot(
    discord: &Discord,
    method: Method,
    path: &str,
    body: Option<&Value>,
) -> Result<Rest, RestError> {
    let mut attempt = 0;
    loop {
        let mut request = discord
            .http
            .request(method.clone(), format!("{}{path}", discord.config.api_base))
            .header(
                "authorization",
                format!("Bot {}", discord.config.bot_token.as_deref().unwrap_or("")),
            )
            .header("content-type", "application/json")
            .header("user-agent", USER_AGENT);
        if let Some(body) = body {
            request = request.json(body);
        }
        let res = request.send().await.map_err(HttpError::from)?;
        let status = res.status().as_u16();
        let ok = res.status().is_success();
        let data = res
            .json::<Value>()
            .await
            .ok()
            .and_then(|v| v.as_object().cloned());
        if status == 429 {
            let after = data
                .as_ref()
                .and_then(|d| d.get("retry_after"))
                .and_then(Value::as_f64)
                .unwrap_or(5.0);
            if after <= 5.0 && attempt < 3 {
                tokio::time::sleep(std::time::Duration::from_millis(
                    (after * 1000.0).ceil() as u64
                ))
                .await;
                attempt += 1;
                continue;
            }
            return Err(RestError::RetryLater(RetryLater { after }));
        }
        if status >= 500 {
            return Err(RestError::RetryLater(RetryLater { after: 30.0 }));
        }
        return Ok(Rest { ok, status, data });
    }
}

/// rest.ts:101 loading: `<a:gitnotify_loading:{id}>`, else the hourglass.
pub async fn loading(discord: &Discord) -> String {
    if let Some(value) = discord.spinner.lock().expect("spinner lock").clone() {
        return value;
    }
    let Some(app) = &discord.config.application_id else {
        return "\u{23f3}".into();
    };
    let found: Result<Option<String>, RestError> = async {
        let path = format!("/applications/{app}/emojis");
        let list = bot(discord, Method::GET, &path, None).await?;
        let id = list.data.as_ref().and_then(|d| d.get("items")).and_then(Value::as_array)
            .and_then(|items| items.iter().find_map(|item| {
                if item.get("name").and_then(Value::as_str) == Some("gitnotify_loading") {
                    item.get("id").and_then(Value::as_str).map(str::to_owned)
                } else { None }
            }));
        if id.is_some() { return Ok(id); }
        if list.ok {
            let made = bot(discord, Method::POST, &path, Some(&serde_json::json!({"name": "gitnotify_loading", "image": super::spinner::SPINNER_GIF}))).await?;
            if made.ok { return Ok(made.data.as_ref().and_then(|d| d.get("id")).and_then(Value::as_str).map(str::to_owned)); }
        }
        Ok(None)
    }.await;
    if let Ok(Some(id)) = found {
        *discord.spinner.lock().expect("spinner lock") =
            Some(format!("<a:gitnotify_loading:{id}>"));
    }
    discord
        .spinner
        .lock()
        .expect("spinner lock")
        .clone()
        .unwrap_or_else(|| "\u{23f3}".into())
}

/// rest.ts:147 has.
pub fn has(bits: Option<&str>, need: u128) -> bool {
    let text = bits.unwrap_or("0").trim();
    let value = if text.is_empty() {
        0
    } else {
        match text.parse::<u128>() {
            Ok(v) => v,
            Err(_) => return false,
        }
    };
    (value & ADMINISTRATOR) == ADMINISTRATOR || (value & need) == need
}

/// rest.ts:156 missing: the names of the bits in `need` that `bits` lacks, in the Worker's order.
pub fn missing(bits: Option<&str>, need: u128) -> Vec<&'static str> {
    [
        ("Manage Channels", MANAGE_CHANNELS),
        ("Manage Roles", MANAGE_ROLES),
        ("Manage Webhooks", MANAGE_WEBHOOKS),
        ("View Channel", VIEW_CHANNEL),
        ("Send Messages", SEND_MESSAGES),
        ("Embed Links", EMBED_LINKS),
        ("Read Message History", READ_MESSAGE_HISTORY),
    ]
    .into_iter()
    .filter(|(_, bit)| (need & bit) == *bit && !has(bits, *bit))
    .map(|(name, _)| name)
    .collect()
}

// p4-discord: the bot's picture and deferred replies.

/// rest.ts:72 botAvatar: the bot's picture (else the app icon) as a `data:image/png;base64,` URI, looked up once.
pub async fn bot_avatar(discord: &Discord) -> Option<String> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    if let Some(v) = discord.avatar.lock().expect("avatar lock").clone() {
        return v;
    }
    let found: Result<Option<String>, RestError> = async {
        let me = bot(discord, Method::GET, "/users/@me", None).await?;
        let avatar = me
            .data
            .as_ref()
            .and_then(|d| d.get("avatar"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let url = if let Some(avatar) = avatar {
            Some(format!(
                "{}/avatars/{}/{avatar}.png?size=256",
                discord.cdn_base,
                me.data
                    .as_ref()
                    .and_then(|d| d.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
            ))
        } else {
            let app = bot(discord, Method::GET, "/applications/@me", None).await?;
            app.data
                .as_ref()
                .and_then(|d| d.get("icon"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(|icon| {
                    format!(
                        "{}/app-icons/{}/{icon}.png?size=256",
                        discord.cdn_base,
                        app.data
                            .as_ref()
                            .and_then(|d| d.get("id"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                    )
                })
        };
        let Some(url) = url else { return Ok(None) };
        let res = discord
            .http
            .get(url)
            .send()
            .await
            .map_err(HttpError::from)?;
        if !res.status().is_success() {
            return Ok(None);
        }
        Ok(Some(format!(
            "data:image/png;base64,{}",
            STANDARD.encode(res.bytes().await.map_err(HttpError::from)?)
        )))
    }
    .await;
    match found {
        Ok(v) => {
            *discord.avatar.lock().expect("avatar lock") = Some(v.clone());
            v
        }
        Err(_) => None,
    }
}

/// rest.ts:134 editOriginal: edits the private reply an interaction started, with the Components V2 flag. Returns
/// Discord's status.
pub async fn edit_original(discord: &Discord, token: &str, body: &Value) -> Result<u16, HttpError> {
    let mut data = body.clone();
    data["flags"] = serde_json::json!(32768);
    let res = discord
        .http
        .patch(format!(
            "{}/webhooks/{}/{token}/messages/@original",
            discord.config.api_base,
            discord.config.application_id.as_deref().unwrap_or("")
        ))
        .header("content-type", "application/json")
        .body(serde_json::to_vec(&data).expect("reply serializes"))
        .send()
        .await?;
    let status = res.status().as_u16();
    if !res.status().is_success() {
        let code = res
            .json::<Value>()
            .await
            .ok()
            .and_then(|v| v["code"].as_i64())
            .unwrap_or(0);
        tracing::warn!(msg = "interaction-edit", outcome = "rejected", status, code);
    }
    Ok(status)
}
