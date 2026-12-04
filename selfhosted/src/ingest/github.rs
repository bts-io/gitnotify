//! `POST /github`, as cloud/src/index.ts:51 to 144. Nothing is trusted until the signature over the raw bytes
//! verifies. Logs carry ids and outcomes only, never payload text.
use std::sync::Arc;

use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::json;

use crate::core::github::events;
use crate::core::installations::{AccessChange, on_authorization_event, on_installation_event};
use crate::core::route::route;
use crate::core::store::{StoreError, load_repo_settings, note_repo};
use crate::core::types::{IgnoredReason, Intent, Routed, safe_int};
use crate::runtime::BoxFuture;
use crate::runtime::queue::{
    FactJob, IntentJob, Job, Tag, entity_of, forget_delivery, record_delivery,
};
use crate::server::AppState;
use crate::shared::self_revokes::is_self_revoke;
use crate::verify::github::verify_signature;

/// The body limit of the GitHub route (index.ts:53).
pub const MAX_BODY: usize = 1024 * 1024;

pub type ApplyAccess =
    Arc<dyn Fn(AccessChange) -> BoxFuture<Result<i64, StoreError>> + Send + Sync>;
pub type RemoveGithubUser =
    Arc<dyn Fn(i64, String) -> BoxFuture<Result<i64, StoreError>> + Send + Sync>;

#[derive(Clone)]
pub struct PlatformAccess {
    pub apply_access: ApplyAccess,
    pub remove_github_user: RemoveGithubUser,
}

#[derive(Clone)]
pub struct AccessHooks {
    pub discord: PlatformAccess,
    pub slack: PlatformAccess,
    pub telegram: PlatformAccess,
}

impl AccessHooks {
    pub fn none() -> Self {
        let platform = PlatformAccess {
            apply_access: Arc::new(|_| Box::pin(async { Ok(0) })),
            remove_github_user: Arc::new(|_, _| Box::pin(async { Ok(0) })),
        };
        Self {
            discord: platform.clone(),
            slack: platform.clone(),
            telegram: platform,
        }
    }
}

/// The GitHub App's webhook.
pub async fn webhook(State(state): State<AppState>, headers: HeaderMap, body: Body) -> Response {
    match handle(state, headers, body).await {
        Ok(response) => response,
        Err(_) => internal_error(),
    }
}

fn reply(status: StatusCode, body: serde_json::Value) -> Response {
    (status, Json(body)).into_response()
}

