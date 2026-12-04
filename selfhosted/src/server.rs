use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::http::{HeaderMap, Method, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, post};
use axum::{Json, Router, routing::get};
use serde::Serialize;
use serde_json::json;
use sqlx::SqlitePool;
use tokio::task::JoinHandle;

use crate::core::store::StoreError;
use crate::core::types::Intent;
use crate::discord::app::DiscordApp;
use crate::discord::client::Discord;
use crate::discord::connect::DiscordLink;
use crate::discord::{deliver, health};
use crate::ingest::entity::{DeliverIntent, Pipeline, handler};
use crate::ingest::entity::{unconfigured_deliverers, unconfigured_work};
use crate::ingest::github::{AccessHooks, PlatformAccess};
use crate::runtime::actor::{Actors, Deliverers};
use crate::runtime::clock::Clock;
use crate::runtime::queue::{Queue, RunWork, spawn_consumer};
use crate::runtime::scheduler::{self, Cron, Scheduler};
use crate::shared::connect::{LinkContext, LinkPlatform, Links};
use crate::slack::app::SlackApp;
use crate::slack::client::Slack;
use crate::slack::connect::SlackLink;
use crate::telegram::app::TelegramApp;
use crate::telegram::client::Telegram;
use crate::telegram::connect::TelegramLink;

/// What the HTTP handlers share.
#[derive(Clone)]
pub struct AppState {
    pub db: SqlitePool,
    pub clock: Clock,
    pub queue: Queue,
    /// `GITHUB_WEBHOOK_SECRET`. None answers the GitHub route with 503 (index.ts:56).
    pub github_webhook_secret: Option<String>,
    pub access: AccessHooks,
    /// GitHub sign-in for the connect and link web flow.
    pub links: Links,
    /// Discord's interactions, Event Webhooks and admin API. None answers the first two with 503 and the admin
    /// routes with 401.
    pub discord: Option<DiscordApp>,
    /// Slack's commands, interactivity, Events API, install flow and admin API. None answers the first three with
    /// 503, the install pages with 503 and the admin routes with 401.
    pub slack: Option<SlackApp>,
    /// Telegram's update webhook and admin API. None answers the webhook with 503 and the admin routes with 401.
    pub telegram: Option<TelegramApp>,
}

impl AppState {
    pub fn new(
        db: SqlitePool,
        clock: Clock,
        queue: Queue,
        github_webhook_secret: Option<String>,
    ) -> Self {
        Self {
            db,
            clock,
            queue,
            github_webhook_secret,
            access: AccessHooks::none(),
            links: Links::unconfigured(),
            discord: None,
            slack: None,
            telegram: None,
        }
    }

    pub fn with_access(self, access: AccessHooks) -> Self {
        Self { access, ..self }
    }

    pub fn with_links(self, links: Links) -> Self {
        Self { links, ..self }
    }

    pub fn with_discord(self, discord: DiscordApp) -> Self {
        Self {
            discord: Some(discord),
            ..self
        }
    }

    pub fn with_slack_app(self, slack: SlackApp) -> Self {
        Self {
            slack: Some(slack),
            ..self
        }
    }

    pub fn with_telegram_app(self, telegram: TelegramApp) -> Self {
        Self {
            telegram: Some(telegram),
            ..self
        }
    }

