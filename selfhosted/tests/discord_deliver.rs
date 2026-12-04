//! Discord delivery end to end: a signed GitHub webhook through the router, the queue and the per-server actor on a
//! manual clock, out to a local fake of Discord that records every request. Held to the Worker's
//! cloud/tests/integration/delivery.test.ts, people.test.ts and scale.test.ts, and to the `discord/` render goldens.
mod support;

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use gitnotify::config::Config;
use gitnotify::core::store::{EntityState, load_entity};
use gitnotify::core::types::Intent;
use gitnotify::discord::client::{API_BASE, Discord, DiscordConfig, HTTP_TIMEOUT};
use gitnotify::discord::deliver::{deliver_intent, deliver_to_guild};
use gitnotify::discord::health::{
    CheckOptions, Checked, DAY, check_guilds, mark_removed, purge_removed, reactivate,
};
use gitnotify::discord::render::{RenderOptions, render_intent, render_pr};
use gitnotify::discord::rest::{
    MANAGE_WEBHOOKS, SETUP_PERMISSIONS, VIEW_CHANNEL, has, loading, missing,
};
use gitnotify::discord::send::{
    Posted, WebhookInfo, describe_webhook, edit_webhook_message, post_webhook, send_dm,
};
use gitnotify::discord::spinner::SPINNER_GIF;
use gitnotify::discord::store::{
    NewWebhook, Notify, Person, Route, RouteKind, ensure_guild, save_person, save_route,
    save_webhook,
};
use gitnotify::runtime::SendResult;
use gitnotify::runtime::clock::{Clock, ManualClock};
use gitnotify::runtime::queue::{IntentJob, Job, Tag};
use gitnotify::server::{AppState, Services, integrations, router, start_with};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use sqlx::SqlitePool;
use support::{NOW, eventually, memory_db, settle};
use tower::ServiceExt;

const SECRET: &str = "test-webhook-secret";
const BOT_TOKEN: &str = "test-bot-token";
const REPO_ID: i64 = 1_234_567_890;
const G1: &str = "100000000000000001";
const G2: &str = "100000000000000002";
const G3: &str = "100000000000000003";
const ARSH: i64 = 42_667_460;
const DM_UA: &str = "DiscordBot (https://api.gitnotify.app, 0.2.0)";
const BOT_UA: &str = "DiscordBot (https://api.gitnotify.app, 0.3.0)";

/// An obviously fake master key, made here: version 1, 32 bytes of 7.
fn master_key() -> String {
    format!("v1:{}", STANDARD.encode([7u8; 32]))
}

// ---------------------------------------------------------------------------------------------------------------
// Fake Discord: an axum server on 127.0.0.1 that records every request and answers from a responder.

#[derive(Debug, Clone)]
struct Call {
    method: String,
    path: String,
    query: Option<String>,
    body: Value,
    authorization: Option<String>,
    user_agent: Option<String>,
    content_type: Option<String>,
}

struct Reply {
    status: u16,
    body: Option<Value>,
    retry_after: Option<&'static str>,
    delay_ms: u64,
}

fn reply(status: u16, body: Value) -> Reply {
    Reply {
        status,
        body: Some(body),
        retry_after: None,
        delay_ms: 0,
    }
}

type Responder = Arc<dyn Fn(&Call, usize) -> Reply + Send + Sync>;

#[derive(Clone)]
struct Fake {
    base: String,
    calls: Arc<Mutex<Vec<Call>>>,
    respond: Arc<Mutex<Responder>>,
}

/// The default answer: a DM channel `dmc` for `/users/@me/channels`, else a message id `m-<n>` (n counts calls).
fn default_reply(call: &Call, n: usize) -> Reply {
    if call.path.ends_with("/users/@me/channels") {
        reply(200, json!({"id": "dmc"}))
    } else {
        reply(200, json!({"id": format!("m-{n}")}))
    }
}

impl Fake {
    async fn start() -> Fake {
        let calls: Arc<Mutex<Vec<Call>>> = Arc::default();
        let respond: Arc<Mutex<Responder>> = Arc::new(Mutex::new(Arc::new(default_reply)));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (c, r) = (calls.clone(), respond.clone());
        let app = Router::new().fallback(
            move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
                let (calls, respond) = (c.clone(), r.clone());
                async move {
                    let header = |n: &str| {
                        headers
                            .get(n)
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_string)
                    };
                    let call = Call {
                        method: method.to_string(),
                        path: uri.path().to_string(),
                        query: uri.query().map(str::to_string),
                        body: if body.is_empty() {
                            Value::Null
                        } else {
                            serde_json::from_slice(&body).unwrap_or_else(|_| {
                                Value::String(String::from_utf8_lossy(&body).into())
                            })
                        },
                        authorization: header("authorization"),
                        user_agent: header("user-agent"),
                        content_type: header("content-type"),
                    };
                    let n = {
                        let mut all = calls.lock().unwrap();
                        all.push(call.clone());
                        all.len()
                    };
                    let responder = respond.lock().unwrap().clone();
                    let answer = responder(&call, n);
                    if answer.delay_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(answer.delay_ms)).await;
                    }
                    let mut res: Response = match answer.body {
                        Some(b) => (StatusCode::from_u16(answer.status).unwrap(), axum::Json(b))
                            .into_response(),
                        None => StatusCode::from_u16(answer.status).unwrap().into_response(),
                    };
                    if let Some(after) = answer.retry_after {
                        res.headers_mut()
                            .insert("retry-after", after.parse().unwrap());
                    }
                    res
                }
            },
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Fake {
            base,
            calls,
            respond,
        }
    }

    fn api(&self) -> String {
        format!("{}/api/v10", self.base)
    }

    /// The webhook URL stored for a channel, as cloud/tests/integration/helpers.ts:21 `hook`.
    fn hook(&self, channel: &str) -> String {
        format!("{}/api/webhooks/{channel}/token-{channel}", self.base)
    }

    fn hook_path(channel: &str) -> String {
        format!("/api/webhooks/{channel}/token-{channel}")
    }

    fn respond(&self, f: impl Fn(&Call, usize) -> Reply + Send + Sync + 'static) {
        *self.respond.lock().unwrap() = Arc::new(f);
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    fn take(&self) -> Vec<Call> {
        std::mem::take(&mut *self.calls.lock().unwrap())
    }

    fn to(&self, channel: &str) -> Vec<Call> {
        let path = Self::hook_path(channel);
        self.calls()
            .into_iter()
            .filter(|c| c.path.starts_with(&path))
            .collect()
    }

    fn dm_opens(&self) -> Vec<Call> {
        self.calls()
            .into_iter()
            .filter(|c| c.path == "/api/v10/users/@me/channels")
            .collect()
    }
}

