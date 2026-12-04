//! Discord's Webhook Events (cloud/src/discord/events.ts): application events over HTTP, signed like
//! interactions. GitNotify listens for APPLICATION_AUTHORIZED to learn that a server installed it.
//! APPLICATION_DEAUTHORIZED names only a user, so it changes nothing. Discord expects 204 within 3 seconds.

use super::client::DiscordError;
use super::health::reactivate;
use crate::runtime::queue::{Job, RepairJob, Tag};
use crate::shared::audit::audit;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::{Json, response::IntoResponse};
use serde_json::{Value, json};

use super::app::DiscordApp;

/// events.ts:259 handleEvents, after the body limit.
pub async fn handle_events(app: &DiscordApp, headers: &HeaderMap, body: &[u8]) -> Response {
    let now = app.discord.clock.now_ms();
    let Some(key) = &app.public_key else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error":"not configured"})),
        )
            .into_response();
    };
    let header = |name| headers.get(name).and_then(|v| v.to_str().ok());
    if crate::verify::discord::verify_interaction(
        key,
        header("x-signature-ed25519"),
        header("x-signature-timestamp"),
        body,
        now,
    )
    .is_err()
    {
        tracing::warn!(msg = "discord-event", outcome = "bad-signature");
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error":"invalid request signature"})),
        )
            .into_response();
    }
    let Ok(b) = serde_json::from_slice::<Value>(body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"invalid JSON"})),
        )
            .into_response();
    };
    if b["type"].as_u64() != Some(1) {
        return StatusCode::NO_CONTENT.into_response();
    }
    match record(app, &b, now).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(_) => error(),
    }
}

fn s<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut v = v;
    for k in path {
        v = v.get(*k)?;
    }
    v.as_str().filter(|s| !s.is_empty())
}
fn error() -> Response {
    tracing::error!(msg = "discord-event", outcome = "error");
    (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
}
async fn record(app: &DiscordApp, b: &Value, now: i64) -> Result<(), DiscordError> {
    let kind = s(b, &["event", "type"]);
    let data = &b["event"]["data"];
    if let Some(guild) = s(data, &["guild", "id"]).filter(|_| {
        kind == Some("APPLICATION_AUTHORIZED") && data["integration_type"].as_i64() == Some(0)
    }) {
        let db = &app.discord.db;
        let back = reactivate(db, guild, now).await?;
        let user = s(data, &["user", "id"]);
        let scopes = data["scopes"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();
        sqlx::query("INSERT INTO discord_guilds (guild_id, status, created_at, installed_by, installed_at, scopes, removed_at) VALUES (?, 'active', ?, ?, ?, ?, NULL) ON CONFLICT (guild_id) DO UPDATE SET status = 'active', installed_by = excluded.installed_by, installed_at = excluded.installed_at, scopes = excluded.scopes, removed_at = NULL").bind(guild).bind(now).bind(user).bind(now).bind(scopes).execute(db).await?;
        audit(
            db,
            &format!("discord:{}", user.unwrap_or("?")),
            "guild.installed",
            guild,
            now,
        )
        .await?;
        if back {
            app.queue
                .send(&Job::Repair(RepairJob {
                    guild_id: guild.into(),
                    user_id: user.unwrap_or("").into(),
                    token: None,
                    tag: Tag {
                        delivery_id: format!("repair:{guild}:{now}"),
                        event: "repair".into(),
                        repo: "-".into(),
                    },
                }))
                .await?;
        }
        tracing::info!(
            msg = "discord-event",
            event = kind.unwrap_or("?"),
            guild,
            outcome = "installed"
        );
    } else {
        tracing::info!(
            msg = "discord-event",
            event = kind.unwrap_or("?"),
            outcome = "noted"
        );
    }
    Ok(())
}