    fn link_context(&self) -> LinkContext {
        LinkContext {
            db: self.db.clone(),
            clock: self.clock.clone(),
            links: self.links.clone(),
        }
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/", get(root))
        .route("/health", get(health))
        .route(
            "/github",
            post(crate::ingest::github::webhook).fallback(not_found),
        )
        .route(
            "/discord/interactions",
            post(discord_interactions).fallback(not_found),
        )
        .route("/discord/events", post(discord_events).fallback(not_found))
        .route("/admin/discord/{*rest}", any(discord_admin))
        .route("/slack/commands", post(slack_commands).fallback(not_found))
        .route("/slack/events", post(slack_events).fallback(not_found))
        .route(
            "/slack/interactions",
            post(slack_interactions).fallback(not_found),
        )
        .route("/slack/install", get(slack_install).fallback(not_found))
        .route("/slack/oauth", get(slack_oauth).fallback(not_found))
        .route("/admin/slack/{*rest}", any(slack_admin))
        .route(
            "/telegram/webhook",
            post(telegram_webhook).fallback(not_found),
        )
        .route("/admin/telegram/{*rest}", any(telegram_admin))
        .route(
            "/connect/installed",
            get(connect_installed)
                .post(save_installed)
                .fallback(not_found),
        )
        .route("/oauth/github", any(oauth_github))
        .route(
            "/connect/{nonce}",
            get(link_start::<DiscordLink>)
                .post(link_save::<DiscordLink>)
                .fallback(not_found),
        )
        .route(
            "/connect/{nonce}/select",
            get(link_select::<DiscordLink>).fallback(not_found),
        )
        .route(
            "/slack/connect/{nonce}",
            get(link_start::<SlackLink>)
                .post(link_save::<SlackLink>)
                .fallback(not_found),
        )
        .route(
            "/slack/connect/{nonce}/select",
            get(link_select::<SlackLink>).fallback(not_found),
        )
        .route(
            "/telegram/connect/{nonce}",
            get(link_start::<TelegramLink>)
                .post(link_save::<TelegramLink>)
                .fallback(not_found),
        )
        .route(
            "/telegram/connect/{nonce}/select",
            get(link_select::<TelegramLink>).fallback(not_found),
        )
        .fallback(not_found)
        .with_state(state)
}

/// `GET {prefix}/connect/{nonce}`.
async fn link_start<T: LinkPlatform>(
    State(state): State<AppState>,
    Path(nonce): Path<String>,
) -> Response {
    crate::shared::connect::start::<T>(&state.link_context(), &nonce).await
}

/// `GET {prefix}/connect/{nonce}/select`.
async fn link_select<T: LinkPlatform>(
    State(state): State<AppState>,
    Path(nonce): Path<String>,
    headers: HeaderMap,
) -> Response {
    crate::shared::connect::select::<T>(&state.link_context(), &nonce, &headers).await
}

/// `POST {prefix}/connect/{nonce}`. A form over `MAX_FORM` answers 413 as the other bounded routes do.
async fn link_save<T: LinkPlatform>(
    State(state): State<AppState>,
    Path(nonce): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    save_form::<T>(&state, &nonce, &headers, body).await
}

async fn save_form<T: LinkPlatform>(
    state: &AppState,
    nonce: &str,
    headers: &HeaderMap,
    body: Body,
) -> Response {
    match axum::body::to_bytes(body, crate::shared::connect::MAX_FORM).await {
        Ok(bytes) => {
            crate::shared::connect::save::<T>(&state.link_context(), nonce, headers, &bytes).await
        }
        Err(_) => (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({"error": "payload too large"})),
        )
            .into_response(),
    }
}

/// `GET /connect/installed` (links.ts:11).
async fn connect_installed(State(state): State<AppState>, headers: HeaderMap) -> Response {
    crate::shared::connect::installed(&state.link_context(), &headers).await
}

/// `POST /connect/installed`: Discord's form post with the nonce `installed`, as Hono matches it.
async fn save_installed(State(state): State<AppState>, headers: HeaderMap, body: Body) -> Response {
    save_form::<DiscordLink>(&state, "installed", &headers, body).await
}

