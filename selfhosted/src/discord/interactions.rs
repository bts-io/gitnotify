//! Discord's interactions endpoint (cloud/src/discord/interactions.ts): PING, the digest time zone autocomplete,
//! slash commands, the setup wizard's components, `/forget-me`'s answer and incident ownership buttons. Nothing is
//! read before the Ed25519 signature over `timestamp + body` verifies, and requests older than five minutes are
//! refused. A click can change who owns an incident. Nothing here writes to GitHub, approves, re-runs or deploys.

use super::client::DiscordError;
use super::{commands, setup, store};
use crate::core::run::RunKind;
use crate::core::types::IncidentStatus;
use crate::runtime::ownership::{
    Ownership, change_incident_owner, incident_by_id, parse_ownership_id,
};
use crate::runtime::queue::{FactJob, IntentJob, Job, Tag};
use crate::shared::audit::audit;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::{Json, response::IntoResponse};
use serde_json::Value;
use serde_json::json;

use super::app::DiscordApp;
use crate::shared::connect::Links;

/// The body limit of `/discord/interactions` and `/discord/events` (index.ts:150).
pub const MAX_BODY: usize = 64 * 1024;

pub const PING: u64 = 1;
pub const APPLICATION_COMMAND: u64 = 2;
pub const MESSAGE_COMPONENT: u64 = 3;
pub const AUTOCOMPLETE: u64 = 4;
pub const PONG: u64 = 1;
pub const CHANNEL_MESSAGE: u64 = 4;
pub const DEFERRED_CHANNEL_MESSAGE: u64 = 5;
pub const UPDATE_MESSAGE: u64 = 7;
pub const AUTOCOMPLETE_RESULT: u64 = 8;
pub const EPHEMERAL: u64 = 1 << 6;

/// interactions.ts:43 handleInteraction, after the body limit.
pub async fn handle_interaction(
    app: &DiscordApp,
    links: &Links,
    headers: &HeaderMap,
    body: &[u8],
) -> Response {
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
        tracing::warn!(msg = "interaction", outcome = "bad-signature");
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
    let ty = b["type"].as_u64();
    let id = b["id"].as_str().unwrap_or("");
    let guild = s(&b, &["guild_id"]);
    if ty == Some(PING) {
        return Json(json!({"type":1})).into_response();
    }
    if ty == Some(AUTOCOMPLETE) {
        let focused = b["data"]["options"][0]["options"]
            .as_array()
            .and_then(|a| a.iter().find(|v| v["focused"] == Value::Bool(true)))
            .map(|v| &v["value"]);
        let typed = match focused {
            Some(Value::String(v)) => v.clone(),
            None | Some(Value::Null) => String::new(),
            Some(v) => v.to_string(),
        };
        return Json(json!({"type":8,"data":{"choices":time_zones(&typed)}})).into_response();
    }
    if ty == Some(APPLICATION_COMMAND) {
        return match commands::handle_command(app, links, &b, now).await {
            Err(_) => error(),
            Ok(v) => {
                tracing::info!(
                    msg = "interaction",
                    interaction = id,
                    guild = guild.unwrap_or(""),
                    command = s(&b, &["data", "name"]).unwrap_or(""),
                    outcome = "answered"
                );
                Json(v).into_response()
            }
        };
    }
    if ty != Some(MESSAGE_COMPONENT) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"unsupported interaction"})),
        )
            .into_response();
    }
    let custom = b["data"]["custom_id"].as_str().unwrap_or("");
    if custom.starts_with("setup:") {
        return match setup::on_setup_component(app, &b, now).await {
            Ok(v) => Json(v).into_response(),
            Err(_) => error(),
        };
    }
    if custom.starts_with("forget:") {
        let mut parts = custom.split(':');
        parts.next();
        let answer = parts.next().unwrap_or("");
        let owner = parts.collect::<Vec<_>>().join(":");
        let who = s(&b, &["member", "user", "id"]).or_else(|| s(&b, &["user", "id"]));
        let Some(guild) = guild.filter(|_| !owner.is_empty() && who == Some(owner.as_str())) else {
            return Json(private(
                "Only the person who ran `/forget-me` can answer this.",
            ))
            .into_response();
        };
        let done = if answer == "yes" {
            match commands::forget_me(&app.discord.db, guild, &owner, now).await {
                Ok(v) => v,
                Err(_) => return error(),
            }
        } else {
            commands::notice("Nothing removed.")
        };
        tracing::info!(
            msg = "interaction",
            interaction = id,
            guild,
            action = format!("forget:{answer}"),
            outcome = "answered"
        );
        return Json(
            json!({"type":7,"data":{"components":done.components,"allowed_mentions":{"parse":[]}}}),
        )
        .into_response();
    }
    match ownership(app, &b, id, guild, custom, now).await {
        Ok(v) => Json(v).into_response(),
        Err(_) => error(),
    }
}

