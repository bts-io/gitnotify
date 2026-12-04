//! Slack's Events API (cloud/src/slack/events.ts): the URL check, and the two events that mean GitNotify was removed
//! from a workspace (`app_uninstalled`, `tokens_revoked` for the bot). Subscribes to nothing that carries messages.
use axum::{
    Json,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

use super::{app::SlackApp, store::mark_workspace_removed};
use crate::verify::slack::verify_slack_request;

/// events.ts:13 handleSlackEvents, after the body limit.
pub async fn handle_events(app: &SlackApp, headers: &HeaderMap, body: &[u8]) -> Response {
    let now = app.slack.clock.now_ms();
    let Some(secret) = &app.signing_secret else {
        return json_error(StatusCode::SERVICE_UNAVAILABLE, "not configured");
    };
    let header = |key| headers.get(key).and_then(|value| value.to_str().ok());
    if verify_slack_request(
        secret,
        header("x-slack-signature"),
        header("x-slack-request-timestamp"),
        body,
        now,
    )
    .is_err()
    {
        tracing::warn!(msg = "slack-event", outcome = "bad-signature");
        return json_error(StatusCode::UNAUTHORIZED, "invalid request signature");
    }
    let Ok(body) = serde_json::from_slice::<Value>(body) else {
        return json_error(StatusCode::BAD_REQUEST, "invalid JSON");
    };
    if body["type"] == "url_verification" {
        let challenge = body.get("challenge").filter(|value| !value.is_null());
        return Json(json!({"challenge": challenge.unwrap_or(&json!(""))})).into_response();
    }
    if body["type"] != "event_callback" {
        return StatusCode::OK.into_response();
    }
    let kind = body["event"]["type"].as_str().unwrap_or("?");
    let team = body["team_id"].as_str().unwrap_or("");
    let bot_revoked = kind == "tokens_revoked"
        && body["event"]["tokens"]["bot"]
            .as_array()
            .is_some_and(|tokens| !tokens.is_empty());
    let mut outcome = "noted";
    if !team.is_empty() && (kind == "app_uninstalled" || bot_revoked) {
        if mark_workspace_removed(&app.slack.db, team, now)
            .await
            .is_err()
        {
            tracing::error!(msg = "slack-event", outcome = "error");
            return (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response();
        }
        outcome = "removed";
    }
    tracing::info!(msg = "slack-event", event = kind, team, outcome);
    StatusCode::OK.into_response()
}

fn json_error(status: StatusCode, text: &str) -> Response {
    (status, Json(json!({"error": text}))).into_response()
}