/// `/oauth/github`, every method (links.ts:39 and connect.ts:55).
async fn oauth_github(
    State(state): State<AppState>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let value = crate::shared::connect::query_value(uri.query(), "state");
    let platform = match crate::shared::link::link_platform(&state.db, &value).await {
        Ok(platform) => platform,
        Err(_) => {
            tracing::error!(msg = "oauth", outcome = "error");
            return (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response();
        }
    };
    let cx = state.link_context();
    match platform {
        Some(crate::shared::link::Platform::Slack) => {
            crate::shared::connect::callback::<SlackLink>(&cx, uri.query(), &headers).await
        }
        Some(crate::shared::link::Platform::Telegram) => {
            crate::shared::connect::callback::<TelegramLink>(&cx, uri.query(), &headers).await
        }
        _ if method == Method::GET || method == Method::HEAD => {
            crate::shared::connect::callback::<DiscordLink>(&cx, uri.query(), &headers).await
        }
        _ => not_found().await,
    }
}

/// The GitHub access hooks of the three integrations (index.ts:86 to 104), for `AppState::with_access`.
pub fn access_hooks(db: SqlitePool, clock: Clock) -> AccessHooks {
    AccessHooks {
        discord: PlatformAccess {
            apply_access: {
                let db = db.clone();
                let clock = clock.clone();
                Arc::new(move |change| {
                    let db = db.clone();
                    let clock = clock.clone();
                    Box::pin(async move {
                        let now = clock.now_ms();
                        crate::discord::store::apply_access_change(&db, &change, now).await
                    })
                })
            },
            remove_github_user: {
                let db = db.clone();
                let clock = clock.clone();
                Arc::new(move |id, login| {
                    let db = db.clone();
                    let clock = clock.clone();
                    Box::pin(async move {
                        let now = clock.now_ms();
                        crate::discord::store::remove_github_user(&db, id, &login, now).await
                    })
                })
            },
        },
        slack: PlatformAccess {
            apply_access: {
                let db = db.clone();
                let clock = clock.clone();
                Arc::new(move |change| {
                    let db = db.clone();
                    let clock = clock.clone();
                    Box::pin(async move {
                        let now = clock.now_ms();
                        crate::slack::store::apply_access_change(&db, &change, now).await
                    })
                })
            },
            remove_github_user: {
                let db = db.clone();
                let clock = clock.clone();
                Arc::new(move |id, login| {
                    let db = db.clone();
                    let clock = clock.clone();
                    Box::pin(async move {
                        let _now = clock.now_ms();
                        crate::slack::people::remove_github_user(&db, id, &login).await
                    })
                })
            },
        },
        telegram: PlatformAccess {
            apply_access: {
                let db = db.clone();
                let clock = clock.clone();
                Arc::new(move |change| {
                    let db = db.clone();
                    let clock = clock.clone();
                    Box::pin(async move {
                        let now = clock.now_ms();
                        crate::telegram::store::apply_access_change(&db, &change, now).await
                    })
                })
            },
            remove_github_user: {
                let db = db.clone();
                let clock = clock.clone();
                Arc::new(move |id, login| {
                    let db = db.clone();
                    let clock = clock.clone();
                    Box::pin(async move {
                        let _now = clock.now_ms();
                        crate::telegram::people::remove_github_user(&db, id, &login).await
                    })
                })
            },
        },
    }
}

/// `POST /discord/interactions` (index.ts:148): 64 KiB at most, then the signed interaction.
async fn discord_interactions(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Ok(bytes) = axum::body::to_bytes(body, crate::discord::interactions::MAX_BODY).await else {
        return payload_too_large();
    };
    match &state.discord {
        Some(app) => {
            crate::discord::interactions::handle_interaction(app, &state.links, &headers, &bytes)
                .await
        }
        None => not_configured(),
    }
}

/// `POST /discord/events` (index.ts:155): 64 KiB at most, then the signed event.
async fn discord_events(State(state): State<AppState>, headers: HeaderMap, body: Body) -> Response {
    let Ok(bytes) = axum::body::to_bytes(body, crate::discord::interactions::MAX_BODY).await else {
        return payload_too_large();
    };
    match &state.discord {
        Some(app) => crate::discord::events::handle_events(app, &headers, &bytes).await,
        None => not_configured(),
    }
}

/// `/admin/discord/*`, every method (index.ts:194).
async fn discord_admin(
    State(state): State<AppState>,
    method: Method,
    Path(rest): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Ok(bytes) = axum::body::to_bytes(body, crate::discord::admin::MAX_ADMIN_BODY).await else {
        return payload_too_large();
    };
    crate::discord::admin::handle(state.discord.as_ref(), &method, &rest, &headers, &bytes).await
}

/// `POST /slack/commands` (index.ts:162): 64 KiB at most, then the signed command.
async fn slack_commands(State(state): State<AppState>, headers: HeaderMap, body: Body) -> Response {
    let Ok(bytes) = axum::body::to_bytes(body, crate::slack::commands::MAX_BODY).await else {
        return payload_too_large();
    };
    match &state.slack {
        Some(app) => {
            crate::slack::commands::handle_command(app, &state.links, &headers, &bytes).await
        }
        None => not_configured(),
    }
}

/// `POST /slack/events` (index.ts:167): 64 KiB at most, then the signed event.
async fn slack_events(State(state): State<AppState>, headers: HeaderMap, body: Body) -> Response {
    let Ok(bytes) = axum::body::to_bytes(body, crate::slack::commands::MAX_BODY).await else {
        return payload_too_large();
    };
    match &state.slack {
        Some(app) => crate::slack::events::handle_events(app, &headers, &bytes).await,
        None => not_configured(),
    }
}

/// `POST /slack/interactions` (index.ts:172): 64 KiB at most, then the signed interaction.
async fn slack_interactions(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Ok(bytes) = axum::body::to_bytes(body, crate::slack::commands::MAX_BODY).await else {
        return payload_too_large();
    };
    match &state.slack {
        Some(app) => crate::slack::interactions::handle_interaction(app, &headers, &bytes).await,
        None => not_configured(),
    }
}

/// `GET /slack/install` (install.ts:28).
async fn slack_install(State(state): State<AppState>) -> Response {
    crate::slack::install::install(state.slack.as_ref()).await
}

/// `GET /slack/oauth` (install.ts:54).
async fn slack_oauth(State(state): State<AppState>, uri: Uri, headers: HeaderMap) -> Response {
    crate::slack::install::oauth(state.slack.as_ref(), uri.query(), &headers).await
}

/// `/admin/slack/*`, every method (index.ts:195).
async fn slack_admin(
    State(state): State<AppState>,
    method: Method,
    Path(rest): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Ok(bytes) = axum::body::to_bytes(body, crate::slack::admin::MAX_ADMIN_BODY).await else {
        return payload_too_large();
    };
    crate::slack::admin::handle(state.slack.as_ref(), &method, &rest, &headers, &bytes).await
}

/// `POST /telegram/webhook` (index.ts:178): 64 KiB at most, then the update behind its secret header.
async fn telegram_webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Ok(bytes) = axum::body::to_bytes(body, crate::telegram::webhook::MAX_BODY).await else {
        return payload_too_large();
    };
    match &state.telegram {
        Some(app) => {
            crate::telegram::webhook::handle_webhook(app, &state.links, &headers, &bytes).await
        }
        None => not_configured(),
    }
}

