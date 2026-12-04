//! Everything a Telegram group needs beyond card delivery, end to end through the axum router with the webhook's
//! secret header (a fake secret made here), the real queue and consumer on a manual clock, and a stateful fake of
//! the Bot API. Held to cloud/tests/integration/telegram-webhook.test.ts, telegram-setup.test.ts,
//! telegram-admin.test.ts, telegram-connect.test.ts:119 to 276, telegram-people.test.ts:314 to 617 and 868 to
//! 1019, and cloud/tests/unit/telegram-text.test.ts (parseCommand).
#[path = "support/telegram_fake.rs"]
mod fake;
mod support;

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use fake::{BOT_ID, Bot, Fake};
use gitnotify::config::Config;
use gitnotify::github::GitHub;
use gitnotify::ingest::entity::{DeliverIntent, unconfigured_deliverers, unconfigured_work};
use gitnotify::runtime::clock::{Clock, ManualClock};
use gitnotify::runtime::queue::{Job, Queue, Tag, TelegramWorkJob};
use gitnotify::server::{AppState, Integrations, Services, router, start_with, with_telegram};
use gitnotify::shared::connect::Links;
use gitnotify::telegram::admin::DESCRIPTIONS;
use gitnotify::telegram::app::{COMMAND_LIMIT, COMMAND_WINDOW_MS, TelegramApp};
use gitnotify::telegram::client::{Telegram, TelegramConfig};
use gitnotify::telegram::commands::{
    ANONYMOUS, DM_BLOCKED, DM_FAILED, DM_SENT, DONE_DM, DONE_MENTION, DONE_OFF, FORGET_ASK,
    LINK_BLOCKED, NOT_LINKED, NOTIFY_ASK, NOTIFY_DM_BLOCKED, PRIVATE_CHAT, REFUSAL, START_CONNECT,
    START_LINK, START_NOTIFY, UNKNOWN_ROLE, WELCOME, help,
};
use gitnotify::telegram::health::{DAY, purge_removed_groups};
use gitnotify::telegram::names::RouteKind;
use gitnotify::telegram::people::{
    Notify, Person, forget_person, person_by_user, save_person, set_notify,
};
use gitnotify::telegram::setup::{run_repair, run_setup};
use gitnotify::telegram::store::{ChatRoute, Group, group_by_chat, migrate_group, routes_in};
use gitnotify::telegram::text::{COMMANDS, ParsedCommand, parse_command};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use support::{NOW, eventually, memory_db, settle};
use tower::ServiceExt;

const GITHUB_SECRET: &str = "test-webhook-secret";
/// An obviously fake bot token, made here (the shape `<bot id>:<secret>`). Never a real one.
const BOT_TOKEN: &str = "123456789:fake-telegram-test-token";
const ADMIN_TOKEN: &str = "test-admin-token";
const PUBLIC: &str = "https://gitnotify.test";
const BOT: &str = "gitnotify_app_bot";
const HANI: i64 = 5_000_000_001;
const OTHER: i64 = 5_000_000_002;
const ARSH: i64 = 5_000_000_003;
/// The user Telegram shows as the sender of an anonymous admin's message.
const ANONYMOUS_ADMIN_BOT: i64 = 1_087_968_824;
const G1: i64 = -1_001_000_000_401;
const G2: i64 = -1_001_000_000_402;
const BASIC: i64 = -4_000_401;
const REPO_ID: i64 = 701;
const REPO: &str = "h1n054ur/PingFlare";
const ACTIVITY_COLOR: i64 = 0x6fb9f0;
const DEPLOYS_COLOR: i64 = 0x8eee98;
/// U+2060, the word joiner `html()` puts after every `@`.
const WJ: char = '\u{2060}';

/// The webhook secret given to setWebhook, made here.
fn secret() -> String {
    format!("fake-tg-secret-{}", "7".repeat(24))
}

// ---------------------------------------------------------------------------------------------------------------
// Harness: the real server, queue, consumer and Telegram work on a manual clock, against the fake Bot API.

struct H {
    db: SqlitePool,
    manual: ManualClock,
    app: Router,
    services: Option<Services>,
    queue: Queue,
    fake: Fake,
    telegram: Telegram,
    /// The app the router serves, for its limits.
    tg: Option<TelegramApp>,
}

struct Options {
    secret: Option<String>,
    bot_token: Option<String>,
    bot_username: String,
    admin_token: Option<String>,
    public_url: Option<String>,
    links: Option<Links>,
    with_app: bool,
    /// Start the consumer. Without it, queued jobs stay in `runtime_queue` for the test to read.
    consumer: bool,
}

fn links() -> Links {
    Links::new(
        GitHub::default(),
        Some("client-1".into()),
        Some("client-secret-1".into()),
        Some(PUBLIC.into()),
        Some("gitnotify".into()),
    )
}

impl Default for Options {
    fn default() -> Self {
        Options {
            secret: Some(secret()),
            bot_token: Some(BOT_TOKEN.into()),
            bot_username: BOT.into(),
            admin_token: Some(ADMIN_TOKEN.into()),
            public_url: Some(PUBLIC.into()),
            links: Some(links()),
            with_app: true,
            consumer: true,
        }
    }
}

async fn harness_with(o: Options) -> H {
    let db = memory_db().await;
    let (clock, manual) = Clock::manual(NOW);
    let fake = Fake::start().await;
    let telegram = Telegram::new(
        db.clone(),
        clock.clone(),
        TelegramConfig {
            api_base: fake.base.clone(),
            bot_token: o.bot_token.clone(),
            timeout: Duration::from_secs(5),
        },
    );
    let (services, queue) = if o.consumer {
        let deliver_intent: DeliverIntent = Arc::new(|_| Box::pin(async { Ok(Vec::new()) }));
        let base = Integrations {
            deliverers: unconfigured_deliverers(),
            deliver_intent,
            daily: Vec::new(),
            quarter: Vec::new(),
            work: unconfigured_work(),
        };
        let services = start_with(
            db.clone(),
            clock.clone(),
            with_telegram(base, telegram.clone()),
        )
        .await
        .unwrap();
        let queue = services.queue.clone();
        (Some(services), queue)
    } else {
        (None, Queue::new(db.clone(), clock.clone()))
    };
    let mut state = AppState::new(db.clone(), clock, queue.clone(), Some(GITHUB_SECRET.into()));
    if let Some(links) = o.links {
        state = state.with_links(links);
    }
    let mut tg = None;
    if o.with_app {
        let app = TelegramApp::new(
            telegram.clone(),
            queue.clone(),
            o.secret,
            o.bot_username,
            o.admin_token,
            o.public_url,
        );
        tg = Some(app.clone());
        state = state.with_telegram_app(app);
    }
    let app = router(state);
    settle().await;
    H {
        db,
        manual,
        app,
        services,
        queue,
        fake,
        telegram,
        tg,
    }
}

async fn harness() -> H {
    harness_with(Options::default()).await
}

/// No consumer: queued jobs stay readable.
async fn quiet() -> H {
    harness_with(Options {
        consumer: false,
        ..Options::default()
    })
    .await
}

async fn done(h: H) {
    if let Some(services) = h.services {
        services.shutdown().await;
    }
    h.db.close().await;
}

async fn count(db: &SqlitePool, sql: &str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(db).await.unwrap()
}

async fn busy(h: &H) -> bool {
    h.queue.pending().await.unwrap() > 0
        || count(&h.db, "SELECT COUNT(*) FROM runtime_marks").await > 0
}

