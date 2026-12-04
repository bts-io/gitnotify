//! Telegram delivery end to end: a signed GitHub webhook through the router, the queue and the per-group actor on a
//! manual clock, out to a local fake of the Bot API that records every call. Held to the Worker's
//! cloud/tests/integration/telegram-cards.test.ts, telegram-people.test.ts (intents, holds, purge),
//! cloud/tests/unit/telegram-api.test.ts, telegram-names.test.ts, telegram-intents.test.ts (`telegramMention`)
//! and the `telegram/` render goldens.
mod support;

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::http::{HeaderMap, Request, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use gitnotify::config::Config;
use gitnotify::core::store::{EntityState, load_entity};
use gitnotify::core::types::{Intent, Person as GithubPerson};
use gitnotify::ingest::entity::{DeliverIntent, unconfigured_deliverers};
use gitnotify::runtime::SendResult;
use gitnotify::runtime::actor::{CardTarget, Deliverers, Platform};
use gitnotify::runtime::clock::{Clock, ManualClock};
use gitnotify::runtime::queue::{IntentJob, Job, Tag};
use gitnotify::server::{AppState, Services, router, start};
use gitnotify::telegram::api::{TelegramResult, bot_user_id, telegram_api};
use gitnotify::telegram::cards::{MAX_TEXT, TelegramMessage};
use gitnotify::telegram::client::{API_BASE, HTTP_TIMEOUT, Telegram, TelegramConfig};
use gitnotify::telegram::deliver::{deliver_to_group, deliverer};
use gitnotify::telegram::health::{DAY, daily_job, purge_removed_groups};
use gitnotify::telegram::intents::render_telegram_intent;
use gitnotify::telegram::names::{MAX_TOPIC_NAME, RouteKind, TOPIC_COLORS, topic_gone, topic_name};
use gitnotify::telegram::notify::{deliver_intent, telegram_mention};
use gitnotify::telegram::people::{
    Notify, Person, is_telegram_user_id, people_in, person_for, save_person,
};
use gitnotify::telegram::render::{TelegramRenderOptions, render_telegram_pr, render_telegram_run};
use gitnotify::telegram::store::{
    NewRoute, Route, forget_message, mark_route_for_repair, message_for, routes_for_repo,
    save_message, save_route,
};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use sqlx::SqlitePool;
use support::{NOW, eventually, memory_db, settle};
use tower::ServiceExt;

const SECRET: &str = "test-webhook-secret";
/// An obviously fake bot token, made here (the shape `<bot id>:<secret>`). Never a real one.
const BOT_TOKEN: &str = "123456789:fake-telegram-test-token";
const REPO_ID: i64 = 1_234_567_890;
const G1: i64 = -1_001_000_000_301;
const G2: i64 = -1_001_000_000_302;
const G3: i64 = -1_001_000_000_303;
const HANI: i64 = 5_000_000_001;
const OTHER: i64 = 5_000_000_002;
const ARSH: i64 = 42_667_460;
/// U+2060, the word joiner `html()` puts after every `@`.
const WJ: char = '\u{2060}';

// ---------------------------------------------------------------------------------------------------------------
// Fake Telegram: an axum server on 127.0.0.1 that records every Bot API call and answers from a responder.

#[derive(Debug, Clone)]
struct Call {
    /// The request path, `/bot<token>/<method>` for a Bot API call.
    path: String,
    token: String,
    method: String,
    /// The JSON body as sent, parsed with its key order.
    body: Value,
    raw: String,
    content_type: Option<String>,
}

struct Reply {
    status: u16,
    body: Option<Value>,
    /// A body that is not JSON.
    raw: Option<&'static str>,
    delay_ms: u64,
}

fn reply(status: u16, body: Value) -> Reply {
    Reply {
        status,
        body: Some(body),
        raw: None,
        delay_ms: 0,
    }
}

/// telegram-cards.test.ts:52 refuse.
fn refuse(code: u16, description: &str) -> Reply {
    reply(
        code,
        json!({"ok": false, "error_code": code, "description": description}),
    )
}

fn limited(after: i64) -> Reply {
    reply(
        429,
        json!({
            "ok": false,
            "error_code": 429,
            "description": format!("Too Many Requests: retry after {after}"),
            "parameters": {"retry_after": after},
        }),
    )
}

fn raw(status: u16, text: &'static str) -> Reply {
    Reply {
        status,
        body: None,
        raw: Some(text),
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

/// telegram-cards.test.ts:41 tgOk: a post gets a fresh message id `5000 + n` (n counts calls), an edit and a delete
/// succeed.
fn default_reply(call: &Call, n: usize) -> Reply {
    match call.method.as_str() {
        "sendMessage" => reply(
            200,
            json!({"ok": true, "result": {"message_id": 5000 + n as i64, "chat": {"id": call.body["chat_id"]}}}),
        ),
        "editMessageText" => reply(
            200,
            json!({"ok": true, "result": {"message_id": call.body["message_id"], "chat": {"id": call.body["chat_id"]}}}),
        ),
        "deleteMessage" => reply(200, json!({"ok": true, "result": true})),
        _ => refuse(404, "Not Found: method not found"),
    }
}

impl Fake {
    async fn start() -> Fake {
        let calls: Arc<Mutex<Vec<Call>>> = Arc::default();
        let respond: Arc<Mutex<Responder>> = Arc::new(Mutex::new(Arc::new(default_reply)));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (c, r) = (calls.clone(), respond.clone());
        let app = Router::new().fallback(move |uri: Uri, headers: HeaderMap, body: Bytes| {
            let (calls, respond) = (c.clone(), r.clone());
            async move {
                let path = uri.path().to_string();
                let (token, method) = path
                    .strip_prefix("/bot")
                    .and_then(|rest| rest.rsplit_once('/'))
                    .map(|(t, m)| (t.to_string(), m.to_string()))
                    .unwrap_or_default();
                let raw = String::from_utf8_lossy(&body).to_string();
                let call = Call {
                    path,
                    token,
                    method,
                    body: serde_json::from_str(&raw).unwrap_or(Value::Null),
                    raw,
                    content_type: headers
                        .get("content-type")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string),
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
                let status = StatusCode::from_u16(answer.status).unwrap();
                let res: Response = match (answer.body, answer.raw) {
                    (_, Some(raw)) => (status, raw).into_response(),
                    (Some(b), None) => (status, axum::Json(b)).into_response(),
                    (None, None) => status.into_response(),
                };
                res
            }
        });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Fake {
            base,
            calls,
            respond,
        }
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

    fn methods(&self) -> Vec<String> {
        self.calls().into_iter().map(|c| c.method).collect()
    }

    fn sends(&self) -> Vec<Call> {
        self.calls()
            .into_iter()
            .filter(|c| c.method == "sendMessage")
            .collect()
    }

    fn sends_to(&self, chat: i64) -> Vec<Call> {
        self.sends()
            .into_iter()
            .filter(|c| c.body["chat_id"] == chat)
            .collect()
    }
}

/// The keys of a call's JSON body, in the order they were sent.
fn keys(call: &Call) -> Vec<String> {
    call.body
        .as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default()
}

fn text(call: &Call) -> String {
    call.body["text"].as_str().unwrap_or_default().to_string()
}

fn mention_link(user: i64) -> String {
    format!("<a href=\"tg://user?id={user}\">")
}

/// What the Worker sends on every call: the bot token only in the path, a JSON body, HTML parse mode and link
/// previews off on every post and edit, the text within 4,096 UTF-16 units, a word joiner after every `@`, and a
/// `tg://user?id=` link only as the first line of an intended mention into a group (never in a private message).
fn assert_calls_safe(calls: &[Call], intended: &[i64]) {
    for c in calls {
        let what = format!("{} {}", c.method, c.body["chat_id"]);
        assert_eq!(c.token, BOT_TOKEN, "{what}");
        assert_eq!(c.path, format!("/bot{BOT_TOKEN}/{}", c.method), "{what}");
        assert_eq!(
            c.content_type.as_deref(),
            Some("application/json"),
            "{what}"
        );
        assert!(!c.raw.contains(BOT_TOKEN), "{what}: the token in the body");
        if c.method == "sendMessage" || c.method == "editMessageText" {
            assert_eq!(c.body["parse_mode"], "HTML", "{what}");
            assert_eq!(
                c.body["link_preview_options"],
                json!({"is_disabled": true}),
                "{what}"
            );
            let t = text(c);
            assert!(t.encode_utf16().count() <= MAX_TEXT, "{what}: too long");
            let chars: Vec<char> = t.chars().collect();
            for (i, ch) in chars.iter().enumerate() {
                if *ch == '@' {
                    assert_eq!(chars.get(i + 1), Some(&WJ), "{what}: a bare @ in {t:?}");
                }
            }
            let links = t.matches("tg://").count();
            if links > 0 {
                assert_eq!(links, 1, "{what}: more than one tg:// link");
                assert!(
                    c.body["chat_id"].as_i64().unwrap() < 0,
                    "{what}: a mention link in a private message"
                );
                let ok = intended.iter().any(|u| {
                    t.starts_with(&mention_link(*u)) && t.lines().next().unwrap().ends_with("</a>")
                });
                assert!(ok, "{what}: an unintended mention in {t:?}");
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Harness: the real server, queue, actors and Telegram deliverer on a manual clock. Discord and Slack stay
// unconfigured, so it compiles without the Slack row.

struct H {
    db: SqlitePool,
    manual: ManualClock,
    clock: Clock,
    app: Router,
    services: Services,
    fake: Fake,
    telegram: Telegram,
}

fn config(fake: &Fake, timeout: Duration) -> TelegramConfig {
    TelegramConfig {
        api_base: fake.base.clone(),
        bot_token: Some(BOT_TOKEN.into()),
        timeout,
    }
}

/// Telegram's intent delivery alone, as `server::with_telegram` adds it after Discord's and Slack's (part 6).
fn telegram_intents(telegram: Telegram) -> DeliverIntent {
    Arc::new(move |intent: Intent| {
        let t = telegram.clone();
        Box::pin(async move {
            deliver_intent(&t, &intent)
                .await
                .map(|r| vec![r])
                .map_err(|_| ())
        })
    })
}

async fn harness() -> H {
    let db = memory_db().await;
    let (clock, manual) = Clock::manual(NOW);
    let fake = Fake::start().await;
    let telegram = Telegram::new(
        db.clone(),
        clock.clone(),
        config(&fake, Duration::from_secs(5)),
    );
    let deliverers = Deliverers {
        telegram: deliverer(telegram.clone()),
        ..unconfigured_deliverers()
    };
    let services = start(
        db.clone(),
        clock.clone(),
        deliverers,
        telegram_intents(telegram.clone()),
    )
    .await
    .unwrap();
    let app = router(AppState::new(
        db.clone(),
        clock.clone(),
        services.queue.clone(),
        Some(SECRET.into()),
    ));
    settle().await;
    H {
        db,
        manual,
        clock,
        app,
        services,
        fake,
        telegram,
    }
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

/// telegram-helpers.ts:167 seedGroup: a supergroup with forum topics, `status` and `removed_at` as given.
async fn seed_group(db: &SqlitePool, chat: i64, status: &str, removed_at: Option<i64>) {
    sqlx::query(
        "INSERT OR REPLACE INTO telegram_groups (chat_id, type, title, is_forum, status, bot_status, can_manage_topics,
           member_date, migrated_from, added_at, removed_at, created_at, updated_at)
         VALUES (?, 'supergroup', 'Test group', 1, ?, 'administrator', 1, 0, NULL, ?, ?, ?, ?)",
    )
    .bind(chat)
    .bind(status)
    .bind(NOW)
    .bind(removed_at)
    .bind(NOW)
    .bind(NOW)
    .execute(db)
    .await
    .unwrap();
}

/// telegram-cards.test.ts:86 follow: an active group when new, then its routes (a thread id is a topic, None the
/// group itself).
async fn follow(h: &H, chat: i64, repo_id: i64, routes: &[(RouteKind, Option<i64>)]) {
    let known: Option<i64> = sqlx::query_scalar("SELECT 1 FROM telegram_groups WHERE chat_id = ?")
        .bind(chat)
        .fetch_optional(&h.db)
        .await
        .unwrap();
    if known.is_none() {
        seed_group(&h.db, chat, "active", None).await;
    }
    for (kind, thread) in routes {
        save_route(
            &h.db,
            &NewRoute {
                chat_id: chat,
                repo_id,
                kind: *kind,
                thread_id: *thread,
                created_by: HANI,
            },
            NOW,
        )
        .await
        .unwrap();
    }
}

async fn link(h: &H, chat: i64, user: i64, login: &str, id: Option<i64>, notify: Notify) {
    save_person(
        &h.db,
        &Person {
            chat_id: chat,
            telegram_user_id: user,
            github_login: login.into(),
            github_user_id: id,
            notify,
        },
        NOW,
    )
    .await
    .unwrap();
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
    for _ in 0..100 {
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

/// The batch timeout, then waits until the consumer has marked every following group.
async fn consume(h: &H) {
    h.manual.advance(3_000);
    eventually("the consumer takes the batch", || async {
        h.services.queue.pending().await.unwrap() == 0
    })
    .await;
}

async fn stored_pr(db: &SqlitePool, key: &str) -> gitnotify::core::pr::PrState {
    match load_entity(db, key).await.unwrap().unwrap().state {
        EntityState::Pr(s) => s,
        EntityState::Run(_) => panic!("{key} is a run"),
    }
}

async fn message_row(db: &SqlitePool, chat: i64, entity: &str, thread: i64) -> Option<(i64, i64)> {
    sqlx::query_as(
        "SELECT message_id, updated_at FROM telegram_messages WHERE chat_id = ? AND entity = ? AND thread_id = ?",
    )
    .bind(chat)
    .bind(entity)
    .bind(thread)
    .fetch_optional(db)
    .await
    .unwrap()
}

async fn route_flags(db: &SqlitePool, chat: i64, kind: &str) -> (i64, i64) {
    sqlx::query_as(
        "SELECT paused, needs_repair FROM telegram_routes WHERE chat_id = ? AND repo_id = ? AND kind = ?",
    )
    .bind(chat)
    .bind(REPO_ID)
    .bind(kind)
    .fetch_one(db)
    .await
    .unwrap()
}

async fn hold_of(db: &SqlitePool, chat: i64) -> Option<i64> {
    sqlx::query_scalar(
        "SELECT hold_until FROM runtime_spaces WHERE platform = 'telegram' AND space = ?",
    )
    .bind(chat.to_string())
    .fetch_optional(db)
    .await
    .unwrap()
    .flatten()
}

async fn sends(db: &SqlitePool, key: &str) -> Vec<String> {
    sqlx::query_scalar("SELECT target FROM sends WHERE delivery_id = ? ORDER BY target")
        .bind(key)
        .fetch_all(db)
        .await
        .unwrap()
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

fn pr_entity() -> String {
    format!("pr:{REPO_ID}:12")
}

fn run_entity() -> String {
    format!("run:{REPO_ID}:555:1")
}

fn route_intent(case: &str) -> Intent {
    serde_json::from_value(golden(&format!("core/{case}"))["output"]["intents"][0].clone()).unwrap()
}

fn golden_intent(case: &str) -> Intent {
    serde_json::from_value(golden(&format!("telegram/{case}"))["input"]["intent"].clone()).unwrap()
}

/// The same intent under another ledger key, so the `sends` ledger does not stop it.
fn rekey(intent: &Intent, key: &str) -> Intent {
    let mut v = serde_json::to_value(intent).unwrap();
    v["key"] = json!(key);
    serde_json::from_value(v).unwrap()
}

fn intent_key(intent: &Intent) -> String {
    serde_json::to_value(intent).unwrap()["key"]
        .as_str()
        .unwrap()
        .to_string()
}

fn options(people: &[&str]) -> TelegramRenderOptions {
    TelegramRenderOptions {
        interactive: true,
        people: people.iter().map(|s| s.to_string()).collect(),
    }
}

/// What a post or edit carries for `message`, as deliver.ts:98 builds it.
fn message_body(chat: i64, message: &TelegramMessage) -> Value {
    let mut v = json!({
        "chat_id": chat,
        "text": message.text,
        "parse_mode": "HTML",
        "link_preview_options": {"is_disabled": true},
    });
    if let Some(m) = &message.reply_markup {
        v["reply_markup"] = serde_json::to_value(m).unwrap();
    }
    v
}

fn review_job(intent: Intent) -> Job {
    Job::Intent(IntentJob {
        tag: Tag {
            delivery_id: "delivery-pr-review-requested-user".into(),
            event: "pull_request".into(),
            repo: "Northwind-Co-Software/shipyard".into(),
        },
        intent,
    })
}

// ---------------------------------------------------------------------------------------------------------------
// Settings, names, ids and the Bot API client

#[test]
fn config_reads_the_telegram_token() {
    let c = Config::from_map([("TELEGRAM_BOT_TOKEN", BOT_TOKEN)]).unwrap();
    assert_eq!(c.telegram_bot_token.as_deref(), Some(BOT_TOKEN));
    let debug = format!("{c:?}");
    assert!(debug.contains("telegram_bot_token: true"), "{debug}");
    assert!(!debug.contains("fake-telegram-test-token"), "{debug}");
    let t = TelegramConfig::from_config(&c);
    assert_eq!(t.api_base, API_BASE);
    assert_eq!(API_BASE, "https://api.telegram.org");
    assert_eq!(t.timeout, HTTP_TIMEOUT);
    assert_eq!(HTTP_TIMEOUT, Duration::from_secs(10));
    assert_eq!(t.bot_token.as_deref(), Some(BOT_TOKEN));
    let empty = Config::from_map([("TELEGRAM_BOT_TOKEN", "")]).unwrap();
    assert_eq!(empty.telegram_bot_token, None);
    assert_eq!(TelegramConfig::from_config(&empty).bot_token, None);
}

/// cloud/tests/unit/telegram-names.test.ts, case for case, plus TOPIC_GONE.
#[test]
fn topic_names_kinds_and_gone_topics_match_the_worker() {
    use RouteKind::{Activity, Deploys};
    assert_eq!(Activity.as_str(), "activity");
    assert_eq!(Deploys.as_str(), "deploys");
    assert_eq!(RouteKind::parse("activity"), Some(Activity));
    assert_eq!(RouteKind::parse("deploys"), Some(Deploys));
    assert_eq!(RouteKind::parse("Activity"), None);

    assert_eq!(
        topic_name("h1n054ur/PingFlare", Activity),
        "PingFlare · activity"
    );
    assert_eq!(
        topic_name("h1n054ur/PingFlare", Deploys),
        "PingFlare · deploys"
    );
    assert_eq!(
        topic_name("  lone   repo ", Activity),
        "lone repo · activity"
    );
    assert_eq!(topic_name("o/   ", Activity), "repo · activity");
    let name = topic_name(&format!("o/{}", "x".repeat(300)), Deploys);
    assert_eq!(name.encode_utf16().count(), MAX_TOPIC_NAME);
    assert!(name.ends_with("… · deploys"), "{name}");

    let allowed = [0x6fb9f0, 0xffd67e, 0xcb86db, 0x8eee98, 0xff93b2, 0xfb6f5f];
    assert_eq!(TOPIC_COLORS, [(Activity, 0x6fb9f0), (Deploys, 0x8eee98)]);
    for (_, color) in TOPIC_COLORS {
        assert!(allowed.contains(&color));
    }

    for gone in [
        "Bad Request: message thread not found",
        "Bad Request: TOPIC_ID_INVALID",
        "Bad Request: topic_deleted",
        "Bad Request: Thread Not Found",
    ] {
        assert!(topic_gone(gone), "{gone}");
    }
    for other in [
        "",
        "Forbidden: bot was kicked from the supergroup chat",
        "Bad Request: message to edit not found",
        "Bad Request: TOPIC_NOT_MODIFIED",
        "Bad Request: chat not found",
    ] {
        assert!(!topic_gone(other), "{other}");
    }
}

/// people.ts:12 and cloud/tests/unit/telegram-intents.test.ts:275 telegramMention.
#[test]
fn mentions_are_one_escaped_link_for_a_valid_telegram_user_id() {
    for good in [1, HANI, 9_007_199_254_740_991] {
        assert!(is_telegram_user_id(good), "{good}");
    }
    for bad in [0, -1, G1, 9_007_199_254_740_992, 1 << 60, i64::MAX] {
        assert!(!is_telegram_user_id(bad), "{bad}");
    }

    let card = render_telegram_intent(
        &golden_intent("intent-review-requested"),
        &TelegramRenderOptions::default(),
    );
    let m = telegram_mention(&card, HANI, "Arsh1a");
    assert_eq!(
        m.text,
        format!(
            "<a href=\"tg://user?id=5000000001\">Arsh1a</a>\n{}",
            card.text
        )
    );
    assert_eq!(m.reply_markup, card.reply_markup);
    assert_eq!(m.text.matches("tg://").count(), 1);
    let evil = telegram_mention(&card, HANI, "\"><b>@x");
    assert_eq!(
        evil.text.lines().next().unwrap(),
        format!("<a href=\"tg://user?id=5000000001\">\"&gt;&lt;b&gt;@{WJ}x</a>")
    );
    let long = telegram_mention(&card, HANI, &"y".repeat(80));
    assert_eq!(
        long.text.lines().next().unwrap(),
        format!(
            "<a href=\"tg://user?id=5000000001\">{}…</a>",
            "y".repeat(63)
        )
    );
    for bad in [0, G1, 1 << 60] {
        assert_eq!(telegram_mention(&card, bad, "Arsh1a"), card, "{bad}");
    }

    // The whole message stays within 4,096 characters with dozens of failed jobs.
    let mut v =
        golden("telegram/intent-incident-opened-owner-interactive")["input"]["intent"].clone();
    v["failedJobs"] = Value::Array(
        (0..80)
            .map(|n| json!({"name": format!("job {n} {}", "y".repeat(70)), "step": "z".repeat(70)}))
            .collect(),
    );
    let big = render_telegram_intent(
        &serde_json::from_value(v).unwrap(),
        &TelegramRenderOptions::default(),
    );
    let m = telegram_mention(&big, HANI, &"a".repeat(39));
    assert!(m.text.encode_utf16().count() <= MAX_TEXT);
    assert!(m.text.starts_with("<a href=\"tg://user?id=5000000001\">"));
    assert_eq!(
        m.text.lines().last().unwrap(),
        "<i>Northwind-Co-Software/shipyard</i>"
    );
}

/// cloud/tests/unit/telegram-api.test.ts:59 botUserId.
#[test]
fn bot_user_id_reads_the_number_before_the_colon() {
    assert_eq!(bot_user_id(BOT_TOKEN), Some(123_456_789));
    assert_eq!(bot_user_id("42:x:y"), Some(42));
    for t in [
        "",
        "abc:def",
        ":secret",
        "123456789",
        "12x:secret",
        " 1:x",
        "-1:x",
    ] {
        assert_eq!(bot_user_id(t), None, "{t:?}");
    }
}

#[tokio::test]
async fn the_api_posts_json_to_the_bot_url_and_passes_refusals_through() {
    let h = harness().await;
    let got = telegram_api(
        &h.telegram,
        BOT_TOKEN,
        "sendMessage",
        &json!({"chat_id": G1, "text": "a & b"}),
    )
    .await;
    assert!(got.ok);
    assert_eq!(got.result.as_ref().unwrap()["message_id"], 5001);
    assert_eq!(got.description, None);
    assert_eq!(got.error_code, None);
    assert_eq!(got.retry_after, None);
    let calls = h.fake.take();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].path, format!("/bot{BOT_TOKEN}/sendMessage"));
    assert_eq!(calls[0].content_type.as_deref(), Some("application/json"));
    assert_eq!(
        calls[0].raw,
        format!("{{\"chat_id\":{G1},\"text\":\"a & b\"}}")
    );

    // Telegram's error_code and retry_after come through, so callers tell 403 and 429 apart (api.test.ts:72).
    h.fake.respond(|_, _| limited(7));
    assert_eq!(
        telegram_api(&h.telegram, BOT_TOKEN, "createForumTopic", &json!({})).await,
        TelegramResult {
            ok: false,
            result: None,
            description: Some("Too Many Requests: retry after 7".into()),
            error_code: Some(429),
            retry_after: Some(7.0),
        }
    );
    h.fake
        .respond(|_, _| refuse(403, "Forbidden: bot was blocked by the user"));
    let blocked = telegram_api(&h.telegram, BOT_TOKEN, "sendMessage", &json!({})).await;
    assert_eq!(blocked.error_code, Some(403));
    assert!(!blocked.ok);
    // The HTTP status is not read: an answer saying ok is ok.
    h.fake
        .respond(|_, _| reply(500, json!({"ok": true, "result": true})));
    assert!(
        telegram_api(&h.telegram, BOT_TOKEN, "deleteMessage", &json!({}))
            .await
            .ok
    );
}

/// cloud/tests/unit/telegram-api.test.ts:17 to 56: the token never comes back in a result or an error.
#[tokio::test]
async fn the_api_never_returns_the_token() {
    let h = harness().await;
    // A key that holds the token, next to string values that do.
    let result = |echo: &str| {
        let mut m = serde_json::Map::new();
        m.insert("echo".into(), json!([echo]));
        m.insert(BOT_TOKEN.into(), json!(1));
        Value::Object(m)
    };
    let sent = result(&format!("x{BOT_TOKEN}y"));
    h.fake.respond(move |_, _| {
        reply(
            200,
            json!({
                "ok": false,
                "description": format!("Invalid token {BOT_TOKEN} at /bot{BOT_TOKEN}/getWebhookInfo"),
                "result": sent.clone(),
            }),
        )
    });
    let got = telegram_api(&h.telegram, BOT_TOKEN, "getWebhookInfo", &json!({})).await;
    assert_eq!(
        got.description.as_deref(),
        Some("Invalid token <token> at /bot<token>/getWebhookInfo")
    );
    assert_eq!(
        got.result,
        Some(result("x<token>y")),
        "string values are scrubbed, keys are kept as sent (a JSON.parse reviver sees values only)"
    );
    assert!(!got.ok);

    h.fake.respond(|_, _| raw(200, "<html>bad gateway</html>"));
    assert_eq!(
        telegram_api(&h.telegram, BOT_TOKEN, "getWebhookInfo", &json!({})).await,
        TelegramResult {
            ok: false,
            result: None,
            description: Some("bad response".into()),
            error_code: None,
            retry_after: None,
        }
    );

    // Nothing listening: the reqwest error holds the URL, and so the token. Only "network error" comes back.
    let closed = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        drop(l);
        format!("http://{addr}")
    };
    let gone = Telegram::new(
        h.db.clone(),
        h.clock.clone(),
        TelegramConfig {
            api_base: closed,
            bot_token: Some(BOT_TOKEN.into()),
            timeout: Duration::from_secs(5),
        },
    );
    let failed = telegram_api(&gone, BOT_TOKEN, "getWebhookInfo", &json!({})).await;
    assert_eq!(
        failed,
        TelegramResult {
            ok: false,
            result: None,
            description: Some("network error".into()),
            error_code: None,
            retry_after: None,
        }
    );
    assert!(!format!("{failed:?}").contains("fake-telegram-test-token"));

    // A stalled Telegram times out into the same fixed answer.
    let slow = Telegram::new(
        h.db.clone(),
        h.clock.clone(),
        config(&h.fake, Duration::from_millis(200)),
    );
    h.fake.respond(|_, _| Reply {
        delay_ms: 2_000,
        ..reply(200, json!({"ok": true}))
    });
    let started = std::time::Instant::now();
    let stalled = telegram_api(&slow, BOT_TOKEN, "sendMessage", &json!({})).await;
    assert!(started.elapsed() < Duration::from_millis(1_500));
    assert_eq!(stalled.description.as_deref(), Some("network error"));
    assert!(!format!("{stalled:?}").contains("fake-telegram-test-token"));
}

#[tokio::test]
async fn store_reads_routes_messages_and_people_like_the_worker() {
    let h = harness().await;
    follow(
        &h,
        G1,
        REPO_ID,
        &[
            (RouteKind::Activity, Some(1001)),
            (RouteKind::Deploys, None),
        ],
    )
    .await;
    follow(&h, G2, REPO_ID, &[(RouteKind::Activity, Some(2001))]).await;
    follow(&h, G3, 777, &[(RouteKind::Activity, Some(3001))]).await;
    // A removed group, a paused route and an unknown kind are not delivered to.
    follow(&h, -4, REPO_ID, &[(RouteKind::Activity, Some(4001))]).await;
    sqlx::query("UPDATE telegram_groups SET status = 'removed', removed_at = ? WHERE chat_id = -4")
        .bind(NOW)
        .execute(&h.db)
        .await
        .unwrap();
    follow(&h, -5, REPO_ID, &[(RouteKind::Activity, Some(5001))]).await;
    sqlx::query("UPDATE telegram_routes SET paused = 1 WHERE chat_id = -5")
        .execute(&h.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO telegram_routes (chat_id, repo_id, kind, thread_id, created_by, created_at, updated_at) VALUES (?, ?, 'other', 9, 1, 0, 0)")
        .bind(G2)
        .bind(REPO_ID)
        .execute(&h.db)
        .await
        .unwrap();
    assert_eq!(
        routes_for_repo(&h.db, REPO_ID).await.unwrap(),
        vec![
            Route {
                chat_id: G1,
                repo_id: REPO_ID,
                kind: RouteKind::Activity,
                thread_id: Some(1001)
            },
            Route {
                chat_id: G1,
                repo_id: REPO_ID,
                kind: RouteKind::Deploys,
                thread_id: None
            },
            Route {
                chat_id: G2,
                repo_id: REPO_ID,
                kind: RouteKind::Activity,
                thread_id: Some(2001)
            },
        ]
    );
    // saveTelegramRoute keeps created_by and created_at, renews thread_id and updated_at.
    save_route(
        &h.db,
        &NewRoute {
            chat_id: G1,
            repo_id: REPO_ID,
            kind: RouteKind::Activity,
            thread_id: Some(1009),
            created_by: OTHER,
        },
        NOW + 5,
    )
    .await
    .unwrap();
    let row: (Option<i64>, i64, i64, i64) = sqlx::query_as("SELECT thread_id, created_by, created_at, updated_at FROM telegram_routes WHERE chat_id = ? AND kind = 'activity'")
        .bind(G1)
        .fetch_one(&h.db)
        .await
        .unwrap();
    assert_eq!(row, (Some(1009), HANI, NOW, NOW + 5));

    // The message ledger: no topic is thread 0.
    let entity = pr_entity();
    assert_eq!(message_for(&h.db, G1, &entity, None).await.unwrap(), None);
    save_message(&h.db, G1, &entity, None, 77, NOW)
        .await
        .unwrap();
    save_message(&h.db, G1, &entity, Some(1009), 78, NOW)
        .await
        .unwrap();
    assert_eq!(
        message_for(&h.db, G1, &entity, None).await.unwrap(),
        Some(77)
    );
    assert_eq!(message_row(&h.db, G1, &entity, 0).await, Some((77, NOW)));
    save_message(&h.db, G1, &entity, Some(1009), 79, NOW + 9)
        .await
        .unwrap();
    assert_eq!(
        message_row(&h.db, G1, &entity, 1009).await,
        Some((79, NOW + 9))
    );
    forget_message(&h.db, G1, &entity, None).await.unwrap();
    assert_eq!(message_for(&h.db, G1, &entity, None).await.unwrap(), None);
    assert_eq!(
        message_for(&h.db, G1, &entity, Some(1009)).await.unwrap(),
        Some(79)
    );

    // Repair marks the one route, by chat, topic, repository and kind.
    mark_route_for_repair(
        &h.db,
        G1,
        Some(1009),
        REPO_ID,
        RouteKind::Activity,
        NOW + 20,
    )
    .await
    .unwrap();
    assert_eq!(route_flags(&h.db, G1, "activity").await, (1, 1));
    assert_eq!(route_flags(&h.db, G1, "deploys").await, (0, 0));
    // A route without a topic is matched by its null thread identity.
    mark_route_for_repair(&h.db, G1, None, REPO_ID, RouteKind::Deploys, NOW + 20)
        .await
        .unwrap();
    assert_eq!(route_flags(&h.db, G1, "deploys").await, (1, 1));

    // People: by GitHub id first, else by login in any case, `off` and `dm` as stored, anything else mention.
    link(&h, G1, HANI, "h1n054ur", None, Notify::Mention).await;
    link(&h, G1, OTHER, "old-name", Some(ARSH), Notify::Dm).await;
    link(&h, G1, 5_000_000_003, "Arsh1a", None, Notify::Off).await;
    let by_id = person_for(
        &h.db,
        G1,
        &GithubPerson {
            login: "Arsh1a".into(),
            id: Some(ARSH),
        },
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(by_id.telegram_user_id, OTHER);
    assert_eq!(by_id.notify, Notify::Dm);
    let by_login = person_for(
        &h.db,
        G1,
        &GithubPerson {
            login: "H1N054UR".into(),
            id: None,
        },
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(by_login.telegram_user_id, HANI);
    assert_eq!(by_login.github_user_id, None);
    assert!(
        person_for(
            &h.db,
            G2,
            &GithubPerson {
                login: "h1n054ur".into(),
                id: None
            }
        )
        .await
        .unwrap()
        .is_none()
    );
    sqlx::query("UPDATE telegram_people SET notify = 'weird', github_user_id = 0 WHERE telegram_user_id = ?")
        .bind(HANI)
        .execute(&h.db)
        .await
        .unwrap();
    let people = people_in(&h.db, G1).await.unwrap();
    // The Worker's `SELECT *` reads the people through telegram_people_login, so in lower(github_login) order.
    assert_eq!(
        people
            .iter()
            .map(|p| (p.github_login.as_str(), p.notify))
            .collect::<Vec<_>>(),
        vec![
            ("Arsh1a", Notify::Off),
            ("h1n054ur", Notify::Mention),
            ("old-name", Notify::Dm)
        ]
    );
    assert_eq!(people[1].github_user_id, None, "a stored 0 reads as no id");
    assert_eq!(Notify::Dm.as_str(), "dm");
    assert_eq!(Notify::Mention.as_str(), "mention");
    assert_eq!(Notify::Off.as_str(), "off");

    // Linking the same GitHub account again moves it to the new Telegram user (people.ts:31).
    link(&h, G1, 5_000_000_009, "ARSH1A", None, Notify::Mention).await;
    let moved: Vec<i64> =
        sqlx::query_scalar("SELECT telegram_user_id FROM telegram_people WHERE chat_id = ? AND lower(github_login) = 'arsh1a'")
            .bind(G1)
            .fetch_all(&h.db)
            .await
            .unwrap();
    assert_eq!(moved, vec![5_000_000_009]);
}

// ---------------------------------------------------------------------------------------------------------------
// Cards: webhook in, queue, actor, Telegram out (telegram-cards.test.ts)

#[tokio::test]
async fn a_pr_card_is_posted_once_into_its_topic_then_edited() {
    let h = harness().await;
    seed_settings(&h.db).await;
    follow(
        &h,
        G1,
        REPO_ID,
        &[
            (RouteKind::Activity, Some(1001)),
            (RouteKind::Deploys, Some(1002)),
        ],
    )
    .await;
    webhook(&h, "route-pr-opened", "t1").await;
    flush(&h).await;
    let calls = h.fake.take();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].method, "sendMessage");
    let card = render_telegram_pr(&stored_pr(&h.db, &pr_entity()).await);
    assert!(card.reply_markup.is_some(), "a PR card has link buttons");
    let mut want = message_body(G1, &card);
    want["message_thread_id"] = json!(1001);
    assert_eq!(calls[0].body, want);
    assert_eq!(
        keys(&calls[0]),
        [
            "chat_id",
            "text",
            "parse_mode",
            "link_preview_options",
            "reply_markup",
            "message_thread_id"
        ]
    );
    let (id, posted_at) = message_row(&h.db, G1, &pr_entity(), 1001).await.unwrap();
    assert_eq!(id, 5001);
    assert_calls_safe(&calls, &[]);

    webhook(&h, "route-pr-synchronize", "t2").await;
    flush(&h).await;
    let calls = h.fake.take();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].method, "editMessageText");
    let card = render_telegram_pr(&stored_pr(&h.db, &pr_entity()).await);
    let mut want = message_body(G1, &card);
    want["message_id"] = json!(5001);
    assert_eq!(calls[0].body, want);
    assert_eq!(
        keys(&calls[0]),
        [
            "chat_id",
            "text",
            "parse_mode",
            "link_preview_options",
            "reply_markup",
            "message_id"
        ]
    );
    let (again, edited_at) = message_row(&h.db, G1, &pr_entity(), 1001).await.unwrap();
    assert_eq!(again, 5001);
    assert!(edited_at > posted_at, "an edit renews the card's retention");
    assert_calls_safe(&calls, &[]);
}

#[tokio::test]
async fn a_route_without_a_topic_posts_into_the_group_itself() {
    let h = harness().await;
    seed_settings(&h.db).await;
    follow(&h, G1, REPO_ID, &[(RouteKind::Activity, None)]).await;
    webhook(&h, "route-pr-opened", "t3").await;
    flush(&h).await;
    let calls = h.fake.take();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].body.get("message_thread_id").is_none());
    assert_eq!(calls[0].body["chat_id"], G1);
    assert_eq!(
        message_row(&h.db, G1, &pr_entity(), 0).await.unwrap().0,
        5001
    );
    assert_calls_safe(&calls, &[]);
}

#[tokio::test]
async fn two_groups_get_one_card_each_and_removed_public_or_paused_ones_none() {
    let h = harness().await;
    seed_settings(&h.db).await;
    follow(&h, G1, REPO_ID, &[(RouteKind::Activity, Some(1004))]).await;
    follow(&h, G2, REPO_ID, &[(RouteKind::Activity, None)]).await;
    follow(&h, G3, 8699, &[(RouteKind::Activity, Some(1007))]).await;
    follow(
        &h,
        -1_001_000_000_304,
        REPO_ID,
        &[(RouteKind::Activity, Some(1005))],
    )
    .await;
    sqlx::query("UPDATE telegram_routes SET paused = 1 WHERE chat_id = -1001000000304")
        .execute(&h.db)
        .await
        .unwrap();
    follow(
        &h,
        -1_001_000_000_305,
        REPO_ID,
        &[(RouteKind::Activity, Some(1006))],
    )
    .await;
    seed_group(&h.db, -1_001_000_000_305, "removed", Some(NOW)).await;
    follow(
        &h,
        -1_001_000_000_306,
        REPO_ID,
        &[(RouteKind::Activity, Some(1008))],
    )
    .await;
    seed_group(&h.db, -1_001_000_000_306, "public", Some(NOW)).await;
    webhook(&h, "route-pr-opened", "t5").await;
    flush(&h).await;
    let mut chats: Vec<i64> = h
        .fake
        .sends()
        .iter()
        .map(|c| c.body["chat_id"].as_i64().unwrap())
        .collect();
    chats.sort();
    let mut want = vec![G1, G2];
    want.sort();
    assert_eq!(chats, want);
    assert_eq!(h.fake.calls().len(), 2);
    assert_eq!(
        count(&h.db, "SELECT COUNT(*) FROM entities").await,
        1,
        "one core state"
    );
    assert!(h.services.queue.dead_letters().await.unwrap().is_empty());
    assert_calls_safe(&h.fake.calls(), &[]);
}

#[tokio::test]
async fn a_burst_waits_three_seconds_and_is_coalesced_into_one_post() {
    let h = harness().await;
    seed_settings(&h.db).await;
    follow(&h, G1, REPO_ID, &[(RouteKind::Activity, Some(1008))]).await;
    webhook(&h, "route-pr-opened", "b1").await;
    webhook(&h, "route-pr-synchronize", "b2").await;
    webhook(&h, "route-pr-ready-for-review", "b3").await;
    consume(&h).await;
    // DEBOUNCE_MS is 3 s for Telegram (group-do.ts:7).
    h.manual.advance(2_999);
    settle().await;
    assert!(h.fake.calls().is_empty(), "nothing before the debounce");
    h.manual.advance(1);
    eventually("the card is posted", || async { h.fake.calls().len() == 1 }).await;
    flush(&h).await;
    assert_eq!(h.fake.methods(), vec!["sendMessage"]);
    let card = render_telegram_pr(&stored_pr(&h.db, &pr_entity()).await);
    assert_eq!(
        text(&h.fake.calls()[0]),
        card.text,
        "the card shows the latest state"
    );
}

#[tokio::test]
async fn a_429_holds_only_that_group_until_retry_after_then_retries() {
    let h = harness().await;
    seed_settings(&h.db).await;
    follow(&h, G1, REPO_ID, &[(RouteKind::Activity, Some(1009))]).await;
    follow(&h, G2, REPO_ID, &[(RouteKind::Activity, Some(1010))]).await;
    h.fake.respond(|c, n| {
        if c.body["chat_id"] == G1 {
            limited(7)
        } else {
            default_reply(c, n)
        }
    });
    webhook(&h, "route-pr-opened", "l1").await;
    consume(&h).await;
    h.manual.advance(3_000);
    eventually("the second group gets its card", || async {
        message_row(&h.db, G2, &pr_entity(), 1010).await.is_some()
    })
    .await;
    eventually("the first group is refused", || async {
        h.fake.sends_to(G1).len() == 1
    })
    .await;
    assert!(message_row(&h.db, G1, &pr_entity(), 1009).await.is_none());
    let alarm_at = h.clock.now_ms();
    assert_eq!(hold_of(&h.db, G1).await, Some(alarm_at + 7_000));
    assert_eq!(hold_of(&h.db, G2).await, None);
    assert_eq!(
        count(
            &h.db,
            "SELECT COUNT(*) FROM runtime_marks WHERE platform = 'telegram' AND space = '-1001000000301'"
        )
        .await,
        1,
        "the held group keeps its card pending"
    );
    assert_eq!(
        h.services.queue.pending().await.unwrap(),
        0,
        "the queue message is not bounced"
    );
    h.manual.advance(6_999);
    settle().await;
    assert_eq!(h.fake.sends_to(G1).len(), 1, "nothing before retry_after");
    h.fake.respond(default_reply);
    h.manual.advance(1);
    eventually("the post is retried", || async {
        h.fake.sends_to(G1).len() == 2
    })
    .await;
    flush(&h).await;
    assert!(message_row(&h.db, G1, &pr_entity(), 1009).await.is_some());
    assert_eq!(h.fake.sends_to(G2).len(), 1);
    assert!(h.services.queue.dead_letters().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_5xx_network_error_or_unreadable_answer_is_retried_later_not_dropped() {
    let h = harness().await;
    follow(&h, G1, REPO_ID, &[(RouteKind::Activity, Some(1011))]).await;
    seed_entity_golden(&h, &pr_entity(), "telegram/pr-open").await;
    let entity = pr_entity();
    let deliver = || deliver_to_group(&h.telegram, G1, &entity, REPO_ID);
    h.fake.respond(|_, _| raw(502, "bad gateway"));
    assert_eq!(
        deliver().await.unwrap(),
        SendResult::Retry {
            status: 0,
            after: Some(30.0)
        }
    );
    h.fake.respond(|_, _| refuse(500, "Internal Server Error"));
    assert_eq!(
        deliver().await.unwrap(),
        SendResult::Retry {
            status: 500,
            after: Some(30.0)
        }
    );
    h.fake
        .respond(|_, _| reply(400, json!({"ok": false, "description": "no code"})));
    assert_eq!(
        deliver().await.unwrap(),
        SendResult::Retry {
            status: 0,
            after: Some(30.0)
        }
    );
    h.fake
        .respond(|_, _| reply(429, json!({"ok": false, "error_code": 429})));
    assert_eq!(
        deliver().await.unwrap(),
        SendResult::Retry {
            status: 429,
            after: Some(30.0)
        },
        "a 429 without retry_after waits 30 s"
    );
    assert!(message_row(&h.db, G1, &pr_entity(), 1011).await.is_none());
    h.fake.respond(default_reply);
    assert_eq!(deliver().await.unwrap(), SendResult::Sent { status: 0 });
    assert!(message_row(&h.db, G1, &pr_entity(), 1011).await.is_some());
}

#[tokio::test]
async fn not_modified_counts_as_delivered_and_renews_the_card() {
    let h = harness().await;
    follow(&h, G1, REPO_ID, &[(RouteKind::Activity, Some(1012))]).await;
    seed_entity_golden(&h, &pr_entity(), "telegram/pr-open").await;
    deliver_to_group(&h.telegram, G1, &pr_entity(), REPO_ID)
        .await
        .unwrap();
    sqlx::query("UPDATE telegram_messages SET updated_at = 1")
        .execute(&h.db)
        .await
        .unwrap();
    h.fake.take();
    h.fake.respond(|c, n| {
        if c.method == "editMessageText" {
            refuse(400, "Bad Request: message is not modified: specified new message content and reply markup are exactly the same as a current content and reply markup of the message")
        } else {
            default_reply(c, n)
        }
    });
    assert_eq!(
        deliver_to_group(&h.telegram, G1, &pr_entity(), REPO_ID)
            .await
            .unwrap(),
        SendResult::Sent { status: 0 }
    );
    assert_eq!(h.fake.methods(), vec!["editMessageText"]);
    assert_eq!(
        message_row(&h.db, G1, &pr_entity(), 1012).await,
        Some((5001, NOW))
    );
}

#[tokio::test]
async fn a_deleted_card_is_posted_again_into_the_same_topic() {
    let h = harness().await;
    seed_settings(&h.db).await;
    follow(&h, G1, REPO_ID, &[(RouteKind::Activity, Some(1013))]).await;
    webhook(&h, "route-pr-opened", "r1").await;
    flush(&h).await;
    let (first, _) = message_row(&h.db, G1, &pr_entity(), 1013).await.unwrap();
    h.fake.respond(|c, n| {
        if c.method == "editMessageText" {
            refuse(400, "Bad Request: message to edit not found")
        } else {
            default_reply(c, n)
        }
    });
    webhook(&h, "route-pr-reopened", "r2").await;
    flush(&h).await;
    let calls = h.fake.take();
    assert_eq!(
        calls.iter().map(|c| c.method.as_str()).collect::<Vec<_>>(),
        vec!["sendMessage", "editMessageText", "sendMessage"]
    );
    assert_eq!(calls[2].body["message_thread_id"], 1013);
    let (again, _) = message_row(&h.db, G1, &pr_entity(), 1013).await.unwrap();
    assert_ne!(again, first);
    assert_eq!(again, 5003);
    assert_calls_safe(&calls, &[]);
}

#[tokio::test]
async fn a_deleted_topic_pauses_only_that_route_for_repair() {
    let h = harness().await;
    follow(
        &h,
        G1,
        REPO_ID,
        &[
            (RouteKind::Activity, Some(1014)),
            (RouteKind::Deploys, Some(1015)),
        ],
    )
    .await;
    seed_entity_golden(&h, &pr_entity(), "telegram/pr-open").await;
    h.fake.respond(|c, n| {
        if c.body["message_thread_id"] == 1014 {
            refuse(400, "Bad Request: message thread not found")
        } else {
            default_reply(c, n)
        }
    });
    assert_eq!(
        deliver_to_group(&h.telegram, G1, &pr_entity(), REPO_ID)
            .await
            .unwrap(),
        SendResult::Drop {
            status: 400,
            reason: "topic-gone".into()
        }
    );
    assert_eq!(route_flags(&h.db, G1, "activity").await, (1, 1));
    assert_eq!(route_flags(&h.db, G1, "deploys").await, (0, 0));
    h.fake.take();
    assert_eq!(
        deliver_to_group(&h.telegram, G1, &pr_entity(), REPO_ID)
            .await
            .unwrap(),
        SendResult::Sent { status: 0 },
        "a paused route gets nothing"
    );
    assert!(h.fake.calls().is_empty());

    // An edit into a deleted topic (telegram-cards.test.ts:418).
    follow(&h, G2, REPO_ID, &[(RouteKind::Activity, Some(2014))]).await;
    save_message(&h.db, G2, &pr_entity(), Some(2014), 4141, 0)
        .await
        .unwrap();
    h.fake.respond(|c, n| {
        if c.method == "editMessageText" {
            refuse(400, "Bad Request: TOPIC_DELETED")
        } else {
            default_reply(c, n)
        }
    });
    assert_eq!(
        deliver_to_group(&h.telegram, G2, &pr_entity(), REPO_ID)
            .await
            .unwrap(),
        SendResult::Drop {
            status: 400,
            reason: "topic-gone".into()
        }
    );
    assert_eq!(h.fake.methods(), vec!["editMessageText"]);
    assert_eq!(route_flags(&h.db, G2, "activity").await, (1, 1));
    assert_eq!(
        message_row(&h.db, G2, &pr_entity(), 2014).await,
        Some((4141, 0))
    );
}

#[tokio::test]
async fn a_gone_target_pauses_a_route_without_a_topic_for_repair() {
    let h = harness().await;
    follow(&h, G1, REPO_ID, &[(RouteKind::Activity, None)]).await;
    seed_entity_golden(&h, &pr_entity(), "telegram/pr-open").await;
    h.fake
        .respond(|_, _| refuse(400, "Bad Request: message thread not found"));
    assert_eq!(
        deliver_to_group(&h.telegram, G1, &pr_entity(), REPO_ID)
            .await
            .unwrap(),
        SendResult::Drop {
            status: 400,
            reason: "topic-gone".into()
        }
    );
    assert_eq!(route_flags(&h.db, G1, "activity").await, (1, 1));
    let calls = h.fake.take();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].method, "sendMessage");
    assert!(calls[0].body.get("message_thread_id").is_none());
}

#[tokio::test]
async fn other_refusals_are_dropped_and_leave_the_route_alone() {
    let h = harness().await;
    follow(&h, G1, REPO_ID, &[(RouteKind::Activity, Some(1016))]).await;
    seed_entity_golden(&h, &pr_entity(), "telegram/pr-open").await;
    let entity = pr_entity();
    let deliver = || deliver_to_group(&h.telegram, G1, &entity, REPO_ID);
    h.fake
        .respond(|_, _| refuse(403, "Forbidden: bot was kicked from the supergroup chat"));
    assert_eq!(
        deliver().await.unwrap(),
        SendResult::Drop {
            status: 403,
            reason: "refused".into()
        }
    );
    h.fake.respond(|_, _| {
        refuse(
            400,
            "Bad Request: Can't parse entities: unsupported start tag \"x\" at byte offset 3",
        )
    });
    assert_eq!(
        deliver().await.unwrap(),
        SendResult::Drop {
            status: 400,
            reason: "bad-html".into()
        }
    );
    // Sent, but no message id to remember (deliver.ts:128).
    h.fake
        .respond(|_, _| reply(200, json!({"ok": true, "result": {"message_id": "x"}})));
    assert_eq!(
        deliver().await.unwrap(),
        SendResult::Drop {
            status: 0,
            reason: "refused".into()
        }
    );
    assert!(message_row(&h.db, G1, &pr_entity(), 1016).await.is_none());
    assert_eq!(route_flags(&h.db, G1, "activity").await, (0, 0));
    assert_eq!(h.fake.methods(), vec!["sendMessage"; 3]);
}

#[tokio::test]
async fn no_bot_token_drops_without_a_call() {
    let h = harness().await;
    let untokened = Telegram::new(
        h.db.clone(),
        h.clock.clone(),
        TelegramConfig {
            bot_token: None,
            ..config(&h.fake, Duration::from_secs(5))
        },
    );
    seed_entity_golden(&h, &pr_entity(), "telegram/pr-open").await;
    // No route: nothing to do, before the token is looked at.
    assert_eq!(
        deliver_to_group(&untokened, G1, &pr_entity(), REPO_ID)
            .await
            .unwrap(),
        SendResult::Sent { status: 0 }
    );
    follow(&h, G1, REPO_ID, &[(RouteKind::Activity, Some(1017))]).await;
    assert_eq!(
        deliver_to_group(&untokened, G1, &pr_entity(), REPO_ID)
            .await
            .unwrap(),
        SendResult::Drop {
            status: 0,
            reason: "no-token".into()
        }
    );
    link(&h, G1, OTHER, "Arsh1a", Some(ARSH), Notify::Mention).await;
    assert_eq!(
        deliver_intent(&untokened, &route_intent("route-pr-review-requested-user"))
            .await
            .unwrap(),
        SendResult::Drop {
            status: 0,
            reason: "no-token".into()
        }
    );
    // A missing entity is nothing to send.
    assert_eq!(
        deliver_to_group(&h.telegram, G1, "pr:1:404", REPO_ID)
            .await
            .unwrap(),
        SendResult::Sent { status: 0 }
    );
    assert!(h.fake.calls().is_empty());
}

#[tokio::test]
async fn golden_cards_go_out_exactly_as_rendered() {
    let h = harness().await;
    follow(
        &h,
        G1,
        REPO_ID,
        &[
            (RouteKind::Activity, Some(1001)),
            (RouteKind::Deploys, Some(1002)),
        ],
    )
    .await;
    for (i, login) in ["Arsh1a", "h1n054ur", "mark", "dana", "eve", "frank"]
        .iter()
        .enumerate()
    {
        link(&h, G1, HANI + i as i64, login, None, Notify::Dm).await;
    }
    seed_entity_golden(&h, &pr_entity(), "telegram/pr-open").await;
    seed_entity_golden(&h, &run_entity(), "telegram/run-ci-incident-interactive").await;

    assert_eq!(
        deliver_to_group(&h.telegram, G1, &pr_entity(), REPO_ID)
            .await
            .unwrap(),
        SendResult::Sent { status: 0 }
    );
    let calls = h.fake.take();
    assert_eq!(calls.len(), 1);
    let out = &golden("telegram/pr-open")["output"];
    let mut want = json!({
        "chat_id": G1,
        "text": out["text"],
        "parse_mode": "HTML",
        "link_preview_options": {"is_disabled": true},
        "reply_markup": out["reply_markup"],
        "message_thread_id": 1001,
    });
    if out.get("reply_markup").is_none() {
        want.as_object_mut().unwrap().remove("reply_markup");
    }
    assert_eq!(calls[0].body, want, "pr-open byte for byte");
    assert_calls_safe(&calls, &[]);

    // The run card is interactive, with the group's people in the order the store reads them
    // (lower(github_login), telegram_people_login), as the Worker sends it.
    assert_eq!(
        deliver_to_group(&h.telegram, G1, &run_entity(), REPO_ID)
            .await
            .unwrap(),
        SendResult::Sent { status: 0 }
    );
    let calls = h.fake.take();
    assert_eq!(calls.len(), 1);
    let state = match load_entity(&h.db, &run_entity())
        .await
        .unwrap()
        .unwrap()
        .state
    {
        EntityState::Run(s) => s,
        EntityState::Pr(_) => unreachable!(),
    };
    let rendered = render_telegram_run(
        &state,
        &options(&["Arsh1a", "dana", "eve", "frank", "h1n054ur", "mark"]),
    )
    .unwrap();
    let mut want = message_body(G1, &rendered);
    want["message_thread_id"] = json!(1002);
    assert_eq!(calls[0].body, want);
    assert!(
        calls[0].raw.contains("callback_data"),
        "ownership buttons for the linked people"
    );
    assert_calls_safe(&calls, &[]);
}

#[tokio::test]
async fn a_hidden_run_takes_its_card_down() {
    let h = harness().await;
    follow(&h, G1, REPO_ID, &[(RouteKind::Deploys, Some(1019))]).await;
    let run = run_entity();
    seed_entity_golden(&h, &run, "telegram/run-skipped-hidden").await;
    let (db, entity) = (&h.db, &run);
    let seed_card = || async move {
        save_message(db, G1, entity, Some(1019), 4242, 0)
            .await
            .unwrap();
    };
    let deliver = || deliver_to_group(&h.telegram, G1, &run, REPO_ID);
    seed_card().await;
    assert_eq!(deliver().await.unwrap(), SendResult::Sent { status: 0 });
    let calls = h.fake.take();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].method, "deleteMessage");
    assert_eq!(
        calls[0].raw,
        format!("{{\"chat_id\":{G1},\"message_id\":4242}}")
    );
    assert!(message_row(&h.db, G1, &run, 1019).await.is_none());

    // Nothing up: nothing to take down.
    assert_eq!(deliver().await.unwrap(), SendResult::Sent { status: 0 });
    assert!(h.fake.take().is_empty());

    // Already gone in Telegram: forgotten too.
    seed_card().await;
    h.fake
        .respond(|_, _| refuse(400, "Bad Request: message to delete not found"));
    assert_eq!(deliver().await.unwrap(), SendResult::Sent { status: 0 });
    assert!(message_row(&h.db, G1, &run, 1019).await.is_none());

    // Refused: dropped, the card stays remembered, and a delete never counts a topic as gone.
    for description in [
        "Bad Request: message can't be deleted for everyone",
        "Bad Request: message thread not found",
    ] {
        seed_card().await;
        h.fake.respond(move |_, _| refuse(400, description));
        assert_eq!(
            deliver().await.unwrap(),
            SendResult::Drop {
                status: 400,
                reason: "refused".into()
            },
            "{description}"
        );
        assert!(message_row(&h.db, G1, &run, 1019).await.is_some());
    }
    assert_eq!(route_flags(&h.db, G1, "deploys").await, (0, 0));

    // Too fast: retried later, kept.
    h.fake.respond(|_, _| limited(3));
    assert_eq!(
        deliver().await.unwrap(),
        SendResult::Retry {
            status: 429,
            after: Some(3.0)
        }
    );
    assert!(message_row(&h.db, G1, &run, 1019).await.is_some());
}

#[tokio::test]
async fn every_text_is_escaped_with_the_at_joiner() {
    let h = harness().await;
    follow(&h, G1, REPO_ID, &[(RouteKind::Activity, Some(1031))]).await;
    seed_entity_golden(&h, &pr_entity(), "telegram/pr-injection").await;
    deliver_to_group(&h.telegram, G1, &pr_entity(), REPO_ID)
        .await
        .unwrap();
    let card = h.fake.take();
    assert_eq!(
        text(&card[0]),
        golden("telegram/pr-injection")["output"]["text"]
    );
    assert!(text(&card[0]).contains(&format!("@{WJ}everyone")));
    assert!(!text(&card[0]).contains("<script"));
    assert_calls_safe(&card, &[]);

    // A review body full of markup, to a person linked under a login full of markup, found by GitHub id.
    link(&h, G1, OTHER, "\"><b>@x", Some(ARSH), Notify::Mention).await;
    link(&h, G1, HANI, "h1n054ur", None, Notify::Mention).await;
    let review = route_intent("route-pr-review-requested-user");
    deliver_intent(&h.telegram, &review).await.unwrap();
    let changes = golden_intent("intent-changes-requested-injection");
    deliver_intent(&h.telegram, &changes).await.unwrap();
    let calls = h.fake.take();
    assert_eq!(calls.len(), 2);
    assert_eq!(
        text(&calls[0]).lines().next().unwrap(),
        format!("<a href=\"tg://user?id={OTHER}\">\"&gt;&lt;b&gt;@{WJ}x</a>")
    );
    assert_eq!(
        text(&calls[1]),
        format!(
            "<a href=\"tg://user?id={HANI}\">h1n054ur</a>\n{}",
            golden("telegram/intent-changes-requested-injection")["output"]["text"]
                .as_str()
                .unwrap()
        )
    );
    assert_calls_safe(&calls[..1], &[OTHER]);
    assert_calls_safe(&calls[1..], &[HANI]);
}

// ---------------------------------------------------------------------------------------------------------------
// Intents (telegram-people.test.ts:618)

#[tokio::test]
async fn a_mention_carries_one_tg_link_in_the_activity_topic_and_is_sent_once() {
    let h = harness().await;
    seed_settings(&h.db).await;
    follow(
        &h,
        G1,
        REPO_ID,
        &[
            (RouteKind::Activity, Some(1041)),
            (RouteKind::Deploys, Some(1042)),
        ],
    )
    .await;
    link(&h, G1, OTHER, "Arsh1a", Some(ARSH), Notify::Mention).await;
    link(&h, G1, HANI, "h1n054ur", None, Notify::Mention).await;
    webhook(
        &h,
        "route-pr-review-requested-user",
        "delivery-pr-review-requested-user",
    )
    .await;
    flush(&h).await;
    let calls = h.fake.calls();
    let mentions: Vec<&Call> = calls.iter().filter(|c| text(c).contains("tg://")).collect();
    assert_eq!(mentions.len(), 1, "one mention next to the PR card");
    let m = mentions[0];
    let intent = route_intent("route-pr-review-requested-user");
    let body = render_telegram_intent(&intent, &options(&["Arsh1a", "h1n054ur"]));
    let mut want = message_body(G1, &telegram_mention(&body, OTHER, "Arsh1a"));
    want["message_thread_id"] = json!(1041);
    assert_eq!(m.body, want);
    assert_eq!(
        keys(m),
        [
            "chat_id",
            "text",
            "parse_mode",
            "link_preview_options",
            "reply_markup",
            "message_thread_id"
        ]
    );
    assert_eq!(
        text(m).lines().next().unwrap(),
        format!("<a href=\"tg://user?id={OTHER}\">Arsh1a</a>")
    );
    assert!(text(m).contains("<b>🟡 Review requested: #"));
    let all: String = calls.iter().map(|c| c.raw.clone()).collect();
    assert_eq!(all.matches("tg://").count(), 1);
    assert_calls_safe(&calls, &[OTHER]);
    assert_eq!(
        sends(&h.db, &intent_key(&intent)).await,
        vec![format!("telegram-mention:{G1}:{OTHER}")]
    );

    // Redelivered: already sent, nobody pinged twice.
    h.fake.take();
    h.services.queue.send(&review_job(intent)).await.unwrap();
    flush(&h).await;
    assert!(h.fake.calls().is_empty());
}

#[tokio::test]
async fn a_dm_goes_once_across_groups_straight_to_the_person() {
    let h = harness().await;
    let (a, b) = (G1, G2);
    follow(&h, a, REPO_ID, &[(RouteKind::Activity, Some(1043))]).await;
    follow(&h, b, REPO_ID, &[(RouteKind::Activity, Some(1044))]).await;
    follow(&h, G3, 888, &[(RouteKind::Activity, Some(1045))]).await;
    link(&h, a, OTHER, "Arsh1a", Some(ARSH), Notify::Dm).await;
    link(&h, b, OTHER, "arsh1a", None, Notify::Dm).await;
    link(&h, G3, OTHER, "Arsh1a", Some(ARSH), Notify::Dm).await;
    link(&h, a, HANI, "h1n054ur", None, Notify::Mention).await;
    let intent = route_intent("route-pr-review-requested-user");
    assert_eq!(
        deliver_intent(&h.telegram, &intent).await.unwrap(),
        SendResult::Sent { status: 200 }
    );
    let calls = h.fake.take();
    assert_eq!(calls.len(), 1, "one private message across two groups");
    let body = render_telegram_intent(&intent, &options(&["Arsh1a", "h1n054ur"]));
    assert_eq!(calls[0].body, message_body(OTHER, &body));
    assert_eq!(
        keys(&calls[0]),
        [
            "chat_id",
            "text",
            "parse_mode",
            "link_preview_options",
            "reply_markup"
        ]
    );
    assert!(!text(&calls[0]).contains("tg://"));
    assert_calls_safe(&calls, &[]);
    assert_eq!(
        sends(&h.db, &intent_key(&intent)).await,
        vec![format!("telegram-dm:{OTHER}")]
    );
    // Already sent: nothing, and nothing to fold.
    assert_eq!(
        deliver_intent(&h.telegram, &intent).await.unwrap(),
        SendResult::Sent { status: 0 }
    );

    // Off, and someone nobody linked: nothing.
    sqlx::query("UPDATE telegram_people SET notify = 'off' WHERE telegram_user_id = ?")
        .bind(OTHER)
        .execute(&h.db)
        .await
        .unwrap();
    assert_eq!(
        deliver_intent(&h.telegram, &rekey(&intent, "tp-off"))
            .await
            .unwrap(),
        SendResult::Sent { status: 0 }
    );
    let mut stranger = serde_json::to_value(rekey(&intent, "tp-nobody")).unwrap();
    stranger["to"] = json!({"login": "stranger", "id": 1});
    deliver_intent(&h.telegram, &serde_json::from_value(stranger).unwrap())
        .await
        .unwrap();
    assert!(h.fake.calls().is_empty());
    assert_eq!(count(&h.db, "SELECT COUNT(*) FROM sends").await, 1);
}

#[tokio::test]
async fn incidents_go_to_the_deploys_topic_else_the_group_itself() {
    let h = harness().await;
    let (a, b) = (G1, G2);
    follow(
        &h,
        a,
        REPO_ID,
        &[
            (RouteKind::Activity, Some(1045)),
            (RouteKind::Deploys, Some(1046)),
        ],
    )
    .await;
    follow(
        &h,
        b,
        REPO_ID,
        &[(RouteKind::Activity, None), (RouteKind::Deploys, None)],
    )
    .await;
    for (chat, base) in [(a, 5_000_000_010), (b, 5_000_000_020)] {
        for (i, login) in ["Arsh1a", "h1n054ur", "mark"].iter().enumerate() {
            link(&h, chat, base + i as i64, login, None, Notify::Mention).await;
        }
    }
    let intent = golden_intent("intent-incident-handed-interactive");
    assert_eq!(
        deliver_intent(&h.telegram, &intent).await.unwrap(),
        SendResult::Sent { status: 200 }
    );
    let calls = h.fake.take();
    assert_eq!(calls.len(), 2);
    let out = &golden("telegram/intent-incident-handed-interactive")["output"];
    let card: TelegramMessage = TelegramMessage {
        text: out["text"].as_str().unwrap().to_string(),
        reply_markup: None,
    };
    let mut want_a = message_body(a, &telegram_mention(&card, 5_000_000_012, "mark"));
    want_a["reply_markup"] = out["reply_markup"].clone();
    want_a["message_thread_id"] = json!(1046);
    assert_eq!(calls[0].body, want_a);
    let mut want_b = message_body(b, &telegram_mention(&card, 5_000_000_022, "mark"));
    want_b["reply_markup"] = out["reply_markup"].clone();
    assert_eq!(calls[1].body, want_b);
    assert!(calls[1].body.get("message_thread_id").is_none());
    assert!(calls[0].raw.contains("own:take:7"));
    assert_calls_safe(&calls[..1], &[5_000_000_012]);
    assert_calls_safe(&calls[1..], &[5_000_000_022]);

    // Found by GitHub id after a login change.
    link(&h, a, OTHER, "old-login", Some(ARSH), Notify::Mention).await;
    deliver_intent(&h.telegram, &route_intent("route-pr-review-requested-user"))
        .await
        .unwrap();
    let firsts: Vec<String> = h
        .fake
        .take()
        .iter()
        .filter(|c| c.body["chat_id"] == a)
        .map(|c| text(c).lines().next().unwrap().to_string())
        .collect();
    assert_eq!(
        firsts,
        vec![format!("<a href=\"tg://user?id={OTHER}\">old-login</a>")]
    );
}

#[tokio::test]
async fn a_mention_into_a_deleted_topic_marks_its_route_for_repair() {
    let h = harness().await;
    follow(
        &h,
        G1,
        REPO_ID,
        &[
            (RouteKind::Activity, Some(1053)),
            (RouteKind::Deploys, Some(1054)),
        ],
    )
    .await;
    link(&h, G1, OTHER, "Arsh1a", Some(ARSH), Notify::Mention).await;
    h.fake
        .respond(|_, _| refuse(400, "Bad Request: message thread not found"));
    let intent = route_intent("route-pr-review-requested-user");
    assert_eq!(
        deliver_intent(&h.telegram, &intent).await.unwrap(),
        SendResult::Drop {
            status: 400,
            reason: "topic-gone".into()
        }
    );
    assert!(sends(&h.db, &intent_key(&intent)).await.is_empty());
    assert_eq!(route_flags(&h.db, G1, "activity").await, (1, 1));
    assert_eq!(route_flags(&h.db, G1, "deploys").await, (0, 0));
    assert_eq!(hold_of(&h.db, G1).await, None, "a refusal holds nothing");

    // Other refusals of a mention: dropped, route untouched.
    follow(&h, G2, REPO_ID, &[(RouteKind::Activity, Some(2053))]).await;
    link(&h, G2, OTHER, "Arsh1a", Some(ARSH), Notify::Mention).await;
    h.fake
        .respond(|_, _| refuse(400, "Bad Request: can't parse entities: x"));
    assert_eq!(
        deliver_intent(&h.telegram, &rekey(&intent, "tp-bad-html"))
            .await
            .unwrap(),
        SendResult::Drop {
            status: 400,
            reason: "bad-html".into()
        }
    );
    assert_eq!(route_flags(&h.db, G2, "activity").await, (0, 0));
}

#[tokio::test]
async fn paused_removed_and_refused_private_messages_are_never_retried_or_recorded() {
    let h = harness().await;
    let (p, r, x) = (G1, G2, G3);
    follow(&h, p, REPO_ID, &[(RouteKind::Activity, Some(1047))]).await;
    sqlx::query("UPDATE telegram_routes SET paused = 1 WHERE chat_id = ?")
        .bind(p)
        .execute(&h.db)
        .await
        .unwrap();
    link(&h, p, OTHER, "Arsh1a", Some(ARSH), Notify::Mention).await;
    follow(&h, r, REPO_ID, &[(RouteKind::Activity, Some(1048))]).await;
    seed_group(&h.db, r, "removed", Some(NOW)).await;
    link(&h, r, OTHER, "Arsh1a", Some(ARSH), Notify::Mention).await;
    let intent = route_intent("route-pr-review-requested-user");
    assert_eq!(
        deliver_intent(&h.telegram, &intent).await.unwrap(),
        SendResult::Sent { status: 0 }
    );
    assert!(h.fake.calls().is_empty());

    follow(&h, x, REPO_ID, &[(RouteKind::Activity, Some(1049))]).await;
    link(&h, x, OTHER, "Arsh1a", Some(ARSH), Notify::Dm).await;
    let cases: [(Reply, SendResult); 4] = [
        (
            refuse(
                403,
                "Forbidden: bot can't initiate conversation with a user",
            ),
            SendResult::Drop {
                status: 403,
                reason: "dm-blocked".into(),
            },
        ),
        (
            refuse(400, "Bad Request: chat not found"),
            SendResult::Drop {
                status: 400,
                reason: "refused".into(),
            },
        ),
        (
            limited(9),
            SendResult::Retry {
                status: 429,
                after: Some(9.0),
            },
        ),
        (
            raw(502, "bad gateway"),
            SendResult::Retry {
                status: 0,
                after: Some(30.0),
            },
        ),
    ];
    for (i, (answer, want)) in cases.into_iter().enumerate() {
        let answer = Arc::new(Mutex::new(Some(answer)));
        h.fake.respond(move |c, n| {
            answer
                .lock()
                .unwrap()
                .take()
                .unwrap_or_else(|| default_reply(c, n))
        });
        assert_eq!(
            deliver_intent(&h.telegram, &rekey(&intent, &format!("tp-refused-{i}")))
                .await
                .unwrap(),
            want
        );
    }
    assert_eq!(count(&h.db, "SELECT COUNT(*) FROM sends").await, 0);
    assert_eq!(
        hold_of(&h.db, x).await,
        None,
        "a private message never holds the group"
    );
    assert_eq!(route_flags(&h.db, x, "activity").await, (0, 0));
}

#[tokio::test]
async fn a_card_429_holds_the_mention_while_a_dm_still_goes_out() {
    let h = harness().await;
    seed_settings(&h.db).await;
    follow(&h, G1, REPO_ID, &[(RouteKind::Activity, Some(1050))]).await;
    link(&h, G1, OTHER, "Arsh1a", Some(ARSH), Notify::Mention).await;
    // A card for the same group hits Telegram's limit first: the group is held for 20 s.
    h.fake.respond(|c, n| {
        if c.body["chat_id"] == G1 {
            limited(20)
        } else {
            default_reply(c, n)
        }
    });
    webhook(&h, "route-pr-opened", "tp-card").await;
    consume(&h).await;
    h.manual.advance(3_000);
    eventually("the card is refused", || async {
        h.fake.calls().len() == 1
    })
    .await;
    let held_from = h.clock.now_ms();
    eventually("the group is held", || async {
        hold_of(&h.db, G1).await == Some(held_from + 20_000)
    })
    .await;
    h.fake.respond(default_reply);
    h.fake.take();

    let intent = route_intent("route-pr-review-requested-user");
    assert_eq!(
        deliver_intent(&h.telegram, &intent).await.unwrap(),
        SendResult::Retry {
            status: 429,
            after: Some(20.0)
        }
    );
    h.manual.advance(5_000);
    assert_eq!(
        deliver_intent(&h.telegram, &intent).await.unwrap(),
        SendResult::Retry {
            status: 429,
            after: Some(15.0)
        }
    );
    assert!(h.fake.calls().is_empty(), "a held mention makes no call");
    assert!(sends(&h.db, &intent_key(&intent)).await.is_empty());

    // The same person asks for private messages: those go straight out during the hold (notify.ts:57).
    link(&h, G1, OTHER, "Arsh1a", Some(ARSH), Notify::Dm).await;
    assert_eq!(
        deliver_intent(&h.telegram, &intent).await.unwrap(),
        SendResult::Sent { status: 200 }
    );
    let calls = h.fake.take();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].body["chat_id"], OTHER);
    assert_eq!(
        sends(&h.db, &intent_key(&intent)).await,
        vec![format!("telegram-dm:{OTHER}")]
    );
    assert_eq!(
        hold_of(&h.db, G1).await,
        Some(held_from + 20_000),
        "the hold stands"
    );
    assert_eq!(
        count(
            &h.db,
            "SELECT COUNT(*) FROM runtime_marks WHERE platform = 'telegram'"
        )
        .await,
        1,
        "the card still waits"
    );
}

#[tokio::test]
async fn a_mention_429_holds_the_groups_cards_until_retry_after() {
    let h = harness().await;
    seed_settings(&h.db).await;
    follow(&h, G1, REPO_ID, &[(RouteKind::Activity, Some(1051))]).await;
    link(&h, G1, OTHER, "Arsh1a", Some(ARSH), Notify::Mention).await;
    h.fake.respond(|_, _| limited(30));
    let intent = route_intent("route-pr-review-requested-user");
    assert_eq!(
        deliver_intent(&h.telegram, &intent).await.unwrap(),
        SendResult::Retry {
            status: 429,
            after: Some(30.0)
        }
    );
    assert_eq!(hold_of(&h.db, G1).await, Some(NOW + 30_000));
    h.fake.respond(default_reply);
    h.fake.take();

    webhook(&h, "route-pr-opened", "tp-card-2").await;
    consume(&h).await;
    h.manual.advance(3_000);
    settle().await;
    assert!(
        h.fake.calls().is_empty(),
        "the card waits for the mention's hold"
    );
    // NOW + 6 s so far: the hold ends at NOW + 30 s.
    h.manual.advance(23_999);
    settle().await;
    assert!(h.fake.calls().is_empty(), "nothing before retry_after");
    h.manual.advance(1);
    eventually("the card goes once the hold ends", || async {
        h.fake.calls().len() == 1
    })
    .await;
    assert!(
        !text(&h.fake.calls()[0]).contains("tg://"),
        "the card, not the mention"
    );
}

#[tokio::test]
async fn an_intent_retry_wins_with_the_longest_wait() {
    let h = harness().await;
    follow(&h, G1, REPO_ID, &[(RouteKind::Activity, Some(1061))]).await;
    follow(&h, G2, REPO_ID, &[(RouteKind::Activity, Some(1062))]).await;
    link(&h, G1, OTHER, "Arsh1a", Some(ARSH), Notify::Mention).await;
    link(&h, G2, HANI, "Arsh1a", Some(ARSH), Notify::Dm).await;
    let script: Arc<Mutex<VecDeque<Reply>>> = Arc::new(Mutex::new(VecDeque::from([
        limited(4),
        raw(502, "bad gateway"),
    ])));
    h.fake
        .respond(move |_, _| script.lock().unwrap().pop_front().unwrap());
    // The mention's 429 (4 s) and the private message's failure (30 s): the first retry's status, the longest wait.
    assert_eq!(
        deliver_intent(&h.telegram, &route_intent("route-pr-review-requested-user"))
            .await
            .unwrap(),
        SendResult::Retry {
            status: 429,
            after: Some(30.0)
        }
    );
    let calls = h.fake.take();
    assert_eq!(
        calls
            .iter()
            .map(|c| c.body["chat_id"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        vec![G1, HANI]
    );
    assert_eq!(count(&h.db, "SELECT COUNT(*) FROM sends").await, 0);
    assert_eq!(hold_of(&h.db, G1).await, Some(NOW + 4_000));
    assert_eq!(hold_of(&h.db, G2).await, None);
}

#[tokio::test]
async fn the_actor_delivers_telegram_targets_by_chat_id() {
    let h = harness().await;
    follow(&h, G1, REPO_ID, &[(RouteKind::Activity, Some(1071))]).await;
    seed_entity_golden(&h, &pr_entity(), "telegram/pr-open").await;
    let deliver = deliverer(h.telegram.clone());
    assert_eq!(
        deliver(CardTarget {
            platform: Platform::Telegram,
            space: G1.to_string(),
            entity: pr_entity(),
            repo_id: REPO_ID,
        })
        .await,
        Ok(SendResult::Sent { status: 0 })
    );
    assert_eq!(h.fake.sends_to(G1).len(), 1);
    assert!(
        deliver(CardTarget {
            platform: Platform::Telegram,
            space: "not-a-chat".into(),
            entity: pr_entity(),
            repo_id: REPO_ID,
        })
        .await
        .is_err()
    );
}

// ---------------------------------------------------------------------------------------------------------------
// Removed and public groups after 30 days (telegram-people.test.ts:1104, telegram-cards.test.ts:518)

async fn seed_gone(db: &SqlitePool, chat: i64, status: &str, removed_at: Option<i64>) {
    seed_group(db, chat, status, removed_at).await;
    let space = chat.to_string();
    let rows = [
        "INSERT INTO telegram_routes (chat_id, repo_id, kind, thread_id, created_by, created_at, updated_at) VALUES (?1, 1, 'activity', NULL, 1, 0, 0)",
        "INSERT INTO telegram_group_repos (chat_id, repo_id, installation_id, full_name, connected_by_telegram, connected_by_github, created_at) VALUES (?1, 1, 11, 'o/r', 1, 1, 0)",
        "INSERT INTO telegram_messages (chat_id, entity, thread_id, message_id, updated_at) VALUES (?1, 'pr:1:1', 0, 1, ?3)",
        "INSERT INTO telegram_people (chat_id, telegram_user_id, github_login, notify, created_at) VALUES (?1, 5000000001, 'octo', 'mention', 0)",
        "INSERT INTO telegram_digests (chat_id, kind, telegram_user_id, via, tz, times, created_at, updated_at) VALUES (?1, 'team', 0, 'group', 'UTC', '[]', 0, 0)",
        "INSERT INTO telegram_email_relays (chat_id, secret_ciphertext, secret_iv, key_version, created_at, updated_at) VALUES (?1, 'c', 'i', 1, 0, 0)",
        "INSERT INTO link_sessions (nonce, platform, space_id, user_id, created_at, expires_at) VALUES ('telegram-' || ?2, 'telegram', ?2, '1', 0, ?3)",
        "INSERT INTO link_sessions (nonce, platform, space_id, user_id, created_at, expires_at) VALUES ('discord-' || ?2, 'discord', ?2, '1', 0, ?3)",
    ];
    for sql in rows {
        sqlx::query(sql)
            .bind(chat)
            .bind(&space)
            .bind(NOW)
            .execute(db)
            .await
            .unwrap();
    }
}

const PURGED_TABLES: [&str; 7] = [
    "telegram_routes",
    "telegram_group_repos",
    "telegram_messages",
    "telegram_people",
    "telegram_digests",
    "telegram_email_relays",
    "telegram_groups",
];

async fn rows_for(db: &SqlitePool, chat: i64) -> Vec<(String, i64)> {
    let mut out = Vec::new();
    for t in PURGED_TABLES {
        let n: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {t} WHERE chat_id = ?"))
            .bind(chat)
            .fetch_one(db)
            .await
            .unwrap();
        out.push((t.to_string(), n));
    }
    for platform in ["telegram", "discord"] {
        let n: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM link_sessions WHERE platform = ? AND space_id = ?",
        )
        .bind(platform)
        .bind(chat.to_string())
        .fetch_one(db)
        .await
        .unwrap();
        out.push((format!("link_sessions:{platform}"), n));
    }
    out
}

/// Every purged table at `n` rows, Discord's link session always kept.
fn all_rows(n: i64) -> Vec<(String, i64)> {
    PURGED_TABLES
        .iter()
        .map(|t| (t.to_string(), n))
        .chain([
            ("link_sessions:telegram".to_string(), n),
            ("link_sessions:discord".to_string(), 1),
        ])
        .collect()
}

#[tokio::test]
async fn removed_and_public_groups_are_purged_after_30_days_and_only_those() {
    let db = memory_db().await;
    let (removed, public, recent, exact, active) = (-701, -702, -703, -704, -705);
    seed_gone(&db, removed, "removed", Some(NOW - 31 * DAY)).await;
    seed_gone(&db, public, "public", Some(NOW - 40 * DAY)).await;
    seed_gone(&db, recent, "removed", Some(NOW - 29 * DAY)).await;
    seed_gone(&db, exact, "public", Some(NOW - 30 * DAY)).await;
    seed_gone(&db, active, "active", None).await;
    assert_eq!(purge_removed_groups(&db, NOW).await.unwrap(), 2);
    assert_eq!(rows_for(&db, removed).await, all_rows(0));
    assert_eq!(rows_for(&db, public).await, all_rows(0));
    for kept in [recent, exact, active] {
        assert_eq!(rows_for(&db, kept).await, all_rows(1), "{kept}");
    }
    let audit: Vec<(String, String, String, i64)> =
        sqlx::query_as("SELECT actor, action, subject, at FROM audit ORDER BY subject")
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(
        audit,
        vec![
            ("purge".into(), "group.deleted".into(), "-701".into(), NOW),
            ("purge".into(), "group.deleted".into(), "-702".into(), NOW),
        ]
    );
    assert_eq!(purge_removed_groups(&db, NOW).await.unwrap(), 0);
}

#[tokio::test]
async fn the_daily_job_purges_removed_groups() {
    let h = harness().await;
    seed_gone(&h.db, -711, "removed", Some(NOW - 31 * DAY)).await;
    seed_gone(&h.db, -712, "removed", Some(NOW)).await;
    daily_job(h.telegram.clone())(NOW).await;
    assert_eq!(rows_for(&h.db, -711).await, all_rows(0));
    assert_eq!(rows_for(&h.db, -712).await, all_rows(1));
    assert!(h.fake.calls().is_empty(), "the purge calls no Bot API");
}

// ---------------------------------------------------------------------------------------------------------------
// Logs: ids and outcomes only (telegram-cards.test.ts:504, telegram-people.test.ts:721)

/// Captures what the fmt subscriber writes, for the no-payload-in-logs check (tests/ingest.rs pattern).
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

/// One global subscriber sees every callsite (a thread default misses callsites another test reached first), and
/// its writer keeps only this test's thread. The current thread test runtime keeps every task of this test there.
#[tokio::test]
async fn logs_hold_ids_and_outcomes_never_payload_text_or_the_token() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        // Only this crate's events: the HTTP and SQL libraries' own traces are not the Worker's logs.
        tracing_subscriber::fmt()
            .with_writer(ThreadLogs)
            .with_ansi(false)
            .with_env_filter(tracing_subscriber::EnvFilter::new("gitnotify=trace"))
            .init();
    });
    let logs = Logs::default();
    CAPTURE.with(|c| *c.borrow_mut() = Some(logs.clone()));
    let h = harness().await;
    seed_settings(&h.db).await;
    follow(&h, G1, REPO_ID, &[(RouteKind::Activity, Some(1020))]).await;
    follow(&h, G2, REPO_ID, &[(RouteKind::Activity, Some(1021))]).await;
    link(&h, G1, OTHER, "Arsh1a", Some(ARSH), Notify::Mention).await;
    link(&h, G2, HANI, "Arsh1a", Some(ARSH), Notify::Dm).await;
    h.fake.respond(|c, n| {
        let chat = c.body["chat_id"].as_i64().unwrap_or_default();
        if chat == G1 {
            refuse(400, "Bad Request: message thread not found")
        } else if chat > 0 {
            refuse(
                403,
                "Forbidden: bot can't initiate conversation with a user",
            )
        } else {
            default_reply(c, n)
        }
    });
    webhook(
        &h,
        "route-pr-review-requested-user",
        "delivery-pr-review-requested-user",
    )
    .await;
    flush(&h).await;
    // The response echoes the token: still never logged.
    h.fake
        .respond(|_, _| refuse(400, &format!("Bad Request: token {BOT_TOKEN} rejected")));
    seed_entity_golden(&h, &run_entity(), "telegram/run-ci-incident-interactive").await;
    follow(&h, G2, REPO_ID, &[(RouteKind::Deploys, Some(1022))]).await;
    deliver_to_group(&h.telegram, G2, &run_entity(), REPO_ID)
        .await
        .unwrap();
    assert!(!h.fake.calls().is_empty());
    let text = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    for wanted in [
        G1.to_string().as_str(),
        G2.to_string().as_str(),
        "topic-gone",
        "dm-blocked",
        "refused",
        "card",
        "intent",
    ] {
        assert!(
            text.contains(wanted),
            "{wanted:?} missing from the logs: {text}"
        );
    }
    for secret_text in [
        "Add the billing page",
        "Arsh1a",
        &OTHER.to_string(),
        &HANI.to_string(),
        BOT_TOKEN,
        "fake-telegram-test-token",
        "inline_keyboard",
        "callback_data",
        "parse_mode",
        "thread not found",
        "initiate conversation",
        "rejected",
        "tg://",
        "<b>",
        "/bot",
    ] {
        assert!(!text.contains(secret_text), "{secret_text:?} in logs");
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Wiring with the Discord and Slack rows: server::with_telegram over server::with_slack and server::integrations.
mod wiring {
    use super::*;
    use gitnotify::discord::client::{Discord, DiscordConfig};
    use gitnotify::server::{integrations, start_with, with_slack, with_telegram};
    use gitnotify::slack::client::{Slack, SlackConfig};

    async fn wired() -> H {
        let db = memory_db().await;
        let (clock, manual) = Clock::manual(NOW);
        let fake = Fake::start().await;
        let telegram = Telegram::new(
            db.clone(),
            clock.clone(),
            config(&fake, Duration::from_secs(5)),
        );
        // Discord and Slack point at the same fake: with no server or workspace seeded they are never called.
        let discord = Discord::new(
            db.clone(),
            clock.clone(),
            DiscordConfig {
                api_base: format!("{}/discord", fake.base),
                bot_token: Some("fake-discord-token".into()),
                application_id: Some("app-1".into()),
                master_key: None,
                interactive: false,
                timeout: Duration::from_secs(5),
            },
        );
        let slack = Slack::new(
            db.clone(),
            clock.clone(),
            SlackConfig {
                api_base: format!("{}/slack", fake.base),
                master_key: None,
                timeout: Duration::from_secs(5),
            },
        );
        let services = start_with(
            db.clone(),
            clock.clone(),
            with_telegram(with_slack(integrations(discord), slack), telegram.clone()),
        )
        .await
        .unwrap();
        let app = router(AppState::new(
            db.clone(),
            clock.clone(),
            services.queue.clone(),
            Some(SECRET.into()),
        ));
        settle().await;
        H {
            db,
            manual,
            clock,
            app,
            services,
            fake,
            telegram,
        }
    }

    #[tokio::test]
    async fn cards_and_intents_reach_telegram_through_the_wired_server() {
        let h = wired().await;
        seed_settings(&h.db).await;
        follow(&h, G1, REPO_ID, &[(RouteKind::Activity, Some(1081))]).await;
        link(&h, G1, OTHER, "Arsh1a", Some(ARSH), Notify::Mention).await;
        webhook(
            &h,
            "route-pr-review-requested-user",
            "delivery-pr-review-requested-user",
        )
        .await;
        flush(&h).await;
        let calls = h.fake.calls();
        assert!(
            calls.iter().all(|c| c.path.starts_with("/bot")),
            "only Telegram is called"
        );
        assert_eq!(h.fake.sends().len(), 2, "the PR card and the mention");
        assert_eq!(
            calls.iter().filter(|c| text(c).contains("tg://")).count(),
            1
        );
        assert_calls_safe(&calls, &[OTHER]);
    }

    #[tokio::test]
    async fn the_daily_cron_purges_removed_groups_next_to_the_other_jobs() {
        let h = wired().await;
        seed_gone(&h.db, -721, "removed", Some(NOW - 40 * DAY)).await;
        // NOW is 12:00 UTC: the next daily fire is 03:17 the day after.
        h.manual.advance(15 * 60 * 60 * 1000 + 17 * 60 * 1000 - 1);
        settle().await;
        assert_eq!(rows_for(&h.db, -721).await, all_rows(1));
        h.manual.advance(1);
        eventually("the removed group is purged", || async {
            count(
                &h.db,
                "SELECT COUNT(*) FROM telegram_groups WHERE chat_id = -721",
            )
            .await
                == 0
        })
        .await;
        assert_eq!(rows_for(&h.db, -721).await, all_rows(0));
    }
}