/// `/admin/telegram/*`, every method (index.ts:196).
async fn telegram_admin(
    State(state): State<AppState>,
    method: Method,
    Path(rest): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Ok(bytes) = axum::body::to_bytes(body, crate::telegram::admin::MAX_ADMIN_BODY).await else {
        return payload_too_large();
    };
    crate::telegram::admin::handle(state.telegram.as_ref(), &method, &rest, &headers, &bytes).await
}

fn payload_too_large() -> Response {
    (
        StatusCode::PAYLOAD_TOO_LARGE,
        Json(json!({"error": "payload too large"})),
    )
        .into_response()
}

/// interactions.ts:45 and events.ts:261: no public key.
fn not_configured() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"error": "not configured"})),
    )
        .into_response()
}

/// `GET /` (index.ts:44).
async fn root() -> Response {
    Json(json!({"service": "gitnotify", "ok": true})).into_response()
}

/// `app.notFound` (index.ts:198).
async fn not_found() -> Response {
    (StatusCode::NOT_FOUND, Json(json!({"error": "not found"}))).into_response()
}

/// The background half of the server: the queue consumer, the per-space actors and the scheduler.
pub struct Services {
    pub queue: Queue,
    pub actors: Actors,
    consumer: JoinHandle<()>,
    scheduler: JoinHandle<()>,
}