/// Every message body carries `allowed_mentions` with an empty `parse`, and names users only for `intended`.
fn assert_mentions_safe(calls: &[Call], intended: &[&str]) {
    for c in calls {
        if c.body.get("components").is_none() {
            continue;
        }
        let am = &c.body["allowed_mentions"];
        assert_eq!(am["parse"], json!([]), "{} {}: parse", c.method, c.path);
        match am.get("users") {
            None => {}
            Some(users) => {
                let users: Vec<&str> = users
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|u| u.as_str().unwrap())
                    .collect();
                assert_eq!(users.len(), 1, "one intended mention at most");
                assert!(intended.contains(&users[0]), "unintended mention {users:?}");
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Harness: the real server, queue, actors and Discord deliverer on a manual clock.

struct H {
    db: SqlitePool,
    manual: ManualClock,
    app: Router,
    services: Services,
    fake: Fake,
    discord: Discord,
}

fn config(fake: &Fake, interactive: bool, timeout: Duration) -> DiscordConfig {
    DiscordConfig {
        api_base: fake.api(),
        bot_token: Some(BOT_TOKEN.into()),
        application_id: Some("app-1".into()),
        master_key: Some(master_key()),
        interactive,
        timeout,
    }
}

async fn harness_with(interactive: bool) -> H {
    let db = memory_db().await;
    let (clock, manual) = Clock::manual(NOW);
    let fake = Fake::start().await;
    let discord = Discord::new(
        db.clone(),
        clock.clone(),
        config(&fake, interactive, Duration::from_secs(5)),
    );
    let services = start_with(db.clone(), clock.clone(), integrations(discord.clone()))
        .await
        .unwrap();
    let app = router(AppState::new(
        db.clone(),
        clock,
        services.queue.clone(),
        Some(SECRET.into()),
    ));
    // Let the scheduler read its start time before the clock moves.
    settle().await;
    H {
        db,
        manual,
        app,
        services,
        fake,
        discord,
    }
}

async fn harness() -> H {
    harness_with(false).await
}

fn golden(path: &str) -> Value {
    let file = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(format!("{path}.json"));
    serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
}

fn signature(body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(SECRET.as_bytes()).unwrap();
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

/// Posts a `core.route` golden's payload as a signed webhook, with its own delivery id.
async fn webhook(h: &H, case: &str, delivery: &str) {
    let c = golden(&format!("core/{case}"));
    let body = serde_json::to_vec(&c["input"]["payload"]).unwrap();
    let request = Request::builder()
        .method("POST")
        .uri("/github")
        .header("content-type", "application/json")
        .header("x-github-event", c["input"]["event"].as_str().unwrap())
        .header("x-github-delivery", delivery)
        .header("x-hub-signature-256", signature(&body))
        .body(Body::from(body))
        .unwrap();
    let response = h.app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let text = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    assert_eq!(status, StatusCode::ACCEPTED, "{case}: {text:?}");
}

/// The settings every `core.route` golden tracks (route-pr-opened's).
async fn seed_settings(db: &SqlitePool) {
    let s = &golden("core/route-pr-opened")["input"]["settings"];
    sqlx::query(
        "INSERT INTO repo_settings (repo_id, full_name, ci_path, deploy_path, sites, branches, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(s["repoId"].as_i64().unwrap())
    .bind(s["fullName"].as_str().unwrap())
    .bind(s["ciPath"].as_str())
    .bind(s["deployPath"].as_str())
    .bind(s["sites"].to_string())
    .bind(s["branches"].to_string())
    .bind(NOW)
    .execute(db)
    .await
    .unwrap();
}

/// A server following `REPO_ID` as cloud/tests/integration/helpers.ts:40 seedGuild: a webhook per channel, routes,
/// and linked people `(login, github id, discord user id, notify)`.
async fn seed_guild(
    h: &H,
    guild: &str,
    channels: &[(RouteKind, &str)],
    people: &[(&str, Option<i64>, &str, Notify)],
) {
    seed_guild_for(h, guild, REPO_ID, channels, people).await;
}

async fn seed_guild_for(
    h: &H,
    guild: &str,
    repo_id: i64,
    channels: &[(RouteKind, &str)],
    people: &[(&str, Option<i64>, &str, Notify)],
) {
    let key = master_key();
    ensure_guild(&h.db, guild, NOW).await.unwrap();
    for (kind, channel) in channels {
        save_webhook(
            &h.db,
            Some(&key),
            &NewWebhook {
                guild_id: guild.into(),
                channel_id: (*channel).into(),
                webhook_id: (*channel).into(),
                url: h.fake.hook(channel),
            },
            NOW,
        )
        .await
        .unwrap();
        save_route(
            &h.db,
            &Route {
                guild_id: guild.into(),
                repo_id,
                kind: *kind,
                channel_id: (*channel).into(),
            },
            NOW,
        )
        .await
        .unwrap();
    }
    for (login, id, user, notify) in people {
        save_person(
            &h.db,
            &Person {
                guild_id: guild.into(),
                discord_user_id: (*user).into(),
                github_login: (*login).into(),
                github_user_id: *id,
                notify: *notify,
            },
            NOW,
        )
        .await
        .unwrap();
    }
}

async fn count(db: &SqlitePool, sql: &str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(db).await.unwrap()
}

async fn busy(h: &H) -> bool {
    h.services.queue.pending().await.unwrap() > 0
        || count(&h.db, "SELECT COUNT(*) FROM runtime_marks").await > 0
}

/// Moves the clock in 500 ms steps until the queue and every space's marks are empty.
async fn flush(h: &H) {
    for _ in 0..80 {
        if !busy(h).await {
            settle().await;
            if !busy(h).await {
                return;
            }
        }
        h.manual.advance(500);
        settle().await;
    }
    panic!("the queue and the marks never emptied");
}

async fn stored_pr(db: &SqlitePool, key: &str) -> gitnotify::core::pr::PrState {
    match load_entity(db, key).await.unwrap().unwrap().state {
        EntityState::Pr(s) => s,
        EntityState::Run(_) => panic!("{key} is a run"),
    }
}

async fn message_row(db: &SqlitePool, entity: &str, channel: &str) -> Option<(String, i64)> {
    sqlx::query_as(
        "SELECT message_id, updated_at FROM discord_messages WHERE entity = ? AND channel_id = ?",
    )
    .bind(entity)
    .bind(channel)
    .fetch_optional(db)
    .await
    .unwrap()
}

fn pr_entity() -> String {
    format!("pr:{REPO_ID}:12")
}

fn edit_body(full: &Value) -> Value {
    json!({"components": full["components"], "allowed_mentions": full["allowed_mentions"]})
}

fn mentioned(full: &Value, user: &str) -> Value {
    let mut v = full.clone();
    v["allowed_mentions"] = json!({"parse": [], "users": [user]});
    v["components"][0]["components"]
        .as_array_mut()
        .unwrap()
        .insert(0, json!({"type": 10, "content": format!("<@{user}>")}));
    v
}

fn dm_people(h_people: &[&str]) -> RenderOptions {
    RenderOptions {
        interactive: false,
        people: h_people.iter().map(|s| s.to_string()).collect(),
    }
}

fn route_intent(case: &str) -> Intent {
    serde_json::from_value(golden(&format!("core/{case}"))["output"]["intents"][0].clone()).unwrap()
}

// ---------------------------------------------------------------------------------------------------------------
// Settings and helpers

#[test]
fn config_reads_the_discord_settings() {
    let config = Config::from_map([
        ("DISCORD_BOT_TOKEN", "fake-bot-tok3n"),
        ("DISCORD_APPLICATION_ID", "app-9"),
        ("GITNOTIFY_MASTER_KEY", "v1:ZmFrZQ=="),
        ("DISCORD_INTERACTIVE", "1"),
    ])
    .unwrap();
    assert_eq!(config.discord_bot_token.as_deref(), Some("fake-bot-tok3n"));
    assert_eq!(config.discord_application_id.as_deref(), Some("app-9"));
    assert_eq!(config.gitnotify_master_key.as_deref(), Some("v1:ZmFrZQ=="));
    assert!(config.discord_interactive);
    let printed = format!("{config:?}");
    assert!(!printed.contains("fake-bot-tok3n") && !printed.contains("ZmFrZQ"));

    let d = DiscordConfig::from_config(&config);
    assert_eq!(d.api_base, API_BASE);
    assert_eq!(d.api_base, "https://discord.com/api/v10");
    assert_eq!(d.timeout, HTTP_TIMEOUT);
    assert_eq!(d.bot_token.as_deref(), Some("fake-bot-tok3n"));
    assert_eq!(d.application_id.as_deref(), Some("app-9"));
    assert_eq!(d.master_key.as_deref(), Some("v1:ZmFrZQ=="));
    assert!(d.interactive);

    for (value, on) in [("true", false), ("", false), ("1", true), ("0", false)] {
        let c =
            Config::from_map([("DISCORD_INTERACTIVE", value), ("DISCORD_BOT_TOKEN", "")]).unwrap();
        assert_eq!(c.discord_interactive, on, "{value:?}");
        assert_eq!(c.discord_bot_token, None);
    }
}

#[test]
fn permissions_match_the_worker() {
    assert_eq!(SETUP_PERMISSIONS, 805_391_376);
    assert!(
        has(Some("8"), MANAGE_WEBHOOKS),
        "Administrator has everything"
    );
    assert!(has(Some("1024"), VIEW_CHANNEL));
    assert!(!has(Some("1024"), MANAGE_WEBHOOKS));
    assert!(!has(None, VIEW_CHANNEL));
    assert!(!has(Some("not a number"), VIEW_CHANNEL));
    assert!(has(Some("805391376"), SETUP_PERMISSIONS));
    assert_eq!(
        missing(Some("1024"), SETUP_PERMISSIONS),
        vec![
            "Manage Channels",
            "Manage Roles",
            "Manage Webhooks",
            "Send Messages",
            "Embed Links",
            "Read Message History"
        ]
    );
    assert_eq!(missing(Some("8"), SETUP_PERMISSIONS), Vec::<&str>::new());
    assert_eq!(missing(None, VIEW_CHANNEL), vec!["View Channel"]);
}

fn card() -> gitnotify::discord::message::DiscordMessage {
    let c = golden("discord/pr-open");
    let state = serde_json::from_value(c["input"]["state"].clone()).unwrap();
    render_pr(&state)
}

#[tokio::test]
async fn classify_reads_status_code_and_retry_after() {
    let h = harness().await;
    let url = h.fake.hook("cls");
    let answers: Vec<(Reply, SendResult)> = vec![
        (
            reply(429, json!({"retry_after": 1.5})),
            SendResult::Retry {
                status: 429,
                after: Some(1.5),
            },
        ),
        (
            Reply {
                status: 429,
                body: None,
                retry_after: Some("3"),
                delay_ms: 0,
            },
            SendResult::Retry {
                status: 429,
                after: Some(3.0),
            },
        ),
        (
            Reply {
                status: 429,
                body: None,
                retry_after: None,
                delay_ms: 0,
            },
            SendResult::Retry {
                status: 429,
                after: None,
            },
        ),
        (
            reply(503, json!({})),
            SendResult::Retry {
                status: 503,
                after: None,
            },
        ),
        (
            reply(404, json!({"code": 10008})),
            SendResult::Drop {
                status: 404,
                reason: "unknown-message".into(),
            },
        ),
        (
            reply(404, json!({"code": 10015})),
            SendResult::Drop {
                status: 404,
                reason: "unknown-webhook".into(),
            },
        ),
        (
            reply(403, json!({"code": 50007})),
            SendResult::Drop {
                status: 403,
                reason: "cannot-dm".into(),
            },
        ),
        (
            reply(400, json!({"message": "bad"})),
            SendResult::Drop {
                status: 400,
                reason: "rejected".into(),
            },
        ),
        (
            Reply {
                status: 204,
                body: None,
                retry_after: None,
                delay_ms: 0,
            },
            SendResult::Sent { status: 204 },
        ),
    ];
    let body = card();
    for (answer, expected) in answers {
        let answer = Arc::new(Mutex::new(Some(answer)));
        h.fake
            .respond(move |_, _| answer.lock().unwrap().take().unwrap());
        let got = edit_webhook_message(&h.discord.http, &url, "m-1", &body)
            .await
            .unwrap();
        assert_eq!(got, expected);
    }
    h.fake.respond(|_, _| reply(200, json!({"id": "m-77"})));
    assert_eq!(
        post_webhook(&h.discord.http, &url, &body).await.unwrap(),
        Posted {
            result: SendResult::Sent { status: 200 },
            message_id: Some("m-77".into()),
        }
    );
    h.fake.respond(|_, _| reply(200, json!({"id": 5})));
    assert_eq!(
        post_webhook(&h.discord.http, &url, &body)
            .await
            .unwrap()
            .message_id,
        None
    );
}

#[tokio::test]
async fn webhook_urls_are_built_like_the_worker() {
    let h = harness().await;
    let body = card();
    let full = serde_json::to_value(&body).unwrap();
    let base = h.fake.hook("u1");
    post_webhook(&h.discord.http, &base, &body).await.unwrap();
    post_webhook(
        &h.discord.http,
        &format!("{base}?thread_id=5&wait=false"),
        &body,
    )
    .await
    .unwrap();
    edit_webhook_message(
        &h.discord.http,
        &format!("{base}/?wait=true"),
        "m 1/2",
        &body,
    )
    .await
    .unwrap();
    gitnotify::discord::send::delete_webhook_message(&h.discord.http, &base, "m-9")
        .await
        .unwrap();
    let calls = h.fake.take();
    let shape: Vec<(&str, &str, Option<&str>)> = calls
        .iter()
        .map(|c| (c.method.as_str(), c.path.as_str(), c.query.as_deref()))
        .collect();
    assert_eq!(
        shape,
        vec![
            (
                "POST",
                "/api/webhooks/u1/token-u1",
                Some("with_components=true&wait=true")
            ),
            (
                "POST",
                "/api/webhooks/u1/token-u1",
                Some("thread_id=5&wait=true&with_components=true")
            ),
            (
                "PATCH",
                "/api/webhooks/u1/token-u1/messages/m%201%2F2",
                Some("with_components=true")
            ),
            ("DELETE", "/api/webhooks/u1/token-u1/messages/m-9", None),
        ]
    );
    assert_eq!(calls[0].body, full);
    assert_eq!(calls[2].body, edit_body(&full));
    assert_eq!(calls[3].body, Value::Null);
    for c in &calls[..3] {
        assert_eq!(c.content_type.as_deref(), Some("application/json"));
        assert_eq!(c.authorization, None, "a webhook's token is in its URL");
    }
}

#[tokio::test]
async fn describe_webhook_reads_its_ids() {
    let h = harness().await;
    let url = h.fake.hook("dw");
    h.fake.respond(|_, _| {
        reply(
            200,
            json!({"id": "w1", "guild_id": "g1", "channel_id": "c1", "application_id": null, "avatar": "av"}),
        )
    });
    assert_eq!(
        describe_webhook(&h.discord.http, &url).await.unwrap(),
        Some(WebhookInfo {
            id: "w1".into(),
            guild_id: "g1".into(),
            channel_id: "c1".into(),
            application_id: None,
            avatar: Some("av".into()),
        })
    );
    h.fake
        .respond(|_, _| reply(200, json!({"id": "w1", "channel_id": "c1"})));
    assert_eq!(describe_webhook(&h.discord.http, &url).await.unwrap(), None);
    h.fake.respond(|_, _| reply(404, json!({"code": 10015})));
    assert_eq!(describe_webhook(&h.discord.http, &url).await.unwrap(), None);
    assert!(h.fake.calls().iter().all(|c| c.method == "GET"));
}

#[tokio::test]
async fn a_dm_without_a_bot_token_is_dropped_and_a_bad_channel_retries() {
    let h = harness().await;
    let body = card();
    assert_eq!(
        send_dm(&h.discord.http, &h.fake.api(), None, "U1", &body)
            .await
            .unwrap(),
        SendResult::Drop {
            status: 0,
            reason: "missing-secret".into()
        }
    );
    assert_eq!(
        send_dm(&h.discord.http, &h.fake.api(), Some(""), "U1", &body)
            .await
            .unwrap(),
        SendResult::Drop {
            status: 0,
            reason: "missing-secret".into()
        }
    );
    assert!(h.fake.calls().is_empty());
    h.fake.respond(|_, _| reply(200, json!({"id": 12})));
    assert_eq!(
        send_dm(&h.discord.http, &h.fake.api(), Some(BOT_TOKEN), "U1", &body)
            .await
            .unwrap(),
        SendResult::Retry {
            status: 200,
            after: None
        }
    );
    assert_eq!(h.fake.calls().len(), 1);
}

#[tokio::test]
async fn a_stalled_discord_call_times_out() {
    let db = memory_db().await;
    let (clock, _manual) = Clock::manual(NOW);
    let fake = Fake::start().await;
    fake.respond(|_, _| Reply {
        status: 200,
        body: Some(json!({"id": "late"})),
        retry_after: None,
        delay_ms: 5_000,
    });
    let discord = Discord::new(db, clock, config(&fake, false, Duration::from_millis(200)));
    let started = Instant::now();
    assert!(
        post_webhook(&discord.http, &fake.hook("slow"), &card())
            .await
            .is_err()
    );
    assert!(started.elapsed() < Duration::from_secs(2));
}

// ---------------------------------------------------------------------------------------------------------------
// Cards: webhook in, queue, actor, Discord out (delivery.test.ts)

#[tokio::test]
async fn a_pr_card_is_posted_once_then_edited() {
    let h = harness().await;
    seed_settings(&h.db).await;
    seed_guild(&h, G1, &[(RouteKind::Activity, "g1-a")], &[]).await;
    webhook(&h, "route-pr-opened", "c1").await;
    flush(&h).await;
    let calls = h.fake.take();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].method, "POST");
    assert_eq!(calls[0].path, Fake::hook_path("g1-a"));
    assert_eq!(
        calls[0].query.as_deref(),
        Some("with_components=true&wait=true")
    );
    let expected = serde_json::to_value(render_pr(&stored_pr(&h.db, &pr_entity()).await)).unwrap();
    assert_eq!(calls[0].body, expected);
    let (id, posted_at) = message_row(&h.db, &pr_entity(), "g1-a").await.unwrap();
    assert_eq!(id, "m-1");

    webhook(&h, "route-pr-synchronize", "c2").await;
    flush(&h).await;
    let calls = h.fake.take();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].method, "PATCH");
    assert_eq!(
        calls[0].path,
        format!("{}/messages/m-1", Fake::hook_path("g1-a"))
    );
    assert_eq!(calls[0].query.as_deref(), Some("with_components=true"));
    let expected = serde_json::to_value(render_pr(&stored_pr(&h.db, &pr_entity()).await)).unwrap();
    assert_eq!(calls[0].body, edit_body(&expected));
    let (id, edited_at) = message_row(&h.db, &pr_entity(), "g1-a").await.unwrap();
    assert_eq!(id, "m-1");
    assert!(edited_at > posted_at, "an edit renews the card's retention");
    assert_mentions_safe(&calls, &[]);
}

#[tokio::test]
async fn two_servers_get_one_card_each_and_others_none() {
    let h = harness().await;
    seed_settings(&h.db).await;
    seed_guild(
        &h,
        G1,
        &[(RouteKind::Activity, "g1-a"), (RouteKind::Deploys, "g1-d")],
        &[],
    )
    .await;
    seed_guild(&h, G2, &[(RouteKind::Activity, "g2-a")], &[]).await;
    seed_guild(&h, G3, &[(RouteKind::Activity, "g3-a")], &[]).await;
    sqlx::query("UPDATE discord_routes SET paused = 1 WHERE guild_id = ?")
        .bind(G3)
        .execute(&h.db)
        .await
        .unwrap();
    seed_guild_for(
        &h,
        "100000000000000004",
        777,
        &[(RouteKind::Activity, "iso-a")],
        &[],
    )
    .await;
    webhook(&h, "route-pr-opened", "c3").await;
    flush(&h).await;
    let mut paths: Vec<String> = h.fake.calls().iter().map(|c| c.path.clone()).collect();
    paths.sort();
    assert_eq!(
        paths,
        vec![Fake::hook_path("g1-a"), Fake::hook_path("g2-a")]
    );
    assert_eq!(
        count(&h.db, "SELECT COUNT(*) FROM entities").await,
        1,
        "one core state"
    );
    assert_mentions_safe(&h.fake.calls(), &[]);
}

#[tokio::test]
async fn a_burst_is_coalesced_into_one_call_per_channel() {
    let h = harness().await;
    seed_settings(&h.db).await;
    seed_guild(&h, G1, &[(RouteKind::Activity, "g1-a")], &[]).await;
    webhook(&h, "route-pr-opened", "b1").await;
    webhook(&h, "route-pr-synchronize", "b2").await;
    webhook(&h, "route-pr-ready-for-review", "b3").await;
    flush(&h).await;
    let calls = h.fake.to("g1-a");
    assert_eq!(calls.len(), 1);
    let expected = serde_json::to_value(render_pr(&stored_pr(&h.db, &pr_entity()).await)).unwrap();
    assert_eq!(calls[0].body, expected, "the card shows the latest state");
}

#[tokio::test]
async fn a_deleted_card_is_posted_again() {
    let h = harness().await;
    seed_settings(&h.db).await;
    seed_guild(&h, G1, &[(RouteKind::Activity, "g1-a")], &[]).await;
    webhook(&h, "route-pr-opened", "r1").await;
    flush(&h).await;
    h.fake.take();
    h.fake.respond(|c, _| {
        if c.method == "PATCH" {
            reply(404, json!({"code": 10008}))
        } else {
            reply(200, json!({"id": "m-again"}))
        }
    });
    webhook(&h, "route-pr-reopened", "r2").await;
    flush(&h).await;
    let calls = h.fake.take();
    let methods: Vec<&str> = calls.iter().map(|c| c.method.as_str()).collect();
    assert_eq!(methods, vec!["PATCH", "POST"]);
    assert_eq!(
        calls[1].query.as_deref(),
        Some("with_components=true&wait=true")
    );
    let expected = serde_json::to_value(render_pr(&stored_pr(&h.db, &pr_entity()).await)).unwrap();
    assert_eq!(calls[1].body, expected);
    assert_eq!(
        message_row(&h.db, &pr_entity(), "g1-a").await.unwrap().0,
        "m-again"
    );
}

#[tokio::test]
async fn a_429_holds_the_server_until_retry_after_then_retries() {
    let h = harness().await;
    seed_settings(&h.db).await;
    seed_guild(&h, G1, &[(RouteKind::Activity, "g1-a")], &[]).await;
    webhook(&h, "route-pr-opened", "l1").await;
    flush(&h).await;
    h.fake.take();
    h.fake.respond(|c, n| {
        if c.method == "PATCH" {
            reply(429, json!({"retry_after": 2.2}))
        } else {
            default_reply(c, n)
        }
    });
    webhook(&h, "route-pr-synchronize", "l2").await;
    // The batch timeout, then the server's debounce.
    h.manual.advance(3_000);
    eventually("the consumer takes the batch", || async {
        h.services.queue.pending().await.unwrap() == 0
    })
    .await;
    h.manual.advance(1_000);
    eventually("the first edit is refused", || async {
        h.fake.calls().len() == 1
    })
    .await;
    // Held for retry_after: 2.2 s.
    h.manual.advance(2_199);
    settle().await;
    assert_eq!(h.fake.calls().len(), 1, "nothing before retry_after");
    h.fake.respond(default_reply);
    h.manual.advance(1);
    eventually("the edit is retried", || async {
        h.fake.calls().len() == 2
    })
    .await;
    let calls = h.fake.take();
    assert_eq!(calls[0].path, calls[1].path);
    assert_eq!(calls[1].method, "PATCH");
    flush(&h).await;
    assert!(h.fake.calls().is_empty());
    assert_eq!(h.services.queue.pending().await.unwrap(), 0);
    assert!(h.services.queue.dead_letters().await.unwrap().is_empty());
    let state = stored_pr(&h.db, &pr_entity()).await;
    let applied = serde_json::to_value(&state).unwrap()["applied"].clone();
    assert_eq!(
        applied
            .as_array()
            .unwrap()
            .iter()
            .filter(|a| a.as_str() == Some("l2"))
            .count(),
        1,
        "the fact is applied once"
    );
}

#[tokio::test]
async fn a_429_in_one_server_does_not_hold_up_another() {
    let h = harness().await;
    seed_settings(&h.db).await;
    seed_guild(&h, G1, &[(RouteKind::Activity, "g1-a")], &[]).await;
    seed_guild(&h, G2, &[(RouteKind::Activity, "g2-a")], &[]).await;
    h.fake.respond(|c, n| {
        if c.path.contains("g1-a") {
            reply(429, json!({"retry_after": 30}))
        } else {
            default_reply(c, n)
        }
    });
    webhook(&h, "route-pr-opened", "iso-1").await;
    h.manual.advance(3_000);
    eventually("the consumer takes the batch", || async {
        h.services.queue.pending().await.unwrap() == 0
    })
    .await;
    h.manual.advance(1_000);
    eventually("the second server gets its card", || async {
        message_row(&h.db, &pr_entity(), "g2-a").await.is_some()
    })
    .await;
    assert_eq!(h.fake.to("g2-a").len(), 1);
    assert_eq!(h.fake.to("g1-a").len(), 1);
    assert!(message_row(&h.db, &pr_entity(), "g1-a").await.is_none());
    assert_eq!(
        count(&h.db, "SELECT COUNT(*) FROM runtime_marks WHERE platform = 'discord' AND space = '100000000000000001'").await,
        1,
        "the held server keeps its card pending"
    );
}

#[tokio::test]
async fn a_removed_webhook_pauses_its_route_for_repair() {
    let h = harness().await;
    seed_settings(&h.db).await;
    seed_guild(&h, G1, &[(RouteKind::Activity, "g1-a")], &[]).await;
    h.fake.respond(|_, _| reply(404, json!({"code": 10015})));
    seed_entity_golden(&h, &pr_entity(), "discord/pr-open").await;
    assert_eq!(
        deliver_to_guild(&h.discord, G1, &pr_entity(), REPO_ID)
            .await
            .unwrap(),
        SendResult::Drop {
            status: 404,
            reason: "unknown-webhook".into()
        }
    );
    let row: (i64, i64) = sqlx::query_as(
        "SELECT paused, needs_repair FROM discord_routes WHERE guild_id = ? AND channel_id = 'g1-a'",
    )
    .bind(G1)
    .fetch_one(&h.db)
    .await
    .unwrap();
    assert_eq!(row, (1, 1));
    h.fake.take();
    webhook(&h, "route-pr-synchronize", "rw-2").await;
    flush(&h).await;
    assert!(
        h.fake.calls().is_empty(),
        "a paused route is not called again"
    );
}

#[tokio::test]
async fn a_route_without_a_webhook_is_dropped_without_a_call() {
    let h = harness().await;
    seed_guild(&h, G1, &[(RouteKind::Activity, "g1-a")], &[]).await;
    sqlx::query("DELETE FROM discord_webhooks")
        .execute(&h.db)
        .await
        .unwrap();
    seed_entity_golden(&h, &pr_entity(), "discord/pr-open").await;
    assert_eq!(
        deliver_to_guild(&h.discord, G1, &pr_entity(), REPO_ID)
            .await
            .unwrap(),
        SendResult::Drop {
            status: 0,
            reason: "no-webhook".into()
        }
    );
    assert!(h.fake.calls().is_empty());
    // No entity: nothing to draw, nothing called.
    assert_eq!(
        deliver_to_guild(&h.discord, G1, "pr:1:404", 1)
            .await
            .unwrap(),
        SendResult::Sent { status: 0 }
    );
    assert!(h.fake.calls().is_empty());
}

async fn seed_entity_golden(h: &H, key: &str, case: &str) {
    sqlx::query(
        "INSERT INTO entities (key, repo_id, state, updated_at, version) VALUES (?, ?, ?, ?, 1)",
    )
    .bind(key)
    .bind(REPO_ID)
    .bind(golden(case)["input"]["state"].to_string())
    .bind(NOW)
    .execute(&h.db)
    .await
    .unwrap();
}

#[tokio::test]
async fn golden_cards_go_out_exactly_as_rendered() {
    let h = harness_with(true).await;
    let people = ["Arsh1a", "h1n054ur", "mark", "dana", "eve", "frank"];
    let linked: Vec<(&str, Option<i64>, String, Notify)> = people
        .iter()
        .enumerate()
        .map(|(i, l)| (*l, None, format!("u{}", i + 1), Notify::Dm))
        .collect();
    let linked: Vec<(&str, Option<i64>, &str, Notify)> = linked
        .iter()
        .map(|(l, id, u, n)| (*l, *id, u.as_str(), *n))
        .collect();
    seed_guild(
        &h,
        G1,
        &[(RouteKind::Activity, "g1-a"), (RouteKind::Deploys, "g1-d")],
        &linked,
    )
    .await;
    seed_entity_golden(&h, &pr_entity(), "discord/pr-open").await;
    let run = format!("run:{REPO_ID}:555:1");
    seed_entity_golden(&h, &run, "discord/run-ci-incident-interactive").await;
    for (entity, channel, case) in [
        (pr_entity(), "g1-a", "discord/pr-open"),
        (run.clone(), "g1-d", "discord/run-ci-incident-interactive"),
    ] {
        assert_eq!(
            deliver_to_guild(&h.discord, G1, &entity, REPO_ID)
                .await
                .unwrap(),
            SendResult::Sent { status: 200 }
        );
        let calls = h.fake.take();
        assert_eq!(calls.len(), 1, "{case}");
        assert_eq!(calls[0].path, Fake::hook_path(channel), "{case}");
        let fixture = golden(case);
        let expected = if case == "discord/run-ci-incident-interactive" {
            let state = serde_json::from_value(fixture["input"]["state"].clone()).unwrap();
            let mut options: RenderOptions =
                serde_json::from_value(fixture["input"]["options"].clone()).unwrap();
            // SQLite returns linked people in github_login byte order.
            options.people.sort();
            serde_json::to_value(gitnotify::discord::render::render_run(&state, &options).unwrap())
                .unwrap()
        } else {
            fixture["output"].clone()
        };
        assert_eq!(calls[0].body, expected, "{case}");
    }
}

#[tokio::test]
async fn a_hidden_run_takes_its_card_down() {
    let h = harness().await;
    seed_guild(&h, G1, &[(RouteKind::Deploys, "g1-d")], &[]).await;
    let run = format!("run:{REPO_ID}:555:1");
    seed_entity_golden(&h, &run, "discord/run-skipped-hidden").await;
    sqlx::query(
        "INSERT INTO discord_messages (entity, channel_id, guild_id, message_id, updated_at) VALUES (?, 'g1-d', ?, 'old-msg', 0)",
    )
    .bind(&run)
    .bind(G1)
    .execute(&h.db)
    .await
    .unwrap();
    assert_eq!(
        deliver_to_guild(&h.discord, G1, &run, REPO_ID)
            .await
            .unwrap(),
        SendResult::Sent { status: 0 }
    );
    let calls = h.fake.take();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].method, "DELETE");
    assert_eq!(
        calls[0].path,
        format!("{}/messages/old-msg", Fake::hook_path("g1-d"))
    );
    assert_eq!(calls[0].query, None);
    assert!(message_row(&h.db, &run, "g1-d").await.is_none());
    deliver_to_guild(&h.discord, G1, &run, REPO_ID)
        .await
        .unwrap();
    assert!(h.fake.calls().is_empty(), "never posted while hidden");
}

