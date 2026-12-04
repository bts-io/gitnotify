//! Operator tooling under `/admin/telegram/` (cloud/src/telegram/admin.ts): bearer `ADMIN_TOKEN`, compared in
//! constant time. `POST webhook` registers this server's update webhook and the command list, `GET webhook` shows
//! Telegram's view of it. `POST digests/run` queues the group's active digest schedules.

use axum::http::{HeaderMap, Method};
use axum::response::Response;

use super::app::TelegramApp;

/// The body limit of the admin routes.
pub const MAX_ADMIN_BODY: usize = 64 * 1024;

/// admin.ts:28: the only updates Telegram sends (CLAUDE.md: never more).
pub const ALLOWED_UPDATES: [&str; 3] = ["message", "callback_query", "my_chat_member"];

/// admin.ts:10 what setMyCommands shows, in `COMMANDS` order.
pub const DESCRIPTIONS: [(&str, &str); 9] = [
    ("connect", "Connect GitHub repositories you administer"),
    ("setup", "A topic per repository, or this group"),
    ("status", "What GitNotify follows in this group"),
    ("repair", "Recreate missing topics"),
    ("link", "Link your GitHub account in this group"),
    ("notify", "Mention, private message or off"),
    ("digest", "Team digest here, or yours privately"),
    (
        "forget_me",
        "Remove your link and notification records here",
    ),
    ("help", "What GitNotify does and its commands"),
];

/// `/admin/telegram/{rest}`. `app` None (Telegram not configured) refuses as a missing token does.
pub async fn handle(
    app: Option<&TelegramApp>,
    method: &Method,
    rest: &str,
    headers: &HeaderMap,
    body: &[u8],
) -> Response {
    use super::api::bot_api;
    use axum::{Json, http::StatusCode, response::IntoResponse};
    use serde_json::{Value, json};
    let error = |status, text: &str| (status, Json(json!({"error":text}))).into_response();
    let Some(app) = app else {
        return error(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    let now = app.telegram.clock.now_ms();
    let Some(token) = app.admin_token.as_deref() else {
        return error(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    let given = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let given = given.strip_prefix("Bearer ").unwrap_or(given);
    if !crate::verify::same_secret(token, given) {
        return error(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    if method == Method::POST && rest == "digests/run" {
        use crate::shared::digest::{DigestTable, SpaceId, run_now};
        let chat = serde_json::from_slice::<Value>(body)
            .ok()
            .and_then(|v| v["chatId"].as_i64())
            .filter(|chat| *chat < 0);
        let Some(chat) = chat else {
            return error(StatusCode::BAD_REQUEST, "chatId is required");
        };
        let result = async {
            let queued = run_now(
                &app.telegram.db,
                &app.queue,
                DigestTable::Telegram,
                SpaceId::Int(chat),
                now,
            )
            .await?;
            crate::shared::audit::audit(
                &app.telegram.db,
                "admin",
                "digests.run",
                &chat.to_string(),
                now,
            )
            .await?;
            Ok::<_, crate::core::store::StoreError>(queued)
        }
        .await;
        return match result {
            Ok(queued) => (StatusCode::ACCEPTED, Json(json!({"queued": queued}))).into_response(),
            Err(_) => {
                tracing::error!(msg = "admin", outcome = "error");
                (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
            }
        };
    }
    let failed = |text: &str, description: Option<String>| {
        let mut body = json!({"error":text});
        if let Some(d) = description {
            body["description"] = json!(d);
        }
        (StatusCode::BAD_GATEWAY, Json(body)).into_response()
    };
    if method == Method::POST && rest == "webhook" {
        let (Some(_), Some(secret), Some(url)) = (
            &app.telegram.config.bot_token,
            &app.webhook_secret,
            &app.public_url,
        ) else {
            return error(StatusCode::SERVICE_UNAVAILABLE, "not configured");
        };
        let w=bot_api(&app.telegram,"setWebhook",&json!({"url":format!("{url}/telegram/webhook"),"secret_token":secret,"allowed_updates":ALLOWED_UPDATES})).await;
        if !w.ok {
            return failed("setWebhook failed", w.description);
        }
        let commands: Vec<_> = DESCRIPTIONS
            .iter()
            .map(|(command, description)| json!({"command":command,"description":description}))
            .collect();
        let c = bot_api(
            &app.telegram,
            "setMyCommands",
            &json!({"commands":commands}),
        )
        .await;
        if !c.ok {
            return failed("setMyCommands failed", c.description);
        }
        if crate::shared::audit::audit(&app.telegram.db, "admin", "telegram.webhook.set", url, now)
            .await
            .is_err()
        {
            tracing::error!(msg = "admin", outcome = "error");
            return (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response();
        }
        return Json(json!({"webhook":true,"commands":9})).into_response();
    }
    if method == Method::GET && rest == "webhook" {
        if app.telegram.config.bot_token.is_none() {
            return error(StatusCode::SERVICE_UNAVAILABLE, "not configured");
        }
        let i = bot_api(&app.telegram, "getWebhookInfo", &json!({})).await;
        if !i.ok {
            return failed("getWebhookInfo failed", i.description);
        }
        let mut info = json!({});
        for key in [
            "url",
            "pending_update_count",
            "last_error_date",
            "last_error_message",
            "allowed_updates",
        ] {
            if let Some(v) = i.result.as_ref().and_then(|v| v.get(key)) {
                info[key] = v.clone();
            }
        }
        return Json::<Value>(info).into_response();
    }
    error(StatusCode::NOT_FOUND, "not found")
}