/// What the integrations plug into the runtime: one card deliverer per platform, the intent delivery across them,
/// and their share of the daily cron.
#[derive(Clone)]
pub struct Integrations {
    pub deliverers: Deliverers,
    pub deliver_intent: DeliverIntent,
    pub daily: Vec<scheduler::Job>,
    /// Their share of the quarter-hour cron: queueing the digests that are due (index.ts:231 to 238). Each is
    /// given the server's queue, so the consumer wakes for what it queues.
    pub quarter: Vec<QuarterJob>,
    /// Setup and repair jobs (Discord's, queue.ts:204), and the digest jobs (queue.ts:161 to 202).
    pub work: RunWork,
}

/// A quarter-hour job: the server's queue and the scheduled time (UTC ms).
pub type QuarterJob = Arc<dyn Fn(Queue, i64) -> crate::runtime::BoxFuture<()> + Send + Sync>;

/// Discord's deliverer, intent delivery and daily health check. Slack and Telegram stay unconfigured.
pub fn integrations(discord: Discord) -> Integrations {
    let deliverers = Deliverers {
        discord: deliver::deliverer(discord.clone()),
        ..unconfigured_deliverers()
    };
    let daily = vec![health::daily_job(discord.clone())];
    let discord_for_work = discord.clone();
    let deliver_intent: DeliverIntent = Arc::new(move |intent| {
        let discord = discord.clone();
        Box::pin(async move {
            deliver::deliver_intent(&discord, &intent)
                .await
                .map(|result| vec![result])
                .map_err(|_| ())
        })
    });
    Integrations {
        deliverers,
        deliver_intent,
        daily,
        quarter: Vec::new(),
        work: crate::discord::setup::work(discord_for_work),
    }
}

/// `start` with the integrations' daily jobs registered next to the purge.
pub async fn start_with(
    db: SqlitePool,
    clock: Clock,
    integrations: Integrations,
) -> Result<Services, StoreError> {
    let queue = Queue::new(db.clone(), clock.clone());
    queue.recover().await?;
    let actors = Actors::new(db.clone(), clock.clone(), integrations.deliverers);
    actors.resume().await?;
    let consumer = spawn_consumer(
        queue.clone(),
        handler(Pipeline {
            db: db.clone(),
            clock: clock.clone(),
            queue: queue.clone(),
            actors: actors.clone(),
            deliver_intent: integrations.deliver_intent,
            work: integrations.work,
        }),
    );
    let mut scheduler = Scheduler::new(clock).on(Cron::Daily, purge_job(db));
    for job in integrations.daily {
        scheduler = scheduler.on(Cron::Daily, job);
    }
    for job in integrations.quarter {
        let queue = queue.clone();
        scheduler = scheduler.on(
            Cron::QuarterHour,
            Arc::new(move |at| job(queue.clone(), at)),
        );
    }
    let scheduler = scheduler.spawn();
    Ok(Services {
        queue,
        actors,
        consumer,
        scheduler,
    })
}