// ---------------------------------------------------------------------------------------------------------------
// Intents: linked people only (delivery.test.ts:234, people.test.ts:137)

#[tokio::test]
async fn a_review_request_dms_the_linked_reviewer_once_across_servers() {
    let h = harness().await;
    seed_settings(&h.db).await;
    let arsh = ("Arsh1a", Some(ARSH), "U-arsh", Notify::Dm);
    seed_guild(
        &h,
        G1,
        &[(RouteKind::Activity, "g1-a")],
        &[("h1n054ur", None, "U-h", Notify::Dm), arsh],
    )
    .await;
    seed_guild(&h, G2, &[(RouteKind::Activity, "g2-a")], &[arsh]).await;
    // A server that does not follow the repository, where the reviewer is also linked: must not matter.
    seed_guild_for(
        &h,
        "400000000000000004",
        888,
        &[(RouteKind::Activity, "other-a")],
        &[arsh],
    )
    .await;
    webhook(
        &h,
        "route-pr-review-requested-user",
        "delivery-pr-review-requested-user",
    )
    .await;
    flush(&h).await;

    let opens = h.fake.dm_opens();
    assert_eq!(opens.len(), 1, "one DM across both servers");
    assert_eq!(opens[0].method, "POST");
    assert_eq!(opens[0].body, json!({"recipient_id": "U-arsh"}));
    assert_eq!(
        opens[0].authorization.as_deref(),
        Some("Bot test-bot-token")
    );
    assert_eq!(opens[0].user_agent.as_deref(), Some(DM_UA));
    let sends: Vec<Call> = h
        .fake
        .calls()
        .into_iter()
        .filter(|c| c.path == "/api/v10/channels/dmc/messages")
        .collect();
    assert_eq!(sends.len(), 1);
    assert_eq!(
        sends[0].authorization.as_deref(),
        Some("Bot test-bot-token")
    );
    let intent = route_intent("route-pr-review-requested-user");
    // The intent's card for the first following server's people, in discord user id order (U-arsh, U-h).
    let expected =
        serde_json::to_value(render_intent(&intent, &dm_people(&["Arsh1a", "h1n054ur"]))).unwrap();
    assert_eq!(sends[0].body, expected);
    assert!(h.fake.to("other-a").is_empty());
    assert_eq!(
        count(&h.db, "SELECT COUNT(*) FROM sends WHERE delivery_id = 'delivery-pr-review-requested-user:review:Arsh1a' AND target = 'dm:U-arsh'").await,
        1
    );
    assert_mentions_safe(&h.fake.calls(), &[]);

    // Again (a redelivered intent): already sent, nobody messaged twice.
    h.fake.take();
    h.services
        .queue
        .send(&Job::Intent(IntentJob {
            tag: Tag {
                delivery_id: "delivery-pr-review-requested-user".into(),
                event: "pull_request".into(),
                repo: "Northwind-Co-Software/shipyard".into(),
            },
            intent,
        }))
        .await
        .unwrap();
    flush(&h).await;
    assert!(h.fake.calls().is_empty());
}