fn internal_error() -> Response {
    tracing::error!(msg = "github", outcome = "error");
    (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

fn intent_kind(intent: &Intent) -> &'static str {
    match intent {
        Intent::ReviewRequested { .. } => "review_requested",
        Intent::ReviewResult { .. } => "review_result",
        Intent::IncidentOpened { .. } => "incident_opened",
        Intent::IncidentHanded { .. } => "incident_handed",
        Intent::IncidentResolved { .. } => "incident_resolved",
    }
}

async fn handle(state: AppState, headers: HeaderMap, body: Body) -> Result<Response, StoreError> {
    let now = state.clock.now_ms();
    if header(&headers, "content-length")
        .and_then(|s| s.parse::<u64>().ok())
        .is_some_and(|size| size > MAX_BODY as u64)
    {
        return Ok(reply(
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({"error": "payload too large"}),
        ));
    }
    let Some(secret) = state
        .github_webhook_secret
        .as_deref()
        .filter(|s| !s.is_empty())
    else {
        tracing::error!(msg = "github", outcome = "not-configured");
        return Ok(reply(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error": "not configured"}),
        ));
    };
    let Ok(raw) = axum::body::to_bytes(body, MAX_BODY).await else {
        return Ok(reply(
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({"error": "payload too large"}),
        ));
    };
    if verify_signature(secret, &raw, header(&headers, "x-hub-signature-256")).is_err() {
        tracing::warn!(msg = "github", outcome = "bad-signature");
        return Ok(reply(
            StatusCode::UNAUTHORIZED,
            json!({"error": "invalid signature"}),
        ));
    }
    let event = header(&headers, "x-github-event").unwrap_or("");
    let delivery = header(&headers, "x-github-delivery").unwrap_or("");
    if event == "ping" {
        tracing::info!(msg = "github", event, delivery, outcome = "pong");
        return Ok(reply(StatusCode::OK, json!({"ok": true})));
    }
    if delivery.is_empty() {
        return Ok(reply(
            StatusCode::BAD_REQUEST,
            json!({"error": "missing X-GitHub-Delivery"}),
        ));
    }
    let lossy = String::from_utf8_lossy(&raw);
    let text: &str = lossy.strip_prefix('\u{feff}').unwrap_or(&lossy);
    if serde_json::from_str::<serde::de::IgnoredAny>(text).is_err() {
        tracing::warn!(msg = "github", event, delivery, outcome = "bad-json");
        return Ok(reply(
            StatusCode::BAD_REQUEST,
            json!({"error": "invalid JSON"}),
        ));
    }
    let bytes = text.as_bytes();
    if matches!(event, "installation" | "installation_repositories") {
        let change = on_installation_event(&state.db, event, bytes, now).await?;
        let mut affected = (state.access.discord.apply_access)(change.clone()).await?;
        affected += (state.access.slack.apply_access)(change.clone()).await?;
        affected += (state.access.telegram.apply_access)(change.clone()).await?;
        let kind = match change {
            AccessChange::Removed { .. } => "removed",
            AccessChange::Suspended { .. } => "suspended",
            AccessChange::Unsuspended { .. } => "unsuspended",
            AccessChange::None { .. } => "none",
        };
        tracing::info!(
            msg = "github",
            event,
            delivery,
            outcome = format!("installation-{kind}"),
            affected
        );
        return Ok(reply(
            StatusCode::ACCEPTED,
            json!({"ok": true, "access": kind}),
        ));
    }
    if event == "github_app_authorization" {
        let revoked = on_authorization_event(bytes);
        let removed = if let Some(revoked) = &revoked {
            let id = revoked.github_user_id;
            if is_self_revoke(&state.db, id, now).await? {
                tracing::info!(
                    msg = "github",
                    event,
                    delivery,
                    outcome = "authorization-revoked-self"
                );
                return Ok(reply(StatusCode::ACCEPTED, json!({"ok": true})));
            }
            let mut removed =
                (state.access.discord.remove_github_user)(id, revoked.login.clone()).await?;
            removed += (state.access.slack.remove_github_user)(id, revoked.login.clone()).await?;
            removed +=
                (state.access.telegram.remove_github_user)(id, revoked.login.clone()).await?;
            removed
        } else {
            0
        };
        let outcome = if revoked.is_some() {
            "authorization-revoked"
        } else {
            "ignored"
        };
        tracing::info!(msg = "github", event, delivery, outcome, removed);
        return Ok(reply(StatusCode::ACCEPTED, json!({"ok": true})));
    }
    let repo_id = events::repository_of(bytes).and_then(|r| safe_int(r.repository.id));
    let settings = match repo_id {
        Some(id) => load_repo_settings(&state.db, id).await?,
        None => None,
    };
    let (repo, facts, intents) = match route(settings.as_ref(), event, bytes, delivery, now) {
        Routed::Ignored { repo, reason } => {
            let label = match reason {
                IgnoredReason::UntrackedRepository => "untracked-repository",
                IgnoredReason::Unhandled => "unhandled",
                IgnoredReason::Unparsed => "unparsed",
            };
            tracing::info!(msg = "github", event, delivery, repo = ?repo.as_ref().map(|r| r.id), outcome = "ignored", reason = label);
            return Ok(reply(
                StatusCode::ACCEPTED,
                json!({"ok": true, "ignored": reason}),
            ));
        }
        Routed::Work {
            repo,
            facts,
            intents,
        } => (repo, facts, intents),
    };
    note_repo(&state.db, &repo, now).await?;
    if !record_delivery(&state.db, delivery, now).await? {
        tracing::info!(
            msg = "github",
            event,
            delivery,
            repo = repo.id,
            outcome = "duplicate"
        );
        return Ok(reply(
            StatusCode::ACCEPTED,
            json!({"ok": true, "duplicate": true}),
        ));
    }
    let tag = Tag {
        delivery_id: delivery.into(),
        event: event.into(),
        repo: repo.full_name,
    };
    let jobs: Vec<Job> = facts
        .into_iter()
        .map(|fact| {
            Job::Fact(FactJob {
                tag: tag.clone(),
                fact,
            })
        })
        .chain(intents.into_iter().map(|intent| {
            Job::Intent(IntentJob {
                tag: tag.clone(),
                intent,
            })
        }))
        .collect();
    if state.queue.send_batch(&jobs).await.is_err() {
        forget_delivery(&state.db, delivery).await?;
        tracing::error!(
            msg = "github",
            event,
            delivery,
            repo = repo.id,
            outcome = "enqueue-failed"
        );
        return Ok(reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": "could not queue"}),
        ));
    }
    let targets: Vec<&str> = jobs
        .iter()
        .map(|job| match job {
            Job::Fact(_) => entity_of(job).expect("fact has an entity"),
            Job::Intent(job) => intent_kind(&job.intent),
            // Ingress only queues facts and intents.
            Job::Setup(_) => "setup",
            Job::Repair(_) => "repair",
            Job::SlackSetup(_) => "slack-setup",
            Job::SlackRepair(_) => "slack-repair",
            Job::TelegramSetup(_) => "telegram-setup",
            Job::TelegramRepair(_) => "telegram-repair",
            Job::Digest(_) => "digest",
            Job::SlackDigest(_) => "slack-digest",
            Job::TelegramDigest(_) => "telegram-digest",
        })
        .collect();
    tracing::info!(msg = "github", event, delivery, repo = repo.id, outcome = "queued", targets = ?targets);
    Ok(reply(
        StatusCode::ACCEPTED,
        json!({"ok": true, "queued": jobs.len()}),
    ))
}