/// Moves the clock in 500 ms steps until the queue and every space's marks are empty.
async fn flush(h: &H) {
    for _ in 0..200 {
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

/// What is waiting in the queue, as the JSON bodies the Worker would have sent.
async fn queued(h: &H) -> Vec<Value> {
    let rows: Vec<String> = sqlx::query_scalar("SELECT body FROM runtime_queue ORDER BY id")
        .fetch_all(&h.db)
        .await
        .unwrap();
    rows.iter()
        .map(|b| serde_json::from_str(b).unwrap())
        .collect()
}

/// The last queued Telegram work job.
async fn work_job(h: &H) -> TelegramWorkJob {
    let last = queued(h).await.pop().expect("a queued job");
    match serde_json::from_value::<Job>(last).unwrap() {
        Job::TelegramSetup(job) | Job::TelegramRepair(job) => job,
        other => panic!("not a Telegram job: {other:?}"),
    }
}

async fn audits(db: &SqlitePool) -> Vec<(String, String, String)> {
    sqlx::query_as("SELECT actor, action, subject FROM audit ORDER BY id")
        .fetch_all(db)
        .await
        .unwrap()
}

async fn audit_count(db: &SqlitePool, action: &str, subject: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM audit WHERE action = ? AND subject = ?")
        .bind(action)
        .bind(subject)
        .fetch_one(db)
        .await
        .unwrap()
}

struct Answer {
    status: StatusCode,
    text: String,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap_or(Value::Null)
    }

    /// The reply's text, `""` for an empty 200.
    fn reply_text(&self) -> String {
        self.json()["text"].as_str().unwrap_or_default().to_string()
    }
}

async fn send(h: &H, request: Request<Body>) -> Answer {
    let response = h.app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    Answer {
        status,
        text: String::from_utf8_lossy(&bytes).into(),
    }
}

/// POSTs raw bytes to the webhook with this secret header (None: no header).
async fn post_raw(h: &H, raw: Vec<u8>, header: Option<&str>) -> Answer {
    let mut request = Request::builder()
        .method("POST")
        .uri("/telegram/webhook")
        .header("content-type", "application/json");
    if let Some(s) = header {
        request = request.header("x-telegram-bot-api-secret-token", s);
    }
    send(h, request.body(Body::from(raw)).unwrap()).await
}

/// telegram-helpers.ts:118 tgPost: the update with Telegram's secret header.
async fn tg_post(h: &H, update: &Value) -> Answer {
    post_raw(h, update.to_string().into_bytes(), Some(&secret())).await
}

/// Forgets every command limit, so a test's commands are not limited by the ones before.
fn fresh_limits(h: &H) {
    if let Some(tg) = &h.tg {
        tg.limits.lock().unwrap().clear();
    }
}

static NEXT_UPDATE: AtomicI64 = AtomicI64::new(1);
static NEXT_MESSAGE: AtomicI64 = AtomicI64::new(1);

fn now_s(h: &H) -> i64 {
    h.manual.now() / 1000
}

fn user(id: i64) -> Value {
    json!({"id": id, "is_bot": false, "first_name": format!("User {id}")})
}

/// telegram-helpers.ts:24 chat: a supergroup titled `Test group` unless told otherwise.
fn chat(id: i64) -> Value {
    chat_with(id, "supergroup", Some("Test group"), None, false)
}

fn forum_chat(id: i64) -> Value {
    chat_with(id, "supergroup", Some("Test group"), None, true)
}

fn chat_with(
    id: i64,
    kind: &str,
    title: Option<&str>,
    username: Option<&str>,
    forum: bool,
) -> Value {
    let mut c = json!({"id": id, "type": kind});
    if kind == "private" {
        c["first_name"] = json!("Someone");
    } else if let Some(t) = title {
        c["title"] = json!(t);
    }
    if let Some(u) = username {
        c["username"] = json!(u);
    }
    if forum {
        c["is_forum"] = json!(true);
    }
    c
}

/// telegram-helpers.ts:42 botMember.
fn bot_member(status: &str, can_manage_topics: bool) -> Value {
    let bot = json!({"id": BOT_ID, "is_bot": true, "first_name": "GitNotify", "username": BOT});
    match status {
        "administrator" => json!({
            "status": status, "user": bot, "can_be_edited": false, "is_anonymous": false,
            "can_manage_chat": true, "can_delete_messages": true, "can_invite_users": true,
            "can_pin_messages": true, "can_manage_topics": can_manage_topics,
        }),
        "restricted" => {
            json!({"status": status, "user": bot, "is_member": true, "can_send_messages": false, "until_date": 0})
        }
        "kicked" => json!({"status": status, "user": bot, "until_date": 0}),
        _ => json!({"status": status, "user": bot}),
    }
}

/// telegram-helpers.ts:72 memberUpdate, done by `HANI` at `date` (seconds).
fn member_update(c: &Value, from: Value, to: Value, date: i64) -> Value {
    json!({
        "update_id": NEXT_UPDATE.fetch_add(1, Ordering::Relaxed),
        "my_chat_member": {"chat": c, "from": user(HANI), "date": date, "old_chat_member": from, "new_chat_member": to},
    })
}

/// telegram-helpers.ts:90 messageUpdate: a text starting with `/` carries a `bot_command` entity at offset 0 over
/// its first word (length in UTF-16 units).
fn message_update(c: &Value, text: Option<&str>, by: i64, date: i64, thread: Option<i64>) -> Value {
    let mut m = json!({
        "message_id": NEXT_MESSAGE.fetch_add(1, Ordering::Relaxed),
        "from": user(by),
        "chat": c,
        "date": date,
    });
    if let Some(t) = thread {
        m["message_thread_id"] = json!(t);
        m["is_topic_message"] = json!(true);
    }
    if let Some(t) = text {
        m["text"] = json!(t);
        if t.starts_with('/') {
            let first = t.split(char::is_whitespace).next().unwrap_or("");
            m["entities"] = json!([{"type": "bot_command", "offset": 0, "length": first.encode_utf16().count()}]);
        }
    }
    json!({"update_id": NEXT_UPDATE.fetch_add(1, Ordering::Relaxed), "message": m})
}

/// A command from `by` in `c`, now, with the limits forgotten first.
async fn command(h: &H, c: &Value, text: &str, by: i64) -> Answer {
    fresh_limits(h);
    let u = message_update(c, Some(text), by, now_s(h), None);
    let a = tg_post(h, &u).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    a
}

async fn command_text(h: &H, c: &Value, text: &str, by: i64) -> String {
    command(h, c, text, by).await.reply_text()
}

/// The JSON keys of a value, in the order they were written.
fn keys(v: &Value) -> Vec<String> {
    v.as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------------------------
// Seeds.

struct GroupSeed {
    kind: &'static str,
    title: Option<&'static str>,
    is_forum: i64,
    status: &'static str,
    bot_status: &'static str,
    can_manage_topics: i64,
    member_date: i64,
    added_at: Option<i64>,
    removed_at: Option<i64>,
}

impl Default for GroupSeed {
    fn default() -> Self {
        GroupSeed {
            kind: "supergroup",
            title: Some("Test group"),
            is_forum: 0,
            status: "active",
            bot_status: "member",
            can_manage_topics: 0,
            member_date: 0,
            added_at: Some(NOW),
            removed_at: None,
        }
    }
}

/// A forum where GitNotify is an admin with Manage Topics.
fn forum() -> GroupSeed {
    GroupSeed {
        is_forum: 1,
        bot_status: "administrator",
        can_manage_topics: 1,
        ..GroupSeed::default()
    }
}

/// telegram-helpers.ts:171 seedGroup.
async fn seed_group(db: &SqlitePool, chat_id: i64, o: GroupSeed) {
    sqlx::query("INSERT OR REPLACE INTO telegram_groups (chat_id, type, title, is_forum, status, bot_status, can_manage_topics, member_date, migrated_from, added_at, removed_at, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, NULL, ?, ?, ?, ?)")
        .bind(chat_id).bind(o.kind).bind(o.title).bind(o.is_forum).bind(o.status).bind(o.bot_status)
        .bind(o.can_manage_topics).bind(o.member_date).bind(o.added_at).bind(o.removed_at).bind(NOW).bind(NOW)
        .execute(db).await.unwrap();
}

type GroupRow = (
    String,
    Option<String>,
    i64,
    String,
    String,
    i64,
    i64,
    Option<i64>,
    Option<i64>,
    Option<i64>,
);

/// type, title, is_forum, status, bot_status, can_manage_topics, member_date, migrated_from, added_at, removed_at.
async fn group_row(db: &SqlitePool, chat_id: i64) -> Option<GroupRow> {
    sqlx::query_as("SELECT type, title, is_forum, status, bot_status, can_manage_topics, member_date, migrated_from, added_at, removed_at FROM telegram_groups WHERE chat_id = ?")
        .bind(chat_id).fetch_optional(db).await.unwrap()
}

async fn group_count(db: &SqlitePool) -> i64 {
    count(db, "SELECT count(*) FROM telegram_groups").await
}

/// telegram-setup.test.ts:47 connectRepo.
async fn connect_repo(db: &SqlitePool, chat_id: i64, repo_id: i64, full_name: &str) {
    sqlx::query("INSERT OR REPLACE INTO telegram_group_repos (chat_id, repo_id, installation_id, full_name, connected_by_telegram, connected_by_github, created_at) VALUES (?, ?, 11, ?, ?, 78293294, ?)")
        .bind(chat_id).bind(repo_id).bind(full_name).bind(HANI).bind(NOW).execute(db).await.unwrap();
}

/// telegram-setup.test.ts:58 seedRoute: `thread` None is the group itself.
async fn seed_route(
    db: &SqlitePool,
    chat_id: i64,
    repo_id: i64,
    kind: &str,
    thread: Option<i64>,
    paused: i64,
    needs_repair: i64,
) {
    sqlx::query("INSERT OR REPLACE INTO telegram_routes (chat_id, repo_id, kind, thread_id, paused, needs_repair, created_by, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)")
        .bind(chat_id).bind(repo_id).bind(kind).bind(thread).bind(paused).bind(needs_repair).bind(HANI).bind(NOW).bind(NOW)
        .execute(db).await.unwrap();
}

/// kind, thread_id, paused, needs_repair, by kind.
async fn routes(
    db: &SqlitePool,
    chat_id: i64,
    repo_id: i64,
) -> Vec<(String, Option<i64>, i64, i64)> {
    sqlx::query_as("SELECT kind, thread_id, paused, needs_repair FROM telegram_routes WHERE chat_id = ? AND repo_id = ? ORDER BY kind")
        .bind(chat_id).bind(repo_id).fetch_all(db).await.unwrap()
}

async fn link(db: &SqlitePool, chat_id: i64, user: i64, login: &str, notify: Notify) {
    save_person(
        db,
        &Person {
            chat_id,
            telegram_user_id: user,
            github_login: login.into(),
            github_user_id: None,
            notify,
        },
        NOW,
    )
    .await
    .unwrap();
}

async fn seed_incident(db: &SqlitePool) -> i64 {
    sqlx::query(
        "INSERT INTO incidents (key, repo_id, repo, kind, scope, status, owner, merger, author, pr, pr_url, first_run, first_number, last_run, failures, opened_at, updated_at)
         VALUES ('k', ?, ?, 'ci', 'main', 'open', 'Arsh1a', 'Arsh1a', 'h1n054ur', 42, 'https://github.com/x/y/pull/42', ?, 7, ?, 2, 0, 0)",
    )
    .bind(REPO_ID)
    .bind(REPO)
    .bind(format!("run:{REPO_ID}:1:1"))
    .bind(format!("run:{REPO_ID}:2:1"))
    .execute(db)
    .await
    .unwrap();
    sqlx::query_scalar("SELECT id FROM incidents WHERE key = 'k'")
        .fetch_one(db)
        .await
        .unwrap()
}

async fn owner(db: &SqlitePool, id: i64) -> String {
    sqlx::query_scalar("SELECT owner FROM incidents WHERE id = ?")
        .bind(id)
        .fetch_one(db)
        .await
        .unwrap()
}

/// A group following `REPO` with both routes in the group itself, and `HANI` linked as `h1n054ur`.
async fn seed_following(h: &H, chat_id: i64) {
    seed_group(&h.db, chat_id, GroupSeed::default()).await;
    connect_repo(&h.db, chat_id, REPO_ID, REPO).await;
    seed_route(&h.db, chat_id, REPO_ID, "activity", None, 0, 0).await;
    seed_route(&h.db, chat_id, REPO_ID, "deploys", None, 0, 0).await;
    link(&h.db, chat_id, HANI, "h1n054ur", Notify::Mention).await;
}

async fn sessions(db: &SqlitePool) -> Vec<(String, String, String, String)> {
    sqlx::query_as("SELECT nonce, space_id, user_id, purpose FROM link_sessions WHERE platform = 'telegram' ORDER BY created_at, nonce")
        .fetch_all(db).await.unwrap()
}

/// The bot's group reply for `text`: `sendMessage` with the reply under the command.
fn group_reply(chat_id: i64, text: &str, message_id: i64) -> Value {
    json!({
        "method": "sendMessage",
        "chat_id": chat_id,
        "text": text,
        "parse_mode": "HTML",
        "link_preview_options": {"is_disabled": true},
        "reply_parameters": {"message_id": message_id, "allow_sending_without_reply": true},
    })
}

// ---------------------------------------------------------------------------------------------------------------
// Part 1: settings, parsing, stores.

#[tokio::test]
async fn config_reads_the_telegram_webhook_settings() {
    let config = Config::from_map([
        ("TELEGRAM_BOT_TOKEN", BOT_TOKEN),
        ("TELEGRAM_WEBHOOK_SECRET", "secret-1"),
        ("TELEGRAM_BOT_USERNAME", BOT),
        ("ADMIN_TOKEN", "admin-1"),
        ("PUBLIC_URL", PUBLIC),
    ])
    .unwrap();
    assert_eq!(config.telegram_webhook_secret.as_deref(), Some("secret-1"));
    assert_eq!(config.telegram_bot_username.as_deref(), Some(BOT));
    let debug = format!("{config:?}");
    assert!(debug.contains("telegram_webhook_secret: true"));
    assert!(!debug.contains("secret-1"));
    let empty = Config::from_map([
        ("TELEGRAM_WEBHOOK_SECRET", ""),
        ("TELEGRAM_BOT_USERNAME", ""),
    ])
    .unwrap();
    assert!(empty.telegram_webhook_secret.is_none());
    assert!(empty.telegram_bot_username.is_none());

    let db = memory_db().await;
    let (clock, _) = Clock::manual(NOW);
    let telegram = Telegram::new(
        db.clone(),
        clock.clone(),
        TelegramConfig::from_config(&config),
    );
    let app = TelegramApp::from_config(
        &config,
        telegram.clone(),
        Queue::new(db.clone(), clock.clone()),
    );
    let app = app.unwrap();
    assert_eq!(app.webhook_secret.as_deref(), Some("secret-1"));
    assert_eq!(app.bot_username, BOT);
    assert_eq!(app.admin_token.as_deref(), Some("admin-1"));
    assert_eq!(app.public_url.as_deref(), Some(PUBLIC));
    assert!(app.limits.lock().unwrap().is_empty());
    let unset = TelegramApp::from_config(&empty, telegram, Queue::new(db.clone(), clock));
    assert!(unset.is_none());
    db.close().await;
}

#[tokio::test]
async fn config_without_a_bot_username_leaves_telegram_unconfigured() {
    let db = memory_db().await;
    let (clock, _) = Clock::manual(NOW);
    for (token, secret, username) in [
        (Some(BOT_TOKEN), Some("test-secret"), None),
        (Some(BOT_TOKEN), Some("test-secret"), Some("")),
        (None, Some("test-secret"), Some(BOT)),
        (Some(BOT_TOKEN), None, Some(BOT)),
    ] {
        let vars = [
            ("TELEGRAM_BOT_TOKEN", token),
            ("TELEGRAM_WEBHOOK_SECRET", secret),
            ("TELEGRAM_BOT_USERNAME", username),
        ]
        .into_iter()
        .filter_map(|(key, value)| value.map(|value| (key, value)));
        let config = Config::from_map(vars).unwrap();
        let telegram = Telegram::new(
            db.clone(),
            clock.clone(),
            TelegramConfig::from_config(&config),
        );
        assert!(
            TelegramApp::from_config(&config, telegram, Queue::new(db.clone(), clock.clone()))
                .is_none()
        );
    }
    db.close().await;
}

fn cmd(text: &str) -> Value {
    let first = text.split(char::is_whitespace).next().unwrap_or("");
    json!({"text": text, "entities": [{"type": "bot_command", "offset": 0, "length": first.encode_utf16().count()}]})
}

fn parsed(name: &'static str, addressed: bool, args: &[&str]) -> Option<ParsedCommand> {
    Some(ParsedCommand {
        name,
        addressed,
        args: args.iter().map(|a| a.to_string()).collect(),
    })
}

#[test]
fn parse_command_reads_only_a_leading_command_for_this_bot() {
    assert_eq!(
        COMMANDS,
        [
            "connect",
            "setup",
            "status",
            "repair",
            "link",
            "notify",
            "digest",
            "forget_me",
            "help"
        ]
    );
    assert_eq!(
        parse_command(&cmd("/help"), BOT),
        parsed("help", false, &[])
    );
    assert_eq!(
        parse_command(&cmd(&format!("/status@{BOT} now please")), BOT),
        parsed("status", true, &["now", "please"])
    );
    assert_eq!(
        parse_command(&cmd("/HELP@GitNotify_App_Bot"), BOT),
        parsed("help", true, &[])
    );
    assert_eq!(parse_command(&cmd("/help@otherbot"), BOT), None);
    assert_eq!(parse_command(&json!({"text": "hello /help"}), BOT), None);
    assert_eq!(
        parse_command(
            &json!({"text": "hello /help", "entities": [{"type": "bot_command", "offset": 6, "length": 5}]}),
            BOT
        ),
        None
    );
    assert_eq!(
        parse_command(
            &json!({"text": "/help", "entities": [{"type": "bold", "offset": 0, "length": 5}]}),
            BOT
        ),
        None
    );
    assert_eq!(parse_command(&json!({}), BOT), None);
    assert_eq!(
        parse_command(&cmd("/start"), BOT),
        parsed("start", false, &[])
    );
    assert_eq!(
        parse_command(&cmd("/forget_me"), BOT),
        parsed("forget_me", false, &[])
    );
    assert_eq!(
        parse_command(&cmd(&format!("/nope@{BOT}")), BOT),
        parsed("unknown", true, &[])
    );
    assert_eq!(
        parse_command(&cmd("/nope"), BOT),
        parsed("unknown", false, &[])
    );
    // Arguments split on any whitespace, as typed. Lengths count UTF-16 units.
    assert_eq!(
        parse_command(&cmd("/notify   DM\tnow\n"), BOT),
        parsed("notify", false, &["DM", "now"])
    );
    assert_eq!(
        parse_command(&cmd("/digest 😀 x"), BOT),
        parsed("digest", false, &["😀", "x"])
    );
    // Only the first entity counts, and only a string text.
    assert_eq!(
        parse_command(
            &json!({"text": "/help", "entities": [{"type": "bold", "offset": 0, "length": 1}, {"type": "bot_command", "offset": 0, "length": 5}]}),
            BOT
        ),
        None
    );
    assert_eq!(
        parse_command(
            &json!({"text": 5, "entities": [{"type": "bot_command", "offset": 0, "length": 5}]}),
            BOT
        ),
        None
    );
    assert_eq!(
        parse_command(
            &json!({"text": "", "entities": [{"type": "bot_command", "offset": 0, "length": 0}]}),
            BOT
        ),
        None
    );
    // Without a configured username, a command addressed to any bot is someone else's.
    assert_eq!(parse_command(&cmd(&format!("/help@{BOT}")), ""), None);
    assert_eq!(parse_command(&cmd("/help"), ""), parsed("help", false, &[]));
}

#[tokio::test]
async fn groups_and_routes_read_as_the_worker() {
    let db = memory_db().await;
    seed_group(
        &db,
        G1,
        GroupSeed {
            title: None,
            is_forum: 1,
            status: "public",
            bot_status: "administrator",
            can_manage_topics: 1,
            member_date: 1_790_000_000,
            added_at: None,
            removed_at: Some(NOW + 5),
            ..GroupSeed::default()
        },
    )
    .await;
    assert_eq!(
        group_by_chat(&db, G1).await.unwrap(),
        Some(Group {
            chat_id: G1,
            kind: "supergroup".into(),
            title: None,
            is_forum: true,
            status: "public".into(),
            bot_status: "administrator".into(),
            can_manage_topics: true,
            member_date: 1_790_000_000,
            migrated_from: None,
            added_at: None,
            removed_at: Some(NOW + 5),
            created_at: NOW,
            updated_at: NOW,
        })
    );
    assert_eq!(group_by_chat(&db, G2).await.unwrap(), None);
    connect_repo(&db, G1, 2, "o/b-repo").await;
    connect_repo(&db, G1, 1, "o/a-repo").await;
    connect_repo(&db, G2, 3, "o/elsewhere").await;
    seed_route(&db, G1, 2, "deploys", Some(12), 1, 1).await;
    seed_route(&db, G1, 2, "activity", None, 0, 0).await;
    seed_route(&db, G1, 1, "deploys", Some(11), 0, 0).await;
    seed_route(&db, G2, 3, "activity", None, 0, 0).await;
    // A route whose repository is no longer connected is not listed (the join).
    seed_route(&db, G1, 9, "activity", None, 0, 0).await;
    let route = |repo_id, full_name: &str, kind, thread_id, paused, needs_repair| ChatRoute {
        repo_id,
        full_name: full_name.into(),
        kind,
        thread_id,
        paused,
        needs_repair,
    };
    assert_eq!(
        routes_in(&db, G1).await.unwrap(),
        vec![
            route(1, "o/a-repo", RouteKind::Deploys, Some(11), false, false),
            route(2, "o/b-repo", RouteKind::Activity, None, false, false),
            route(2, "o/b-repo", RouteKind::Deploys, Some(12), true, true),
        ]
    );
    db.close().await;
}

#[tokio::test]
async fn notify_and_forget_touch_only_that_person_in_that_group() {
    let db = memory_db().await;
    link(&db, G1, HANI, "h1n054ur", Notify::Mention).await;
    link(&db, G2, HANI, "h1n054ur", Notify::Mention).await;
    link(&db, G1, OTHER, "someone", Notify::Mention).await;
    assert!(set_notify(&db, G1, HANI, Notify::Dm).await.unwrap());
    assert!(!set_notify(&db, G1, ARSH, Notify::Off).await.unwrap());
    assert_eq!(
        person_by_user(&db, G1, HANI).await.unwrap().unwrap().notify,
        Notify::Dm
    );
    assert_eq!(
        person_by_user(&db, G2, HANI).await.unwrap().unwrap().notify,
        Notify::Mention
    );
    for target in [
        format!("telegram-dm:{HANI}"),
        format!("telegram-mention:{G1}:{HANI}"),
        format!("telegram-dm:{G1}:{HANI}"),
        format!("telegram-email:{G1}:{HANI}"),
        format!("telegram-mention:{G2}:{HANI}"),
        format!("telegram-mention:{G1}:{OTHER}"),
    ] {
        sqlx::query("INSERT INTO sends (delivery_id, target, sent_at) VALUES ('d1', ?, ?)")
            .bind(target)
            .bind(NOW)
            .execute(&db)
            .await
            .unwrap();
    }
    for (chat, kind, who) in [
        (G1, "person", HANI),
        (G1, "team", 0),
        (G2, "person", HANI),
        (G1, "person", OTHER),
    ] {
        sqlx::query("INSERT INTO telegram_digests (chat_id, kind, telegram_user_id, thread_id, via, tz, times, created_at, updated_at) VALUES (?, ?, ?, NULL, 'dm', 'UTC', '[\"09:00\"]', ?, ?)")
            .bind(chat).bind(kind).bind(who).bind(NOW).bind(NOW).execute(&db).await.unwrap();
    }
    assert_eq!(forget_person(&db, G1, HANI, NOW + 1).await.unwrap(), (1, 5));
    assert!(person_by_user(&db, G1, HANI).await.unwrap().is_none());
    assert!(person_by_user(&db, G2, HANI).await.unwrap().is_some());
    assert!(person_by_user(&db, G1, OTHER).await.unwrap().is_some());
    assert_eq!(count(&db, "SELECT count(*) FROM sends").await, 2);
    assert_eq!(count(&db, "SELECT count(*) FROM telegram_digests").await, 3);
    assert_eq!(
        audits(&db).await,
        vec![(
            format!("telegram:{HANI}"),
            "person.forget".into(),
            G1.to_string()
        )]
    );
    assert_eq!(forget_person(&db, G1, HANI, NOW + 2).await.unwrap(), (0, 0));
    assert_eq!(audits(&db).await.len(), 2);
    db.close().await;
}

/// Every `telegram_*` table there is, so a new one fails this test until the move, the purge and the forget and
/// revocation paths know it (CLAUDE.md).
const TELEGRAM_TABLES: [&str; 7] = [
    "telegram_digests",
    "telegram_email_relays",
    "telegram_group_repos",
    "telegram_groups",
    "telegram_messages",
    "telegram_people",
    "telegram_routes",
];

async fn seed_every_table(db: &SqlitePool, chat_id: i64) {
    seed_group(
        db,
        chat_id,
        GroupSeed {
            kind: "group",
            is_forum: 1,
            ..GroupSeed::default()
        },
    )
    .await;
    connect_repo(db, chat_id, REPO_ID, REPO).await;
    seed_route(db, chat_id, REPO_ID, "activity", Some(5), 0, 0).await;
    link(db, chat_id, HANI, "h1n054ur", Notify::Dm).await;
    sqlx::query("INSERT INTO telegram_messages (chat_id, entity, thread_id, message_id, updated_at) VALUES (?, 'pr:1:2', 0, 77, ?)")
        .bind(chat_id).bind(NOW).execute(db).await.unwrap();
    sqlx::query("INSERT INTO telegram_digests (chat_id, kind, telegram_user_id, thread_id, via, tz, times, created_at, updated_at) VALUES (?, 'team', 0, NULL, 'group', 'UTC', '[\"09:00\"]', ?, ?)")
        .bind(chat_id).bind(NOW).bind(NOW).execute(db).await.unwrap();
    sqlx::query("INSERT INTO telegram_email_relays (chat_id, url, secret_ciphertext, secret_iv, key_version, status, created_at, updated_at) VALUES (?, 'https://relay.test', 'c', 'i', 1, 'active', ?, ?)")
        .bind(chat_id).bind(NOW).bind(NOW).execute(db).await.unwrap();
}

async fn rows_of(db: &SqlitePool, chat_id: i64) -> Vec<i64> {
    let mut out = Vec::new();
    for table in TELEGRAM_TABLES {
        out.push(
            sqlx::query_scalar(&format!("SELECT count(*) FROM {table} WHERE chat_id = ?"))
                .bind(chat_id)
                .fetch_one(db)
                .await
                .unwrap(),
        );
    }
    out
}

#[tokio::test]
async fn a_supergroup_migration_moves_every_telegram_table_once() {
    let db = memory_db().await;
    let tables: Vec<String> = sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE 'telegram\\_%' ESCAPE '\\' ORDER BY name")
        .fetch_all(&db).await.unwrap();
    assert_eq!(
        tables, TELEGRAM_TABLES,
        "a new telegram_* table needs migrate_group, the purge and forget"
    );
    seed_every_table(&db, BASIC).await;
    migrate_group(&db, BASIC, G1, NOW + 10).await.unwrap();
    // Everything moved but the cards (their message ids belong to the old chat).
    assert_eq!(rows_of(&db, BASIC).await, vec![0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(rows_of(&db, G1).await, vec![1, 1, 1, 1, 0, 1, 1]);
    let row = group_row(&db, G1).await.unwrap();
    assert_eq!(
        (row.0.as_str(), row.2, row.7, row.8),
        ("supergroup", 1, Some(BASIC), Some(NOW))
    );
    assert_eq!(
        audit_count(&db, "group.migrated", &format!("{BASIC}->{G1}")).await,
        1
    );
    // A second upgrade message finds nothing to move and writes no audit.
    migrate_group(&db, BASIC, G1, NOW + 11).await.unwrap();
    assert_eq!(
        audit_count(&db, "group.migrated", &format!("{BASIC}->{G1}")).await,
        1
    );
    assert_eq!(rows_of(&db, G1).await, vec![1, 1, 1, 1, 0, 1, 1]);
    // A group never recorded: nothing written, no audit.
    migrate_group(&db, -4_000_999, G2, NOW).await.unwrap();
    assert!(group_row(&db, G2).await.is_none());
    assert_eq!(
        audit_count(&db, "group.migrated", &format!("-4000999->{G2}")).await,
        0
    );
    db.close().await;
}

#[tokio::test]
async fn a_migration_keeps_the_new_supergroups_own_rows() {
    let db = memory_db().await;
    seed_every_table(&db, BASIC).await;
    // The new supergroup was recorded first, with its own person row for the same user.
    seed_group(
        &db,
        G1,
        GroupSeed {
            title: Some("New title"),
            ..GroupSeed::default()
        },
    )
    .await;
    link(&db, G1, HANI, "new-login", Notify::Off).await;
    migrate_group(&db, BASIC, G1, NOW + 10).await.unwrap();
    let row = group_row(&db, G1).await.unwrap();
    assert_eq!((row.1.as_deref(), row.7), (Some("New title"), Some(BASIC)));
    let person = person_by_user(&db, G1, HANI).await.unwrap().unwrap();
    assert_eq!(
        (person.github_login.as_str(), person.notify),
        ("new-login", Notify::Off)
    );
    assert_eq!(rows_of(&db, BASIC).await, vec![0, 0, 0, 0, 0, 0, 0]);
    db.close().await;
}

// ---------------------------------------------------------------------------------------------------------------
// Part 2: the endpoint, membership, upgrades, public groups, everything else dropped.

#[tokio::test]
async fn the_secret_is_checked_before_anything_is_read() {
    let h = harness().await;
    let update = message_update(&chat(G1), Some("/help"), HANI, now_s(&h), None);
    let wrong = format!("{}x", secret());
    for header in [None, Some(""), Some("wrong"), Some(wrong.as_str())] {
        let a = post_raw(&h, update.to_string().into_bytes(), header).await;
        assert_eq!(a.status, StatusCode::UNAUTHORIZED, "{header:?}");
        assert_eq!(a.json(), json!({"error": "invalid secret"}));
    }
    // Not even a body that isn't JSON is looked at.
    let a = post_raw(&h, b"not json".to_vec(), Some("wrong")).await;
    assert_eq!(a.status, StatusCode::UNAUTHORIZED);
    assert_eq!(group_count(&h.db).await, 0);
    assert!(h.fake.calls().is_empty());
    done(h).await;
}

#[tokio::test]
async fn without_a_webhook_secret_the_route_answers_503_and_large_bodies_413() {
    let h = harness_with(Options {
        secret: None,
        ..Options::default()
    })
    .await;
    for header in [None, Some("")] {
        let a = post_raw(&h, b"{}".to_vec(), header).await;
        assert_eq!(a.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(a.json(), json!({"error": "not configured"}));
    }
    done(h).await;
    let h = harness_with(Options {
        with_app: false,
        ..Options::default()
    })
    .await;
    let a = post_raw(&h, b"{}".to_vec(), Some(&secret())).await;
    assert_eq!(
        (a.status, a.json()),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error": "not configured"})
        )
    );
    done(h).await;
    let h = harness().await;
    let big = vec![b' '; 64 * 1024 + 1];
    let a = post_raw(&h, big, Some(&secret())).await;
    assert_eq!(
        (a.status, a.json()),
        (
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({"error": "payload too large"})
        )
    );
    // Exactly 64 KiB passes the limit and is then read as JSON.
    let a = post_raw(&h, vec![b' '; 64 * 1024], Some(&secret())).await;
    assert_eq!(
        (a.status, a.json()),
        (StatusCode::BAD_REQUEST, json!({"error": "invalid JSON"}))
    );
    // Other methods on the route are not found.
    let a = send(
        &h,
        Request::builder()
            .method("GET")
            .uri("/telegram/webhook")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(
        (a.status, a.json()),
        (StatusCode::NOT_FOUND, json!({"error": "not found"}))
    );
    done(h).await;
}

#[tokio::test]
async fn a_body_that_is_not_json_is_refused_once_the_secret_matches() {
    let h = harness().await;
    let a = post_raw(&h, b"{not json".to_vec(), Some(&secret())).await;
    assert_eq!(
        (a.status, a.json()),
        (StatusCode::BAD_REQUEST, json!({"error": "invalid JSON"}))
    );
    // JSON that is not an object is an update with nothing in it.
    for raw in ["null", "[]", "5", "\"x\"", "{}"] {
        let a = post_raw(&h, raw.as_bytes().to_vec(), Some(&secret())).await;
        assert_eq!((a.status, a.text.as_str()), (StatusCode::OK, ""), "{raw}");
    }
    assert!(h.fake.calls().is_empty());
    done(h).await;
}

#[tokio::test]
async fn the_bot_added_to_a_private_group_is_recorded_audited_and_says_hello() {
    let h = harness().await;
    let date = now_s(&h);
    let c = chat_with(G1, "supergroup", Some("Acme <team>"), None, true);
    let a = tg_post(
        &h,
        &member_update(
            &c,
            bot_member("left", false),
            bot_member("member", false),
            date,
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK);
    let reply = a.json();
    assert_eq!(
        reply,
        json!({"method": "sendMessage", "chat_id": G1, "text": WELCOME, "parse_mode": "HTML", "link_preview_options": {"is_disabled": true}})
    );
    assert_eq!(
        keys(&reply),
        [
            "method",
            "chat_id",
            "text",
            "parse_mode",
            "link_preview_options"
        ]
    );
    assert_eq!(
        group_row(&h.db, G1).await,
        Some((
            "supergroup".into(),
            Some("Acme <team>".into()),
            1,
            "active".into(),
            "member".into(),
            0,
            date,
            None,
            Some(NOW),
            None
        ))
    );
    assert_eq!(
        audits(&h.db).await,
        vec![(
            format!("telegram:{HANI}"),
            "group.added".into(),
            G1.to_string()
        )]
    );
    // A repeated join update is an update, not a second welcome.
    let a = tg_post(
        &h,
        &member_update(
            &c,
            bot_member("left", false),
            bot_member("member", false),
            date,
        ),
    )
    .await;
    assert_eq!((a.status, a.text.as_str()), (StatusCode::OK, ""));
    assert_eq!(audits(&h.db).await.len(), 1);
    // Nothing is sent to Telegram: the welcome rides on the response.
    assert!(h.fake.calls().is_empty());
    done(h).await;
}

#[tokio::test]
async fn a_basic_group_is_recorded_as_type_group_and_promotions_change_rights_quietly() {
    let h = harness().await;
    let date = now_s(&h);
    let basic = chat_with(BASIC, "group", Some("Basic"), None, false);
    let a = tg_post(
        &h,
        &member_update(
            &basic,
            bot_member("left", false),
            bot_member("member", false),
            date,
        ),
    )
    .await;
    assert_eq!(a.reply_text(), WELCOME);
    assert_eq!(group_row(&h.db, BASIC).await.unwrap().0, "group");
    let c = forum_chat(G1);
    tg_post(
        &h,
        &member_update(
            &c,
            bot_member("left", false),
            bot_member("member", false),
            date,
        ),
    )
    .await;
    let a = tg_post(
        &h,
        &member_update(
            &c,
            bot_member("member", false),
            bot_member("administrator", true),
            date + 1,
        ),
    )
    .await;
    assert_eq!((a.status, a.text.as_str()), (StatusCode::OK, ""));
    let row = group_row(&h.db, G1).await.unwrap();
    assert_eq!(
        (row.3.as_str(), row.4.as_str(), row.5, row.6),
        ("active", "administrator", 1, date + 1)
    );
    // Demoted back: no rights left, still no message.
    let a = tg_post(
        &h,
        &member_update(
            &c,
            bot_member("administrator", true),
            bot_member("member", false),
            date + 2,
        ),
    )
    .await;
    assert_eq!(a.text, "");
    let row = group_row(&h.db, G1).await.unwrap();
    assert_eq!((row.4.as_str(), row.5), ("member", 0));
    // Manage Topics only counts for an admin, and restricted but still a member stays restricted.
    tg_post(
        &h,
        &member_update(
            &c,
            bot_member("member", false),
            bot_member("restricted", false),
            date + 3,
        ),
    )
    .await;
    assert_eq!(group_row(&h.db, G1).await.unwrap().4, "restricted");
    assert_eq!(audit_count(&h.db, "group.added", &G1.to_string()).await, 1);
    done(h).await;
}

#[tokio::test]
async fn added_straight_in_as_admin_says_hello_and_a_creator_counts_as_admin() {
    let h = harness().await;
    let date = now_s(&h);
    let a = tg_post(
        &h,
        &member_update(
            &forum_chat(G1),
            bot_member("left", false),
            bot_member("administrator", true),
            date,
        ),
    )
    .await;
    assert_eq!(a.reply_text(), WELCOME);
    let row = group_row(&h.db, G1).await.unwrap();
    assert_eq!((row.4.as_str(), row.5), ("administrator", 1));
    let creator = json!({"status": "creator", "user": {"id": BOT_ID, "is_bot": true, "first_name": "GitNotify"}, "is_anonymous": false});
    let a = tg_post(
        &h,
        &member_update(&chat(G2), bot_member("kicked", false), creator, date),
    )
    .await;
    assert_eq!(a.reply_text(), WELCOME);
    let row = group_row(&h.db, G2).await.unwrap();
    // A creator has no can_manage_topics field, so no Manage Topics is recorded.
    assert_eq!((row.4.as_str(), row.5), ("administrator", 0));
    done(h).await;
}

#[tokio::test]
async fn removed_then_added_again_comes_back_and_older_updates_never_move_a_group_back() {
    let h = harness().await;
    let date = now_s(&h);
    let c = chat(G1);
    tg_post(
        &h,
        &member_update(
            &c,
            bot_member("left", false),
            bot_member("member", false),
            date,
        ),
    )
    .await;
    h.manual.advance(1000);
    let a = tg_post(
        &h,
        &member_update(
            &c,
            bot_member("member", false),
            bot_member("left", false),
            date + 10,
        ),
    )
    .await;
    assert_eq!((a.status, a.text.as_str()), (StatusCode::OK, ""));
    let row = group_row(&h.db, G1).await.unwrap();
    assert_eq!(
        (row.3.as_str(), row.4.as_str(), row.5, row.6, row.9),
        ("removed", "left", 0, date + 10, Some(NOW + 1000))
    );
    assert_eq!(
        audit_count(&h.db, "group.removed", &G1.to_string()).await,
        1
    );
    // An older join (out of order) changes nothing and says nothing.
    let a = tg_post(
        &h,
        &member_update(
            &c,
            bot_member("left", false),
            bot_member("member", false),
            date + 5,
        ),
    )
    .await;
    assert_eq!(a.text, "");
    assert_eq!(group_row(&h.db, G1).await.unwrap().3, "removed");
    // A second removal is noted but not audited again.
    tg_post(
        &h,
        &member_update(
            &c,
            bot_member("member", false),
            bot_member("kicked", false),
            date + 11,
        ),
    )
    .await;
    assert_eq!(
        audit_count(&h.db, "group.removed", &G1.to_string()).await,
        1
    );
    // Restricted and no longer a member counts as left.
    // Added again later: active, a fresh added_at, a welcome.
    h.manual.advance(1000);
    let a = tg_post(
        &h,
        &member_update(
            &c,
            bot_member("kicked", false),
            bot_member("member", false),
            date + 20,
        ),
    )
    .await;
    assert_eq!(a.reply_text(), WELCOME);
    let row = group_row(&h.db, G1).await.unwrap();
    assert_eq!(
        (row.3.as_str(), row.8, row.9),
        ("active", Some(NOW + 2000), None)
    );
    assert_eq!(audit_count(&h.db, "group.added", &G1.to_string()).await, 2);
    let gone = json!({"status": "restricted", "user": {"id": BOT_ID, "is_bot": true, "first_name": "GitNotify"}, "is_member": false, "until_date": 0});
    tg_post(
        &h,
        &member_update(&c, bot_member("member", false), gone, date + 30),
    )
    .await;
    let row = group_row(&h.db, G1).await.unwrap();
    assert_eq!((row.3.as_str(), row.4.as_str()), ("removed", "left"));
    // Leaving a group never recorded writes nothing.
    tg_post(
        &h,
        &member_update(
            &chat(G2),
            bot_member("member", false),
            bot_member("left", false),
            date,
        ),
    )
    .await;
    assert!(group_row(&h.db, G2).await.is_none());
    done(h).await;
}

#[tokio::test]
async fn a_public_group_is_refused_never_recorded_and_purged_after_30_days() {
    let h = harness().await;
    let date = now_s(&h);
    let public = chat_with(
        G1,
        "supergroup",
        Some("Public"),
        Some("public_group"),
        false,
    );
    let a = tg_post(
        &h,
        &member_update(
            &public,
            bot_member("left", false),
            bot_member("member", false),
            date,
        ),
    )
    .await;
    assert_eq!(
        a.json(),
        json!({"method": "sendMessage", "chat_id": G1, "text": REFUSAL, "parse_mode": "HTML", "link_preview_options": {"is_disabled": true}})
    );
    assert!(group_row(&h.db, G1).await.is_none());
    assert!(audits(&h.db).await.is_empty());
    // A recorded group that turned public is paused with its rights, audited once, and purged after 30 days.
    seed_every_table(&h.db, G2).await;
    let turned = chat_with(
        G2,
        "supergroup",
        Some("Now public"),
        Some("now_public"),
        false,
    );
    let a = tg_post(
        &h,
        &member_update(
            &turned,
            bot_member("member", false),
            bot_member("administrator", true),
            date,
        ),
    )
    .await;
    assert_eq!(a.text, "", "already a member: no second message");
    let row = group_row(&h.db, G2).await.unwrap();
    assert_eq!(
        (row.3.as_str(), row.4.as_str(), row.5, row.9),
        ("public", "administrator", 1, Some(NOW))
    );
    assert_eq!(audit_count(&h.db, "group.public", &G2.to_string()).await, 1);
    tg_post(
        &h,
        &member_update(
            &turned,
            bot_member("member", false),
            bot_member("administrator", true),
            date + 1,
        ),
    )
    .await;
    assert_eq!(audit_count(&h.db, "group.public", &G2.to_string()).await, 1);
    assert_eq!(
        purge_removed_groups(&h.db, NOW + 29 * DAY).await.unwrap(),
        0
    );
    assert_eq!(rows_of(&h.db, G2).await, vec![1, 1, 1, 1, 1, 1, 1]);
    assert_eq!(
        purge_removed_groups(&h.db, NOW + 31 * DAY).await.unwrap(),
        1
    );
    assert_eq!(rows_of(&h.db, G2).await, vec![0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(
        audit_count(&h.db, "group.deleted", &G2.to_string()).await,
        1
    );
    assert!(h.fake.calls().is_empty());
    done(h).await;
}

#[tokio::test]
async fn private_chats_channels_and_malformed_membership_updates_are_ignored() {
    let h = harness().await;
    let date = now_s(&h);
    for c in [
        chat_with(HANI, "private", None, None, false),
        chat_with(-1_002_000_000_001, "channel", Some("News"), None, false),
        chat_with(G1, "secret-chat", Some("Odd"), None, false),
    ] {
        let a = tg_post(
            &h,
            &member_update(
                &c,
                bot_member("left", false),
                bot_member("member", false),
                date,
            ),
        )
        .await;
        assert_eq!((a.status, a.text.as_str()), (StatusCode::OK, ""));
    }
    let mut odd = member_update(
        &chat(G2),
        bot_member("left", false),
        bot_member("member", false),
        date,
    );
    odd["my_chat_member"]["new_chat_member"]["status"] = json!("owner");
    tg_post(&h, &odd).await;
    let mut no_date = member_update(
        &chat(G2),
        bot_member("left", false),
        bot_member("member", false),
        date,
    );
    no_date["my_chat_member"]["date"] = json!("soon");
    tg_post(&h, &no_date).await;
    assert_eq!(group_count(&h.db).await, 0);
    assert!(audits(&h.db).await.is_empty());
    done(h).await;
}

#[tokio::test]
async fn upgrades_move_the_group_on_migrate_to_or_migrate_from_once() {
    let h = harness().await;
    seed_every_table(&h.db, BASIC).await;
    let mut to = message_update(
        &chat_with(BASIC, "group", Some("Test group"), None, false),
        None,
        HANI,
        now_s(&h),
        None,
    );
    to["message"]["migrate_to_chat_id"] = json!(G1);
    let a = tg_post(&h, &to).await;
    assert_eq!((a.status, a.text.as_str()), (StatusCode::OK, ""));
    assert_eq!(rows_of(&h.db, G1).await, vec![1, 1, 1, 1, 0, 1, 1]);
    // Telegram also sends migrate_from_chat_id from the new supergroup: nothing left to move, no second audit.
    let mut from = message_update(&chat(G1), None, HANI, now_s(&h), None);
    from["message"]["migrate_from_chat_id"] = json!(BASIC);
    tg_post(&h, &from).await;
    assert_eq!(
        audit_count(&h.db, "group.migrated", &format!("{BASIC}->{G1}")).await,
        1
    );
    // migrate_from_chat_id first works the same.
    seed_every_table(&h.db, -4_000_402).await;
    let mut first = message_update(&chat(G2), None, HANI, now_s(&h), None);
    first["message"]["migrate_from_chat_id"] = json!(-4_000_402);
    tg_post(&h, &first).await;
    assert_eq!(rows_of(&h.db, G2).await, vec![1, 1, 1, 1, 0, 1, 1]);
    assert_eq!(rows_of(&h.db, -4_000_402).await, vec![0, 0, 0, 0, 0, 0, 0]);
    // A group GitNotify never recorded: nothing.
    let mut unknown = message_update(
        &chat_with(-4_000_403, "group", Some("x"), None, false),
        None,
        HANI,
        now_s(&h),
        None,
    );
    unknown["message"]["migrate_to_chat_id"] = json!(-1_001_000_000_403_i64);
    tg_post(&h, &unknown).await;
    assert!(group_row(&h.db, -1_001_000_000_403).await.is_none());
    assert!(h.fake.calls().is_empty());
    done(h).await;
}

#[tokio::test]
async fn plain_messages_edits_and_unknown_updates_are_dropped_unread() {
    let h = harness().await;
    seed_group(&h.db, G1, GroupSeed::default()).await;
    let before = group_row(&h.db, G1).await;
    let date = now_s(&h);
    let mut updates = vec![
        message_update(
            &chat(G1),
            Some("hello team, the deploy is out"),
            HANI,
            date + 50,
            None,
        ),
        message_update(&chat(G2), Some("hello team"), HANI, date + 50, None),
        message_update(&chat(G1), None, HANI, date + 50, None),
        message_update(&chat(G1), Some("/nope"), HANI, date + 50, None),
        message_update(&chat(G1), Some("/help@otherbot"), HANI, date + 50, None),
        json!({"update_id": 1, "edited_message": {"message_id": 1, "chat": chat(G1), "date": date, "text": "/help"}}),
        json!({"update_id": 2, "channel_post": {"message_id": 1, "chat": chat(G1), "date": date, "text": "x"}}),
        json!({"update_id": 3, "message_reaction": {"chat": chat(G1)}}),
    ];
    // A message without its chat id or date is dropped too.
    let mut no_date = message_update(&chat(G2), Some("/help"), HANI, date, None);
    no_date["message"]["date"] = Value::Null;
    updates.push(no_date);
    for u in updates {
        let a = tg_post(&h, &u).await;
        assert_eq!((a.status, a.text.as_str()), (StatusCode::OK, ""), "{u}");
    }
    assert_eq!(group_row(&h.db, G1).await, before);
    assert!(group_row(&h.db, G2).await.is_none());
    assert!(audits(&h.db).await.is_empty());
    assert!(h.fake.calls().is_empty());
    done(h).await;
}

// ---------------------------------------------------------------------------------------------------------------
// Part 3: commands, the admin check, the limits.

fn help_text() -> String {
    [
        "<b>GitNotify</b>",
        "Live cards for pull requests, CI and deploys, edited in place instead of a stream of messages. GitNotify never reads this group's messages.",
        "",
        "/connect: sign in to GitHub and connect repositories you administer",
        "/setup: a topic per repository, or this group",
        "/status: what GitNotify follows in this group",
        "/repair: recreate topics that were deleted",
        "/link: link your GitHub account",
        "/notify: choose how you are notified: mention, DM or off",
        "/digest: a team digest here, or yours by DM",
        "/forget_me: remove your link and notification records here",
        "/help: this list",
    ]
    .join("\n")
}

#[tokio::test]
async fn help_answers_in_the_group_and_in_its_forum_topic() {
    let h = harness().await;
    assert_eq!(help(), help_text());
    let u = message_update(&chat(G1), Some("/help"), HANI, now_s(&h), None);
    let id = u["message"]["message_id"].as_i64().unwrap();
    let a = tg_post(&h, &u).await;
    assert_eq!(a.json(), group_reply(G1, &help_text(), id));
    assert_eq!(
        keys(&a.json()),
        [
            "method",
            "chat_id",
            "text",
            "parse_mode",
            "link_preview_options",
            "reply_parameters"
        ]
    );
    // In a forum topic the answer stays in that topic. The bot's own @name (any case) and /start answer help.
    for text in [
        format!("/help@{BOT}"),
        "/HELP@GitNotify_App_Bot".into(),
        "/start".into(),
    ] {
        fresh_limits(&h);
        let u = message_update(&forum_chat(G1), Some(&text), HANI, now_s(&h), Some(77));
        let id = u["message"]["message_id"].as_i64().unwrap();
        let mut want = group_reply(G1, &help_text(), id);
        want["message_thread_id"] = json!(77);
        let a = tg_post(&h, &u).await;
        assert_eq!(a.json(), want, "{text}");
        assert_eq!(
            keys(&a.json()).last().map(String::as_str),
            Some("message_thread_id")
        );
    }
    // The command recorded the group it came from, with GitNotify's role unknown.
    let row = group_row(&h.db, G1).await.unwrap();
    assert_eq!(
        (row.3.as_str(), row.4.as_str(), row.8),
        ("active", "unknown", None)
    );
    assert!(h.fake.calls().is_empty());
    done(h).await;
}

#[tokio::test]
async fn an_unknown_command_addressed_to_gitnotify_gets_help_and_others_get_nothing() {
    let h = harness().await;
    let a = command(&h, &chat(G1), &format!("/nope@{BOT} please"), HANI).await;
    assert_eq!(
        a.reply_text(),
        format!("That isn't a GitNotify command.\n\n{}", help_text())
    );
    assert!(!a.text.contains("please"), "the text typed is never echoed");
    assert_eq!(command(&h, &chat(G1), "/nope", HANI).await.text, "");
    assert_eq!(
        command(&h, &chat(G1), "/help@otherbot", HANI).await.text,
        ""
    );
    done(h).await;
}

#[tokio::test]
async fn private_chats_answer_help_or_point_to_a_group_and_record_nothing() {
    let h = harness().await;
    let me = chat_with(HANI, "private", None, None, false);
    for (text, want) in [
        ("/start", help_text()),
        ("/help", help_text()),
        ("/start connect", START_CONNECT.to_string()),
        ("/start link", START_LINK.to_string()),
        ("/start notify", START_NOTIFY.to_string()),
        (
            "/start digest",
            "You're all set. Go back to your group and run /digest again.".to_string(),
        ),
        ("/start elsewhere", help_text()),
        ("/status", PRIVATE_CHAT.to_string()),
        ("/connect", PRIVATE_CHAT.to_string()),
        ("/forget_me", PRIVATE_CHAT.to_string()),
    ] {
        fresh_limits(&h);
        let u = message_update(&me, Some(text), HANI, now_s(&h), None);
        let id = u["message"]["message_id"].as_i64().unwrap();
        assert_eq!(
            tg_post(&h, &u).await.json(),
            group_reply(HANI, &want, id),
            "{text}"
        );
    }
    assert_eq!(group_count(&h.db).await, 0);
    assert!(sessions(&h.db).await.is_empty());
    assert!(h.fake.calls().is_empty());
    // A channel post with a command is dropped.
    let a = command(
        &h,
        &chat_with(-1_002_000_000_001, "channel", Some("News"), None, false),
        "/help",
        HANI,
    )
    .await;
    assert_eq!(a.text, "");
    done(h).await;
}

#[tokio::test]
async fn commands_in_public_groups_are_refused_and_pause_a_recorded_group() {
    let h = harness().await;
    let date = now_s(&h);
    seed_group(
        &h.db,
        G1,
        GroupSeed {
            member_date: date,
            ..GroupSeed::default()
        },
    )
    .await;
    // In the same second as the last update, a public command still refuses and pauses the group.
    let public = chat_with(
        G1,
        "supergroup",
        Some("Test group"),
        Some("public_group"),
        false,
    );
    let u = message_update(&public, Some("/status"), HANI, date, None);
    let id = u["message"]["message_id"].as_i64().unwrap();
    let a = tg_post(&h, &u).await;
    assert_eq!(a.json(), group_reply(G1, REFUSAL, id));
    let row = group_row(&h.db, G1).await.unwrap();
    assert_eq!((row.3.as_str(), row.6, row.9), ("public", date, Some(NOW)));
    // An unrecorded public group: the refusal, nothing recorded.
    let other = chat_with(G2, "supergroup", Some("x"), Some("other_public"), false);
    assert_eq!(command_text(&h, &other, "/setup", HANI).await, REFUSAL);
    assert!(group_row(&h.db, G2).await.is_none());
    assert!(h.fake.calls().is_empty());
    done(h).await;
}

#[tokio::test]
async fn stale_commands_get_no_answer_and_a_newer_one_brings_a_removed_group_back() {
    let h = harness().await;
    let date = now_s(&h);
    seed_group(
        &h.db,
        G1,
        GroupSeed {
            member_date: date + 100,
            ..GroupSeed::default()
        },
    )
    .await;
    let before = group_row(&h.db, G1).await;
    assert_eq!(command(&h, &chat(G1), "/help", HANI).await.text, "");
    assert_eq!(group_row(&h.db, G1).await, before);
    // A removed group: a command from the same second stays out, a newer one brings it back with the role unknown.
    seed_group(
        &h.db,
        G2,
        GroupSeed {
            status: "removed",
            bot_status: "kicked",
            member_date: date,
            removed_at: Some(NOW),
            ..GroupSeed::default()
        },
    )
    .await;
    assert_eq!(command(&h, &chat(G2), "/help", HANI).await.text, "");
    assert_eq!(group_row(&h.db, G2).await.unwrap().3, "removed");
    h.manual.advance(1000);
    let c = chat_with(G2, "supergroup", Some("Renamed"), None, true);
    assert_eq!(command_text(&h, &c, "/help", HANI).await, help_text());
    let row = group_row(&h.db, G2).await.unwrap();
    assert_eq!(
        (
            row.1.as_deref(),
            row.2,
            row.3.as_str(),
            row.4.as_str(),
            row.6,
            row.9
        ),
        (Some("Renamed"), 1, "active", "unknown", date + 1, None)
    );
    done(h).await;
}

#[tokio::test]
async fn the_group_command_limit_stays_quiet() {
    let h = harness().await;
    fresh_limits(&h);
    for n in 1..=COMMAND_LIMIT {
        let u = message_update(&chat(G1), Some("/help"), HANI, now_s(&h), None);
        assert_eq!(
            tg_post(&h, &u).await.reply_text(),
            help_text(),
            "command {n}"
        );
    }
    let u = message_update(&chat(G1), Some("/help"), OTHER, now_s(&h), None);
    let a = tg_post(&h, &u).await;
    assert_eq!((a.status, a.text.as_str()), (StatusCode::OK, ""));
    // Another group has its own limit, and the next minute answers again.
    let u = message_update(&chat(G2), Some("/help"), HANI, now_s(&h), None);
    assert_eq!(tg_post(&h, &u).await.reply_text(), help_text());
    h.manual.advance(COMMAND_WINDOW_MS);
    let u = message_update(&chat(G1), Some("/help"), HANI, now_s(&h), None);
    assert_eq!(tg_post(&h, &u).await.reply_text(), help_text());
    done(h).await;
}

/// The command reply for `text`, with every limit forgotten but the per-person ones.
async fn person_limited(h: &H, text: &str, by: i64) -> String {
    h.tg.as_ref()
        .unwrap()
        .limits
        .lock()
        .unwrap()
        .remove(&format!("telegram:cmd:{G1}"));
    let u = message_update(&forum_chat(G1), Some(text), by, now_s(h), None);
    tg_post(h, &u).await.reply_text()
}

#[tokio::test]
async fn connect_setup_repair_and_link_slow_down_after_five_a_minute() {
    let h = quiet().await;
    seed_group(&h.db, G1, forum()).await;
    connect_repo(&h.db, G1, REPO_ID, REPO).await;
    h.fake.set_role(HANI, "creator");
    h.fake.set_role(OTHER, "creator");
    fresh_limits(&h);
    for _ in 0..3 {
        assert!(
            person_limited(&h, "/setup", HANI)
                .await
                .starts_with("Setting up")
        );
    }
    for _ in 0..2 {
        assert_eq!(
            person_limited(&h, "/repair", HANI).await,
            "Checking GitNotify's topics…"
        );
    }
    let calls = h.fake.calls().len();
    // Setup and repair share one limit per person. Nothing reaches Telegram or the queue once it is spent.
    assert_eq!(
        person_limited(&h, "/repair", HANI).await,
        "Slow down a little. Try again in a minute."
    );
    assert_eq!(
        person_limited(&h, "/setup", HANI).await,
        "Slow down a little. Try again in a minute."
    );
    assert_eq!(h.fake.calls().len(), calls);
    assert_eq!(queued(&h).await.len(), 5);
    assert!(
        person_limited(&h, "/setup", OTHER)
            .await
            .starts_with("Setting up")
    );
    // /status has no personal limit, /connect and /link have their own.
    assert!(
        person_limited(&h, "/status", HANI)
            .await
            .starts_with("<b>GitNotify status</b>")
    );
    for _ in 0..COMMAND_LIMIT {
        assert_eq!(person_limited(&h, "/connect", HANI).await, DM_SENT);
        assert_eq!(person_limited(&h, "/link", HANI).await, DM_SENT);
    }
    let calls = h.fake.calls().len();
    assert_eq!(
        person_limited(&h, "/connect", HANI).await,
        "Slow down a little. Try again in a minute."
    );
    assert_eq!(
        person_limited(&h, "/link", HANI).await,
        "Slow down a little. Try again in a minute."
    );
    assert_eq!(h.fake.calls().len(), calls);
    assert_eq!(sessions(&h.db).await.len(), 10);
    h.manual.advance(COMMAND_WINDOW_MS);
    assert_eq!(person_limited(&h, "/link", HANI).await, DM_SENT);
    done(h).await;
}

/// A command from `by` that Telegram marks as sent by the group itself (an anonymous admin).
fn anonymous(c: &Value, text: &str, date: i64) -> Value {
    let mut u = message_update(c, Some(text), ANONYMOUS_ADMIN_BOT, date, None);
    u["message"]["sender_chat"] =
        json!({"id": c["id"], "type": "supergroup", "title": "Test group"});
    u
}

#[tokio::test]
async fn group_commands_need_a_group_admin_checked_with_get_chat_member() {
    let h = quiet().await;
    seed_group(&h.db, G1, forum()).await;
    connect_repo(&h.db, G1, REPO_ID, REPO).await;
    for cmd in ["connect", "setup", "repair", "status"] {
        h.fake.take();
        assert_eq!(
            command_text(&h, &chat(G1), &format!("/{cmd}"), OTHER).await,
            format!("/{cmd} needs a group admin.")
        );
        let calls = h.fake.take();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].method, "getChatMember");
        assert_eq!(calls[0].token, BOT_TOKEN);
        assert_eq!(calls[0].body, json!({"chat_id": G1, "user_id": OTHER}));
        assert_eq!(keys(&calls[0].body), ["chat_id", "user_id"]);
    }
    assert!(sessions(&h.db).await.is_empty());
    assert!(queued(&h).await.is_empty());
    // A creator and an administrator are both admins.
    h.fake.set_role(HANI, "creator");
    h.fake.set_role(OTHER, "administrator");
    assert!(
        command_text(&h, &chat(G1), "/status", HANI)
            .await
            .starts_with("<b>GitNotify status</b>")
    );
    assert!(
        command_text(&h, &chat(G1), "/status", OTHER)
            .await
            .starts_with("<b>GitNotify status</b>")
    );
    // Telegram can't say: the unknown-role line, nothing made.
    h.fake.world().member_error = Some("Bad Request: user not found".into());
    assert_eq!(
        command_text(&h, &chat(G1), "/setup", HANI).await,
        UNKNOWN_ROLE
    );
    assert!(queued(&h).await.is_empty());
    h.fake.world().member_error = None;
    // An anonymous admin or a message without a sender: said so, without calling Telegram.
    h.fake.take();
    for cmd in [
        "connect",
        "setup",
        "repair",
        "status",
        "link",
        "notify dm",
        "forget_me",
        "digest team",
    ] {
        fresh_limits(&h);
        let a = tg_post(&h, &anonymous(&chat(G1), &format!("/{cmd}"), now_s(&h))).await;
        assert_eq!(a.reply_text(), ANONYMOUS, "{cmd}");
        fresh_limits(&h);
        let mut u = message_update(&chat(G1), Some(&format!("/{cmd}")), HANI, now_s(&h), None);
        u["message"].as_object_mut().unwrap().remove("from");
        assert_eq!(tg_post(&h, &u).await.reply_text(), UNKNOWN_ROLE, "{cmd}");
    }
    assert!(h.fake.calls().is_empty());
    assert!(sessions(&h.db).await.is_empty());
    done(h).await;
    // No bot token: nobody can be checked.
    let h = harness_with(Options {
        bot_token: None,
        consumer: false,
        ..Options::default()
    })
    .await;
    seed_group(&h.db, G1, forum()).await;
    assert_eq!(
        command_text(&h, &chat(G1), "/status", HANI).await,
        UNKNOWN_ROLE
    );
    assert!(h.fake.calls().is_empty());
    done(h).await;
}

fn sign_in_keyboard(nonce: &str) -> Value {
    json!({"inline_keyboard": [[{"text": "Sign in with GitHub", "url": format!("{PUBLIC}/telegram/connect/{nonce}")}]]})
}

fn start_button(purpose: &str) -> Value {
    json!({"inline_keyboard": [[{"text": "Open GitNotify", "url": format!("https://t.me/{BOT}?start={purpose}")}]]})
}

#[tokio::test]
async fn connect_sends_the_sign_in_link_only_by_private_message() {
    let h = quiet().await;
    seed_group(&h.db, G1, forum()).await;
    h.fake.set_role(HANI, "creator");
    let c = chat_with(G1, "supergroup", Some("Acme <b> @team"), None, true);
    let a = command(&h, &c, "/connect", HANI).await;
    assert_eq!(a.reply_text(), DM_SENT);
    assert!(
        !a.text.contains("/telegram/connect/"),
        "no link in the group"
    );
    let s = sessions(&h.db).await;
    assert_eq!(s.len(), 1);
    let (nonce, space, who, purpose) = s[0].clone();
    assert_eq!(
        (space, who, purpose),
        (G1.to_string(), HANI.to_string(), "connect".to_string())
    );
    let dm = h.fake.sent();
    assert_eq!(dm.len(), 1);
    assert_eq!(
        dm[0],
        json!({
            "chat_id": HANI,
            "text": format!("<b>Connect GitHub to Acme &lt;b&gt; @{WJ}team</b>\nSign in to GitHub and choose repositories. Only repositories you administer and GitNotify is installed on are offered.\nThe link works once, for 10 minutes, only for you, only for that group."),
            "parse_mode": "HTML",
            "link_preview_options": {"is_disabled": true},
            "reply_markup": sign_in_keyboard(&nonce),
        })
    );
    assert_eq!(
        keys(&dm[0]),
        [
            "chat_id",
            "text",
            "parse_mode",
            "link_preview_options",
            "reply_markup"
        ]
    );
    assert_eq!(h.fake.methods(), ["getChatMember", "sendMessage"]);
    assert_eq!(
        audits(&h.db).await,
        vec![(
            format!("telegram:{HANI}"),
            "connect.start".into(),
            G1.to_string()
        )]
    );
    // Never started the bot: a t.me button, the link stays out of the group.
    h.fake.world().dm_blocked = true;
    let u = message_update(&chat(G1), Some("/connect"), HANI, now_s(&h), None);
    let id = u["message"]["message_id"].as_i64().unwrap();
    fresh_limits(&h);
    let a = tg_post(&h, &u).await;
    let mut want = group_reply(G1, DM_BLOCKED, id);
    want.as_object_mut()
        .unwrap()
        .shift_remove("reply_parameters");
    want["reply_markup"] = start_button("connect");
    want["reply_parameters"] = json!({"message_id": id, "allow_sending_without_reply": true});
    assert_eq!(a.json(), want);
    assert_eq!(
        keys(&a.json()),
        [
            "method",
            "chat_id",
            "text",
            "parse_mode",
            "link_preview_options",
            "reply_markup",
            "reply_parameters"
        ]
    );
    // Another failure: try again later.
    h.fake.world().dm_blocked = false;
    h.fake.world().dm_error = Some("Bad Request: chat not found".into());
    assert_eq!(
        command_text(&h, &chat(G1), "/connect", HANI).await,
        DM_FAILED
    );
    assert_eq!(
        audit_count(&h.db, "connect.start", &G1.to_string()).await,
        1
    );
    done(h).await;
    // Without GitHub sign-in: said so, nothing asked of Telegram but the admin check.
    let h = harness_with(Options {
        links: Some(Links::unconfigured()),
        consumer: false,
        ..Options::default()
    })
    .await;
    seed_group(&h.db, G1, forum()).await;
    h.fake.set_role(HANI, "creator");
    assert_eq!(
        command_text(&h, &chat(G1), "/connect", HANI).await,
        "GitHub sign-in isn't configured on this GitNotify yet."
    );
    assert_eq!(
        command_text(&h, &chat(G1), "/link", HANI).await,
        "GitHub sign-in isn't configured on this GitNotify yet."
    );
    assert_eq!(h.fake.methods(), ["getChatMember"]);
    assert!(sessions(&h.db).await.is_empty());
    done(h).await;
    let h = harness_with(Options {
        public_url: None,
        consumer: false,
        ..Options::default()
    })
    .await;
    seed_group(&h.db, G1, forum()).await;
    h.fake.set_role(HANI, "creator");
    assert_eq!(
        command_text(&h, &chat(G1), "/connect", HANI).await,
        "GitHub sign-in isn't configured on this GitNotify yet."
    );
    assert!(sessions(&h.db).await.is_empty());
    done(h).await;
}

#[tokio::test]
async fn link_sends_a_sign_in_link_privately_to_anyone_without_a_role_check() {
    let h = quiet().await;
    let a = command(
        &h,
        &chat_with(G1, "supergroup", None, None, false),
        "/link",
        OTHER,
    )
    .await;
    assert_eq!(a.reply_text(), DM_SENT);
    let (nonce, space, who, purpose) = sessions(&h.db).await[0].clone();
    assert_eq!(
        (space, who, purpose),
        (G1.to_string(), OTHER.to_string(), "link".to_string())
    );
    assert_eq!(h.fake.methods(), ["sendMessage"]);
    assert_eq!(
        h.fake.sent()[0],
        json!({
            "chat_id": OTHER,
            "text": "<b>Link your GitHub account in </b>\nSign in with GitHub so GitNotify knows which pull requests, reviews and incidents are yours in this group.\nThe link works once, for 10 minutes, only for you. GitNotify reads your GitHub id and login, nothing else, and revokes the token straight away.",
            "parse_mode": "HTML",
            "link_preview_options": {"is_disabled": true},
            "reply_markup": sign_in_keyboard(&nonce),
        })
    );
    assert_eq!(
        audits(&h.db).await,
        vec![(
            format!("telegram:{OTHER}"),
            "link.start".into(),
            G1.to_string()
        )]
    );
    h.fake.world().dm_blocked = true;
    let a = command(&h, &chat(G1), "/link", OTHER).await;
    assert_eq!(
        (a.reply_text(), a.json()["reply_markup"].clone()),
        (LINK_BLOCKED.to_string(), start_button("link"))
    );
    h.fake.world().dm_blocked = false;
    h.fake.world().dm_error = Some("Bad Request: chat not found".into());
    assert_eq!(command_text(&h, &chat(G1), "/link", OTHER).await, DM_FAILED);
    assert_eq!(audit_count(&h.db, "link.start", &G1.to_string()).await, 1);
    done(h).await;
}

#[tokio::test]
async fn notify_changes_how_and_dm_needs_a_private_confirmation_first() {
    let h = quiet().await;
    assert_eq!(
        command_text(&h, &chat(G1), "/notify mention", HANI).await,
        NOT_LINKED
    );
    link(&h.db, G1, HANI, "h1n054ur", Notify::Mention).await;
    link(&h.db, G2, HANI, "h1n054ur", Notify::Mention).await;
    for text in ["/notify", "/notify loud", "/notify   "] {
        assert_eq!(
            command_text(&h, &chat(G1), text, HANI).await,
            NOTIFY_ASK,
            "{text}"
        );
    }
    assert_eq!(
        command_text(&h, &chat(G1), "/notify OFF", HANI).await,
        DONE_OFF
    );
    assert_eq!(
        person_by_user(&h.db, G1, HANI)
            .await
            .unwrap()
            .unwrap()
            .notify,
        Notify::Off
    );
    assert_eq!(
        person_by_user(&h.db, G2, HANI)
            .await
            .unwrap()
            .unwrap()
            .notify,
        Notify::Mention
    );
    assert_eq!(
        command_text(&h, &chat(G1), "/notify mention", HANI).await,
        DONE_MENTION
    );
    assert!(h.fake.calls().is_empty());
    // dm: the private confirmation first, saved only when it arrives.
    h.fake.world().dm_blocked = true;
    let a = command(&h, &chat(G1), "/notify dm", HANI).await;
    assert_eq!(
        (a.reply_text(), a.json()["reply_markup"].clone()),
        (NOTIFY_DM_BLOCKED.to_string(), start_button("notify"))
    );
    assert_eq!(
        person_by_user(&h.db, G1, HANI)
            .await
            .unwrap()
            .unwrap()
            .notify,
        Notify::Mention
    );
    h.fake.world().dm_blocked = false;
    h.fake.world().dm_error = Some("Bad Request: chat not found".into());
    assert_eq!(
        command_text(&h, &chat(G1), "/notify dm", HANI).await,
        DM_FAILED
    );
    h.fake.world().dm_error = None;
    h.fake.take();
    assert_eq!(
        command_text(
            &h,
            &chat_with(G1, "supergroup", Some("Acme & Co"), None, false),
            "/notify dm",
            HANI
        )
        .await,
        DONE_DM
    );
    assert_eq!(
        h.fake.sent(),
        vec![json!({
            "chat_id": HANI,
            "text": "GitNotify will send you your reviews and incidents from Acme &amp; Co here. Run /notify mention in that group to switch back.",
            "parse_mode": "HTML",
            "link_preview_options": {"is_disabled": true},
        })]
    );
    assert_eq!(
        person_by_user(&h.db, G1, HANI)
            .await
            .unwrap()
            .unwrap()
            .notify,
        Notify::Dm
    );
    let notified: Vec<String> = audits(&h.db)
        .await
        .into_iter()
        .filter(|a| a.1 == "person.notify")
        .map(|a| a.2)
        .collect();
    assert_eq!(
        notified,
        [
            format!("{G1}:off"),
            format!("{G1}:mention"),
            format!("{G1}:dm")
        ]
    );
    done(h).await;
}

#[tokio::test]
async fn forget_me_asks_with_buttons_only_the_asker_can_answer() {
    let h = quiet().await;
    let u = message_update(&chat(G1), Some("/forget_me"), HANI, now_s(&h), None);
    let id = u["message"]["message_id"].as_i64().unwrap();
    let a = tg_post(&h, &u).await;
    let mut want = group_reply(G1, FORGET_ASK, id);
    want.as_object_mut()
        .unwrap()
        .shift_remove("reply_parameters");
    want["reply_markup"] = json!({"inline_keyboard": [[
        {"text": "Yes, forget me", "callback_data": format!("forget:yes:{HANI}")},
        {"text": "Cancel", "callback_data": format!("forget:no:{HANI}")},
    ]]});
    want["reply_parameters"] = json!({"message_id": id, "allow_sending_without_reply": true});
    assert_eq!(a.json(), want);
    assert_eq!(
        keys(&a.json()),
        [
            "method",
            "chat_id",
            "text",
            "parse_mode",
            "link_preview_options",
            "reply_markup",
            "reply_parameters"
        ]
    );
    assert!(h.fake.calls().is_empty());
    done(h).await;
}

#[tokio::test]
async fn setup_and_repair_commands_queue_a_job_or_say_why_not() {
    let h = quiet().await;
    seed_group(&h.db, G1, forum()).await;
    h.fake.set_role(HANI, "creator");
    assert_eq!(
        command_text(&h, &chat(G1), "/setup", HANI).await,
        "<b>Nothing to set up</b>\nConnect repositories first with /connect."
    );
    connect_repo(&h.db, G1, REPO_ID, REPO).await;
    seed_route(&h.db, G1, REPO_ID, "activity", Some(1), 0, 0).await;
    seed_route(&h.db, G1, REPO_ID, "deploys", Some(2), 0, 0).await;
    assert_eq!(
        command_text(&h, &chat(G1), "/setup", HANI).await,
        "Every connected repository already has its place. /repair fixes anything missing. /connect adds more repositories."
    );
    assert!(queued(&h).await.is_empty());
    for n in 1..=49 {
        connect_repo(&h.db, G1, 800 + n, &format!("o/repo-{n}")).await;
    }
    // 50 connected repositories, one already routed: a job, its result posted as a reply in the command's topic.
    let u = message_update(&forum_chat(G1), Some("/setup"), HANI, now_s(&h), Some(77));
    let id = u["message"]["message_id"].as_i64().unwrap();
    fresh_limits(&h);
    let a = tg_post(&h, &u).await;
    let mut want = group_reply(
        G1,
        "Setting up… GitNotify posts the result here when it's done.",
        id,
    );
    want["message_thread_id"] = json!(77);
    assert_eq!(a.json(), want);
    let jobs = queued(&h).await;
    assert_eq!(
        jobs,
        vec![
            json!({"type": "telegram-setup", "chatId": G1, "userId": HANI, "messageId": id, "threadId": 77, "deliveryId": format!("telegram-setup:{G1}"), "event": "telegram-setup", "repo": "-"})
        ]
    );
    assert_eq!(
        keys(&jobs[0]),
        [
            "type",
            "chatId",
            "userId",
            "messageId",
            "threadId",
            "deliveryId",
            "event",
            "repo"
        ]
    );
    connect_repo(&h.db, G1, 900, "o/repo-51").await;
    assert_eq!(
        command_text(&h, &chat(G1), "/setup", HANI).await,
        "A group can follow up to 50 repositories. Disconnecting comes later."
    );
    assert_eq!(queued(&h).await.len(), 1);
    // Repair always queues. Outside a topic the job's threadId is null.
    let u = message_update(&chat(G1), Some("/repair"), HANI, now_s(&h), None);
    let id = u["message"]["message_id"].as_i64().unwrap();
    fresh_limits(&h);
    assert_eq!(
        tg_post(&h, &u).await.reply_text(),
        "Checking GitNotify's topics…"
    );
    assert_eq!(
        queued(&h).await[1],
        json!({"type": "telegram-repair", "chatId": G1, "userId": HANI, "messageId": id, "threadId": null, "deliveryId": format!("telegram-repair:{G1}"), "event": "telegram-repair", "repo": "-"})
    );
    // Inside the webhook only the admin check reaches Telegram.
    assert!(h.fake.methods().iter().all(|m| m == "getChatMember"));
    done(h).await;
}

#[tokio::test]
async fn status_shows_the_group_role_routes_people_and_digests() {
    let h = quiet().await;
    h.fake.set_role(HANI, "creator");
    seed_group(
        &h.db,
        G1,
        GroupSeed {
            title: Some("Acme <team> @dev"),
            ..forum()
        },
    )
    .await;
    connect_repo(&h.db, G1, REPO_ID, REPO).await;
    connect_repo(&h.db, G1, 2, "o/broken").await;
    connect_repo(&h.db, G1, 3, "o/paused").await;
    connect_repo(&h.db, G1, 4, "o/new").await;
    seed_route(&h.db, G1, REPO_ID, "activity", Some(1001), 0, 0).await;
    seed_route(&h.db, G1, REPO_ID, "deploys", None, 0, 0).await;
    seed_route(&h.db, G1, 2, "activity", None, 1, 1).await;
    seed_route(&h.db, G1, 2, "deploys", None, 0, 0).await;
    seed_route(&h.db, G1, 3, "activity", None, 1, 0).await;
    seed_route(&h.db, G1, 3, "deploys", None, 1, 0).await;
    seed_route(&h.db, G1, 4, "activity", None, 0, 0).await;
    link(&h.db, G1, HANI, "h1n054ur", Notify::Dm).await;
    link(&h.db, G1, OTHER, "someone", Notify::Mention).await;
    for (kind, who, thread, via) in [
        ("team", 0, Some(5), "group"),
        ("person", HANI, None, "dm"),
        ("person", OTHER, None, "email"),
        ("person", ARSH, None, "off"),
    ] {
        sqlx::query("INSERT INTO telegram_digests (chat_id, kind, telegram_user_id, thread_id, via, tz, times, created_at, updated_at) VALUES (?, ?, ?, ?, ?, 'Etc/GMT-5', '[\"09:00\",\"17:30\"]', ?, ?)")
            .bind(G1).bind(kind).bind(who).bind(thread).bind(via).bind(NOW).bind(NOW).execute(&h.db).await.unwrap();
    }
    sqlx::query("INSERT INTO telegram_email_relays (chat_id, url, secret_ciphertext, secret_iv, key_version, status, created_at, updated_at) VALUES (?, 'https://relay.test', 'c', 'i', 1, 'pending', ?, ?)")
        .bind(G1).bind(NOW).bind(NOW).execute(&h.db).await.unwrap();
    let want = [
        format!("<b>GitNotify status</b> for Acme &lt;team&gt; @{WJ}dev"),
        "Added on 2026-09-24.".to_string(),
        "GitNotify is an admin here and can manage topics, so /setup can make a topic per repository.".into(),
        "• h1n054ur/PingFlare: activity in a topic · deploys in this group".into(),
        "• o/broken: activity in this group · deploys in this group ⚠️ needs /repair".into(),
        "• o/paused: activity in this group · deploys in this group ⏸️ paused (GitHub access suspended)".into(),
        "".into(),
        "<b>Connected, not set up yet</b> (run /setup)".into(),
        "• o/new".into(),
        "".into(),
        "<b>People linked:</b> 2 (including you, as h1n054ur, notified by DM)".into(),
        "<b>Digests:</b> team digest in a topic at 09:00, 17:30 (Etc/GMT-5) · 2 personal · email set up, not tested yet (/digest email &lt;address&gt;)".into(),
    ]
    .join("\n");
    // The chat as Telegram sends it: each command records its title and whether topics are on.
    let acme = |forum: bool| chat_with(G1, "supergroup", Some("Acme <team> @dev"), None, forum);
    assert_eq!(command_text(&h, &acme(true), "/status", HANI).await, want);
    // The role line follows the group's topics and GitNotify's rights.
    for (is_forum, bot_status, manage, line) in [
        (
            0,
            "administrator",
            1,
            "Topics are off in this group, so cards will go to the group itself.",
        ),
        (
            1,
            "administrator",
            0,
            "GitNotify is an admin here but can't manage topics yet. Give it Manage Topics so /setup can make a topic per repository.",
        ),
        (
            1,
            "unknown",
            0,
            "GitNotify hasn't reported its role here yet. Make it an admin with Manage Topics so /setup can make a topic per repository.",
        ),
        (
            1,
            "member",
            0,
            "GitNotify isn't an admin here. Make it an admin with Manage Topics so /setup can make a topic per repository.",
        ),
    ] {
        sqlx::query("UPDATE telegram_groups SET is_forum = ?, bot_status = ?, can_manage_topics = ? WHERE chat_id = ?")
            .bind(is_forum).bind(bot_status).bind(manage).bind(G1).execute(&h.db).await.unwrap();
        let text = command_text(&h, &acme(is_forum == 1), "/status", HANI).await;
        assert_eq!(text.lines().nth(2), Some(line), "{bot_status}");
    }
    // Email states, and someone not linked.
    for (relay, label) in [
        ("active", "on"),
        (
            "paused",
            "⏸️ paused after failures (test it again with /digest email &lt;address&gt;)",
        ),
    ] {
        sqlx::query("UPDATE telegram_email_relays SET status = ? WHERE chat_id = ?")
            .bind(relay)
            .bind(G1)
            .execute(&h.db)
            .await
            .unwrap();
        let text = command_text(&h, &acme(true), "/status", HANI).await;
        assert!(
            text.ends_with(&format!("· 2 personal · email {label}")),
            "{text}"
        );
    }
    h.fake.set_role(ARSH, "administrator");
    let text = command_text(&h, &acme(true), "/status", ARSH).await;
    assert!(text.contains("<b>People linked:</b> 2 (you aren't linked: /link)"));
    done(h).await;
}

#[tokio::test]
async fn status_says_how_to_start_and_stays_within_4096_characters() {
    let h = quiet().await;
    h.fake.set_role(HANI, "creator");
    seed_group(
        &h.db,
        G1,
        GroupSeed {
            added_at: None,
            ..GroupSeed::default()
        },
    )
    .await;
    assert_eq!(
        command_text(&h, &chat(G1), "/status", HANI).await,
        [
            "<b>GitNotify status</b> for Test group",
            "Topics are off in this group, so cards will go to the group itself.",
            "<b>Follows nothing yet.</b> Run /connect, then /setup.",
            "",
            "<b>People linked:</b> 0 (you aren't linked: /link)",
            "<b>Digests:</b> no team digest (/digest team) · 0 personal · email off (/digest email)",
        ]
        .join("\n")
    );
    seed_group(&h.db, G2, GroupSeed::default()).await;
    for n in 0..80 {
        let name = format!(
            "organisation-with-a-long-name/repository-number-{n:02}-{}",
            "x".repeat(20)
        );
        connect_repo(&h.db, G2, 1000 + n, &name).await;
        if n % 2 == 0 {
            seed_route(&h.db, G2, 1000 + n, "activity", Some(n), 0, 0).await;
            seed_route(&h.db, G2, 1000 + n, "deploys", Some(n), 0, 0).await;
        }
    }
    let text = command_text(&h, &chat(G2), "/status", HANI).await;
    assert!(text.encode_utf16().count() <= 4096);
    assert!(text.contains("<b>People linked:</b> 0"));
    assert!(text.contains("<b>Digests:</b> no team digest"));
    let more = text
        .lines()
        .find(|l| l.starts_with("<i>and "))
        .expect("an and-more line");
    let listed = text.lines().filter(|l| l.starts_with("• ")).count();
    assert_eq!(more, format!("<i>and {} more</i>", 80 - listed));
    done(h).await;
}

// ---------------------------------------------------------------------------------------------------------------
// Part 4: setup and repair jobs.

/// Every Bot API method the jobs may call. Nothing reads messages, deletes anything or changes anyone's rights.
const ALLOWED: [&str; 4] = [
    "getChatMember",
    "sendMessage",
    "createForumTopic",
    "editForumTopic",
];

fn job(chat_id: i64, message_id: i64, thread_id: Option<i64>, kind: &str) -> TelegramWorkJob {
    TelegramWorkJob {
        chat_id,
        user_id: HANI,
        message_id,
        thread_id,
        tag: Tag {
            delivery_id: format!("telegram-{kind}:{chat_id}"),
            event: format!("telegram-{kind}"),
            repo: "-".into(),
        },
    }
}

fn assert_allowed(h: &H) {
    for c in h.fake.calls() {
        assert!(
            ALLOWED.contains(&c.method.as_str()),
            "{} was called",
            c.method
        );
        assert_eq!(c.token, BOT_TOKEN);
    }
}

/// The text of the one result the job posted.
fn result_text(h: &H) -> String {
    let sent = h.fake.sent();
    assert_eq!(sent.len(), 1, "one result post");
    sent[0]["text"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn setup_makes_a_topic_pair_per_repository_routes_them_and_replies_in_the_group() {
    let h = quiet().await;
    seed_group(&h.db, G1, forum()).await;
    connect_repo(&h.db, G1, REPO_ID, REPO).await;
    run_setup(&h.telegram, &job(G1, 31, Some(77), "setup"))
        .await
        .unwrap();
    let calls = h.fake.calls();
    // GitNotify's own rights first.
    assert_eq!(
        (calls[0].method.as_str(), calls[0].body.clone()),
        ("getChatMember", json!({"chat_id": G1, "user_id": BOT_ID}))
    );
    assert_eq!(
        h.fake.bodies("createForumTopic"),
        vec![
            json!({"chat_id": G1, "name": "PingFlare · activity", "icon_color": ACTIVITY_COLOR}),
            json!({"chat_id": G1, "name": "PingFlare · deploys", "icon_color": DEPLOYS_COLOR}),
        ]
    );
    assert_eq!(
        keys(&h.fake.bodies("createForumTopic")[0]),
        ["chat_id", "name", "icon_color"]
    );
    assert_allowed(&h);
    assert_eq!(
        routes(&h.db, G1, REPO_ID).await,
        vec![
            ("activity".into(), Some(1001), 0, 0),
            ("deploys".into(), Some(1002), 0, 0)
        ]
    );
    let created_by: Vec<i64> = sqlx::query_scalar("SELECT created_by FROM telegram_routes")
        .fetch_all(&h.db)
        .await
        .unwrap();
    assert_eq!(created_by, [HANI, HANI]);
    let tracked: String =
        sqlx::query_scalar("SELECT full_name FROM repo_settings WHERE repo_id = ?")
            .bind(REPO_ID)
            .fetch_one(&h.db)
            .await
            .unwrap();
    assert_eq!(tracked, REPO);
    assert_eq!(
        audits(&h.db).await,
        vec![(
            format!("telegram:{HANI}"),
            "setup.done".into(),
            format!("{G1}:{REPO_ID}")
        )]
    );
    let post = h.fake.sent()[0].clone();
    assert_eq!(
        post,
        json!({
            "chat_id": G1,
            "text": "<b>GitNotify is set up</b>\n✅ h1n054ur/PingFlare: its own activity and deploys topics\n\nNew pull requests and runs will appear there. /status shows everything. /repair fixes anything deleted later.",
            "parse_mode": "HTML",
            "link_preview_options": {"is_disabled": true},
            "reply_parameters": {"message_id": 31, "allow_sending_without_reply": true},
            "message_thread_id": 77,
        })
    );
    assert_eq!(
        keys(&post),
        [
            "chat_id",
            "text",
            "parse_mode",
            "link_preview_options",
            "reply_parameters",
            "message_thread_id"
        ]
    );
    // The group row now holds GitNotify's fresh rights.
    let row = group_row(&h.db, G1).await.unwrap();
    assert_eq!((row.4.as_str(), row.5), ("administrator", 1));
    done(h).await;
}

#[tokio::test]
async fn setup_routes_to_the_group_itself_when_topics_are_off_or_cannot_be_managed() {
    let h = quiet().await;
    seed_group(&h.db, G1, GroupSeed::default()).await;
    connect_repo(&h.db, G1, REPO_ID, REPO).await;
    run_setup(&h.telegram, &job(G1, 31, None, "setup"))
        .await
        .unwrap();
    assert!(h.fake.bodies("createForumTopic").is_empty());
    assert_eq!(
        routes(&h.db, G1, REPO_ID).await,
        vec![
            ("activity".into(), None, 0, 0),
            ("deploys".into(), None, 0, 0)
        ]
    );
    assert_eq!(
        result_text(&h),
        "<b>GitNotify is set up</b>\n✅ h1n054ur/PingFlare: cards go to this group\n\nNew pull requests and runs will appear there. /status shows everything. /repair fixes anything deleted later."
    );
    assert!(h.fake.sent()[0].get("message_thread_id").is_none());
    // A forum where GitNotify can't manage topics: the group itself, and how to move them later.
    h.fake.take();
    h.fake.world().bot = Bot::Member {
        status: "administrator",
        can_manage_topics: false,
    };
    seed_group(&h.db, G2, forum()).await;
    connect_repo(&h.db, G2, REPO_ID, REPO).await;
    run_setup(&h.telegram, &job(G2, 32, None, "setup"))
        .await
        .unwrap();
    assert!(h.fake.bodies("createForumTopic").is_empty());
    assert_eq!(
        result_text(&h),
        "<b>GitNotify is set up</b>\n✅ h1n054ur/PingFlare: cards go to this group\n\nTopics are on, but GitNotify can't manage them, so cards go to the group itself. Give GitNotify Manage Topics, then run /repair to move them into topics.\nNew pull requests and runs will appear there. /status shows everything. /repair fixes anything deleted later."
    );
    assert_eq!(group_row(&h.db, G2).await.unwrap().5, 0);
    done(h).await;
}

#[tokio::test]
async fn setup_uses_fresh_rights_and_does_nothing_for_a_removed_group() {
    let h = quiet().await;
    seed_group(
        &h.db,
        G1,
        GroupSeed {
            is_forum: 1,
            bot_status: "unknown",
            ..GroupSeed::default()
        },
    )
    .await;
    connect_repo(&h.db, G1, REPO_ID, REPO).await;
    run_setup(&h.telegram, &job(G1, 31, None, "setup"))
        .await
        .unwrap();
    assert_eq!(h.fake.bodies("createForumTopic").len(), 2);
    // Telegram can't say: the stored rights stand (here, none), and the group gets the cards.
    h.fake.take();
    h.fake.world().bot = Bot::Error("Bad Request: chat not found".into());
    seed_group(
        &h.db,
        G2,
        GroupSeed {
            is_forum: 1,
            bot_status: "unknown",
            ..GroupSeed::default()
        },
    )
    .await;
    connect_repo(&h.db, G2, REPO_ID, REPO).await;
    run_setup(&h.telegram, &job(G2, 31, None, "setup"))
        .await
        .unwrap();
    assert!(h.fake.bodies("createForumTopic").is_empty());
    assert_eq!(group_row(&h.db, G2).await.unwrap().4, "unknown");
    // A creator counts as an admin, and a kicked bot is stored as kicked.
    for (bot, status) in [("creator", "administrator"), ("kicked", "kicked")] {
        h.fake.world().bot = Bot::Member {
            status: bot,
            can_manage_topics: false,
        };
        sqlx::query("DELETE FROM telegram_routes WHERE chat_id = ?")
            .bind(G2)
            .execute(&h.db)
            .await
            .unwrap();
        run_setup(&h.telegram, &job(G2, 31, None, "setup"))
            .await
            .unwrap();
        assert_eq!(group_row(&h.db, G2).await.unwrap().4, status);
    }
    // A removed group: nothing at all.
    h.fake.take();
    let removed = -1_001_000_000_409;
    seed_group(
        &h.db,
        removed,
        GroupSeed {
            status: "removed",
            ..forum()
        },
    )
    .await;
    connect_repo(&h.db, removed, REPO_ID, REPO).await;
    run_setup(&h.telegram, &job(removed, 31, None, "setup"))
        .await
        .unwrap();
    run_repair(&h.telegram, &job(removed, 31, None, "repair"))
        .await
        .unwrap();
    assert!(h.fake.calls().is_empty());
    assert!(routes(&h.db, removed, REPO_ID).await.is_empty());
    done(h).await;
    // No bot token: nothing either.
    let h = harness_with(Options {
        bot_token: None,
        consumer: false,
        ..Options::default()
    })
    .await;
    seed_group(&h.db, G1, forum()).await;
    connect_repo(&h.db, G1, REPO_ID, REPO).await;
    run_setup(&h.telegram, &job(G1, 31, None, "setup"))
        .await
        .unwrap();
    assert!(h.fake.calls().is_empty());
    assert!(audits(&h.db).await.is_empty());
    done(h).await;
}

#[tokio::test]
async fn setup_builds_only_what_is_missing_and_keeps_a_suspended_route_paused() {
    let h = quiet().await;
    seed_group(&h.db, G1, forum()).await;
    connect_repo(&h.db, G1, 1, "o/routed").await;
    seed_route(&h.db, G1, 1, "activity", Some(11), 0, 0).await;
    seed_route(&h.db, G1, 1, "deploys", Some(12), 0, 0).await;
    connect_repo(&h.db, G1, 790, "o/suspended").await;
    seed_route(&h.db, G1, 790, "activity", Some(990), 1, 0).await;
    run_setup(&h.telegram, &job(G1, 31, None, "setup"))
        .await
        .unwrap();
    assert_eq!(
        h.fake.bodies("createForumTopic"),
        vec![json!({"chat_id": G1, "name": "suspended · deploys", "icon_color": DEPLOYS_COLOR})]
    );
    assert_eq!(
        routes(&h.db, G1, 790).await,
        vec![
            ("activity".into(), Some(990), 1, 0),
            ("deploys".into(), Some(1001), 0, 0)
        ]
    );
    assert_eq!(
        routes(&h.db, G1, 1).await,
        vec![
            ("activity".into(), Some(11), 0, 0),
            ("deploys".into(), Some(12), 0, 0)
        ]
    );
    assert_eq!(
        audit_count(&h.db, "setup.done", &format!("{G1}:790")).await,
        1
    );
    done(h).await;
}

#[tokio::test]
async fn setup_saves_the_first_topic_before_a_429_and_the_retry_finishes() {
    let h = quiet().await;
    seed_group(&h.db, G1, forum()).await;
    connect_repo(&h.db, G1, REPO_ID, REPO).await;
    h.fake.world().limit_create = Some((2, 7));
    let err = run_setup(&h.telegram, &job(G1, 31, None, "setup"))
        .await
        .unwrap_err();
    assert_eq!(err, gitnotify::runtime::queue::WorkError::RetryLater(7.0));
    assert_eq!(
        routes(&h.db, G1, REPO_ID).await,
        vec![("activity".into(), Some(1001), 0, 0)]
    );
    assert!(
        h.fake.sent().is_empty(),
        "no result before the job finishes"
    );
    assert!(audits(&h.db).await.is_empty());
    run_setup(&h.telegram, &job(G1, 31, None, "setup"))
        .await
        .unwrap();
    assert_eq!(
        routes(&h.db, G1, REPO_ID).await,
        vec![
            ("activity".into(), Some(1001), 0, 0),
            ("deploys".into(), Some(1002), 0, 0)
        ]
    );
    assert_eq!(h.fake.bodies("createForumTopic").len(), 3);
    assert!(result_text(&h).starts_with("<b>GitNotify is set up</b>"));
    // A 429 on the result post is a wait too.
    h.fake.take();
    h.fake.world().limit_group_send = Some(3);
    sqlx::query("DELETE FROM telegram_routes")
        .execute(&h.db)
        .await
        .unwrap();
    let err = run_setup(&h.telegram, &job(G1, 31, None, "setup"))
        .await
        .unwrap_err();
    assert_eq!(err, gitnotify::runtime::queue::WorkError::RetryLater(3.0));
    done(h).await;
}

#[tokio::test]
async fn setup_reports_a_refusal_per_repository_escaped_and_keeps_going() {
    let h = quiet().await;
    seed_group(&h.db, G1, forum()).await;
    connect_repo(&h.db, G1, REPO_ID, REPO).await;
    connect_repo(&h.db, G1, 2, "o/second").await;
    h.fake.world().create_error =
        Some("Bad Request: not enough rights to create a topic <b>".into());
    run_setup(&h.telegram, &job(G1, 31, None, "setup"))
        .await
        .unwrap();
    assert_eq!(
        h.fake.bodies("createForumTopic").len(),
        2,
        "one try per repository"
    );
    assert_eq!(
        result_text(&h),
        "<b>Setup finished with problems</b>\n❌ h1n054ur/PingFlare: Bad Request: not enough rights to create a topic &lt;b&gt;\n❌ o/second: Bad Request: not enough rights to create a topic &lt;b&gt;\n\nRun /setup again after fixing the problem. What was created is kept."
    );
    assert_eq!(
        count(&h.db, "SELECT count(*) FROM telegram_routes").await,
        0
    );
    assert_eq!(
        audit_count(&h.db, "setup.partial", &format!("{G1}:{REPO_ID},2")).await,
        1
    );
    // A topic answer without its id.
    h.fake.take();
    h.fake.world().create_error = None;
    h.fake.world().create_garbage = true;
    run_setup(&h.telegram, &job(G1, 31, None, "setup"))
        .await
        .unwrap();
    assert!(result_text(&h).contains("❌ h1n054ur/PingFlare: bad response"));
    done(h).await;
}

#[tokio::test]
async fn repair_recreates_a_deleted_topic_and_probes_without_renaming() {
    let h = quiet().await;
    seed_group(&h.db, G1, forum()).await;
    connect_repo(&h.db, G1, REPO_ID, REPO).await;
    seed_route(&h.db, G1, REPO_ID, "activity", Some(501), 0, 0).await;
    seed_route(&h.db, G1, REPO_ID, "deploys", Some(502), 1, 1).await;
    h.fake.existing(501, G1, "PingFlare · activity");
    h.fake.existing(502, G1, "PingFlare · deploys");
    h.fake.remove(502);
    run_repair(&h.telegram, &job(G1, 41, None, "repair"))
        .await
        .unwrap();
    assert_eq!(
        h.fake.bodies("editForumTopic"),
        vec![
            json!({"chat_id": G1, "message_thread_id": 501}),
            json!({"chat_id": G1, "message_thread_id": 502})
        ]
    );
    assert_eq!(
        h.fake.bodies("createForumTopic"),
        vec![json!({"chat_id": G1, "name": "PingFlare · deploys", "icon_color": DEPLOYS_COLOR})]
    );
    assert_allowed(&h);
    assert_eq!(
        routes(&h.db, G1, REPO_ID).await,
        vec![
            ("activity".into(), Some(501), 0, 0),
            ("deploys".into(), Some(1001), 0, 0)
        ]
    );
    assert_eq!(
        result_text(&h),
        "<b>GitNotify repair</b>\n🔧 h1n054ur/PingFlare: restored the deploys topic"
    );
    assert_eq!(
        h.fake.sent()[0]["reply_parameters"],
        json!({"message_id": 41, "allow_sending_without_reply": true})
    );
    assert_eq!(
        audits(&h.db).await,
        vec![(format!("telegram:{HANI}"), "repair".into(), G1.to_string())]
    );
    done(h).await;
}

#[tokio::test]
async fn repair_moves_routes_into_topics_and_back_as_topics_change() {
    let h = quiet().await;
    // Topics manageable now: group routes move into new topics.
    seed_group(&h.db, G1, forum()).await;
    connect_repo(&h.db, G1, REPO_ID, REPO).await;
    seed_route(&h.db, G1, REPO_ID, "activity", None, 0, 0).await;
    seed_route(&h.db, G1, REPO_ID, "deploys", None, 0, 0).await;
    run_repair(&h.telegram, &job(G1, 41, None, "repair"))
        .await
        .unwrap();
    assert_eq!(
        result_text(&h),
        "<b>GitNotify repair</b>\n🔧 h1n054ur/PingFlare: moved activity cards into a new topic\n🔧 h1n054ur/PingFlare: moved deploys cards into a new topic"
    );
    assert_eq!(
        routes(&h.db, G1, REPO_ID).await,
        vec![
            ("activity".into(), Some(1001), 0, 0),
            ("deploys".into(), Some(1002), 0, 0)
        ]
    );
    // Topics turned off: cards go to the group, nothing probed.
    h.fake.take();
    seed_group(&h.db, G2, GroupSeed::default()).await;
    connect_repo(&h.db, G2, REPO_ID, REPO).await;
    seed_route(&h.db, G2, REPO_ID, "activity", Some(11), 0, 0).await;
    seed_route(&h.db, G2, REPO_ID, "deploys", Some(12), 0, 0).await;
    run_repair(&h.telegram, &job(G2, 42, None, "repair"))
        .await
        .unwrap();
    assert!(h.fake.bodies("editForumTopic").is_empty());
    assert_eq!(
        result_text(&h),
        "<b>GitNotify repair</b>\n🔧 h1n054ur/PingFlare: topics are off, so activity cards go to this group\n🔧 h1n054ur/PingFlare: topics are off, so deploys cards go to this group"
    );
    assert_eq!(
        routes(&h.db, G2, REPO_ID).await,
        vec![
            ("activity".into(), None, 0, 0),
            ("deploys".into(), None, 0, 0)
        ]
    );
    // A deleted topic without Manage Topics: the group itself, and what to do.
    h.fake.take();
    h.fake.world().bot = Bot::Member {
        status: "administrator",
        can_manage_topics: false,
    };
    let g3 = -1_001_000_000_403;
    seed_group(&h.db, g3, forum()).await;
    connect_repo(&h.db, g3, REPO_ID, REPO).await;
    seed_route(&h.db, g3, REPO_ID, "activity", Some(21), 0, 0).await;
    run_repair(&h.telegram, &job(g3, 43, None, "repair"))
        .await
        .unwrap();
    assert!(h.fake.bodies("createForumTopic").is_empty());
    assert_eq!(
        result_text(&h),
        "<b>GitNotify repair</b>\n🔧 h1n054ur/PingFlare: the activity topic is gone and GitNotify can't manage topics, so activity cards go to this group. Give it Manage Topics, then run /repair again."
    );
    assert_eq!(
        routes(&h.db, g3, REPO_ID).await,
        vec![("activity".into(), None, 0, 0)]
    );
    done(h).await;
}

#[tokio::test]
async fn repair_says_fine_or_nothing_set_up_and_clears_only_repair_pauses() {
    let h = quiet().await;
    seed_group(&h.db, G1, forum()).await;
    assert_eq!(
        {
            run_repair(&h.telegram, &job(G1, 41, None, "repair"))
                .await
                .unwrap();
            result_text(&h)
        },
        "<b>GitNotify repair</b>\nNothing set up by /setup in this group yet."
    );
    connect_repo(&h.db, G1, REPO_ID, REPO).await;
    seed_route(&h.db, G1, REPO_ID, "activity", Some(501), 1, 1).await;
    seed_route(&h.db, G1, REPO_ID, "deploys", Some(502), 1, 0).await;
    h.fake.existing(501, G1, "PingFlare · activity");
    h.fake.existing(502, G1, "PingFlare · deploys");
    h.fake.take();
    run_repair(&h.telegram, &job(G1, 41, None, "repair"))
        .await
        .unwrap();
    assert_eq!(
        result_text(&h),
        "<b>GitNotify repair</b>\n✅ h1n054ur/PingFlare: fine"
    );
    // The repair pause is cleared, an installation suspension stays.
    assert_eq!(
        routes(&h.db, G1, REPO_ID).await,
        vec![
            ("activity".into(), Some(501), 0, 0),
            ("deploys".into(), Some(502), 1, 0)
        ]
    );
    // Any other refusal of the probe is shown, escaped, and changes nothing.
    h.fake.take();
    h.fake.world().probe_error = Some("Bad Request: not enough rights <i>".into());
    run_repair(&h.telegram, &job(G1, 41, None, "repair"))
        .await
        .unwrap();
    assert_eq!(
        result_text(&h),
        "<b>GitNotify repair</b>\n❌ h1n054ur/PingFlare: Bad Request: not enough rights &lt;i&gt;"
    );
    assert_eq!(routes(&h.db, G1, REPO_ID).await[0].1, Some(501));
    // 80 repositories: the reply stays within 4096 characters at whole lines.
    h.fake.world().probe_error = None;
    h.fake.take();
    seed_group(&h.db, G2, GroupSeed::default()).await;
    for n in 0..80 {
        let name = format!(
            "organisation-with-a-long-name/repository-number-{n:02}-{}",
            "x".repeat(20)
        );
        connect_repo(&h.db, G2, 1000 + n, &name).await;
        seed_route(&h.db, G2, 1000 + n, "activity", None, 0, 0).await;
    }
    run_repair(&h.telegram, &job(G2, 42, None, "repair"))
        .await
        .unwrap();
    let text = result_text(&h);
    assert!(text.encode_utf16().count() <= 4096);
    let shown = text.lines().filter(|l| l.starts_with("✅ ")).count();
    assert!(shown < 80);
    assert!(
        text.ends_with(&format!("<i>and {} more</i>", 80 - shown)),
        "{text}"
    );
    done(h).await;
}

#[tokio::test]
async fn telegram_jobs_run_through_the_queue_next_to_the_other_work() {
    let job_value = Job::TelegramRepair(job(G1, 41, None, "repair"));
    let v = serde_json::to_value(&job_value).unwrap();
    assert_eq!(
        v,
        json!({"type": "telegram-repair", "chatId": G1, "userId": HANI, "messageId": 41, "threadId": null, "deliveryId": format!("telegram-repair:{G1}"), "event": "telegram-repair", "repo": "-"})
    );
    assert_eq!(serde_json::from_value::<Job>(v).unwrap(), job_value);
    // A setup through the command reaches the job and its result, waiting out Telegram's 429 on the way.
    let h = harness().await;
    seed_group(&h.db, G1, forum()).await;
    connect_repo(&h.db, G1, REPO_ID, REPO).await;
    h.fake.set_role(HANI, "creator");
    h.fake.world().limit_create = Some((1, 2));
    assert!(
        command_text(&h, &forum_chat(G1), "/setup", HANI)
            .await
            .starts_with("Setting up")
    );
    flush(&h).await;
    eventually("the setup result", || async { !h.fake.sent().is_empty() }).await;
    assert!(result_text(&h).starts_with("<b>GitNotify is set up</b>"));
    assert_eq!(routes(&h.db, G1, REPO_ID).await.len(), 2);
    assert_eq!(h.queue.pending().await.unwrap(), 0);
    done(h).await;
}

// ---------------------------------------------------------------------------------------------------------------
// Part 5: button presses, admin, logs.

static NEXT_CALLBACK: AtomicI64 = AtomicI64::new(4_000_000_000_000_000_001);

/// A `callback_query` pressed by `by` on message 55 of `c` (None: a message Telegram no longer shows).
fn press(data: Option<&str>, by: i64, c: Option<Value>) -> (Value, String) {
    let id = NEXT_CALLBACK.fetch_add(1, Ordering::Relaxed).to_string();
    let mut q = json!({"id": id, "from": user(by), "chat_instance": "ci-1"});
    if let Some(c) = c {
        q["message"] = json!({"message_id": 55, "chat": c, "date": NOW / 1000});
    }
    if let Some(d) = data {
        q["data"] = json!(d);
    }
    (
        json!({"update_id": NEXT_UPDATE.fetch_add(1, Ordering::Relaxed), "callback_query": q}),
        id,
    )
}

/// Presses and returns the webhook's answer.
async fn pressed(h: &H, data: Option<&str>, by: i64, c: Option<Value>) -> (Value, String) {
    let (u, id) = press(data, by, c);
    let a = tg_post(h, &u).await;
    assert_eq!(a.status, StatusCode::OK);
    (a.json(), id)
}

fn answered(id: &str, text: Option<&str>) -> Value {
    let mut v = json!({"method": "answerCallbackQuery", "callback_query_id": id});
    if let Some(t) = text {
        v["text"] = json!(t);
    }
    v
}

#[tokio::test]
async fn forget_me_buttons_answer_only_the_asker() {
    let h = quiet().await;
    link(&h.db, G1, HANI, "h1n054ur", Notify::Mention).await;
    sqlx::query("INSERT INTO sends (delivery_id, target, sent_at) VALUES ('d1', ?, ?)")
        .bind(format!("telegram-mention:{G1}:{HANI}"))
        .bind(NOW)
        .execute(&h.db)
        .await
        .unwrap();
    let yes = format!("forget:yes:{HANI}");
    let (a, id) = pressed(&h, Some(&yes), OTHER, Some(chat(G1))).await;
    assert_eq!(
        a,
        answered(
            &id,
            Some("Only the person who ran /forget_me can answer this.")
        )
    );
    assert!(person_by_user(&h.db, G1, HANI).await.unwrap().is_some());
    assert!(h.fake.calls().is_empty());
    let (a, id) = pressed(&h, Some(&format!("forget:no:{HANI}")), HANI, Some(chat(G1))).await;
    assert_eq!(a, answered(&id, None));
    assert_eq!(keys(&a), ["method", "callback_query_id"]);
    assert_eq!(
        h.fake.bodies("editMessageText"),
        vec![
            json!({"chat_id": G1, "message_id": 55, "text": "Nothing removed.", "parse_mode": "HTML"})
        ]
    );
    assert!(person_by_user(&h.db, G1, HANI).await.unwrap().is_some());
    h.fake.take();
    let (a, id) = pressed(&h, Some(&yes), HANI, Some(chat(G1))).await;
    assert_eq!(a, answered(&id, None));
    assert_eq!(
        h.fake.bodies("editMessageText")[0]["text"],
        "Done: your GitNotify link in this group and 1 notification record(s) are gone. GitNotify won't notify you here unless you link again."
    );
    assert!(person_by_user(&h.db, G1, HANI).await.unwrap().is_none());
    assert_eq!(
        audit_count(&h.db, "person.forget", &G1.to_string()).await,
        1
    );
    h.fake.take();
    pressed(&h, Some(&yes), HANI, Some(chat(G1))).await;
    assert_eq!(
        h.fake.bodies("editMessageText")[0]["text"],
        "Nothing to forget: GitNotify holds no link or notification records for you in this group."
    );
    sqlx::query("INSERT INTO sends (delivery_id, target, sent_at) VALUES ('d2', ?, ?)")
        .bind(format!("telegram-dm:{HANI}"))
        .bind(NOW)
        .execute(&h.db)
        .await
        .unwrap();
    h.fake.take();
    pressed(&h, Some(&yes), HANI, Some(chat(G1))).await;
    assert_eq!(
        h.fake.bodies("editMessageText")[0]["text"],
        "Done: your GitNotify link in this group (none existed) and 1 notification record(s) are gone. GitNotify won't notify you here unless you link again."
    );
    // The edit failing still answers the press.
    h.fake.world().edit_error = Some("Bad Request: message to edit not found".into());
    let (a, id) = pressed(&h, Some(&format!("forget:no:{HANI}")), HANI, Some(chat(G1))).await;
    assert_eq!(a, answered(&id, None));
    done(h).await;
}

#[tokio::test]
async fn taking_an_incident_changes_its_owner_and_queues_the_card_updates() {
    let h = quiet().await;
    seed_following(&h, G1).await;
    let incident = seed_incident(&h.db).await;
    let (a, id) = pressed(
        &h,
        Some(&format!("own:take:{incident}")),
        HANI,
        Some(chat(G1)),
    )
    .await;
    assert_eq!(
        a,
        answered(
            &id,
            Some("🔧 You own CI on main now. The cards will update in a moment.")
        )
    );
    assert_eq!(owner(&h.db, incident).await, "h1n054ur");
    assert!(audits(&h.db).await.contains(&(
        format!("telegram:{HANI}"),
        "incident.owner".into(),
        format!("{incident}:h1n054ur")
    )));
    let jobs = queued(&h).await;
    assert!(!jobs.is_empty());
    for j in &jobs {
        assert_eq!(j["deliveryId"], format!("own:telegram:{id}"));
        assert_eq!(j["event"], "interaction");
        assert_eq!(j["repo"], REPO);
    }
    assert!(
        jobs.iter().all(|j| j["type"] == "fact"),
        "no intent when the clicker takes it"
    );
    assert!(h.fake.calls().is_empty(), "answered on the response only");
    done(h).await;
}

#[tokio::test]
async fn handing_an_incident_goes_only_to_someone_linked_in_this_group() {
    let h = quiet().await;
    seed_following(&h, G1).await;
    link(&h.db, G1, OTHER, "SomeOne", Notify::Mention).await;
    link(&h.db, G2, ARSH, "ghost", Notify::Mention).await;
    let incident = seed_incident(&h.db).await;
    let (a, id) = pressed(
        &h,
        Some(&format!("own:give:ghost:{incident}")),
        HANI,
        Some(chat(G1)),
    )
    .await;
    assert_eq!(
        a,
        answered(&id, Some("That person isn't linked in this group."))
    );
    assert_eq!(owner(&h.db, incident).await, "Arsh1a");
    let (a, id) = pressed(
        &h,
        Some(&format!("own:give:someone:{incident}")),
        HANI,
        Some(chat(G1)),
    )
    .await;
    assert_eq!(
        a,
        answered(
            &id,
            Some("👉 Handed CI on main to SomeOne. They'll hear about it if they're linked here.")
        )
    );
    assert_eq!(owner(&h.db, incident).await, "SomeOne");
    assert!(
        queued(&h).await.iter().any(|j| j["type"] == "intent"),
        "the new owner hears about it"
    );
    done(h).await;
}

#[tokio::test]
async fn a_private_press_counts_in_a_following_group_where_both_people_are_linked() {
    let h = quiet().await;
    seed_following(&h, G1).await;
    seed_following(&h, G2).await;
    // The hand-over target is linked only in the second following group.
    link(&h.db, G2, OTHER, "someone", Notify::Mention).await;
    let incident = seed_incident(&h.db).await;
    let me = chat_with(HANI, "private", None, None, false);
    let (a, id) = pressed(
        &h,
        Some(&format!("own:give:someone:{incident}")),
        HANI,
        Some(me.clone()),
    )
    .await;
    assert_eq!(
        a,
        answered(
            &id,
            Some("👉 Handed CI on main to someone. They'll hear about it if they're linked here.")
        )
    );
    assert_eq!(owner(&h.db, incident).await, "someone");
    let (a, id) = pressed(
        &h,
        Some(&format!("own:take:{incident}")),
        HANI,
        Some(me.clone()),
    )
    .await;
    assert_eq!(
        a,
        answered(
            &id,
            Some("🔧 You own CI on main now. The cards will update in a moment.")
        )
    );
    // Nobody linked as the target in any following group: refused.
    let (a, id) = pressed(
        &h,
        Some(&format!("own:give:nobody:{incident}")),
        HANI,
        Some(me.clone()),
    )
    .await;
    assert_eq!(
        a,
        answered(&id, Some("That person isn't linked in this group."))
    );
    // Someone linked in no following group.
    let (a, id) = pressed(
        &h,
        Some(&format!("own:take:{incident}")),
        ARSH,
        Some(chat_with(ARSH, "private", None, None, false)),
    )
    .await;
    assert_eq!(
        a,
        answered(
            &id,
            Some("Only people linked to GitNotify in this group can change who owns an incident.")
        )
    );
    done(h).await;
}

#[tokio::test]
async fn unlinked_unfollowed_resolved_and_unknown_buttons_are_refused_privately() {
    let h = quiet().await;
    seed_following(&h, G1).await;
    let incident = seed_incident(&h.db).await;
    let take = format!("own:take:{incident}");
    let (a, id) = pressed(&h, Some(&take), OTHER, Some(chat(G1))).await;
    assert_eq!(
        a,
        answered(
            &id,
            Some("Only people linked to GitNotify in this group can change who owns an incident.")
        )
    );
    // A group that doesn't follow the repository, and a group whose route is paused.
    seed_group(&h.db, G2, GroupSeed::default()).await;
    link(&h.db, G2, HANI, "h1n054ur", Notify::Mention).await;
    let (a, id) = pressed(&h, Some(&take), HANI, Some(chat(G2))).await;
    assert_eq!(
        a,
        answered(&id, Some("This group doesn't follow that repository."))
    );
    sqlx::query("UPDATE telegram_routes SET paused = 1 WHERE chat_id = ?")
        .bind(G1)
        .execute(&h.db)
        .await
        .unwrap();
    let (a, id) = pressed(&h, Some(&take), HANI, Some(chat(G1))).await;
    assert_eq!(
        a,
        answered(&id, Some("This group doesn't follow that repository."))
    );
    sqlx::query("UPDATE telegram_routes SET paused = 0")
        .execute(&h.db)
        .await
        .unwrap();
    sqlx::query("UPDATE incidents SET status = 'resolved' WHERE id = ?")
        .bind(incident)
        .execute(&h.db)
        .await
        .unwrap();
    let (a, id) = pressed(&h, Some(&take), HANI, Some(chat(G1))).await;
    assert_eq!(
        a,
        answered(
            &id,
            Some("This incident is already resolved, so there's nothing to own.")
        )
    );
    for data in [
        Some("nope"),
        Some(""),
        None,
        Some("own:take:x"),
        Some("forget:maybe:1"),
    ] {
        let (a, id) = pressed(&h, data, HANI, Some(chat(G1))).await;
        assert_eq!(
            a,
            answered(&id, Some("This button isn't recognised.")),
            "{data:?}"
        );
    }
    // A message Telegram no longer shows: acknowledged without text.
    let (a, id) = pressed(&h, Some(&take), HANI, None).await;
    assert_eq!(a, answered(&id, None));
    // A malformed callback id is acknowledged with an empty 200 and ignored.
    for bad in ["abc", "1234567890123456789012345678901", "", "12 3"] {
        let (mut u, _) = press(Some(&take), HANI, Some(chat(G1)));
        u["callback_query"]["id"] = json!(bad);
        let a = tg_post(&h, &u).await;
        assert_eq!((a.status, a.text.as_str()), (StatusCode::OK, ""), "{bad}");
    }
    assert_eq!(owner(&h.db, incident).await, "Arsh1a");
    assert!(queued(&h).await.is_empty());
    assert!(h.fake.calls().is_empty());
    done(h).await;
}

async fn admin(h: &H, method: &str, path: &str, token: Option<&str>) -> Answer {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json");
    if let Some(t) = token {
        request = request.header("authorization", format!("Bearer {t}"));
    }
    let body = if method == "POST" {
        Body::from("{}")
    } else {
        Body::empty()
    };
    send(h, request.body(body).unwrap()).await
}

#[tokio::test]
async fn admin_refuses_a_missing_or_wrong_token_and_serves_nothing_before_the_digest_phase() {
    let h = harness().await;
    for (method, token) in [
        ("POST", None),
        ("POST", Some("wrong")),
        ("GET", Some("wrong")),
        ("GET", Some("")),
    ] {
        let a = admin(&h, method, "/admin/telegram/webhook", token).await;
        assert_eq!(
            (a.status, a.json()),
            (StatusCode::UNAUTHORIZED, json!({"error": "unauthorized"}))
        );
    }
    let a = send(
        &h,
        Request::builder()
            .method("GET")
            .uri("/admin/telegram/webhook")
            .header("authorization", ADMIN_TOKEN)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(
        a.status,
        StatusCode::OK,
        "a token without Bearer is accepted, as the Discord admin check"
    );
    h.fake.take();
    for (method, path) in [
        ("POST", "/admin/telegram/nothing"),
        ("GET", "/admin/telegram/nope"),
        ("DELETE", "/admin/telegram/webhook"),
        ("PUT", "/admin/telegram/webhook"),
    ] {
        let a = admin(&h, method, path, Some(ADMIN_TOKEN)).await;
        assert_eq!(
            (a.status, a.json()),
            (StatusCode::NOT_FOUND, json!({"error": "not found"})),
            "{method} {path}"
        );
    }
    let big = Request::builder()
        .method("POST")
        .uri("/admin/telegram/webhook")
        .header("authorization", format!("Bearer {ADMIN_TOKEN}"))
        .body(Body::from(vec![b' '; 64 * 1024 + 1]))
        .unwrap();
    assert_eq!(send(&h, big).await.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(h.fake.calls().is_empty());
    done(h).await;
    for o in [
        Options {
            with_app: false,
            ..Options::default()
        },
        Options {
            admin_token: None,
            ..Options::default()
        },
    ] {
        let h = harness_with(o).await;
        let a = admin(&h, "POST", "/admin/telegram/webhook", Some(ADMIN_TOKEN)).await;
        assert_eq!(
            (a.status, a.json()),
            (StatusCode::UNAUTHORIZED, json!({"error": "unauthorized"}))
        );
        assert!(h.fake.calls().is_empty());
        done(h).await;
    }
}

#[tokio::test]
async fn admin_sets_the_webhook_and_the_commands_then_reads_webhook_info() {
    let h = harness().await;
    let a = admin(&h, "POST", "/admin/telegram/webhook", Some(ADMIN_TOKEN)).await;
    assert_eq!(
        (a.status, a.json()),
        (StatusCode::OK, json!({"webhook": true, "commands": 9}))
    );
    assert_eq!(h.fake.methods(), ["setWebhook", "setMyCommands"]);
    let set = &h.fake.calls()[0];
    assert_eq!(set.token, BOT_TOKEN);
    assert_eq!(
        set.body,
        json!({"url": format!("{PUBLIC}/telegram/webhook"), "secret_token": secret(), "allowed_updates": ["message", "callback_query", "my_chat_member"]})
    );
    assert_eq!(keys(&set.body), ["url", "secret_token", "allowed_updates"]);
    let commands: Vec<Value> = DESCRIPTIONS
        .iter()
        .map(|(c, d)| json!({"command": c, "description": d}))
        .collect();
    assert_eq!(h.fake.calls()[1].body, json!({"commands": commands}));
    assert_eq!(DESCRIPTIONS.map(|(c, _)| c), COMMANDS);
    assert_eq!(DESCRIPTIONS[3], ("repair", "Recreate missing topics"));
    assert!(!a.text.contains(BOT_TOKEN) && !a.text.contains(&secret()));
    assert_eq!(
        audits(&h.db).await,
        vec![("admin".into(), "telegram.webhook.set".into(), PUBLIC.into())]
    );
    // Telegram refusing either call: 502 with its description, and nothing after a refused setWebhook.
    for (refused, error) in [
        ("setWebhook", "setWebhook failed"),
        ("setMyCommands", "setMyCommands failed"),
    ] {
        h.fake.take();
        h.fake.world().refuse = Some(refused);
        let a = admin(&h, "POST", "/admin/telegram/webhook", Some(ADMIN_TOKEN)).await;
        assert_eq!(
            (a.status, a.json()),
            (
                StatusCode::BAD_GATEWAY,
                json!({"error": error, "description": "Bad Request: bad webhook"})
            )
        );
        if refused == "setWebhook" {
            assert_eq!(h.fake.methods(), ["setWebhook"]);
        }
    }
    assert_eq!(audits(&h.db).await.len(), 1);
    // GET shows Telegram's view, only the five fields of the live check.
    h.fake.take();
    h.fake.world().refuse = None;
    h.fake.world().webhook_info = json!({
        "url": format!("{PUBLIC}/telegram/webhook"),
        "has_custom_certificate": false,
        "pending_update_count": 2,
        "last_error_date": 1_700_000_000,
        "last_error_message": "Wrong response from the webhook: 401 Unauthorized",
        "max_connections": 40,
        "allowed_updates": ["message", "callback_query", "my_chat_member"],
    });
    let a = admin(&h, "GET", "/admin/telegram/webhook", Some(ADMIN_TOKEN)).await;
    assert_eq!(
        (a.status, a.json()),
        (
            StatusCode::OK,
            json!({"url": format!("{PUBLIC}/telegram/webhook"), "pending_update_count": 2, "last_error_date": 1_700_000_000, "last_error_message": "Wrong response from the webhook: 401 Unauthorized", "allowed_updates": ["message", "callback_query", "my_chat_member"]})
        )
    );
    assert_eq!(
        keys(&a.json()),
        [
            "url",
            "pending_update_count",
            "last_error_date",
            "last_error_message",
            "allowed_updates"
        ]
    );
    assert_eq!(
        (h.fake.methods(), h.fake.calls()[0].body.clone()),
        (vec!["getWebhookInfo".to_string()], json!({}))
    );
    h.fake.world().webhook_info = json!({"url": "", "pending_update_count": 0});
    let a = admin(&h, "GET", "/admin/telegram/webhook", Some(ADMIN_TOKEN)).await;
    assert_eq!(a.json(), json!({"url": "", "pending_update_count": 0}));
    h.fake.world().refuse = Some("getWebhookInfo");
    let a = admin(&h, "GET", "/admin/telegram/webhook", Some(ADMIN_TOKEN)).await;
    assert_eq!(
        (a.status, a.json()),
        (
            StatusCode::BAD_GATEWAY,
            json!({"error": "getWebhookInfo failed", "description": "Bad Request: bad webhook"})
        )
    );
    done(h).await;
    // Missing settings: 503 without calling Telegram.
    for (o, methods) in [
        (
            Options {
                bot_token: None,
                ..Options::default()
            },
            vec!["POST", "GET"],
        ),
        (
            Options {
                secret: None,
                ..Options::default()
            },
            vec!["POST"],
        ),
        (
            Options {
                public_url: None,
                ..Options::default()
            },
            vec!["POST"],
        ),
    ] {
        let h = harness_with(o).await;
        for method in methods {
            let a = admin(&h, method, "/admin/telegram/webhook", Some(ADMIN_TOKEN)).await;
            assert_eq!(
                (a.status, a.json()),
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    json!({"error": "not configured"})
                ),
                "{method}"
            );
        }
        assert!(h.fake.calls().is_empty());
        done(h).await;
    }
}

/// Captures what the fmt subscriber writes, for the no-secrets-in-logs check.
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
async fn logs_hold_ids_and_outcomes_never_tokens_text_or_usernames() {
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
    let h = quiet().await;
    h.fake.set_role(HANI, "creator");
    let titled = chat_with(G1, "supergroup", Some("Secret Title"), None, true);
    tg_post(
        &h,
        &member_update(
            &titled,
            bot_member("left", false),
            bot_member("administrator", true),
            now_s(&h),
        ),
    )
    .await;
    connect_repo(&h.db, G1, REPO_ID, REPO).await;
    link(&h.db, G1, HANI, "h1n054ur", Notify::Mention).await;
    command(&h, &titled, "hello there, the private plan", HANI).await;
    command(&h, &titled, "/status", HANI).await;
    command(&h, &titled, "/connect", HANI).await;
    command(&h, &titled, "/link", HANI).await;
    command(&h, &titled, "/notify dm", HANI).await;
    command(&h, &titled, "/setup", HANI).await;
    let job = work_job(&h).await;
    run_setup(&h.telegram, &job).await.unwrap();
    run_repair(&h.telegram, &job).await.unwrap();
    let incident = seed_incident(&h.db).await;
    pressed(
        &h,
        Some(&format!("own:give:someone:{incident}")),
        HANI,
        Some(titled.clone()),
    )
    .await;
    pressed(
        &h,
        Some(&format!("own:take:{incident}")),
        HANI,
        Some(titled.clone()),
    )
    .await;
    let mut public = message_update(
        &chat_with(
            G2,
            "supergroup",
            Some("Open Title"),
            Some("open_username"),
            false,
        ),
        Some("/help"),
        HANI,
        now_s(&h),
        None,
    );
    public["message"]["from"]["username"] = json!("hani_username");
    tg_post(&h, &public).await;
    post_raw(&h, b"{}".to_vec(), Some("wrong")).await;
    admin(&h, "POST", "/admin/telegram/webhook", Some(ADMIN_TOKEN)).await;
    settle().await;
    let text = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    for wanted in [
        "telegram",
        "dropped",
        "bad-secret",
        "telegram-setup",
        "telegram-repair",
        "telegram-callback",
        "owner-changed",
        "target-not-linked",
        "dm-sent",
        "link-sent",
        "notify-set",
        "queued",
        &G1.to_string(),
    ] {
        assert!(text.contains(wanted), "the {wanted} log line was captured");
    }
    for secret_text in [
        BOT_TOKEN,
        "fake-telegram-test-token",
        &secret(),
        ADMIN_TOKEN,
        "wrong",
        "Secret Title",
        "Open Title",
        "open_username",
        "hani_username",
        "private plan",
        "PingFlare",
        "h1n054ur",
        "someone",
        "/telegram/connect/",
        PUBLIC,
        &h.fake.base,
        "You own",
        "GitNotify is set up",
        &HANI.to_string(),
    ] {
        assert!(
            !text.contains(secret_text),
            "a log line holds {secret_text}"
        );
    }
    CAPTURE.with(|c| *c.borrow_mut() = None);
    done(h).await;
}