/// Slack's deliverer, its intent delivery after the ones already in `integrations` (Discord's), its daily purge
/// after their daily jobs, and its setup and repair jobs next to theirs (queue.ts:149 to 152 and 210, index.ts:228).
pub fn with_slack(integrations: Integrations, slack: Slack) -> Integrations {
    let Integrations {
        mut deliverers,
        deliver_intent: before,
        mut daily,
        quarter,
        work,
    } = integrations;
    deliverers.slack = crate::slack::deliver::deliverer(slack.clone());
    daily.push(crate::slack::health::daily_job(slack.clone()));
    let work = crate::slack::setup::work(slack.clone(), work);
    let deliver_intent: DeliverIntent = Arc::new(move |intent: Intent| {
        let (before, slack) = (before.clone(), slack.clone());
        Box::pin(async move {
            let mut results = before(intent.clone()).await?;
            let slack_result = crate::slack::notify::deliver_intent(&slack, &intent)
                .await
                .map_err(|_| ())?;
            results.push(slack_result);
            Ok::<_, ()>(results)
        })
    });
    Integrations {
        deliverers,
        deliver_intent,
        daily,
        quarter,
        work,
    }
}

/// Telegram's deliverer, its intent delivery after the ones already in the integrations (Discord's, then Slack's),
/// its daily purge after their daily jobs, and its setup and repair jobs next to theirs (queue.ts:149 to 152 and
/// 210, index.ts:229).
pub fn with_telegram(integrations: Integrations, telegram: Telegram) -> Integrations {
    let Integrations {
        mut deliverers,
        deliver_intent: before,
        mut daily,
        quarter,
        work,
    } = integrations;
    deliverers.telegram = crate::telegram::deliver::deliverer(telegram.clone());
    daily.push(crate::telegram::health::daily_job(telegram.clone()));
    let work = crate::telegram::setup::work(telegram.clone(), work);
    let deliver_intent: DeliverIntent = Arc::new(move |intent: Intent| {
        let (before, telegram) = (before.clone(), telegram.clone());
        Box::pin(async move {
            let mut results = before(intent.clone()).await?;
            let telegram_result = crate::telegram::notify::deliver_intent(&telegram, &intent)
                .await
                .map_err(|_| ())?;
            results.push(telegram_result);
            Ok::<_, ()>(results)
        })
    });
    Integrations {
        deliverers,
        deliver_intent,
        daily,
        quarter,
        work,
    }
}

/// Recovers the queue and the actors, then starts the consumer and the scheduler.
pub async fn start(
    db: SqlitePool,
    clock: Clock,
    deliverers: Deliverers,
    deliver_intent: DeliverIntent,
) -> Result<Services, StoreError> {
    start_with(
        db,
        clock,
        Integrations {
            deliverers,
            deliver_intent,
            daily: Vec::new(),
            quarter: Vec::new(),
            work: unconfigured_work(),
        },
    )
    .await
}

fn purge_job(db: SqlitePool) -> scheduler::Job {
    Arc::new(move |at| {
        let db = db.clone();
        Box::pin(async move {
            if scheduler::purge(&db, at).await.is_err() {
                tracing::error!(msg = "purge", outcome = "error");
            }
        })
    })
}

impl Services {
    /// Stops the consumer, the scheduler and every space's task. Queued work and marks stay in the database.
    pub async fn shutdown(self) {
        self.consumer.abort();
        self.scheduler.abort();
        let _ = self.consumer.await;
        let _ = self.scheduler.await;
        self.actors.shutdown().await;
    }
}

#[derive(Serialize)]
struct Health {
    ok: bool,
    version: &'static str,
}

async fn health() -> Json<Health> {
    Json(Health {
        ok: true,
        version: crate::VERSION,
    })
}

pub async fn shutdown() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, to_bytes},
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    #[tokio::test]
    async fn health_returns_ok_and_crate_version() {
        let pool = crate::db::init("sqlite::memory:").await.unwrap();
        let queue = Queue::new(pool.clone(), Clock::System);
        let state = AppState::new(pool.clone(), Clock::System, queue, None);
        let response = router(state)
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["content-type"], "application/json");
        let body = to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            serde_json::json!({"ok": true, "version": crate::VERSION})
        );
        pool.close().await;
    }
}