#[tokio::test]
async fn a_mention_pings_only_that_person_in_the_repository_channel() {
    let h = harness().await;
    seed_settings(&h.db).await;
    seed_guild(
        &h,
        G1,
        &[(RouteKind::Activity, "g1-a"), (RouteKind::Deploys, "g1-d")],
        &[("Arsh1a", Some(ARSH), "U-arsh", Notify::Mention)],
    )
    .await;
    let intent = route_intent("route-pr-review-requested-user");
    let job = |delivery: &str| {
        Job::Intent(IntentJob {
            tag: Tag {
                delivery_id: delivery.into(),
                event: "pull_request".into(),
                repo: "Northwind-Co-Software/shipyard".into(),
            },
            intent: intent.clone(),
        })
    };
    h.services.queue.send(&job("pref-1")).await.unwrap();
    flush(&h).await;
    let calls = h.fake.take();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].method, "POST");
    assert_eq!(
        calls[0].path,
        Fake::hook_path("g1-a"),
        "reviews go to the activity channel"
    );
    assert_eq!(
        calls[0].query.as_deref(),
        Some("with_components=true&wait=true")
    );
    let card = serde_json::to_value(render_intent(&intent, &dm_people(&["Arsh1a"]))).unwrap();
    assert_eq!(calls[0].body, mentioned(&card, "U-arsh"));
    assert_mentions_safe(&calls, &["U-arsh"]);
    assert_eq!(
        count(
            &h.db,
            &format!("SELECT COUNT(*) FROM sends WHERE target = 'mention:{G1}:U-arsh'")
        )
        .await,
        1
    );

    // The same mention is never sent twice.
    h.services.queue.send(&job("pref-1")).await.unwrap();
    flush(&h).await;
    assert!(h.fake.take().is_empty());

    // Off: nothing at all.
    sqlx::query("UPDATE discord_people SET notify = 'off'")
        .execute(&h.db)
        .await
        .unwrap();
    let mut other = intent.clone();
    if let Intent::ReviewRequested { key, .. } = &mut other {
        *key = "pref-3:review:Arsh1a".into();
    }
    h.services
        .queue
        .send(&Job::Intent(IntentJob {
            tag: Tag {
                delivery_id: "pref-3".into(),
                event: "pull_request".into(),
                repo: "Northwind-Co-Software/shipyard".into(),
            },
            intent: other,
        }))
        .await
        .unwrap();
    flush(&h).await;
    assert!(h.fake.take().is_empty());
}