/// digest.ts:550 timeZones: up to 25 `{name, value}` choices, `UTC` first.
pub fn time_zones(query: &str) -> Vec<Value> {
    let q = query
        .trim()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("_");
    let mut names: Vec<String> = jiff::tz::db().available().map(|n| n.to_string()).collect();
    names.sort();
    names.dedup();
    names.retain(|n| n != "UTC");
    names.insert(0, "UTC".into());
    names
        .into_iter()
        .filter(|n| n.to_lowercase().contains(&q))
        .take(25)
        .map(|n| json!({"name":n,"value":n}))
        .collect()
}

fn s<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut v = v;
    for key in path {
        v = v.get(*key)?;
    }
    v.as_str().filter(|s| !s.is_empty())
}
fn private(content: &str) -> Value {
    json!({"type":4,"data":{"content":content,"flags":64,"allowed_mentions":{"parse":[]}}})
}
fn error() -> Response {
    tracing::error!(msg = "interaction", outcome = "error");
    (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
}
async fn ownership(
    app: &DiscordApp,
    b: &Value,
    id: &str,
    guild: Option<&str>,
    custom: &str,
    now: i64,
) -> Result<Value, DiscordError> {
    let Some(parsed) = parse_ownership_id(custom) else {
        tracing::warn!(
            msg = "interaction",
            interaction = id,
            outcome = "bad-custom-id"
        );
        return Ok(private("This button isn't recognised."));
    };
    let (action, incident) = match &parsed {
        Ownership::Take { id } => ("take", *id),
        Ownership::Give { id, .. } => ("give", *id),
    };
    let db = &app.discord.db;
    let Some(row) = incident_by_id(db, incident)
        .await?
        .filter(|r| r.status == IncidentStatus::Open)
    else {
        tracing::info!(
            msg = "interaction",
            interaction = id,
            action,
            incident,
            outcome = "not-open"
        );
        return Ok(private(
            "This incident is already resolved, so there's nothing to own.",
        ));
    };
    let user = s(b, &["member", "user", "id"]).or_else(|| s(b, &["user", "id"]));
    let routes = store::routes_for_repo(db, row.repo_id).await?;
    let mut guilds = Vec::new();
    if let Some(g) = guild {
        guilds.push(g.to_owned());
    } else {
        for r in &routes {
            if !guilds.contains(&r.guild_id) {
                guilds.push(r.guild_id.clone());
            }
        }
    }
    let mut found = None;
    if let Some(user) = user {
        for g in guilds {
            if let Some(p) = store::person_by_discord(db, &g, user).await? {
                found = Some((p, g));
                break;
            }
        }
    }
    let Some((clicker, g)) = found else {
        tracing::warn!(
            msg = "interaction",
            interaction = id,
            action,
            incident,
            outcome = "not-allowed"
        );
        return Ok(private(
            "Only people linked to GitNotify in this server can change who owns an incident.",
        ));
    };
    if !routes.iter().any(|r| r.guild_id == g) {
        return Ok(private("This server doesn't follow that repository."));
    }
    let mut new_owner = clicker.github_login.clone();
    if let Ownership::Give { to, .. } = parsed {
        let target: Option<(String,)> = sqlx::query_as("SELECT github_login FROM discord_people WHERE guild_id = ? AND lower(github_login) = lower(?)").bind(&g).bind(to).fetch_optional(db).await?;
        let Some((login,)) = target else {
            return Ok(private("That person isn't linked in this server."));
        };
        new_owner = login;
    }
    let Some(fresh) = change_incident_owner(db, &row, &new_owner, now).await? else {
        return Ok(private(
            "This incident is already resolved, so there's nothing to own.",
        ));
    };
    audit(
        db,
        &format!("discord:{}", user.unwrap_or("")),
        "incident.owner",
        &format!("{}:{new_owner}", row.id),
        now,
    )
    .await?;
    let out = crate::shared::ownership::ownership_follow_ups(
        &fresh,
        id,
        &clicker.github_login,
        &new_owner,
        now,
    );
    let tag = Tag {
        delivery_id: format!("own:{id}"),
        event: "interaction".into(),
        repo: fresh.repo,
    };
    let jobs: Vec<_> = out
        .facts
        .into_iter()
        .map(|fact| {
            Job::Fact(FactJob {
                tag: tag.clone(),
                fact,
            })
        })
        .chain(out.intents.into_iter().map(|intent| {
            Job::Intent(IntentJob {
                tag: tag.clone(),
                intent,
            })
        }))
        .collect();
    if app.queue.send_batch(&jobs).await.is_err() {
        tracing::error!(
            msg = "interaction",
            interaction = id,
            action,
            incident,
            outcome = "enqueue-failed"
        );
    }
    tracing::info!(
        msg = "interaction",
        interaction = id,
        action,
        incident,
        guild = g,
        outcome = "owner-changed"
    );
    let what = if row.kind == RunKind::Ci {
        format!("CI on {}", row.scope)
    } else {
        row.label
            .unwrap_or_else(|| format!("the {} deploy", row.scope))
    };
    Ok(private(&if new_owner == clicker.github_login {
        format!("🔧 You own {what} now. The cards will update in a moment.")
    } else {
        format!("👉 Handed {what} to {new_owner}; they'll get a DM if they're linked.")
    }))
}
