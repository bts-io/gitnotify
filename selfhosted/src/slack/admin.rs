//! Operator tooling under `/admin/slack/` (cloud/src/slack/admin.ts): bearer `ADMIN_TOKEN`, compared in constant
//! time. `digests/run` queues a workspace's active schedules.
use axum::{
    Json,
    http::{HeaderMap, Method, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

use super::app::SlackApp;
use crate::shared::{
    audit::audit,
    digest::{DigestFailed, DigestTable, SpaceId, run_now},
};

/// The body limit of the admin routes.
pub const MAX_ADMIN_BODY: usize = 64 * 1024;

/// `/admin/slack/{rest}`. `app` None (Slack not configured) refuses as a missing token does.
pub async fn handle(
    app: Option<&SlackApp>,
    method: &Method,
    rest: &str,
    headers: &HeaderMap,
    body: &[u8],
) -> Response {
    let Some(app) = app else {
        return unauthorized();
    };
    let Some(token) = app.admin_token.as_deref() else {
        return unauthorized();
    };
    let given = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let given = given.strip_prefix("Bearer ").unwrap_or(given);
    if !crate::verify::same_secret(token, given) {
        return unauthorized();
    }
    if method == Method::POST && rest == "digests/run" {
        return match run(app, body).await {
            Ok(response) => response,
            Err(_) => {
                tracing::error!(msg = "admin", outcome = "error");
                (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
            }
        };
    }
    (StatusCode::NOT_FOUND, Json(json!({"error": "not found"}))).into_response()
}

async fn run(app: &SlackApp, body: &[u8]) -> Result<Response, DigestFailed> {
    let now = app.slack.clock.now_ms();
    let body: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let team = body["teamId"].as_str().filter(|team| {
        let bytes = team.as_bytes();
        (3..=31).contains(&bytes.len())
            && matches!(bytes[0], b'T' | b'E')
            && bytes[1..]
                .iter()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    });
    let Some(team) = team else {
        return Ok((
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "teamId is required"})),
        )
            .into_response());
    };
    let queued = run_now(
        &app.slack.db,
        &app.queue,
        DigestTable::Slack,
        SpaceId::Text(team),
        now,
    )
    .await?;
    audit(&app.slack.db, "admin", "digests.run", team, now).await?;
    Ok((StatusCode::ACCEPTED, Json(json!({"queued": queued}))).into_response())
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({"error": "unauthorized"})),
    )
        .into_response()
}