#[tokio::test]
async fn an_unlinked_person_is_never_messaged_and_50007_is_not_retried() {
    let h = harness().await;
    seed_settings(&h.db).await;
    seed_guild(
        &h,
        G1,
        &[(RouteKind::Activity, "g1-a")],
        &[("h1n054ur", None, "U-h", Notify::Dm)],
    )
    .await;
    webhook(&h, "route-pr-review-requested-user", "u-1").await;
    flush(&h).await;
    assert!(h.fake.dm_opens().is_empty(), "Arsh1a is linked nowhere");
    assert_eq!(h.fake.calls().len(), 1, "only the card");
    assert!(h.services.queue.dead_letters().await.unwrap().is_empty());

    // Linked, but Discord refuses the DM for good.
    h.fake.take();
    seed_guild(&h, G1, &[], &[("Arsh1a", Some(ARSH), "U-arsh", Notify::Dm)]).await;
    h.fake.respond(|_, _| reply(403, json!({"code": 50007})));
    h.services
        .queue
        .send(&Job::Intent(IntentJob {
            tag: Tag {
                delivery_id: "u-2".into(),
                event: "pull_request".into(),
                repo: "Northwind-Co-Software/shipyard".into(),
            },
            intent: route_intent("route-pr-review-requested-user"),
        }))
        .await
        .unwrap();
    flush(&h).await;
    assert_eq!(h.fake.dm_opens().len(), 1);
    h.manual.advance(10 * 60 * 1000);
    settle().await;
    assert_eq!(h.fake.calls().len(), 1, "not retried");
    assert_eq!(h.services.queue.pending().await.unwrap(), 0);
    assert_eq!(count(&h.db, "SELECT COUNT(*) FROM sends").await, 0);
}

