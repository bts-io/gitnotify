//! Operator tooling under `/admin/discord/` (cloud/src/discord/admin.ts): health check and repair on demand,
//! command registration, adding an application-owned webhook, routing a repository into a channel, linking a
//! person, removing a card, and reading what a server holds. Bearer `ADMIN_TOKEN`, compared in constant time.
//! Returns ids only, never webhook URLs.

use super::{commands, health, rest, send, store};
use crate::core::{store::track_repo, types::RepoSettings};
use crate::runtime::{
    SendResult,
    queue::{Job, RepairJob, Tag},
};
use crate::shared::audit::audit;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use axum::{Json, response::IntoResponse};
use serde_json::{Value, json};
use sqlx::Row;

use super::app::DiscordApp;

/// The body limit of the admin routes.
pub const MAX_ADMIN_BODY: usize = 64 * 1024;

/// `/admin/discord/{rest}`: the token check, then the route for `method` and `rest` (the path after
/// `/admin/discord/`). `app` None (Discord not configured) refuses as a missing token does.
pub async fn handle(
    app: Option<&DiscordApp>,
    method: &Method,
    rest: &str,
    headers: &HeaderMap,
    body: &[u8],
) -> Response {
    let Some(app) = app.filter(|app| app.admin_token.is_some()) else {
        return unauthorized();
    };
    let token = app.admin_token.as_deref().expect("configured token");
    let given = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let given = given.strip_prefix("Bearer ").unwrap_or(given);
    if !crate::verify::same_secret(token, given) {
        return unauthorized();
    }
    let now = app.discord.clock.now_ms();
    match route(app, method, rest, body, now).await {
        Ok(r) => r,
        Err(_) => error(),
    }
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({"error":"unauthorized"})),
    )
        .into_response()
}
fn error() -> Response {
    tracing::error!(msg = "admin", outcome = "error");
    (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
}
fn bad(text: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"error":text}))).into_response()
}
fn s<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut v = v;
    for k in path {
        v = v.get(*k)?;
    }
    v.as_str().filter(|s| !s.is_empty())
}
struct AdminError;
macro_rules! admin_error {($($t:ty),*)=>{$(impl From<$t> for AdminError {fn from(_:$t)->Self {Self}})*};}
admin_error!(
    super::client::DiscordError,
    super::client::HttpError,
    rest::RestError,
    crate::core::store::StoreError,
    crate::crypto::CryptoError,
    sqlx::Error,
    serde_json::Error
);
fn permission_value(v: Option<&Value>) -> Result<u128, AdminError> {
    match v {
        None => Ok(0),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() {
                Ok(0)
            } else {
                t.parse().map_err(|_| AdminError)
            }
        }
        Some(v) => v.as_u64().map(u128::from).ok_or(AdminError),
    }
}
fn webhook_parts(url: &str) -> Option<(&str, &str)> {
    let path = url
        .strip_prefix("https://discord.com/api/webhooks/")
        .or_else(|| url.strip_prefix("https://discordapp.com/api/webhooks/"))?;
    let (id, token) = path.split_once('/')?;
    (!id.is_empty()
        && id.bytes().all(|b| b.is_ascii_digit())
        && !token.is_empty()
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'))
    .then_some((id, token))
}
async fn route(
    app: &DiscordApp,
    method: &Method,
    path: &str,
    body: &[u8],
    now: i64,
) -> Result<Response, AdminError> {
    let discord = &app.discord;
    let db = &discord.db;
    let parsed = serde_json::from_slice::<Value>(body);
    if method == Method::POST && path == "health" {
        let b = parsed.unwrap_or_else(|_| json!({}));
        let checked = health::check_guilds(
            discord,
            &health::CheckOptions {
                guild_id: s(&b, &["guildId"]).map(str::to_owned),
                limit: None,
            },
        )
        .await?;
        return Ok(
            Json(json!({"checked":checked.checked,"removed":checked.removed})).into_response(),
        );
    }
    if method == Method::POST && path == "digests/run" {
        let b = parsed.unwrap_or(Value::Null);
        let Some(guild) = s(&b, &["guildId"])
            .filter(|g| (5..=20).contains(&g.len()) && g.bytes().all(|b| b.is_ascii_digit()))
        else {
            return Ok(bad("guildId is required"));
        };
        let queued = crate::shared::digest::run_now(
            db,
            &app.queue,
            crate::shared::digest::DigestTable::Discord,
            crate::shared::digest::SpaceId::Text(guild),
            now,
        )
        .await?;
        audit(db, "admin", "digests.run", guild, now).await?;
        return Ok((StatusCode::ACCEPTED, Json(json!({"queued": queued}))).into_response());
    }
    if method == Method::POST && path == "repair" {
        let b = parsed.unwrap_or(Value::Null);
        let Some(guild) = s(&b, &["guildId"])
            .filter(|g| (5..=20).contains(&g.len()) && g.bytes().all(|b| b.is_ascii_digit()))
        else {
            return Ok(bad("guildId is required"));
        };
        app.queue
            .send(&Job::Repair(RepairJob {
                guild_id: guild.into(),
                user_id: "".into(),
                token: None,
                tag: Tag {
                    delivery_id: format!("repair:{guild}:{now}"),
                    event: "repair".into(),
                    repo: "-".into(),
                },
            }))
            .await?;
        audit(db, "admin", "repair.queued", guild, now).await?;
        return Ok((StatusCode::ACCEPTED, Json(json!({"queued":true}))).into_response());
    }
    if method == Method::POST && path == "commands" {
        let result = commands::register_commands(discord).await?;
        audit(
            db,
            "admin",
            "commands.register",
            &result
                .names
                .as_ref()
                .map(|n| n.join(","))
                .unwrap_or_else(|| result.status.to_string()),
            now,
        )
        .await?;
        return Ok((
            if result.names.is_some() {
                StatusCode::OK
            } else {
                StatusCode::BAD_GATEWAY
            },
            Json(result),
        )
            .into_response());
    }
    if method == Method::POST && path == "webhooks" {
        let b = parsed?;
        let Some((url, (id, token))) =
            s(&b, &["url"]).and_then(|url| webhook_parts(url).map(|p| (url, p)))
        else {
            return Ok(bad("a Discord webhook URL is required"));
        };
        let Some(w) =
            send::describe_webhook(&discord.http, &discord.webhook_url(id, token)).await?
        else {
            return Ok(bad("Discord does not know that webhook"));
        };
        store::ensure_guild(db, &w.guild_id, now).await?;
        store::save_webhook(
            db,
            discord.config.master_key.as_deref(),
            &store::NewWebhook {
                guild_id: w.guild_id.clone(),
                channel_id: w.channel_id.clone(),
                webhook_id: w.id.clone(),
                url: url.into(),
            },
            now,
        )
        .await?;
        audit(
            db,
            "admin",
            "webhook.add",
            &format!("{}:{}", w.guild_id, w.channel_id),
            now,
        )
        .await?;
        return Ok(Json(json!({"guildId":w.guild_id,"channelId":w.channel_id,"webhookId":w.id,"applicationOwned":w.application_id.is_some()})).into_response());
    }
    if method == Method::POST && path == "routes" {
        let b = parsed?;
        let kind = match s(&b, &["kind"]) {
            Some("activity") => Some(store::RouteKind::Activity),
            Some("deploys") => Some(store::RouteKind::Deploys),
            _ => None,
        };
        let (Some(guild), Some(channel), Some(name), Some(repo), Some(kind)) = (
            s(&b, &["guildId"]),
            s(&b, &["channelId"]),
            s(&b, &["fullName"]),
            b["repoId"].as_i64().filter(|id| *id != 0),
            kind,
        ) else {
            return Ok(bad(
                "guildId, channelId, kind (activity|deploys), repoId and fullName are required",
            ));
        };
        if store::webhook_url(db, discord.config.master_key.as_deref(), guild, channel)
            .await?
            .is_none()
        {
            return Ok(bad("add that channel's webhook first"));
        }
        track_repo(
            db,
            &RepoSettings {
                repo_id: repo,
                full_name: name.into(),
                ci_path: s(&b, &["ciPath"]).map(str::to_owned),
                deploy_path: s(&b, &["deployPath"]).map(str::to_owned),
                sites: b
                    .get("sites")
                    .and_then(|v| serde_json::from_value(v.clone()).ok()),
                branches: b
                    .get("branches")
                    .and_then(|v| serde_json::from_value(v.clone()).ok()),
            },
            now,
        )
        .await?;
        store::save_route(
            db,
            &store::Route {
                guild_id: guild.into(),
                repo_id: repo,
                kind,
                channel_id: channel.into(),
            },
            now,
        )
        .await?;
        audit(
            db,
            "admin",
            "route.add",
            &format!("{guild}:{repo}:{}", kind.as_str()),
            now,
        )
        .await?;
        return Ok(Json(json!({"ok":true})).into_response());
    }
    if method == Method::POST && path == "people" {
        let b = parsed?;
        let (Some(guild), Some(user), Some(login)) = (
            s(&b, &["guildId"]),
            s(&b, &["discordUserId"]),
            s(&b, &["githubLogin"]),
        ) else {
            return Ok(bad("guildId, discordUserId and githubLogin are required"));
        };
        store::save_person(
            db,
            &store::Person {
                guild_id: guild.into(),
                discord_user_id: user.into(),
                github_login: login.into(),
                github_user_id: b["githubUserId"].as_i64().filter(|id| *id != 0),
                notify: store::Notify::Dm,
            },
            now,
        )
        .await?;
        audit(db, "admin", "person.add", &format!("{guild}:{login}"), now).await?;
        return Ok(Json(json!({"ok":true})).into_response());
    }
    if method == Method::DELETE && path == "messages" {
        let b = parsed?;
        let (Some(guild), Some(channel), Some(message)) = (
            s(&b, &["guildId"]),
            s(&b, &["channelId"]),
            s(&b, &["messageId"]),
        ) else {
            return Ok(bad("guildId, channelId and messageId are required"));
        };
        let Some(url) =
            store::webhook_url(db, discord.config.master_key.as_deref(), guild, channel).await?
        else {
            return Ok(bad("no webhook for that channel"));
        };
        let result = send::delete_webhook_message(&discord.http, &url, message).await?;
        sqlx::query("DELETE FROM discord_messages WHERE channel_id = ? AND message_id = ?")
            .bind(channel)
            .bind(message)
            .execute(db)
            .await?;
        audit(
            db,
            "admin",
            "message.delete",
            &format!("{guild}:{channel}:{message}"),
            now,
        )
        .await?;
        let body = match result {
            SendResult::Sent { status } => json!({"outcome":"sent","status":status}),
            SendResult::Retry { status, after } => {
                let mut b = json!({"outcome":"retry","status":status});
                if let Some(after) = after {
                    b["after"] = json!(after);
                }
                b
            }
            SendResult::Drop { status, reason } => {
                json!({"outcome":"drop","status":status,"reason":reason})
            }
        };
        return Ok(Json(body).into_response());
    }
    let parts: Vec<_> = path.split('/').collect();
    if method == Method::GET && parts.len() == 2 && parts[0] == "guilds" && !parts[1].is_empty() {
        let guild = parts[1];
        let rows=sqlx::query("SELECT r.repo_id, s.full_name, r.kind, r.channel_id FROM discord_routes r LEFT JOIN repo_settings s USING (repo_id) WHERE r.guild_id = ?").bind(guild).fetch_all(db).await?;
        let mut routes = vec![];
        for r in rows {
            routes.push(json!({"repo_id":r.try_get::<i64,_>("repo_id")?,"full_name":r.try_get::<Option<String>,_>("full_name")?,"kind":r.try_get::<String,_>("kind")?,"channel_id":r.try_get::<String,_>("channel_id")?}));
        }
        let people:Vec<_>=store::people_in(db,guild).await?.into_iter().map(|p|json!({"github":p.github_login,"discord":p.discord_user_id,"notify":p.notify.as_str()})).collect();
        return Ok(Json(json!({"guildId":guild,"routes":routes,"people":people})).into_response());
    }
    if method == Method::GET
        && parts.len() == 3
        && parts[0] == "guilds"
        && !parts[1].is_empty()
        && parts[2] == "layouts"
    {
        return layouts(discord, parts[1]).await;
    }
    Ok((StatusCode::NOT_FOUND, Json(json!({"error":"not found"}))).into_response())
}
async fn layouts(discord: &super::client::Discord, guild: &str) -> Result<Response, AdminError> {
    let rows=sqlx::query("SELECT repo_id, category_id, activity_channel_id, deploys_channel_id FROM discord_layouts WHERE guild_id = ?").bind(guild).fetch_all(&discord.db).await?;
    let mut out = vec![];
    for l in rows {
        let mut channels = vec![];
        for column in ["category_id", "activity_channel_id", "deploys_channel_id"] {
            let Some(id) = l
                .try_get::<Option<String>, _>(column)?
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let r = rest::bot(
                discord,
                reqwest::Method::GET,
                &format!("/channels/{id}"),
                None,
            )
            .await?;
            let ow = r
                .data
                .as_ref()
                .and_then(|d| d.get("permission_overwrites"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let everyone = ow.iter().find(|o| o["id"].as_str() == Some(guild));
            let everyone_can_view = match everyone {
                None => true,
                Some(o) => permission_value(o.get("deny"))? & rest::VIEW_CHANNEL == 0,
            };
            let mut roles = vec![];
            for o in &ow {
                if o["type"].as_u64() == Some(0)
                    && o["id"].as_str() != Some(guild)
                    && permission_value(o.get("allow"))? & rest::VIEW_CHANNEL != 0
                {
                    roles.push(o["id"].clone());
                }
            }
            let bot_member = ow.iter().any(|o| {
                o["type"].as_u64() == Some(1)
                    && o["id"].as_str() == discord.config.application_id.as_deref()
            });
            let mut channel = json!({"id":id});
            if let Some(name) = r.data.as_ref().and_then(|d| d.get("name")) {
                channel["name"] = name.clone();
            }
            channel["exists"] = json!(r.ok);
            channel["everyoneCanView"] = json!(everyone_can_view);
            channel["rolesThatCanView"] = json!(roles);
            channel["botMember"] = json!(bot_member);
            channels.push(channel);
        }
        out.push(json!({"repoId":l.try_get::<i64,_>("repo_id")?,"channels":channels}));
    }
    Ok(Json(json!(out)).into_response())
}