#[tokio::test]
async fn an_incident_mention_uses_the_deploys_channel_else_any_route_of_the_server() {
    let h = harness_with(true).await;
    let intent: Intent = serde_json::from_value(
        golden("discord/intent-incident-opened-owner-interactive")["input"]["intent"].clone(),
    )
    .unwrap();
    let (login, id) = match &intent {
        Intent::IncidentOpened { to, .. } => (to.login.clone(), to.id),
        _ => panic!("an incident intent"),
    };
    seed_guild(
        &h,
        G1,
        &[(RouteKind::Activity, "g1-a"), (RouteKind::Deploys, "g1-d")],
        &[(&login, id, "U1", Notify::Mention)],
    )
    .await;
    seed_guild(
        &h,
        G2,
        &[(RouteKind::Activity, "g2-a")],
        &[(&login, id, "U2", Notify::Mention)],
    )
    .await;
    assert_eq!(
        deliver_intent(&h.discord, &intent).await.unwrap(),
        SendResult::Sent { status: 200 }
    );
    let calls = h.fake.take();
    let paths: Vec<&str> = calls.iter().map(|c| c.path.as_str()).collect();
    assert_eq!(
        paths,
        vec![Fake::hook_path("g1-d"), Fake::hook_path("g2-a")]
    );
    let options = RenderOptions {
        interactive: true,
        people: vec![login.clone()],
    };
    let card = serde_json::to_value(render_intent(&intent, &options)).unwrap();
    assert_eq!(calls[0].body, mentioned(&card, "U1"));
    assert_eq!(calls[1].body, mentioned(&card, "U2"));
    assert_mentions_safe(&calls[..1], &["U1"]);
    assert_mentions_safe(&calls[1..], &["U2"]);
}

#[tokio::test]
async fn an_intent_retry_wins_with_the_longest_wait() {
    let h = harness().await;
    let intent = route_intent("route-pr-review-requested-user");
    seed_guild(
        &h,
        G1,
        &[(RouteKind::Activity, "g1-a")],
        &[("Arsh1a", Some(ARSH), "U1", Notify::Mention)],
    )
    .await;
    seed_guild(
        &h,
        G2,
        &[(RouteKind::Activity, "g2-a")],
        &[("Arsh1a", Some(ARSH), "U2", Notify::Mention)],
    )
    .await;
    let script: Arc<Mutex<VecDeque<Reply>>> = Arc::new(Mutex::new(VecDeque::from([
        reply(429, json!({"retry_after": 1.5})),
        reply(429, json!({"retry_after": 4})),
    ])));
    h.fake
        .respond(move |_, _| script.lock().unwrap().pop_front().unwrap());
    assert_eq!(
        deliver_intent(&h.discord, &intent).await.unwrap(),
        SendResult::Retry {
            status: 429,
            after: Some(4.0)
        }
    );
    assert_eq!(count(&h.db, "SELECT COUNT(*) FROM sends").await, 0);
}

// ---------------------------------------------------------------------------------------------------------------
// Health: servers that removed GitNotify (scale.test.ts:94)

async fn guild_row(db: &SqlitePool, guild: &str) -> (String, Option<i64>, Option<i64>) {
    sqlx::query_as("SELECT status, removed_at, checked_at FROM discord_guilds WHERE guild_id = ?")
        .bind(guild)
        .fetch_one(db)
        .await
        .unwrap()
}

async fn seed_health_guild(
    db: &SqlitePool,
    guild: &str,
    status: &str,
    removed_at: Option<i64>,
    checked_at: i64,
) {
    sqlx::query(
        "INSERT INTO discord_guilds (guild_id, status, created_at, removed_at, checked_at) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(guild)
    .bind(status)
    .bind(NOW - 100 * DAY)
    .bind(removed_at)
    .bind(checked_at)
    .execute(db)
    .await
    .unwrap();
    for (kind, needs_repair) in [("activity", 0), ("deploys", 1)] {
        sqlx::query(
            "INSERT INTO discord_routes (guild_id, repo_id, kind, channel_id, created_at, needs_repair) VALUES (?, 1, ?, ?, ?, ?)",
        )
        .bind(guild)
        .bind(kind)
        .bind(format!("{guild}-{kind}"))
        .bind(NOW)
        .bind(needs_repair)
        .execute(db)
        .await
        .unwrap();
    }
}

/// A row for `guild` in every table `purgeRemoved` clears (health.ts:80 to 93).
async fn seed_everything(db: &SqlitePool, guild: &str) {
    for sql in [
        "INSERT INTO discord_webhooks (channel_id, guild_id, webhook_id, url_ciphertext, url_iv, key_version, created_at) VALUES ('ch-' || ?1, ?1, 'w', 'x', 'y', 1, 0)",
        "INSERT INTO discord_messages (entity, channel_id, guild_id, message_id, updated_at) VALUES ('pr:1:1', 'ch-' || ?1, ?1, 'm', 0)",
        "INSERT INTO discord_people (guild_id, discord_user_id, github_login, created_at) VALUES (?1, 'u', 'l', 0)",
        "INSERT INTO discord_layouts (guild_id, repo_id, layout, category_id, created_at) VALUES (?1, 1, 'repo', 'cat', 0)",
        "INSERT INTO discord_guild_repos (guild_id, repo_id, installation_id, full_name, connected_by_discord, connected_by_github, created_at) VALUES (?1, 1, 1, 'o/r', 'u', 1, 0)",
        "INSERT INTO setup_sessions (id, guild_id, discord_user_id, created_at, expires_at) VALUES ('s-' || ?1, ?1, 'u', 0, 0)",
        "INSERT INTO discord_digests (guild_id, kind, via, tz, times, created_at, updated_at) VALUES (?1, 'team', 'channel', 'UTC', '[]', 0, 0)",
        "INSERT INTO discord_email_relays (guild_id, secret_ciphertext, secret_iv, key_version, created_at, updated_at) VALUES (?1, 'x', 'y', 1, 0, 0)",
        "INSERT INTO link_sessions (nonce, platform, space_id, user_id, created_at, expires_at) VALUES ('d-' || ?1, 'discord', ?1, 'u', 0, 0)",
        "INSERT INTO link_sessions (nonce, platform, space_id, user_id, created_at, expires_at) VALUES ('s-' || ?1, 'slack', ?1, 'u', 0, 0)",
    ] {
        sqlx::query(sql).bind(guild).execute(db).await.unwrap();
    }
}

async fn rows_for(db: &SqlitePool, guild: &str) -> Vec<(String, i64)> {
    let mut out = Vec::new();
    for t in [
        "discord_routes",
        "discord_webhooks",
        "discord_messages",
        "discord_people",
        "discord_layouts",
        "discord_guild_repos",
        "setup_sessions",
        "discord_digests",
        "discord_email_relays",
        "discord_guilds",
    ] {
        let n: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {t} WHERE guild_id = ?"))
            .bind(guild)
            .fetch_one(db)
            .await
            .unwrap();
        out.push((t.to_string(), n));
    }
    for p in ["discord", "slack"] {
        let n: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM link_sessions WHERE platform = ? AND space_id = ?",
        )
        .bind(p)
        .bind(guild)
        .fetch_one(db)
        .await
        .unwrap();
        out.push((format!("link_sessions:{p}"), n));
    }
    out
}

async fn audits(db: &SqlitePool) -> Vec<(i64, String, String, String)> {
    sqlx::query_as("SELECT at, actor, action, subject FROM audit ORDER BY id")
        .fetch_all(db)
        .await
        .unwrap()
}

#[tokio::test]
async fn check_guilds_marks_removed_servers_reactivates_and_purges_after_30_days() {
    let h = harness().await;
    let (a, b, c, d) = (
        "700000000000000001",
        "700000000000000002",
        "700000000000000003",
        "700000000000000004",
    );
    seed_health_guild(&h.db, a, "active", None, 1).await;
    seed_health_guild(&h.db, b, "active", None, 2).await;
    seed_health_guild(&h.db, c, "active", None, 3).await;
    seed_health_guild(&h.db, d, "removed", Some(NOW - 10 * DAY), 0).await;
    seed_everything(&h.db, b).await;
    h.fake.respond(move |call, _| {
        if call.path.ends_with(a) {
            reply(404, json!({"code": 10004}))
        } else if call.path.ends_with(b) {
            reply(403, json!({"code": 50001}))
        } else {
            reply(200, json!({"id": "x"}))
        }
    });
    let out = check_guilds(&h.discord, &CheckOptions::default())
        .await
        .unwrap();
    assert_eq!(
        out,
        Checked {
            checked: 3,
            removed: vec![a.to_string(), b.to_string()]
        }
    );
    let calls = h.fake.take();
    let paths: Vec<String> = calls.iter().map(|c| c.path.clone()).collect();
    assert_eq!(
        paths,
        [a, b, c].map(|g| format!("/api/v10/guilds/{g}")).to_vec()
    );
    for call in &calls {
        assert_eq!(call.method, "GET");
        assert_eq!(call.authorization.as_deref(), Some("Bot test-bot-token"));
        assert_eq!(call.user_agent.as_deref(), Some(BOT_UA));
        assert_eq!(call.content_type.as_deref(), Some("application/json"));
    }
    assert_eq!(
        guild_row(&h.db, a).await,
        ("removed".into(), Some(NOW), Some(NOW))
    );
    assert_eq!(
        guild_row(&h.db, b).await,
        ("removed".into(), Some(NOW), Some(NOW))
    );
    assert_eq!(
        guild_row(&h.db, c).await,
        ("active".into(), None, Some(NOW))
    );
    assert_eq!(
        guild_row(&h.db, d).await,
        ("removed".into(), Some(NOW - 10 * DAY), Some(0))
    );
    assert_eq!(
        count(
            &h.db,
            &format!("SELECT COUNT(*) FROM discord_routes WHERE guild_id = '{a}' AND paused = 1")
        )
        .await,
        2
    );
    assert_eq!(
        audits(&h.db).await,
        vec![
            (NOW, "health".into(), "guild.removed".into(), a.into()),
            (NOW, "health".into(), "guild.removed".into(), b.into()),
        ]
    );

    // One server only.
    check_guilds(
        &h.discord,
        &CheckOptions {
            limit: None,
            guild_id: Some(c.into()),
        },
    )
    .await
    .unwrap();
    assert_eq!(h.fake.take().len(), 1);

    // Re-added: routes resume, except the one waiting for repair.
    assert!(reactivate(&h.db, a, NOW).await.unwrap());
    assert_eq!(guild_row(&h.db, a).await.0, "active");
    assert_eq!(guild_row(&h.db, a).await.1, None);
    let paused: Vec<(String, i64)> =
        sqlx::query_as("SELECT kind, paused FROM discord_routes WHERE guild_id = ? ORDER BY kind")
            .bind(a)
            .fetch_all(&h.db)
            .await
            .unwrap();
    assert_eq!(paused, vec![("activity".into(), 0), ("deploys".into(), 1)]);
    assert!(
        !reactivate(&h.db, c, NOW).await.unwrap(),
        "only a removed server"
    );
    assert_eq!(
        audits(&h.db).await.last().unwrap(),
        &(
            NOW,
            "discord".to_string(),
            "guild.reactivated".to_string(),
            a.to_string()
        )
    );

    // Removed more than 30 days ago: everything about it goes. D (10 days) stays.
    mark_removed(&h.db, b, NOW - 31 * DAY).await.unwrap();
    assert_eq!(purge_removed(&h.db, NOW).await.unwrap(), 1);
    let left = rows_for(&h.db, b).await;
    assert!(
        left.iter()
            .all(|(t, n)| *n == 0 || t == "link_sessions:slack"),
        "{left:?}"
    );
    assert!(left.contains(&("link_sessions:slack".into(), 1)));
    assert_eq!(guild_row(&h.db, d).await.0, "removed");
    assert_eq!(
        audits(&h.db).await.last().unwrap(),
        &(
            NOW,
            "purge".to_string(),
            "guild.deleted".to_string(),
            b.to_string()
        )
    );
}

#[tokio::test]
async fn check_guilds_stops_when_discord_asks_to_slow_down() {
    let h = harness().await;
    let (a, b) = ("710000000000000001", "710000000000000002");
    seed_health_guild(&h.db, a, "active", None, 1).await;
    seed_health_guild(&h.db, b, "active", None, 2).await;

    h.fake
        .respond(|_, _| reply(429, json!({"retry_after": 10})));
    assert_eq!(
        check_guilds(&h.discord, &CheckOptions::default())
            .await
            .unwrap(),
        Checked::default()
    );
    assert_eq!(h.fake.take().len(), 1, "the rest wait for the next run");

    h.fake.respond(|_, _| reply(502, json!({})));
    assert_eq!(
        check_guilds(&h.discord, &CheckOptions::default())
            .await
            .unwrap(),
        Checked::default()
    );
    assert_eq!(h.fake.take().len(), 1);

    // A short wait is taken in place, then the same call again.
    h.fake.respond(|call, n| {
        if n == 1 {
            reply(429, json!({"retry_after": 0.05}))
        } else {
            reply(200, json!({"id": call.path.clone()}))
        }
    });
    let out = check_guilds(&h.discord, &CheckOptions::default())
        .await
        .unwrap();
    assert_eq!(out.checked, 2);
    let paths: Vec<String> = h.fake.take().into_iter().map(|c| c.path).collect();
    assert_eq!(
        paths,
        vec![
            format!("/api/v10/guilds/{a}"),
            format!("/api/v10/guilds/{a}"),
            format!("/api/v10/guilds/{b}")
        ]
    );
}

#[tokio::test]
async fn the_daily_cron_checks_servers_then_purges_removed_ones() {
    let h = harness().await;
    let (gone, old) = ("720000000000000001", "720000000000000002");
    seed_health_guild(&h.db, gone, "active", None, 1).await;
    seed_health_guild(&h.db, old, "removed", Some(NOW - 40 * DAY), 0).await;
    h.fake.respond(|_, _| reply(404, json!({"code": 10004})));
    // NOW is 12:00 UTC: the next daily fire is 03:17 the day after.
    h.manual.advance(15 * 60 * 60 * 1000 + 17 * 60 * 1000 - 1);
    settle().await;
    assert!(h.fake.calls().is_empty());
    h.manual.advance(1);
    eventually("the removed server is purged", || async {
        count(
            &h.db,
            &format!("SELECT COUNT(*) FROM discord_guilds WHERE guild_id = '{old}'"),
        )
        .await
            == 0
    })
    .await;
    eventually("the gone server is marked", || async {
        guild_row(&h.db, gone).await.0 == "removed"
    })
    .await;
    assert_eq!(h.fake.calls().len(), 1);
}

// ---------------------------------------------------------------------------------------------------------------
// The loading spinner (rest.ts:101)

#[tokio::test]
async fn loading_finds_or_uploads_the_spinner_once() {
    let h = harness().await;
    h.fake.respond(|call, _| {
        if call.method == "GET" {
            reply(200, json!({"items": [{"id": "e0", "name": "other"}]}))
        } else {
            reply(200, json!({"id": "e1"}))
        }
    });
    assert_eq!(loading(&h.discord).await, "<a:gitnotify_loading:e1>");
    let calls = h.fake.take();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].path, "/api/v10/applications/app-1/emojis");
    assert_eq!(calls[1].method, "POST");
    assert_eq!(calls[1].path, "/api/v10/applications/app-1/emojis");
    assert_eq!(
        calls[1].body,
        json!({"name": "gitnotify_loading", "image": SPINNER_GIF})
    );
    assert_eq!(loading(&h.discord).await, "<a:gitnotify_loading:e1>");
    assert!(h.fake.calls().is_empty(), "found once per process");

    let h = harness().await;
    h.fake.respond(|_, _| reply(500, json!({})));
    assert_eq!(loading(&h.discord).await, "\u{23f3}");
    h.fake.respond(|_, _| {
        reply(
            200,
            json!({"items": [{"id": "e9", "name": "gitnotify_loading"}]}),
        )
    });
    assert_eq!(loading(&h.discord).await, "<a:gitnotify_loading:e9>");
    assert_eq!(
        h.fake.calls().len(),
        2,
        "a failure is not cached, a find uploads nothing"
    );
}

/// Captures what the fmt subscriber writes, for the no-payload-in-logs check.
#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Logs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

thread_local! {
    static CAPTURE: std::cell::RefCell<Option<Logs>> = const { std::cell::RefCell::new(None) };
}

/// Writes into this thread's capture, or nowhere when the thread has none.
struct ThreadLogs;

impl std::io::Write for ThreadLogs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        CAPTURE.with(|c| {
            if let Some(logs) = c.borrow_mut().as_mut() {
                std::io::Write::write_all(logs, buf)?;
            }
            Ok(buf.len())
        })
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for ThreadLogs {
    type Writer = ThreadLogs;
    fn make_writer(&'a self) -> ThreadLogs {
        ThreadLogs
    }
}

#[tokio::test]
async fn delivery_logs_hold_ids_and_outcomes_never_payload_text() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        tracing_subscriber::fmt()
            .with_writer(ThreadLogs)
            .with_ansi(false)
            .with_env_filter("gitnotify=trace")
            .init();
    });
    let logs = Logs::default();
    CAPTURE.with(|c| *c.borrow_mut() = Some(logs.clone()));
    let h = harness().await;
    seed_settings(&h.db).await;
    seed_guild(
        &h,
        G1,
        &[(RouteKind::Activity, "log-a")],
        &[("Arsh1a", Some(ARSH), "U-arsh", Notify::Dm)],
    )
    .await;
    webhook(&h, "route-pr-review-requested-user", "log-delivery").await;
    flush(&h).await;
    assert_eq!(h.fake.to("log-a").len(), 1, "the card was delivered");
    assert_eq!(h.fake.dm_opens().len(), 1, "the DM was delivered");
    assert!(
        h.fake
            .calls()
            .iter()
            .any(|c| c.path == "/api/v10/channels/dmc/messages")
    );
    let text = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert!(text.contains("card"), "the card log was captured");
    assert!(text.contains("intent"), "the intent log was captured");
    for forbidden in [
        "Add the billing page",
        "Long description that must never reach logs.",
        "Arsh1a",
        "h1n054ur",
        BOT_TOKEN,
        SECRET,
        "token-log-a",
        &h.fake.hook("log-a"),
        &master_key(),
    ] {
        assert!(
            !text.contains(forbidden),
            "payload text or a secret reached the log"
        );
    }
    h.services.shutdown().await;
    h.db.close().await;
    CAPTURE.with(|c| *c.borrow_mut() = None);
}
