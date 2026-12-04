//! Everything a Slack workspace needs beyond card delivery, end to end through the axum router with signed Slack
//! requests (a fake signing secret made here), the real queue and consumer on a manual clock, and a stateful fake of
//! Slack. Held to cloud/tests/integration/slack-install.test.ts, slack-commands.test.ts, slack-setup.test.ts,
//! slack-events.test.ts:27 to 140 and slack-people.test.ts:214 to 565.
#[path = "support/slack_fake.rs"]
mod fake;
mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Request, StatusCode};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use fake::{Fake, Role};
use gitnotify::config::Config;
use gitnotify::github::GitHub;
use gitnotify::ingest::entity::{DeliverIntent, unconfigured_deliverers, unconfigured_work};
use gitnotify::runtime::clock::{Clock, ManualClock};
use gitnotify::runtime::queue::{Job, Queue, SlackWorkJob, Tag};
use gitnotify::server::{AppState, Integrations, Services, router, start_with, with_slack};
use gitnotify::shared::connect::Links;
use gitnotify::shared::connect::cookie;
use gitnotify::slack::app::SlackApp;
use gitnotify::slack::client::{HOOKS_BASE, Slack, SlackConfig};
use gitnotify::slack::commands::help;
use gitnotify::slack::install::{BOT_SCOPES, INSTALL_COOKIE, INSTALL_TTL_MS};
use gitnotify::slack::names::{RouteKind, channel_name};
use gitnotify::slack::people::{
    Notify, Person, forget_person, person_by_user, save_person, set_notify,
};
use gitnotify::slack::store::{
    Layout, NewWorkspace, layouts, live_install_session, mark_workspace_removed,
    new_install_session, save_workspace, use_install_session, workspace_by_team, workspace_token,
};
use gitnotify::slack::text::{SUBCOMMANDS, parse_command};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use sqlx::SqlitePool;
use support::{NOW, eventually, memory_db, settle};
use tower::ServiceExt;

const SECRET: &str = "test-webhook-secret";
/// An obviously fake bot token, made here. Never a real one.
const BOT_TOKEN: &str = "xoxb-0000-0000-fake-test-token";
const ADMIN_TOKEN: &str = "test-admin-token";
const CLIENT: &str = "test-slack-client";
const CLIENT_SECRET: &str = "test-slack-client-secret";
const PUBLIC: &str = "https://gitnotify.test";
const T1: &str = "T0000000001";
const T2: &str = "T0000000002";
const ADMIN: &str = "UINSTALL01";
const MEMBER: &str = "UMEMBER001";
const OTHER_ADMIN: &str = "UADMIN0001";
const REPO_ID: i64 = 501;
const REPO: &str = "h1n054ur/PingFlare";
const TRIGGER: &str = "1.2.abc";

/// An obviously fake master key, made here: version 1, 32 bytes of 6.
fn master_key() -> String {
    format!("v1:{}", STANDARD.encode([6u8; 32]))
}

/// The request signing secret, made here.
fn signing() -> String {
    format!("fake-signing-{}", "5".repeat(20))
}

// ---------------------------------------------------------------------------------------------------------------
// Harness: the real server, queue, consumer and Slack work on a manual clock, against the fake Slack.

struct H {
    db: SqlitePool,
    manual: ManualClock,
    app: Router,
    services: Option<Services>,
    queue: Queue,
    fake: Fake,
    slack: Slack,
}

struct Options {
    signing: Option<String>,
    client_id: Option<String>,
    client_secret: Option<String>,
    admin_token: Option<String>,
    public_url: Option<String>,
    links: Option<Links>,
    with_slack: bool,
    /// Start the consumer. Without it, queued jobs stay in `runtime_queue` for the test to read.
    consumer: bool,
    master_key: Option<String>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            signing: Some(signing()),
            client_id: Some(CLIENT.into()),
            client_secret: Some(CLIENT_SECRET.into()),
            admin_token: Some(ADMIN_TOKEN.into()),
            public_url: Some(PUBLIC.into()),
            links: Some(Links::new(
                GitHub::default(),
                Some("client-1".into()),
                Some("client-secret-1".into()),
                Some(PUBLIC.into()),
                Some("gitnotify".into()),
            )),
            with_slack: true,
            consumer: true,
            master_key: Some(master_key()),
        }
    }
}

async fn harness_with(o: Options) -> H {
    let db = memory_db().await;
    let (clock, manual) = Clock::manual(NOW);
    let fake = Fake::start().await;
    let mut slack = Slack::new(
        db.clone(),
        clock.clone(),
        SlackConfig {
            api_base: fake.api(),
            master_key: o.master_key.clone(),
            timeout: Duration::from_secs(5),
        },
    );
    slack.hooks_base = fake.hooks();
    let (services, queue) = if o.consumer {
        let deliver_intent: DeliverIntent = Arc::new(|_| Box::pin(async { Ok(Vec::new()) }));
        let base = Integrations {
            deliverers: unconfigured_deliverers(),
            deliver_intent,
            daily: Vec::new(),
            quarter: Vec::new(),
            work: unconfigured_work(),
        };
        let services = start_with(db.clone(), clock.clone(), with_slack(base, slack.clone()))
            .await
            .unwrap();
        let queue = services.queue.clone();
        (Some(services), queue)
    } else {
        (None, Queue::new(db.clone(), clock.clone()))
    };
    let mut state = AppState::new(db.clone(), clock, queue.clone(), Some(SECRET.into()));
    if let Some(links) = o.links {
        state = state.with_links(links);
    }
    if o.with_slack {
        state = state.with_slack_app(SlackApp::new(
            slack.clone(),
            queue.clone(),
            o.signing,
            o.client_id,
            o.client_secret,
            o.admin_token,
            o.public_url,
        ));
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
        slack,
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

async fn audits(db: &SqlitePool) -> Vec<(String, String, String)> {
    sqlx::query_as("SELECT actor, action, subject FROM audit ORDER BY id")
        .fetch_all(db)
        .await
        .unwrap()
}

fn sign_with(secret: &str, ts: &str, raw: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(format!("v0:{ts}:").as_bytes());
    mac.update(raw);
    format!("v0={}", hex::encode(mac.finalize().into_bytes()))
}

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    text: String,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap_or(Value::Null)
    }
}

async fn send(h: &H, request: Request<Body>) -> Answer {
    let response = h.app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    Answer {
        status,
        headers,
        text: String::from_utf8_lossy(&bytes).into(),
    }
}

/// POSTs raw bytes with the given timestamp and signature headers.
async fn post_raw(
    h: &H,
    path: &str,
    content_type: &str,
    raw: Vec<u8>,
    ts: Option<String>,
    signature: Option<String>,
) -> Answer {
    let mut request = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", content_type);
    if let Some(ts) = ts {
        request = request.header("x-slack-request-timestamp", ts);
    }
    if let Some(signature) = signature {
        request = request.header("x-slack-signature", signature);
    }
    send(h, request.body(Body::from(raw)).unwrap()).await
}

/// Signed like Slack at the clock's current second, `age` seconds ago.
async fn signed_aged(h: &H, path: &str, content_type: &str, raw: &[u8], age: i64) -> Answer {
    let ts = (h.manual.now() / 1000 - age).to_string();
    let signature = sign_with(&signing(), &ts, raw);
    post_raw(
        h,
        path,
        content_type,
        raw.to_vec(),
        Some(ts),
        Some(signature),
    )
    .await
}

async fn signed_form(h: &H, path: &str, raw: &str) -> Answer {
    signed_aged(
        h,
        path,
        "application/x-www-form-urlencoded",
        raw.as_bytes(),
        0,
    )
    .await
}

async fn get(h: &H, path: &str, cookie_header: Option<&str>) -> Answer {
    let mut request = Request::builder().method("GET").uri(path);
    if let Some(c) = cookie_header {
        request = request.header("cookie", c);
    }
    send(h, request.body(Body::empty()).unwrap()).await
}

fn form(pairs: &[(&str, &str)]) -> String {
    let mut f = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        f.append_pair(k, v);
    }
    f.finish()
}

/// slack-helpers.ts:62 commandBody, with the fake's response hook.
fn command_body(h: &H, text: &str, team: &str, user: &str) -> String {
    form(&[
        ("token", "deprecated-verification-token"),
        ("team_id", team),
        ("team_domain", "acme"),
        ("channel_id", "C0000000001"),
        ("channel_name", "general"),
        ("user_id", user),
        ("user_name", "someone"),
        ("command", "/gitnotify"),
        ("text", text),
        ("api_app_id", "A0000000001"),
        ("response_url", &h.fake.response_url()),
        ("trigger_id", TRIGGER),
    ])
}

/// `/gitnotify <text>`: the 200 JSON answer.
async fn command(h: &H, text: &str, team: &str, user: &str) -> Value {
    let a = signed_form(h, "/slack/commands", &command_body(h, text, team, user)).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.text);
    a.json()
}

async fn command_text(h: &H, text: &str, team: &str, user: &str) -> String {
    let v = command(h, text, team, user).await;
    assert_eq!(v["response_type"], "ephemeral");
    v["text"].as_str().unwrap().to_string()
}

/// A block_actions payload as Slack sends it.
fn click_payload(h: &H, action_id: &str, team: &str, user: &str) -> Value {
    json!({
        "type": "block_actions",
        "team": {"id": team},
        "user": {"id": user},
        "trigger_id": TRIGGER,
        "response_url": format!("{}/hooks/actions/{team}/1/xyz", h.fake.base),
        "actions": [{"action_id": action_id}],
    })
}

async fn interact(h: &H, payload: &Value) -> Answer {
    let raw = form(&[("payload", &payload.to_string())]);
    signed_form(h, "/slack/interactions", &raw).await
}

/// Waits for the `n`th response hook post and returns its body.
async fn hooked(h: &H, n: usize) -> Value {
    eventually("a response hook post", || async {
        h.fake.hooked().len() >= n
    })
    .await;
    h.fake.hooked()[n - 1].body.clone()
}

async fn event(h: &H, body: &Value) -> Answer {
    signed_aged(
        h,
        "/slack/events",
        "application/json",
        body.to_string().as_bytes(),
        0,
    )
    .await
}

// ---------------------------------------------------------------------------------------------------------------
// Seeds.

/// slack-helpers.ts:79 seedWorkspace: installed by `installed_by`, its bot token sealed.
async fn seed_workspace(h: &H, team: &str, installed_by: &str) {
    save_workspace(
        &h.db,
        Some(&master_key()),
        &NewWorkspace {
            team_id: team.into(),
            team_name: Some("Acme <b>& Co".into()),
            app_id: "A0000000001".into(),
            bot_user_id: "UBOT00001".into(),
            installed_by: installed_by.into(),
            scopes: BOT_SCOPES.join(","),
            token: BOT_TOKEN.into(),
        },
        NOW,
    )
    .await
    .unwrap();
}

/// slack-setup.test.ts:30 connectRepo.
async fn connect_repo(db: &SqlitePool, team: &str, repo_id: i64, full_name: &str) {
    sqlx::query("INSERT OR REPLACE INTO slack_workspace_repos (team_id, repo_id, installation_id, full_name, connected_by_slack, connected_by_github, created_at) VALUES (?, ?, 11, ?, ?, 78293294, ?)")
        .bind(team).bind(repo_id).bind(full_name).bind(ADMIN).bind(NOW).execute(db).await.unwrap();
}

/// slack-setup.test.ts:41 seedLayout.
async fn seed_layout(
    db: &SqlitePool,
    team: &str,
    repo_id: i64,
    activity: &str,
    deploys: &str,
    needs_repair: i64,
) {
    sqlx::query("INSERT OR REPLACE INTO slack_layouts (team_id, repo_id, activity_channel_id, deploys_channel_id, created_by, created_at) VALUES (?, ?, ?, ?, ?, ?)")
        .bind(team).bind(repo_id).bind(activity).bind(deploys).bind(ADMIN).bind(NOW).execute(db).await.unwrap();
    sqlx::query("INSERT OR REPLACE INTO slack_routes (team_id, repo_id, kind, channel_id, paused, needs_repair, created_at) VALUES (?, ?, 'activity', ?, ?, ?, ?)")
        .bind(team).bind(repo_id).bind(activity).bind(needs_repair).bind(needs_repair).bind(NOW).execute(db).await.unwrap();
    sqlx::query("INSERT OR REPLACE INTO slack_routes (team_id, repo_id, kind, channel_id, paused, needs_repair, created_at) VALUES (?, ?, 'deploys', ?, 0, 0, ?)")
        .bind(team).bind(repo_id).bind(deploys).bind(NOW).execute(db).await.unwrap();
}

async fn routes(db: &SqlitePool, team: &str, repo_id: i64) -> Vec<(String, String, i64, i64)> {
    sqlx::query_as("SELECT kind, channel_id, paused, needs_repair FROM slack_routes WHERE team_id = ? AND repo_id = ? ORDER BY kind")
        .bind(team).bind(repo_id).fetch_all(db).await.unwrap()
}

async fn layout_row(
    db: &SqlitePool,
    team: &str,
    repo_id: i64,
) -> Option<(Option<String>, Option<String>, String)> {
    sqlx::query_as("SELECT activity_channel_id, deploys_channel_id, created_by FROM slack_layouts WHERE team_id = ? AND repo_id = ?")
        .bind(team).bind(repo_id).fetch_optional(db).await.unwrap()
}

async fn link(db: &SqlitePool, team: &str, user: &str, login: &str, notify: Notify) {
    save_person(
        db,
        &Person {
            team_id: team.into(),
            slack_user_id: user.into(),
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

/// A workspace following `REPO` with routes, and `ADMIN` linked as `h1n054ur`.
async fn seed_following(h: &H, team: &str) {
    seed_workspace(h, team, ADMIN).await;
    connect_repo(&h.db, team, REPO_ID, REPO).await;
    seed_layout(&h.db, team, REPO_ID, "C900", "C901", 0).await;
    link(&h.db, team, ADMIN, "h1n054ur", Notify::Mention).await;
}

// ---------------------------------------------------------------------------------------------------------------
// Part 1: settings, stores, the response hook check.

#[test]
fn config_reads_the_slack_app_settings() {
    let config = Config::from_map([
        ("SLACK_CLIENT_ID", "id-1"),
        ("SLACK_CLIENT_SECRET", "secret-1"),
        ("SLACK_SIGNING_SECRET", "signing-1"),
    ])
    .unwrap();
    assert_eq!(config.slack_client_id.as_deref(), Some("id-1"));
    assert_eq!(config.slack_client_secret.as_deref(), Some("secret-1"));
    assert_eq!(config.slack_signing_secret.as_deref(), Some("signing-1"));
    let shown = format!("{config:?}");
    assert!(!shown.contains("secret-1") && !shown.contains("signing-1"));
    assert!(shown.contains("slack_signing_secret: true"));
    let empty = Config::from_map([("SLACK_CLIENT_ID", ""), ("SLACK_SIGNING_SECRET", "")]).unwrap();
    assert_eq!(empty.slack_client_id, None);
    assert_eq!(empty.slack_signing_secret, None);
    assert_eq!(empty.slack_client_secret, None);
}

#[tokio::test]
async fn install_states_are_single_use_and_last_ten_minutes() {
    let db = memory_db().await;
    let state = new_install_session(&db, NOW).await.unwrap();
    assert_eq!(state.len(), 43);
    assert!(
        state
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    );
    assert_ne!(new_install_session(&db, NOW).await.unwrap(), state);
    let (created, expires, used): (i64, i64, Option<i64>) = sqlx::query_as(
        "SELECT created_at, expires_at, used_at FROM slack_install_sessions WHERE state = ?",
    )
    .bind(&state)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(
        (created, expires - created, used),
        (NOW, INSTALL_TTL_MS, None)
    );
    assert!(live_install_session(&db, &state, NOW).await.unwrap());
    assert!(
        !live_install_session(&db, &state, NOW + INSTALL_TTL_MS)
            .await
            .unwrap()
    );
    assert!(!live_install_session(&db, "short", NOW).await.unwrap());
    assert!(
        !live_install_session(&db, &format!("{}!", &state[..42]), NOW)
            .await
            .unwrap()
    );
    assert!(use_install_session(&db, &state, NOW + 5).await.unwrap());
    assert!(!use_install_session(&db, &state, NOW + 6).await.unwrap());
    assert!(!live_install_session(&db, &state, NOW).await.unwrap());
    let used: Option<i64> =
        sqlx::query_scalar("SELECT used_at FROM slack_install_sessions WHERE state = ?")
            .bind(&state)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(used, Some(NOW + 5));
}

#[tokio::test]
async fn workspaces_and_layouts_read_as_the_worker() {
    let h = quiet().await;
    assert_eq!(workspace_by_team(&h.db, T1).await.unwrap(), None);
    seed_workspace(&h, T1, ADMIN).await;
    let w = workspace_by_team(&h.db, T1).await.unwrap().unwrap();
    assert_eq!(w.team_name.as_deref(), Some("Acme <b>& Co"));
    assert_eq!(
        (w.installed_by.as_str(), w.installed_at, w.active),
        (ADMIN, NOW, true)
    );
    assert_eq!(
        w.scopes,
        "chat:write,commands,im:write,groups:read,groups:write,users:read"
    );
    mark_workspace_removed(&h.db, T1, NOW + 1).await.unwrap();
    let w = workspace_by_team(&h.db, T1).await.unwrap().unwrap();
    assert_eq!((w.active, w.removed_at), (false, Some(NOW + 1)));

    connect_repo(&h.db, T2, 2, "zeta/b").await;
    connect_repo(&h.db, T2, 1, "alpha/a").await;
    seed_layout(&h.db, T2, 2, "C2A", "C2D", 0).await;
    seed_layout(&h.db, T2, 1, "C1A", "C1D", 0).await;
    // A layout whose repository is no longer connected is not listed (the JOIN).
    seed_layout(&h.db, T2, 3, "C3A", "C3D", 0).await;
    sqlx::query("UPDATE slack_layouts SET deploys_channel_id = NULL WHERE repo_id = 1")
        .execute(&h.db)
        .await
        .unwrap();
    assert_eq!(
        layouts(&h.db, T2).await.unwrap(),
        vec![
            Layout {
                repo_id: 1,
                full_name: "alpha/a".into(),
                activity_channel_id: Some("C1A".into()),
                deploys_channel_id: None,
                created_by: ADMIN.into(),
            },
            Layout {
                repo_id: 2,
                full_name: "zeta/b".into(),
                activity_channel_id: Some("C2A".into()),
                deploys_channel_id: Some("C2D".into()),
                created_by: ADMIN.into(),
            },
        ]
    );
    done(h).await;
}

#[tokio::test]
async fn notify_and_forget_touch_only_that_person_in_that_workspace() {
    let db = memory_db().await;
    link(&db, T1, ADMIN, "h1n054ur", Notify::Mention).await;
    link(&db, T2, ADMIN, "h1n054ur", Notify::Mention).await;
    assert!(set_notify(&db, T1, ADMIN, Notify::Dm).await.unwrap());
    assert!(!set_notify(&db, T1, MEMBER, Notify::Dm).await.unwrap());
    assert_eq!(
        person_by_user(&db, T1, ADMIN)
            .await
            .unwrap()
            .unwrap()
            .notify,
        Notify::Dm
    );
    assert_eq!(
        person_by_user(&db, T2, ADMIN)
            .await
            .unwrap()
            .unwrap()
            .notify,
        Notify::Mention
    );
    for target in [
        format!("slack-dm:{T1}:{ADMIN}"),
        format!("slack-mention:{T1}:{ADMIN}"),
        format!("slack-email:{T1}:{ADMIN}"),
        format!("slack-dm:{T2}:{ADMIN}"),
    ] {
        sqlx::query("INSERT INTO sends (delivery_id, target, sent_at) VALUES ('d1', ?, ?)")
            .bind(target)
            .bind(NOW)
            .execute(&db)
            .await
            .unwrap();
    }
    sqlx::query("INSERT INTO slack_digests (team_id, kind, slack_user_id, via, tz, times, created_at, updated_at) VALUES (?, 'person', ?, 'dm', 'UTC', '[\"09:00\"]', 0, 0)")
        .bind(T1).bind(ADMIN).execute(&db).await.unwrap();
    assert_eq!(forget_person(&db, T1, ADMIN, NOW).await.unwrap(), (1, 4));
    assert_eq!(person_by_user(&db, T1, ADMIN).await.unwrap(), None);
    assert!(person_by_user(&db, T2, ADMIN).await.unwrap().is_some());
    assert_eq!(count(&db, "SELECT COUNT(*) FROM sends").await, 1);
    assert_eq!(forget_person(&db, T1, ADMIN, NOW).await.unwrap(), (0, 0));
    assert_eq!(
        audits(&db).await,
        vec![
            (format!("slack:{ADMIN}"), "person.forget".into(), T1.into()),
            (format!("slack:{ADMIN}"), "person.forget".into(), T1.into()),
        ]
    );
}

#[tokio::test]
async fn follow_ups_go_only_to_the_response_hooks_base() {
    let db = memory_db().await;
    let (clock, _) = Clock::manual(NOW);
    let mut slack = Slack::new(
        db,
        clock,
        SlackConfig {
            api_base: "http://127.0.0.1:9".into(),
            master_key: None,
            timeout: Duration::from_secs(1),
        },
    );
    assert_eq!(slack.hooks_base, HOOKS_BASE);
    assert!(slack.is_response_url("https://hooks.slack.com/commands/T1/1/x"));
    assert!(!slack.is_response_url("https://evil.example/hooks.slack.com/"));
    assert!(!slack.is_response_url("http://hooks.slack.com/commands"));
    slack.hooks_base = "http://127.0.0.1:1/hooks/".into();
    assert!(slack.is_response_url("http://127.0.0.1:1/hooks/commands/x"));
    assert!(!slack.is_response_url("https://hooks.slack.com/commands/T1/1/x"));
}

// ---------------------------------------------------------------------------------------------------------------
// Part 2: the install flow and the cookie.

#[test]
fn cookies_read_like_hono() {
    let headers = |values: &[&str]| {
        let mut h = HeaderMap::new();
        for v in values {
            h.append("cookie", v.parse().unwrap());
        }
        h
    };
    assert_eq!(cookie(&headers(&[]), INSTALL_COOKIE), None);
    assert_eq!(
        cookie(&headers(&["gn_slack=abc"]), INSTALL_COOKIE).as_deref(),
        Some("abc")
    );
    assert_eq!(
        cookie(&headers(&["a=1; gn_slack = abc ; b=2"]), "gn_slack").as_deref(),
        Some("abc")
    );
    assert_eq!(
        cookie(&headers(&["a=1", "gn_slack=\"q\""]), "gn_slack").as_deref(),
        Some("q")
    );
    assert_eq!(
        cookie(&headers(&["gn_slack=a\\b; gn_slack=ok"]), "gn_slack").as_deref(),
        Some("ok")
    );
    assert_eq!(cookie(&headers(&["gn_link=abc"]), "gn_slack"), None);
    assert_eq!(cookie(&headers(&["gn_slackx=abc"]), "gn_slack"), None);
}

/// Starts an install: the state and the cookie header a browser sends back.
async fn start_install(h: &H) -> (String, String) {
    let a = get(h, "/slack/install", None).await;
    assert_eq!(a.status, StatusCode::FOUND);
    let location = url::Url::parse(a.headers["location"].to_str().unwrap()).unwrap();
    let state = location
        .query_pairs()
        .find(|(k, _)| k == "state")
        .unwrap()
        .1
        .to_string();
    (state.clone(), format!("gn_slack={state}"))
}

fn granted(team: &str) -> Value {
    json!({
        "ok": true,
        "access_token": BOT_TOKEN,
        "token_type": "bot",
        "scope": BOT_SCOPES.join(","),
        "bot_user_id": "UBOT00001",
        "app_id": "A0000000001",
        "team": {"id": team, "name": "Acme <b>& Co"},
        "enterprise": null,
        "is_enterprise_install": false,
        "authed_user": {"id": "UINST0001"},
    })
}

#[tokio::test]
async fn install_redirects_to_slacks_oauth_page_with_the_six_scopes_and_a_fresh_state() {
    let h = quiet().await;
    let a = get(&h, "/slack/install", None).await;
    assert_eq!(a.status, StatusCode::FOUND);
    let location = a.headers["location"].to_str().unwrap().to_string();
    let parsed = url::Url::parse(&location).unwrap();
    assert_eq!(
        format!(
            "{}://{}{}",
            parsed.scheme(),
            parsed.host_str().unwrap(),
            parsed.path()
        ),
        "https://slack.com/oauth/v2/authorize"
    );
    let pairs: Vec<(String, String)> = parsed.query_pairs().into_owned().collect();
    let keys: Vec<&str> = pairs.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(keys, ["client_id", "scope", "redirect_uri", "state"]);
    assert_eq!(pairs[0].1, CLIENT);
    assert_eq!(
        pairs[1].1,
        "chat:write,commands,im:write,groups:read,groups:write,users:read"
    );
    assert_eq!(pairs[2].1, format!("{PUBLIC}/slack/oauth"));
    let state = pairs[3].1.clone();
    assert!(location.ends_with(&format!(
        "?client_id={CLIENT}&scope=chat%3Awrite%2Ccommands%2Cim%3Awrite%2Cgroups%3Aread%2Cgroups%3Awrite%2Cusers%3Aread&redirect_uri=https%3A%2F%2Fgitnotify.test%2Fslack%2Foauth&state={state}"
    )));
    assert_eq!(
        a.headers["set-cookie"],
        format!("gn_slack={state}; Max-Age=600; Path=/slack; HttpOnly; Secure; SameSite=Lax")
    );
    assert!(live_install_session(&h.db, &state, NOW).await.unwrap());
    assert_ne!(start_install(&h).await.0, state);
    assert!(h.fake.calls().is_empty());
    done(h).await;
}

#[tokio::test]
async fn install_and_oauth_answer_503_until_the_slack_app_is_configured() {
    for o in [
        Options {
            client_id: None,
            consumer: false,
            ..Options::default()
        },
        Options {
            public_url: None,
            consumer: false,
            ..Options::default()
        },
        Options {
            with_slack: false,
            consumer: false,
            ..Options::default()
        },
    ] {
        let h = harness_with(o).await;
        let a = get(&h, "/slack/install", None).await;
        assert_eq!(a.status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(a.headers.get("location").is_none());
        assert!(
            a.text
                .contains("<p>Slack isn't configured on this GitNotify yet.</p>")
        );
        assert_eq!(
            count(&h.db, "SELECT COUNT(*) FROM slack_install_sessions").await,
            0
        );
        done(h).await;
    }
    for o in [
        Options {
            client_secret: None,
            consumer: false,
            ..Options::default()
        },
        Options {
            master_key: None,
            consumer: false,
            ..Options::default()
        },
    ] {
        let h = harness_with(o).await;
        let a = get(&h, "/slack/oauth?code=c&state=s", Some("gn_slack=s")).await;
        assert_eq!(a.status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(h.fake.calls().is_empty());
        done(h).await;
    }
    let h = quiet().await;
    let a = send(
        &h,
        Request::builder()
            .method("POST")
            .uri("/slack/install")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(a.status, StatusCode::NOT_FOUND);
    assert_eq!(a.json(), json!({"error": "not found"}));
    done(h).await;
}

#[tokio::test]
async fn oauth_exchanges_the_code_once_seals_the_bot_token_and_audits_the_install() {
    let h = quiet().await;
    h.fake.world().grant = granted("T0000000101");
    let (state, cookie_header) = start_install(&h).await;
    let a = get(
        &h,
        &format!("/slack/oauth?code=the-code-123&state={state}"),
        Some(&cookie_header),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK);
    assert!(a.text.contains("<p>GitNotify is now in <strong>Acme &lt;b&gt;&amp; Co</strong>. Run <code>/gitnotify help</code> in Slack to see what it can do.</p>"));
    assert!(a.text.contains("GitNotify is installed"));

    let calls = h.fake.calls();
    assert_eq!(calls.len(), 1);
    let exchange = &calls[0];
    assert_eq!(
        (exchange.method.as_str(), exchange.http_method.as_str()),
        ("oauth.v2.access", "POST")
    );
    assert_eq!(
        exchange.content_type.as_deref(),
        Some("application/x-www-form-urlencoded")
    );
    assert_eq!(
        exchange.authorization.as_deref(),
        Some(
            format!(
                "Basic {}",
                STANDARD.encode(format!("{CLIENT}:{CLIENT_SECRET}"))
            )
            .as_str()
        )
    );
    assert_eq!(
        exchange.raw,
        "code=the-code-123&redirect_uri=https%3A%2F%2Fgitnotify.test%2Fslack%2Foauth"
    );

    let w = workspace_by_team(&h.db, "T0000000101")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(w.team_name.as_deref(), Some("Acme <b>& Co"));
    assert_eq!(
        (
            w.app_id.as_str(),
            w.bot_user_id.as_str(),
            w.installed_by.as_str()
        ),
        ("A0000000001", "UBOT00001", "UINST0001")
    );
    assert_eq!(
        (w.scopes.as_str(), w.active, w.removed_at, w.installed_at),
        (
            "chat:write,commands,im:write,groups:read,groups:write,users:read",
            true,
            None,
            NOW
        )
    );
    let sealed: String = sqlx::query_scalar(
        "SELECT token_ciphertext FROM slack_workspaces WHERE team_id = 'T0000000101'",
    )
    .fetch_one(&h.db)
    .await
    .unwrap();
    assert!(!sealed.contains("xoxb"));
    assert_eq!(
        workspace_token(&h.db, "T0000000101", Some(&master_key()))
            .await
            .unwrap()
            .as_deref(),
        Some(BOT_TOKEN)
    );
    assert_eq!(
        audits(&h.db).await,
        vec![(
            "slack:UINST0001".into(),
            "workspace.installed".into(),
            "T0000000101".into()
        )]
    );
    let used: Option<i64> =
        sqlx::query_scalar("SELECT used_at FROM slack_install_sessions WHERE state = ?")
            .bind(&state)
            .fetch_one(&h.db)
            .await
            .unwrap();
    assert_eq!(used, Some(NOW));

    // The same state again: refused before Slack is called.
    let again = get(
        &h,
        &format!("/slack/oauth?code=the-code-123&state={state}"),
        Some(&cookie_header),
    )
    .await;
    assert_eq!(again.status, StatusCode::GONE);
    assert!(
        again
            .text
            .contains("<p>Start the install again from the GitNotify link.</p>")
    );
    assert_eq!(h.fake.calls().len(), 1);
    done(h).await;
}

#[tokio::test]
async fn oauth_refuses_a_foreign_missing_or_expired_state_without_calling_slack() {
    let h = quiet().await;
    h.fake.world().grant = granted(T1);
    let (state, cookie_header) = start_install(&h).await;
    let mismatch = "<p>Start the install again from the GitNotify link, in this browser.</p>";
    for c in [None, Some("gn_slack=someone-else"), Some("gn_link=x")] {
        let a = get(&h, &format!("/slack/oauth?code=c&state={state}"), c).await;
        assert_eq!(a.status, StatusCode::BAD_REQUEST);
        assert!(a.text.contains("Link mismatch") && a.text.contains(mismatch));
    }
    let a = get(&h, "/slack/oauth?code=c", Some("gn_slack=")).await;
    assert_eq!(a.status, StatusCode::BAD_REQUEST);
    // Unknown and expired states: 410.
    let unknown = "A".repeat(43);
    let a = get(
        &h,
        &format!("/slack/oauth?code=c&state={unknown}"),
        Some(&format!("gn_slack={unknown}")),
    )
    .await;
    assert_eq!(a.status, StatusCode::GONE);
    assert!(a.text.contains("This link has expired"));
    h.manual.advance(INSTALL_TTL_MS);
    let a = get(
        &h,
        &format!("/slack/oauth?code=c&state={state}"),
        Some(&cookie_header),
    )
    .await;
    assert_eq!(a.status, StatusCode::GONE);
    assert!(h.fake.calls().is_empty());
    assert_eq!(
        count(&h.db, "SELECT COUNT(*) FROM slack_workspaces").await,
        0
    );
    done(h).await;
}

#[tokio::test]
async fn cancelled_codeless_refused_and_garbled_installs_store_nothing() {
    let h = quiet().await;
    // A cancelled install uses up the state and calls nothing.
    let (state, c) = start_install(&h).await;
    let a = get(
        &h,
        &format!("/slack/oauth?error=access_denied&state={state}"),
        Some(&c),
    )
    .await;
    assert_eq!(a.status, StatusCode::BAD_REQUEST);
    assert!(
        a.text.contains("Install cancelled")
            && a.text
                .contains("<p>The install was cancelled. Nothing was added to your workspace.</p>")
    );
    assert!(!live_install_session(&h.db, &state, NOW).await.unwrap());
    // No code: refused, the state stays usable.
    let (state, c) = start_install(&h).await;
    let a = get(&h, &format!("/slack/oauth?state={state}"), Some(&c)).await;
    assert_eq!(a.status, StatusCode::BAD_REQUEST);
    assert!(
        a.text.contains("Install failed")
            && a.text
                .contains("<p>Slack didn't send a code. Start the install again.</p>")
    );
    assert!(live_install_session(&h.db, &state, NOW).await.unwrap());
    assert!(h.fake.calls().is_empty());
    // Slack refuses the code, or answers something that is not JSON: 502, nothing stored, nothing revoked.
    let failed =
        "<p>Slack didn't complete the install. Nothing was added. Try again in a moment.</p>";
    h.fake.world().grant = json!({"ok": false, "error": "invalid_code"});
    let a = get(&h, &format!("/slack/oauth?code=c&state={state}"), Some(&c)).await;
    assert_eq!(a.status, StatusCode::BAD_GATEWAY);
    assert!(a.text.contains(failed));
    h.fake.world().grant_garbage = true;
    let (state, c) = start_install(&h).await;
    let a = get(&h, &format!("/slack/oauth?code=c&state={state}"), Some(&c)).await;
    assert_eq!(a.status, StatusCode::BAD_GATEWAY);
    assert_eq!(h.fake.methods(), ["oauth.v2.access", "oauth.v2.access"]);
    assert_eq!(
        count(&h.db, "SELECT COUNT(*) FROM slack_workspaces").await,
        0
    );
    assert!(audits(&h.db).await.is_empty());
    done(h).await;
}

#[tokio::test]
async fn user_tokens_and_enterprise_installs_are_refused_and_their_token_revoked() {
    let h = quiet().await;
    let mut user_grant = granted(T1);
    user_grant["token_type"] = json!("user");
    user_grant["access_token"] = json!("xoxp-0000-fake-user-token");
    let mut enterprise = granted(T1);
    enterprise["is_enterprise_install"] = json!(true);
    let mut no_team = granted(T1);
    no_team["team"] = Value::Null;
    for (grant, status, text) in [
        (
            user_grant,
            StatusCode::BAD_GATEWAY,
            "Slack didn't complete the install.",
        ),
        (
            enterprise,
            StatusCode::BAD_REQUEST,
            "<p>GitNotify installs into one workspace at a time, not a whole Enterprise Grid organisation. Pick a single workspace and try again.</p>",
        ),
        (no_team, StatusCode::BAD_REQUEST, "One workspace at a time"),
    ] {
        let token = grant["access_token"].as_str().unwrap().to_string();
        h.fake.world().grant = grant;
        h.fake.world().calls.clear();
        let (state, c) = start_install(&h).await;
        let a = get(&h, &format!("/slack/oauth?code=c&state={state}"), Some(&c)).await;
        assert_eq!(a.status, status);
        assert!(a.text.contains(text), "{}", a.text);
        let calls = h.fake.calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(
            (calls[1].method.as_str(), calls[1].http_method.as_str()),
            ("auth.revoke", "POST")
        );
        assert_eq!(calls[1].authorization, Some(format!("Bearer {token}")));
        assert_eq!(calls[1].raw, "");
    }
    assert_eq!(
        count(&h.db, "SELECT COUNT(*) FROM slack_workspaces").await,
        0
    );
    done(h).await;
}

#[tokio::test]
async fn reinstalling_a_removed_workspace_makes_it_active_with_the_new_token() {
    let h = quiet().await;
    seed_workspace(&h, T1, ADMIN).await;
    mark_workspace_removed(&h.db, T1, NOW).await.unwrap();
    let mut grant = granted(T1);
    grant["access_token"] = json!("xoxb-9999-fake-new-token");
    h.fake.world().grant = grant;
    h.manual.advance(1000);
    let (state, c) = start_install(&h).await;
    assert_eq!(
        get(&h, &format!("/slack/oauth?code=c&state={state}"), Some(&c))
            .await
            .status,
        StatusCode::OK
    );
    let w = workspace_by_team(&h.db, T1).await.unwrap().unwrap();
    assert_eq!(
        (
            w.active,
            w.removed_at,
            w.installed_by.as_str(),
            w.installed_at
        ),
        (true, None, "UINST0001", NOW + 1000)
    );
    assert_eq!(
        workspace_token(&h.db, T1, Some(&master_key()))
            .await
            .unwrap()
            .as_deref(),
        Some("xoxb-9999-fake-new-token")
    );
    done(h).await;
}

// ---------------------------------------------------------------------------------------------------------------
// Part 3: the signature, commands and the admin gate.

#[tokio::test]
async fn forged_stale_and_unsigned_requests_are_refused_before_anything_is_read() {
    let h = quiet().await;
    seed_workspace(&h, T1, ADMIN).await;
    let body = command_body(&h, "connect", T1, ADMIN);
    let events =
        json!({"type": "event_callback", "team_id": T1, "event": {"type": "app_uninstalled"}})
            .to_string();
    let click = form(&[(
        "payload",
        &json!({"type": "block_actions", "actions": [{"action_id": "own:take:1"}]}).to_string(),
    )]);
    for (path, raw) in [
        ("/slack/commands", body.clone()),
        ("/slack/events", events.clone()),
        ("/slack/interactions", click.clone()),
    ] {
        let now = (h.manual.now() / 1000).to_string();
        let cases: Vec<(Option<String>, Option<String>)> = vec![
            (None, None),
            (Some(now.clone()), None),
            (None, Some(sign_with(&signing(), &now, raw.as_bytes()))),
            (
                Some(now.clone()),
                Some(sign_with("another-secret", &now, raw.as_bytes())),
            ),
            (Some(now.clone()), Some("v0=zz".into())),
            (
                Some(now.clone()),
                Some(sign_with(&signing(), &now, b"other body")),
            ),
            {
                let old = (h.manual.now() / 1000 - 301).to_string();
                (
                    Some(old.clone()),
                    Some(sign_with(&signing(), &old, raw.as_bytes())),
                )
            },
            {
                let ahead = (h.manual.now() / 1000 + 301).to_string();
                (
                    Some(ahead.clone()),
                    Some(sign_with(&signing(), &ahead, raw.as_bytes())),
                )
            },
            {
                let odd = format!("{now}.5");
                (
                    Some(odd.clone()),
                    Some(sign_with(&signing(), &odd, raw.as_bytes())),
                )
            },
        ];
        for (ts, sig) in cases {
            let a = post_raw(
                &h,
                path,
                "application/x-www-form-urlencoded",
                raw.clone().into_bytes(),
                ts,
                sig,
            )
            .await;
            assert_eq!(a.status, StatusCode::UNAUTHORIZED, "{path}");
            assert_eq!(a.json(), json!({"error": "invalid request signature"}));
        }
    }
    assert!(h.fake.calls().is_empty());
    assert!(audits(&h.db).await.is_empty());
    assert_eq!(count(&h.db, "SELECT COUNT(*) FROM link_sessions").await, 0);
    assert!(workspace_by_team(&h.db, T1).await.unwrap().unwrap().active);
    // Signed 300 seconds ago still counts.
    let a = signed_aged(
        &h,
        "/slack/commands",
        "application/x-www-form-urlencoded",
        command_body(&h, "help", T1, ADMIN).as_bytes(),
        300,
    )
    .await;
    assert_eq!(a.status, StatusCode::OK);
    done(h).await;
}

#[tokio::test]
async fn without_a_signing_secret_the_three_routes_answer_503_and_large_bodies_413() {
    for o in [
        Options {
            signing: None,
            consumer: false,
            ..Options::default()
        },
        Options {
            with_slack: false,
            consumer: false,
            ..Options::default()
        },
    ] {
        let h = harness_with(o).await;
        for path in ["/slack/commands", "/slack/events", "/slack/interactions"] {
            let a = signed_form(&h, path, "ssl_check=1").await;
            assert_eq!(a.status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
            assert_eq!(a.json(), json!({"error": "not configured"}));
        }
        done(h).await;
    }
    let h = quiet().await;
    for path in ["/slack/commands", "/slack/events", "/slack/interactions"] {
        let big = vec![b'a'; 64 * 1024 + 1];
        let a = signed_aged(&h, path, "application/x-www-form-urlencoded", &big, 0).await;
        assert_eq!(a.status, StatusCode::PAYLOAD_TOO_LARGE, "{path}");
        assert_eq!(a.json(), json!({"error": "payload too large"}));
        let get_answer = get(&h, path, None).await;
        assert_eq!(get_answer.status, StatusCode::NOT_FOUND);
    }
    done(h).await;
}

#[tokio::test]
async fn ssl_check_answers_an_empty_200() {
    let h = quiet().await;
    let a = signed_form(&h, "/slack/commands", "ssl_check=1&token=x").await;
    assert_eq!((a.status, a.text.as_str()), (StatusCode::OK, ""));
    done(h).await;
}

fn help_text() -> String {
    [
        "*GitNotify*",
        "Live cards for pull requests, CI and deploys, edited in place instead of a stream of messages.",
        "",
        "`/gitnotify connect`: sign in to GitHub and connect repositories you administer",
        "`/gitnotify setup`: create the private channels for connected repositories",
        "`/gitnotify status`: what GitNotify follows in this workspace",
        "`/gitnotify repair`: recreate anything GitNotify set up that was deleted or moved",
        "`/gitnotify link`: link your GitHub account here",
        "`/gitnotify notify`: choose how you are notified: mention, DM or off",
        "`/gitnotify digest`: a team digest in a private channel, or yours by DM",
        "`/gitnotify forget-me`: remove your link and notification records here",
        "`/gitnotify help`: this list",
    ]
    .join("\n")
}

#[tokio::test]
async fn help_lists_every_subcommand_and_unknown_text_is_not_echoed() {
    assert_eq!(help(), help_text());
    assert_eq!(
        SUBCOMMANDS,
        [
            "connect",
            "setup",
            "status",
            "repair",
            "link",
            "notify",
            "digest",
            "forget-me",
            "help"
        ]
    );
    assert_eq!(parse_command(None), ("help", vec![]));
    assert_eq!(parse_command(Some("  ")), ("help", vec![]));
    assert_eq!(
        parse_command(Some(" Notify  DM extra")),
        ("notify", vec!["DM".to_string(), "extra".to_string()])
    );
    assert_eq!(
        parse_command(Some("deploy now")),
        ("unknown", vec!["now".to_string()])
    );
    let h = quiet().await;
    for text in ["", "help", "HELP"] {
        let v = command(&h, text, T1, ADMIN).await;
        assert_eq!(
            v,
            json!({"response_type": "ephemeral", "text": help_text()})
        );
    }
    let v = command(&h, "<!channel> rm -rf", T1, ADMIN).await;
    let text = v["text"].as_str().unwrap();
    assert_eq!(
        text,
        format!("That isn't a GitNotify command.\n\n{}", help_text())
    );
    assert!(!text.contains("rm -rf"));
    assert!(h.fake.calls().is_empty());
    done(h).await;
}

#[tokio::test]
async fn status_shows_the_workspace_routes_pending_people_and_digests() {
    let h = quiet().await;
    seed_workspace(&h, T1, ADMIN).await;
    let empty = command_text(&h, "status", T1, ADMIN).await;
    assert_eq!(
        empty,
        [
            "*GitNotify status* for Acme &lt;b&gt;&amp; Co",
            "Installed by <@UINSTALL01> on 2026-09-24",
            "*Follows nothing yet.* Run `/gitnotify connect`, then `/gitnotify setup`.",
            "",
            "*People linked:* 0 (you aren't linked: `/gitnotify link`)",
            "*Digests:* no team digest (`/gitnotify digest team`) · 0 personal · email off (`/gitnotify digest email`)",
        ]
        .join("\n")
    );
    assert!(
        h.fake.calls().is_empty(),
        "the installer needs no role check"
    );

    connect_repo(&h.db, T1, REPO_ID, REPO).await;
    connect_repo(&h.db, T1, 502, "h1n054ur/zeta").await;
    seed_layout(&h.db, T1, REPO_ID, "C100", "C101", 0).await;
    link(&h.db, T1, ADMIN, "h1n054ur", Notify::Mention).await;
    link(&h.db, T1, MEMBER, "someone", Notify::Dm).await;
    assert_eq!(
        command_text(&h, "status", T1, ADMIN).await,
        [
            "*GitNotify status* for Acme &lt;b&gt;&amp; Co",
            "Installed by <@UINSTALL01> on 2026-09-24",
            "• h1n054ur/PingFlare: activity <#C100> · deploys <#C101>",
            "",
            "*Connected, not set up yet* (run `/gitnotify setup`)",
            "• h1n054ur/zeta",
            "",
            "*People linked:* 2 (including you, as h1n054ur, notified by mention)",
            "*Digests:* no team digest (`/gitnotify digest team`) · 0 personal · email off (`/gitnotify digest email`)",
        ]
        .join("\n")
    );

    sqlx::query("UPDATE slack_routes SET needs_repair = 1, paused = 1 WHERE kind = 'activity'")
        .execute(&h.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO slack_digests (team_id, kind, slack_user_id, channel_id, via, tz, times, created_at, updated_at) VALUES (?, 'team', '', 'C777', 'channel', 'Etc/GMT-5', '[\"09:00\",\"17:30\"]', 0, 0)")
        .bind(T1).execute(&h.db).await.unwrap();
    sqlx::query("INSERT INTO slack_digests (team_id, kind, slack_user_id, via, tz, times, created_at, updated_at) VALUES (?, 'person', ?, 'dm', 'UTC', '[\"09:00\"]', 0, 0)")
        .bind(T1).bind(MEMBER).execute(&h.db).await.unwrap();
    sqlx::query("INSERT INTO slack_email_relays (team_id, url, secret_ciphertext, secret_iv, key_version, status, created_at, updated_at) VALUES (?, 'https://relay.test', 'x', 'y', 1, 'paused', 0, 0)")
        .bind(T1).execute(&h.db).await.unwrap();
    let text = command_text(&h, "status", MEMBER, MEMBER).await;
    assert!(
        text.starts_with("GitNotify isn't installed in this workspace."),
        "another team"
    );
    h.fake.role(MEMBER, Role::Admin);
    let text = command_text(&h, "status", T1, MEMBER).await;
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[2],
        "• h1n054ur/PingFlare: activity <#C100> · deploys <#C101> ⚠️ needs `/gitnotify repair`"
    );
    assert_eq!(
        lines[7],
        "*People linked:* 2 (including you, as someone, notified by DM)"
    );
    assert_eq!(
        lines[8],
        "*Digests:* team digest in <#C777> at 09:00, 17:30 (Etc/GMT-5) · 1 personal · email ⏸️ paused after failures (test it again with `/gitnotify digest email <address>`)"
    );
    sqlx::query("UPDATE slack_routes SET needs_repair = 0")
        .execute(&h.db)
        .await
        .unwrap();
    for (status, shown) in [
        ("active", "on"),
        (
            "pending",
            "set up, not tested yet (`/gitnotify digest email <address>`)",
        ),
        ("odd", "odd"),
    ] {
        sqlx::query("UPDATE slack_email_relays SET status = ?")
            .bind(status)
            .execute(&h.db)
            .await
            .unwrap();
        let text = command_text(&h, "status", T1, ADMIN).await;
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[2],
            "• h1n054ur/PingFlare: activity <#C100> · deploys <#C101> ⏸️ paused (GitHub access suspended)"
        );
        assert!(
            lines[8].ends_with(&format!("· email {shown}")),
            "{}",
            lines[8]
        );
    }
    done(h).await;
}

#[tokio::test]
async fn workspace_commands_need_an_admin_owner_or_the_installer() {
    let h = quiet().await;
    seed_workspace(&h, T1, ADMIN).await;
    connect_repo(&h.db, T1, REPO_ID, REPO).await;
    for sub in ["status", "connect", "setup", "repair"] {
        assert_eq!(
            command_text(&h, sub, T1, MEMBER).await,
            format!(
                "`/gitnotify {sub}` needs a Slack workspace admin or owner, or the person who installed GitNotify."
            )
        );
        assert_eq!(
            command_text(&h, sub, T2, ADMIN).await,
            "GitNotify isn't installed in this workspace. Add it again: https://gitnotify.test/slack/install"
        );
    }
    let calls = h.fake.calls_to("users.info");
    assert_eq!(calls.len(), 4);
    assert!(
        calls
            .iter()
            .all(|c| c.args.get("user").map(String::as_str) == Some(MEMBER))
    );
    assert!(
        calls
            .iter()
            .all(|c| c.authorization.as_deref() == Some(&format!("Bearer {BOT_TOKEN}")))
    );
    assert!(queued(&h).await.is_empty());
    assert_eq!(count(&h.db, "SELECT COUNT(*) FROM link_sessions").await, 0);
    // Owners and admins pass. A Slack error or a 429 is "couldn't check", without waiting.
    for role in [Role::Admin, Role::Owner, Role::PrimaryOwner] {
        h.fake.role(OTHER_ADMIN, role);
        assert!(
            command_text(&h, "status", T1, OTHER_ADMIN)
                .await
                .starts_with("*GitNotify status*")
        );
    }
    h.fake.world().users_info_error = Some("internal_error".into());
    let unknown = "GitNotify couldn't check your Slack role just now. Try again in a minute.";
    assert_eq!(command_text(&h, "status", T1, OTHER_ADMIN).await, unknown);
    h.fake.world().users_info_error = None;
    h.fake.world().users_info_limited = Some("1");
    let before = h.fake.calls_to("users.info").len();
    assert_eq!(command_text(&h, "status", T1, OTHER_ADMIN).await, unknown);
    assert_eq!(h.fake.calls_to("users.info").len(), before + 1);
    // A removed workspace is not installed.
    mark_workspace_removed(&h.db, T1, NOW).await.unwrap();
    assert!(
        command_text(&h, "status", T1, ADMIN)
            .await
            .starts_with("GitNotify isn't installed")
    );
    done(h).await;
}

fn sign_in_url(text: &str) -> String {
    let start = text.find('<').unwrap() + 1;
    let end = text.find("|Sign in with GitHub>").unwrap();
    text[start..end].to_string()
}

#[tokio::test]
async fn connect_and_link_hand_out_a_ten_minute_sign_in_link() {
    let h = quiet().await;
    seed_workspace(&h, T1, ADMIN).await;
    let text = command_text(&h, "connect", T1, ADMIN).await;
    let url = sign_in_url(&text);
    let nonce = url
        .strip_prefix(&format!("{PUBLIC}/slack/connect/"))
        .unwrap()
        .to_string();
    assert_eq!(nonce.len(), 43);
    assert_eq!(
        text,
        [
            "*Connect GitHub*",
            "Sign in to GitHub and choose repositories. Only repositories you administer and GitNotify is installed on are offered.",
            &format!("<{url}|Sign in with GitHub>"),
            "The link works once, for 10 minutes, only for you, only for this workspace.",
        ]
        .join("\n")
    );
    let row: (String, String, String, String, i64) = sqlx::query_as("SELECT platform, space_id, user_id, purpose, expires_at FROM link_sessions WHERE nonce = ?")
        .bind(&nonce).fetch_one(&h.db).await.unwrap();
    assert_eq!(
        row,
        (
            "slack".into(),
            T1.into(),
            ADMIN.into(),
            "connect".into(),
            NOW + 600_000
        )
    );
    assert_eq!(
        audits(&h.db).await,
        vec![(format!("slack:{ADMIN}"), "connect.start".into(), T1.into())]
    );

    // Anyone may link, no role check.
    let text = command_text(&h, "link", T1, MEMBER).await;
    let url = sign_in_url(&text);
    let nonce = url
        .strip_prefix(&format!("{PUBLIC}/slack/connect/"))
        .unwrap()
        .to_string();
    assert_eq!(
        text,
        [
            "*Link your GitHub account*",
            "Sign in with GitHub so GitNotify knows which pull requests, reviews and incidents are yours in this workspace.",
            &format!("<{url}|Sign in with GitHub>"),
            "The link works once, for 10 minutes, only for you. GitNotify reads your GitHub id and login, nothing else, and revokes the token straight away.",
        ]
        .join("\n")
    );
    let purpose: String = sqlx::query_scalar("SELECT purpose FROM link_sessions WHERE nonce = ?")
        .bind(&nonce)
        .fetch_one(&h.db)
        .await
        .unwrap();
    assert_eq!(purpose, "link");
    assert!(h.fake.calls_to("users.info").is_empty());
    assert_eq!(audits(&h.db).await.len(), 1);
    assert_eq!(
        command_text(&h, "link", T1, "not-a-user").await,
        "Slack didn't send a user id GitNotify can use."
    );
    assert!(
        command_text(&h, "link", T2, MEMBER)
            .await
            .starts_with("GitNotify isn't installed in this workspace.")
    );
    assert_eq!(count(&h.db, "SELECT COUNT(*) FROM link_sessions").await, 2);
    done(h).await;

    for o in [
        Options {
            links: None,
            consumer: false,
            ..Options::default()
        },
        Options {
            public_url: None,
            consumer: false,
            ..Options::default()
        },
    ] {
        let h = harness_with(o).await;
        seed_workspace(&h, T1, ADMIN).await;
        for sub in ["connect", "link"] {
            assert_eq!(
                command_text(&h, sub, T1, ADMIN).await,
                "GitHub sign-in isn't configured on this GitNotify yet."
            );
        }
        assert_eq!(count(&h.db, "SELECT COUNT(*) FROM link_sessions").await, 0);
        done(h).await;
    }
}

#[tokio::test]
async fn notify_changes_how_and_unlinked_people_are_told_to_link() {
    let h = quiet().await;
    seed_workspace(&h, T1, ADMIN).await;
    let pick = "Pick how GitNotify reaches you in this workspace: `/gitnotify notify mention`, `/gitnotify notify dm` or `/gitnotify notify off`.";
    assert_eq!(command_text(&h, "notify", T1, MEMBER).await, pick);
    assert_eq!(command_text(&h, "notify loud", T1, MEMBER).await, pick);
    assert_eq!(
        command_text(&h, "notify dm", T1, MEMBER).await,
        "You aren't linked in this workspace yet. Run `/gitnotify link` first."
    );
    link(&h.db, T1, MEMBER, "someone", Notify::Mention).await;
    for (how, text, stored) in [
        (
            "DM",
            "Done: GitNotify will *DM you* about your reviews and incidents in this workspace.",
            Notify::Dm,
        ),
        (
            "off",
            "Done: GitNotify *won't notify you* in this workspace. The cards still update in the channels.",
            Notify::Off,
        ),
        (
            "mention",
            "Done: GitNotify will *mention you* in the repository's channel about your reviews and incidents.",
            Notify::Mention,
        ),
    ] {
        assert_eq!(
            command_text(&h, &format!("notify {how}"), T1, MEMBER).await,
            text
        );
        assert_eq!(
            person_by_user(&h.db, T1, MEMBER)
                .await
                .unwrap()
                .unwrap()
                .notify,
            stored
        );
    }
    assert_eq!(
        audits(&h.db).await,
        ["dm", "off", "mention"]
            .iter()
            .map(|how| (
                format!("slack:{MEMBER}"),
                "person.notify".to_string(),
                format!("{T1}:{how}")
            ))
            .collect::<Vec<_>>()
    );
    assert!(
        command_text(&h, "notify dm", T2, MEMBER)
            .await
            .starts_with("GitNotify isn't installed")
    );
    assert!(h.fake.calls().is_empty());
    done(h).await;
}

#[tokio::test]
async fn forget_me_asks_first_with_buttons_for_the_asker() {
    let h = quiet().await;
    seed_workspace(&h, T1, ADMIN).await;
    let v = command(&h, "forget-me", T1, MEMBER).await;
    assert_eq!(
        v,
        json!({
            "response_type": "ephemeral",
            "text": "Forget you in this workspace?",
            "blocks": [
                {"type": "section", "text": {"type": "mrkdwn", "verbatim": true, "text": "*Forget you in this workspace?*\nThis removes your GitNotify link here and your notification records. GitNotify won't notify you here until you `/gitnotify link` again."}},
                {"type": "actions", "elements": [
                    {"type": "button", "text": {"type": "plain_text", "text": "Yes, forget me", "emoji": true}, "style": "primary", "action_id": format!("forget:yes:{MEMBER}"), "value": format!("forget:yes:{MEMBER}")},
                    {"type": "button", "text": {"type": "plain_text", "text": "Cancel", "emoji": true}, "action_id": format!("forget:no:{MEMBER}"), "value": format!("forget:no:{MEMBER}")},
                ]},
            ],
        })
    );
    assert!(
        command_text(&h, "forget-me", T2, MEMBER)
            .await
            .starts_with("GitNotify isn't installed")
    );
    done(h).await;
}

#[tokio::test]
async fn connect_setup_and_link_slow_down_after_five_a_minute() {
    let h = quiet().await;
    seed_workspace(&h, T1, ADMIN).await;
    h.fake.role(OTHER_ADMIN, Role::Admin);
    let slow = "Slow down a little. Try again in a minute.";
    for sub in ["connect", "setup", "link"] {
        for _ in 0..5 {
            assert_ne!(command_text(&h, sub, T1, ADMIN).await, slow, "{sub}");
        }
        assert_eq!(command_text(&h, sub, T1, ADMIN).await, slow, "{sub}");
        assert_ne!(
            command_text(&h, sub, T1, OTHER_ADMIN).await,
            slow,
            "another person, {sub}"
        );
    }
    for _ in 0..7 {
        assert_ne!(command_text(&h, "status", T1, ADMIN).await, slow);
        assert_ne!(command_text(&h, "repair", T1, ADMIN).await, slow);
        assert_ne!(command_text(&h, "notify dm", T1, ADMIN).await, slow);
    }
    h.manual.advance(60_000);
    assert_ne!(command_text(&h, "connect", T1, ADMIN).await, slow);
    // connect: five and one for the other admin, link the same, one more connect after the window.
    assert_eq!(count(&h.db, "SELECT COUNT(*) FROM link_sessions").await, 13);
    done(h).await;
}

#[tokio::test]
async fn setup_and_repair_commands_queue_a_job_or_say_why_not() {
    let h = quiet().await;
    seed_workspace(&h, T1, ADMIN).await;
    assert_eq!(
        command_text(&h, "setup", T1, ADMIN).await,
        "*Nothing to set up*\nConnect repositories first with `/gitnotify connect`."
    );
    connect_repo(&h.db, T1, REPO_ID, REPO).await;
    seed_layout(&h.db, T1, REPO_ID, "C100", "C101", 0).await;
    assert_eq!(
        command_text(&h, "setup", T1, ADMIN).await,
        "Every connected repository already has its channels. `/gitnotify repair` fixes anything missing. `/gitnotify connect` adds more repositories."
    );
    assert!(queued(&h).await.is_empty());
    for i in 0..50 {
        connect_repo(&h.db, T1, 1000 + i, &format!("o/r{i:02}")).await;
    }
    assert_eq!(
        command_text(&h, "setup", T1, ADMIN).await,
        "A workspace can follow up to 50 repositories. Disconnecting comes later."
    );
    assert!(queued(&h).await.is_empty());
    sqlx::query("DELETE FROM slack_workspace_repos WHERE repo_id >= 1010")
        .execute(&h.db)
        .await
        .unwrap();
    assert_eq!(
        command_text(&h, "setup", T1, ADMIN).await,
        "Creating channels… This message's follow-up arrives when it's done."
    );
    assert_eq!(
        command_text(&h, "repair", T1, ADMIN).await,
        "Checking GitNotify's channels…"
    );
    let url = h.fake.response_url();
    assert_eq!(
        queued(&h).await,
        vec![
            json!({"type": "slack-setup", "teamId": T1, "userId": ADMIN, "responseUrl": url, "deliveryId": format!("slack-setup:{T1}"), "event": "slack-setup", "repo": "-"}),
            json!({"type": "slack-repair", "teamId": T1, "userId": ADMIN, "responseUrl": url, "deliveryId": format!("slack-repair:{T1}"), "event": "slack-repair", "repo": "-"}),
        ]
    );
    // Nothing was built inside Slack's three seconds.
    assert!(h.fake.calls().is_empty());
    done(h).await;
}

// ---------------------------------------------------------------------------------------------------------------
// Part 4: setup and repair jobs.

const ALLOWED: [&str; 5] = [
    "users.info",
    "conversations.create",
    "conversations.invite",
    "conversations.info",
    "conversations.setPurpose",
];

fn slack_job(h: &H, team: &str, kind: &str) -> Job {
    let job = SlackWorkJob {
        team_id: team.into(),
        user_id: ADMIN.into(),
        response_url: h.fake.response_url(),
        tag: Tag {
            delivery_id: format!("{kind}:{team}"),
            event: kind.into(),
            repo: "-".into(),
        },
    };
    if kind == "slack-setup" {
        Job::SlackSetup(job)
    } else {
        Job::SlackRepair(job)
    }
}

/// Runs one job through the queue and the consumer, then returns the one follow-up's text.
async fn run(h: &H, job: Job) -> String {
    let before = h.fake.hooked().len();
    h.queue.send(&job).await.unwrap();
    flush(h).await;
    let body = hooked(h, before + 1).await;
    assert_eq!(body["response_type"], "ephemeral");
    assert_eq!(body.as_object().unwrap().len(), 2);
    body["text"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn setup_creates_two_private_channels_invites_only_the_admin_and_routes_them() {
    let h = harness().await;
    seed_workspace(&h, T1, ADMIN).await;
    connect_repo(&h.db, T1, REPO_ID, REPO).await;
    connect_repo(&h.db, T1, 502, "h1n054ur/done").await;
    seed_layout(&h.db, T1, 502, "C900", "C901", 0).await;
    let text = run(&h, slack_job(&h, T1, "slack-setup")).await;
    assert_eq!(
        text,
        "*GitNotify is set up*\n✅ h1n054ur/PingFlare: <#C100> · <#C101>\n\nNew pull requests and runs will appear there. `/gitnotify status` shows everything. `/gitnotify repair` fixes anything deleted later."
    );
    let calls = h.fake.calls();
    assert!(calls.iter().all(|c| ALLOWED.contains(&c.method.as_str())));
    assert!(
        calls
            .iter()
            .all(|c| c.authorization.as_deref() == Some(&format!("Bearer {BOT_TOKEN}")))
    );
    assert!(calls.iter().all(|c| !c.raw.contains("token=")));
    assert_eq!(
        calls.iter().map(|c| (c.method.clone(), c.raw.clone())).collect::<Vec<_>>(),
        vec![
            ("conversations.create".into(), "name=gn-pingflare-activity&is_private=true".into()),
            ("conversations.invite".into(), format!("channel=C100&users={ADMIN}")),
            ("conversations.setPurpose".into(), "channel=C100&purpose=GitNotify%3A+live+pull+request+cards+for+h1n054ur%2FPingFlare".into()),
            ("conversations.create".into(), "name=gn-pingflare-deploys&is_private=true".into()),
            ("conversations.invite".into(), format!("channel=C101&users={ADMIN}")),
            ("conversations.setPurpose".into(), "channel=C101&purpose=GitNotify%3A+live+CI+and+deploy+cards+for+h1n054ur%2FPingFlare".into()),
        ]
    );
    assert_eq!(
        routes(&h.db, T1, REPO_ID).await,
        vec![
            ("activity".into(), "C100".into(), 0, 0),
            ("deploys".into(), "C101".into(), 0, 0)
        ]
    );
    assert_eq!(
        layout_row(&h.db, T1, REPO_ID).await,
        Some((Some("C100".into()), Some("C101".into()), ADMIN.into()))
    );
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
            format!("slack:{ADMIN}"),
            "setup.done".into(),
            format!("{T1}:{REPO_ID}")
        )]
    );
    let hook = &h.fake.hooked()[0];
    assert_eq!(hook.path, "/hooks/commands/T0000000001/1/abc");
    // A workspace without a token does nothing and posts nothing.
    mark_workspace_removed(&h.db, T1, NOW).await.unwrap();
    h.queue
        .send(&slack_job(&h, T1, "slack-setup"))
        .await
        .unwrap();
    flush(&h).await;
    assert_eq!(h.fake.hooked().len(), 1);
    done(h).await;
}

#[tokio::test]
async fn setup_takes_the_next_free_name_and_gives_up_after_five() {
    let h = harness().await;
    seed_workspace(&h, T1, ADMIN).await;
    connect_repo(&h.db, T1, REPO_ID, REPO).await;
    h.fake
        .world()
        .taken
        .insert(channel_name(REPO, RouteKind::Activity, 1));
    for attempt in 1..=5 {
        h.fake
            .world()
            .taken
            .insert(channel_name(REPO, RouteKind::Deploys, attempt));
    }
    let text = run(&h, slack_job(&h, T1, "slack-setup")).await;
    assert_eq!(
        text,
        "*Setup finished with problems*\n❌ h1n054ur/PingFlare: Slack already has channels named gn-pingflare-…: rename or delete them, then run /gitnotify setup again.\n\nRun `/gitnotify setup` again after fixing the problem. What was created is kept."
    );
    let names: Vec<String> = h
        .fake
        .calls_to("conversations.create")
        .iter()
        .map(|c| c.args["name"].clone())
        .collect();
    let mut wanted = vec![
        channel_name(REPO, RouteKind::Activity, 1),
        channel_name(REPO, RouteKind::Activity, 2),
    ];
    wanted.extend((1..=5).map(|a| channel_name(REPO, RouteKind::Deploys, a)));
    assert_eq!(names, wanted);
    // The activity channel is kept and routed, the repository is not set up.
    assert_eq!(
        layout_row(&h.db, T1, REPO_ID).await,
        Some((Some("C100".into()), None, ADMIN.into()))
    );
    assert_eq!(
        routes(&h.db, T1, REPO_ID).await,
        vec![("activity".into(), "C100".into(), 0, 0)]
    );
    assert_eq!(
        audits(&h.db).await,
        vec![(
            format!("slack:{ADMIN}"),
            "setup.partial".into(),
            format!("{T1}:{REPO_ID}")
        )]
    );
    done(h).await;
}

#[tokio::test]
async fn setup_reports_slacks_refusal_and_routes_nothing() {
    let h = harness().await;
    seed_workspace(&h, T1, ADMIN).await;
    connect_repo(&h.db, T1, REPO_ID, REPO).await;
    h.fake.world().create_error = Some("restricted_action".into());
    let text = run(&h, slack_job(&h, T1, "slack-setup")).await;
    assert!(
        text.starts_with(
            "*Setup finished with problems*\n❌ h1n054ur/PingFlare: restricted_action\n"
        )
    );
    assert!(routes(&h.db, T1, REPO_ID).await.is_empty());
    assert_eq!(h.fake.methods(), ["conversations.create"]);
    done(h).await;
}

#[tokio::test]
async fn setup_is_resumable_after_a_long_429() {
    let h = harness().await;
    seed_workspace(&h, T1, ADMIN).await;
    connect_repo(&h.db, T1, REPO_ID, REPO).await;
    h.fake.world().limit_create = Some((2, "120"));
    h.queue
        .send(&slack_job(&h, T1, "slack-setup"))
        .await
        .unwrap();
    eventually("the second create", || async {
        h.manual.advance(500);
        settle().await;
        h.fake.calls_to("conversations.create").len() == 2
    })
    .await;
    settle().await;
    assert_eq!(
        layout_row(&h.db, T1, REPO_ID).await,
        Some((Some("C100".into()), None, ADMIN.into()))
    );
    assert_eq!(h.queue.pending().await.unwrap(), 1);
    assert!(h.fake.hooked().is_empty());
    // Not before Slack's 120 seconds.
    h.manual.advance(119_000);
    settle().await;
    assert_eq!(h.fake.calls_to("conversations.create").len(), 2);
    h.manual.advance(2_000);
    flush(&h).await;
    let text = hooked(&h, 1).await["text"].as_str().unwrap().to_string();
    assert!(text.starts_with("*GitNotify is set up*\n✅ h1n054ur/PingFlare: <#C100> · <#C101>"));
    let names: Vec<String> = h
        .fake
        .calls_to("conversations.create")
        .iter()
        .map(|c| c.args["name"].clone())
        .collect();
    assert_eq!(
        names,
        [
            "gn-pingflare-activity",
            "gn-pingflare-deploys",
            "gn-pingflare-deploys"
        ]
    );
    assert_eq!(h.fake.hooked().len(), 1);
    done(h).await;
}

#[tokio::test]
async fn follow_ups_go_only_to_a_response_url_on_the_hooks_base() {
    let h = harness().await;
    seed_workspace(&h, T1, ADMIN).await;
    connect_repo(&h.db, T1, REPO_ID, REPO).await;
    let Job::SlackSetup(mut job) = slack_job(&h, T1, "slack-setup") else {
        unreachable!()
    };
    job.response_url = format!("{}/elsewhere/commands/1", h.fake.base);
    h.queue.send(&Job::SlackSetup(job)).await.unwrap();
    flush(&h).await;
    assert_eq!(routes(&h.db, T1, REPO_ID).await.len(), 2);
    assert!(h.fake.hooked().is_empty());
    done(h).await;
}

#[tokio::test]
async fn repair_recreates_a_missing_channel_as_a_new_private_one_and_repoints_its_route() {
    let h = harness().await;
    seed_following(&h, T1).await;
    h.fake.existing(
        "C900",
        &channel_name(REPO, RouteKind::Activity, 1),
        &[ADMIN],
        true,
    );
    h.fake.existing(
        "C901",
        &channel_name(REPO, RouteKind::Deploys, 1),
        &[ADMIN],
        true,
    );
    h.fake.remove("C901");
    let text = run(&h, slack_job(&h, T1, "slack-repair")).await;
    assert_eq!(
        text,
        "*GitNotify repair*\n🔧 h1n054ur/PingFlare: restored #deploys as <#C100>"
    );
    let creates = h.fake.calls_to("conversations.create");
    assert_eq!(
        creates.iter().map(|c| c.raw.clone()).collect::<Vec<_>>(),
        vec![
            format!(
                "name={}&is_private=true",
                channel_name(REPO, RouteKind::Deploys, 1)
            ),
            format!(
                "name={}&is_private=true",
                channel_name(REPO, RouteKind::Deploys, 2)
            ),
        ]
    );
    let invites: Vec<(String, String)> = h
        .fake
        .calls_to("conversations.invite")
        .iter()
        .map(|c| (c.args["channel"].clone(), c.args["users"].clone()))
        .collect();
    assert_eq!(
        invites,
        [
            ("C900".to_string(), ADMIN.to_string()),
            ("C100".to_string(), ADMIN.to_string())
        ]
    );
    assert!(
        h.fake
            .calls()
            .iter()
            .all(|c| ALLOWED.contains(&c.method.as_str()))
    );
    assert_eq!(
        routes(&h.db, T1, REPO_ID).await,
        vec![
            ("activity".into(), "C900".into(), 0, 0),
            ("deploys".into(), "C100".into(), 0, 0)
        ]
    );
    assert_eq!(
        layout_row(&h.db, T1, REPO_ID).await,
        Some((Some("C900".into()), Some("C100".into()), ADMIN.into()))
    );
    assert_eq!(
        audits(&h.db).await,
        vec![(format!("slack:{ADMIN}"), "repair".into(), T1.into())]
    );
    done(h).await;
}

#[tokio::test]
async fn repair_replaces_a_channel_made_public_and_leaves_the_old_one_alone() {
    let h = harness().await;
    seed_following(&h, T1).await;
    h.fake
        .existing("C900", "gn-pingflare-activity", &[ADMIN], true);
    h.fake
        .existing("C901", "gn-pingflare-deploys", &[ADMIN], true);
    h.fake.publicize("C900");
    let text = run(&h, slack_job(&h, T1, "slack-repair")).await;
    assert_eq!(
        text,
        "*GitNotify repair*\n🔧 h1n054ur/PingFlare: #activity was made public, so GitNotify made a new private channel <#C100>. The old one is left as it is."
    );
    let touching_old: Vec<String> = h
        .fake
        .calls()
        .iter()
        .filter(|c| c.args.get("channel").map(String::as_str) == Some("C900"))
        .map(|c| c.method.clone())
        .collect();
    assert_eq!(touching_old, ["conversations.info"]);
    let (old, new) = {
        let w = h.fake.world();
        (w.channels["C900"].clone(), w.channels["C100"].clone())
    };
    assert!(!old.private && !old.gone);
    assert!(new.private);
    assert_eq!(new.members.iter().collect::<Vec<_>>(), [&ADMIN.to_string()]);
    assert!(
        h.fake
            .calls_to("conversations.create")
            .iter()
            .all(|c| c.args["is_private"] == "true")
    );
    assert_eq!(
        routes(&h.db, T1, REPO_ID).await,
        vec![
            ("activity".into(), "C100".into(), 0, 0),
            ("deploys".into(), "C901".into(), 0, 0)
        ]
    );
    done(h).await;
}

#[tokio::test]
async fn repair_leaves_healthy_channels_alone_and_clears_only_stale_repair_flags() {
    let h = harness().await;
    seed_following(&h, T1).await;
    h.fake
        .existing("C900", "gn-pingflare-activity", &[ADMIN], true);
    h.fake
        .existing("C901", "gn-pingflare-deploys", &[ADMIN], true);
    sqlx::query("UPDATE slack_routes SET paused = 1, needs_repair = 1 WHERE kind = 'activity'")
        .execute(&h.db)
        .await
        .unwrap();
    sqlx::query("UPDATE slack_routes SET paused = 1, needs_repair = 0 WHERE kind = 'deploys'")
        .execute(&h.db)
        .await
        .unwrap();
    let text = run(&h, slack_job(&h, T1, "slack-repair")).await;
    assert_eq!(text, "*GitNotify repair*\n✅ h1n054ur/PingFlare: fine");
    assert_eq!(
        h.fake.methods(),
        ["conversations.info", "conversations.info"]
    );
    assert_eq!(
        routes(&h.db, T1, REPO_ID).await,
        vec![
            ("activity".into(), "C900".into(), 0, 0),
            ("deploys".into(), "C901".into(), 1, 0)
        ]
    );
    // Slack failing to answer keeps every flag and creates nothing.
    sqlx::query("UPDATE slack_routes SET paused = 1, needs_repair = 1 WHERE kind = 'activity'")
        .execute(&h.db)
        .await
        .unwrap();
    h.fake.world().info_error = Some("internal_error".into());
    let text = run(&h, slack_job(&h, T1, "slack-repair")).await;
    assert_eq!(
        text,
        "*GitNotify repair*\n❌ h1n054ur/PingFlare: internal_error"
    );
    assert_eq!(
        routes(&h.db, T1, REPO_ID).await,
        vec![
            ("activity".into(), "C900".into(), 1, 1),
            ("deploys".into(), "C901".into(), 1, 0)
        ]
    );
    assert!(h.fake.calls_to("conversations.create").is_empty());
    done(h).await;
}

#[tokio::test]
async fn repair_with_nothing_set_up_says_so() {
    let h = harness().await;
    seed_workspace(&h, T1, ADMIN).await;
    connect_repo(&h.db, T1, REPO_ID, REPO).await;
    let text = run(&h, slack_job(&h, T1, "slack-repair")).await;
    assert_eq!(
        text,
        "*GitNotify repair*\nNothing set up by `/gitnotify setup` in this workspace yet."
    );
    assert!(h.fake.calls().is_empty());
    done(h).await;
}

#[tokio::test]
async fn slack_jobs_run_through_the_queue_next_to_the_other_work() {
    let job = Job::SlackRepair(SlackWorkJob {
        team_id: T1.into(),
        user_id: ADMIN.into(),
        response_url: "https://hooks.slack.com/commands/x".into(),
        tag: Tag {
            delivery_id: format!("slack-repair:{T1}"),
            event: "slack-repair".into(),
            repo: "-".into(),
        },
    });
    let v = serde_json::to_value(&job).unwrap();
    assert_eq!(
        v,
        json!({"type": "slack-repair", "teamId": T1, "userId": ADMIN, "responseUrl": "https://hooks.slack.com/commands/x", "deliveryId": format!("slack-repair:{T1}"), "event": "slack-repair", "repo": "-"})
    );
    assert_eq!(serde_json::from_value::<Job>(v).unwrap(), job);
    // A setup through the command reaches the job and the follow-up.
    let h = harness().await;
    seed_workspace(&h, T1, ADMIN).await;
    connect_repo(&h.db, T1, REPO_ID, REPO).await;
    command_text(&h, "setup", T1, ADMIN).await;
    flush(&h).await;
    assert!(
        hooked(&h, 1).await["text"]
            .as_str()
            .unwrap()
            .starts_with("*GitNotify is set up*")
    );
    assert_eq!(h.queue.pending().await.unwrap(), 0);
    done(h).await;
}

// ---------------------------------------------------------------------------------------------------------------
// Part 5: interactions, events, admin, logs.

/// Clicks `forget:{answer}:MEMBER` as `user` and returns the `n`th response hook post.
async fn forget_click(h: &H, answer: &str, user: &str, n: usize) -> Value {
    let payload = click_payload(h, &format!("forget:{answer}:{MEMBER}"), T1, user);
    let a = interact(h, &payload).await;
    assert_eq!((a.status, a.text.as_str()), (StatusCode::OK, ""));
    hooked(h, n).await
}

#[tokio::test]
async fn forget_me_buttons_answer_only_the_asker_through_the_response_hook() {
    let h = quiet().await;
    seed_workspace(&h, T1, ADMIN).await;
    link(&h.db, T1, MEMBER, "someone", Notify::Mention).await;
    sqlx::query("INSERT INTO sends (delivery_id, target, sent_at) VALUES ('d1', ?, ?)")
        .bind(format!("slack-mention:{T1}:{MEMBER}"))
        .bind(NOW)
        .execute(&h.db)
        .await
        .unwrap();
    let only = forget_click(&h, "yes", OTHER_ADMIN, 1).await;
    assert_eq!(
        only,
        json!({"response_type": "ephemeral", "replace_original": false, "text": "Only the person who ran `/gitnotify forget-me` can answer this."})
    );
    assert!(person_by_user(&h.db, T1, MEMBER).await.unwrap().is_some());
    let no = forget_click(&h, "no", MEMBER, 2).await;
    assert_eq!(
        no,
        json!({"response_type": "ephemeral", "replace_original": true, "text": "Nothing removed."})
    );
    let yes = forget_click(&h, "yes", MEMBER, 3).await;
    assert_eq!(
        yes["text"],
        "Done: your GitNotify link in this workspace and 1 notification record(s) are gone. GitNotify won't notify you here unless you link again."
    );
    assert_eq!(yes["replace_original"], true);
    assert_eq!(person_by_user(&h.db, T1, MEMBER).await.unwrap(), None);
    let again = forget_click(&h, "yes", MEMBER, 4).await;
    assert_eq!(
        again["text"],
        "Nothing to forget: GitNotify holds no link or notification records for you in this workspace."
    );
    assert!(
        h.fake
            .hooked()
            .iter()
            .all(|p| p.path == format!("/hooks/actions/{T1}/1/xyz"))
    );
    done(h).await;
}

#[tokio::test]
async fn taking_an_incident_changes_its_owner_and_queues_the_card_updates() {
    let h = quiet().await;
    seed_following(&h, T1).await;
    let id = seed_incident(&h.db).await;
    let a = interact(&h, &click_payload(&h, &format!("own:take:{id}"), T1, ADMIN)).await;
    assert_eq!((a.status, a.text.as_str()), (StatusCode::OK, ""));
    assert_eq!(owner(&h.db, id).await, "h1n054ur");
    let reply = hooked(&h, 1).await;
    assert_eq!(
        reply,
        json!({"response_type": "ephemeral", "replace_original": false, "text": "🔧 You own CI on `main` now. The cards will update in a moment."})
    );
    let jobs = queued(&h).await;
    assert!(!jobs.is_empty());
    assert!(jobs.iter().all(|j| j["deliveryId"] == "own:slack:1.2.abc"
        && j["event"] == "interaction"
        && j["repo"] == REPO));
    assert!(jobs.iter().any(|j| j["type"] == "fact"));
    assert!(audits(&h.db).await.contains(&(
        format!("slack:{ADMIN}"),
        "incident.owner".into(),
        format!("{id}:h1n054ur")
    )));
    done(h).await;
}

#[tokio::test]
async fn handing_an_incident_goes_only_to_someone_linked_in_this_workspace() {
    let h = quiet().await;
    seed_following(&h, T1).await;
    link(&h.db, T1, MEMBER, "Arsh1a-New", Notify::Dm).await;
    link(&h.db, T2, OTHER_ADMIN, "elsewhere", Notify::Dm).await;
    let id = seed_incident(&h.db).await;
    interact(
        &h,
        &click_payload(&h, &format!("own:give:elsewhere:{id}"), T1, ADMIN),
    )
    .await;
    assert_eq!(
        hooked(&h, 1).await["text"],
        "That person isn't linked in this workspace."
    );
    assert_eq!(owner(&h.db, id).await, "Arsh1a");
    interact(
        &h,
        &click_payload(&h, &format!("own:give:arsh1a-new:{id}"), T1, ADMIN),
    )
    .await;
    assert_eq!(
        hooked(&h, 2).await["text"],
        "👉 Handed CI on `main` to Arsh1a-New. They'll hear about it if they're linked here."
    );
    assert_eq!(owner(&h.db, id).await, "Arsh1a-New");
    assert!(queued(&h).await.iter().any(|j| j["type"] == "intent"));
    done(h).await;
}

#[tokio::test]
async fn unlinked_people_other_workspaces_resolved_incidents_and_unknown_buttons_are_refused() {
    let h = quiet().await;
    seed_following(&h, T1).await;
    seed_workspace(&h, T2, ADMIN).await;
    link(&h.db, T2, ADMIN, "h1n054ur", Notify::Mention).await;
    let id = seed_incident(&h.db).await;
    let cases = [
        (
            format!("own:take:{id}"),
            T1,
            MEMBER,
            "Only people linked to GitNotify in this workspace can change who owns an incident.",
        ),
        (
            format!("own:take:{id}"),
            T2,
            ADMIN,
            "This workspace doesn't follow that repository.",
        ),
        (
            "own:take:999999".to_string(),
            T1,
            ADMIN,
            "This incident is already resolved, so there's nothing to own.",
        ),
        (
            "own:launch:1".to_string(),
            T1,
            ADMIN,
            "This button isn't recognised.",
        ),
        (
            "forget:maybe:x".to_string(),
            T1,
            ADMIN,
            "This button isn't recognised.",
        ),
    ];
    for (i, (action, team, user, text)) in cases.iter().enumerate() {
        interact(&h, &click_payload(&h, action, team, user)).await;
        assert_eq!(hooked(&h, i + 1).await["text"], *text, "{action}");
    }
    sqlx::query("UPDATE incidents SET status = 'resolved'")
        .execute(&h.db)
        .await
        .unwrap();
    interact(&h, &click_payload(&h, &format!("own:take:{id}"), T1, ADMIN)).await;
    assert_eq!(
        hooked(&h, cases.len() + 1).await["text"],
        "This incident is already resolved, so there's nothing to own."
    );
    assert_eq!(owner(&h.db, id).await, "Arsh1a");
    assert!(queued(&h).await.is_empty());
    done(h).await;
}

#[tokio::test]
async fn link_buttons_other_payloads_and_bad_replies_are_acknowledged_or_refused() {
    let h = quiet().await;
    seed_following(&h, T1).await;
    let id = seed_incident(&h.db).await;
    // Link buttons, empty actions and other payload types: an empty 200, nothing else.
    for payload in [
        click_payload(&h, "link-3", T1, ADMIN),
        click_payload(&h, "", T1, ADMIN),
        json!({"type": "view_submission", "team": {"id": T1}}),
        json!({"type": "block_actions", "actions": []}),
    ] {
        let a = interact(&h, &payload).await;
        assert_eq!((a.status, a.text.as_str()), (StatusCode::OK, ""));
    }
    // Not JSON, or not an object: 400.
    for raw in ["payload=not-json", "payload=%5B1%5D", "other=1"] {
        let a = signed_form(&h, "/slack/interactions", raw).await;
        assert_eq!(a.status, StatusCode::BAD_REQUEST);
        assert_eq!(a.json(), json!({"error": "invalid JSON"}));
    }
    // An ownership button needs a trigger id of Slack's shape.
    for trigger in [json!(null), json!("bad trigger"), json!(7)] {
        let mut payload = click_payload(&h, &format!("own:take:{id}"), T1, ADMIN);
        payload["trigger_id"] = trigger;
        let a = interact(&h, &payload).await;
        assert_eq!(a.status, StatusCode::BAD_REQUEST);
        assert_eq!(a.json(), json!({"error": "invalid interaction"}));
    }
    // A reply URL off the hooks base is never called, the click still counts.
    let mut payload = click_payload(&h, &format!("own:take:{id}"), T1, ADMIN);
    payload["response_url"] = json!(format!("{}/elsewhere/1", h.fake.base));
    assert_eq!(interact(&h, &payload).await.status, StatusCode::OK);
    settle().await;
    assert!(h.fake.hooked().is_empty());
    assert_eq!(owner(&h.db, id).await, "h1n054ur");
    done(h).await;
}

#[tokio::test]
async fn url_verification_answers_its_challenge_and_bad_json_is_refused() {
    let h = quiet().await;
    let a = event(
        &h,
        &json!({"type": "url_verification", "challenge": "c-123", "token": "x"}),
    )
    .await;
    assert_eq!(
        (a.status, a.json()),
        (StatusCode::OK, json!({"challenge": "c-123"}))
    );
    let a = event(&h, &json!({"type": "url_verification"})).await;
    assert_eq!(a.json(), json!({"challenge": ""}));
    let a = signed_aged(&h, "/slack/events", "application/json", b"not json", 0).await;
    assert_eq!(
        (a.status, a.json()),
        (StatusCode::BAD_REQUEST, json!({"error": "invalid JSON"}))
    );
    let a = event(&h, &json!({"type": "app_rate_limited", "team_id": T1})).await;
    assert_eq!((a.status, a.text.as_str()), (StatusCode::OK, ""));
    done(h).await;
}

async fn removed(h: &H, team: &str) -> (String, Option<i64>, Option<String>) {
    sqlx::query_as(
        "SELECT status, removed_at, token_ciphertext FROM slack_workspaces WHERE team_id = ?",
    )
    .bind(team)
    .fetch_one(&h.db)
    .await
    .unwrap()
}

#[tokio::test]
async fn uninstalling_or_revoking_the_bot_token_removes_the_workspace_once() {
    let h = quiet().await;
    seed_workspace(&h, T1, ADMIN).await;
    seed_workspace(&h, T2, ADMIN).await;
    let a = event(
        &h,
        &json!({"type": "event_callback", "team_id": T1, "event": {"type": "app_uninstalled"}}),
    )
    .await;
    assert_eq!((a.status, a.text.as_str()), (StatusCode::OK, ""));
    assert_eq!(removed(&h, T1).await, ("removed".into(), Some(NOW), None));
    h.manual.advance(5_000);
    let revoked = json!({"type": "event_callback", "team_id": T1, "event": {"type": "tokens_revoked", "tokens": {"bot": ["UBOT00001"]}}});
    event(&h, &revoked).await;
    event(
        &h,
        &json!({"type": "event_callback", "team_id": T1, "event": {"type": "app_uninstalled"}}),
    )
    .await;
    assert_eq!(removed(&h, T1).await, ("removed".into(), Some(NOW), None));
    let mut t2 = revoked.clone();
    t2["team_id"] = json!(T2);
    event(&h, &t2).await;
    assert_eq!(removed(&h, T2).await.0, "removed");
    assert_eq!(
        audits(&h.db).await,
        vec![
            ("slack".into(), "workspace.removed".into(), T1.into()),
            ("slack".into(), "workspace.removed".into(), T2.into()),
        ]
    );
    assert!(h.fake.calls().is_empty());
    done(h).await;
}

#[tokio::test]
async fn user_token_revocations_unknown_workspaces_and_other_events_change_nothing() {
    let h = quiet().await;
    seed_workspace(&h, T1, ADMIN).await;
    for body in [
        json!({"type": "event_callback", "team_id": T1, "event": {"type": "tokens_revoked", "tokens": {"oauth": ["U1"]}}}),
        json!({"type": "event_callback", "team_id": T1, "event": {"type": "tokens_revoked", "tokens": {"bot": []}}}),
        json!({"type": "event_callback", "team_id": T1, "event": {"type": "tokens_revoked", "tokens": {"bot": "U1"}}}),
        json!({"type": "event_callback", "team_id": T1, "event": {"type": "member_joined_channel"}}),
        json!({"type": "event_callback", "event": {"type": "app_uninstalled"}}),
        json!({"type": "event_callback", "team_id": "T0000000099", "event": {"type": "app_uninstalled"}}),
        json!({"type": "event_callback", "team_id": T1}),
    ] {
        let a = event(&h, &body).await;
        assert_eq!((a.status, a.text.as_str()), (StatusCode::OK, ""));
    }
    assert!(workspace_by_team(&h.db, T1).await.unwrap().unwrap().active);
    assert!(audits(&h.db).await.is_empty());
    done(h).await;
}

async fn admin(h: &H, method: &str, path: &str, token: Option<&str>) -> Answer {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(t) = token {
        request = request.header("authorization", format!("Bearer {t}"));
    }
    send(
        h,
        request
            .body(Body::from("{\"teamId\":\"T0000000001\"}"))
            .unwrap(),
    )
    .await
}

#[tokio::test]
async fn admin_refuses_a_missing_or_wrong_token_and_serves_nothing_before_the_digest_phase() {
    let h = quiet().await;
    for token in [None, Some("wrong"), Some("")] {
        let a = admin(&h, "POST", "/admin/slack/nothing", token).await;
        assert_eq!(
            (a.status, a.json()),
            (StatusCode::UNAUTHORIZED, json!({"error": "unauthorized"}))
        );
    }
    let a = send(
        &h,
        Request::builder()
            .method("POST")
            .uri("/admin/slack/nothing")
            .header("authorization", ADMIN_TOKEN)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(
        a.status,
        StatusCode::NOT_FOUND,
        "a bare token without Bearer is the token"
    );
    for (method, path) in [
        ("POST", "/admin/slack/nothing"),
        ("GET", "/admin/slack/workspaces"),
        ("DELETE", "/admin/slack/x"),
    ] {
        let a = admin(&h, method, path, Some(ADMIN_TOKEN)).await;
        assert_eq!(
            (a.status, a.json()),
            (StatusCode::NOT_FOUND, json!({"error": "not found"}))
        );
    }
    let big = vec![b'a'; 64 * 1024 + 1];
    let a = send(
        &h,
        Request::builder()
            .method("POST")
            .uri("/admin/slack/nothing")
            .header("authorization", format!("Bearer {ADMIN_TOKEN}"))
            .body(Body::from(big))
            .unwrap(),
    )
    .await;
    assert_eq!(a.status, StatusCode::PAYLOAD_TOO_LARGE);
    done(h).await;
    for o in [
        Options {
            admin_token: None,
            consumer: false,
            ..Options::default()
        },
        Options {
            with_slack: false,
            consumer: false,
            ..Options::default()
        },
    ] {
        let h = harness_with(o).await;
        let a = admin(&h, "POST", "/admin/slack/nothing", Some(ADMIN_TOKEN)).await;
        assert_eq!(a.status, StatusCode::UNAUTHORIZED);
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
async fn logs_hold_ids_and_outcomes_never_tokens_names_or_urls() {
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
    // No consumer: the ownership click's card jobs stay queued (the card log names the repository, as the Worker's).
    let h = quiet().await;
    h.fake.world().grant = granted("T0000000101");
    let (state, c) = start_install(&h).await;
    get(
        &h,
        &format!("/slack/oauth?code=the-code-123&state={state}"),
        Some(&c),
    )
    .await;
    seed_following(&h, T1).await;
    connect_repo(&h.db, T1, 502, "h1n054ur/SecretRepo").await;
    command_text(&h, "status", T1, ADMIN).await;
    command_text(&h, "setup", T1, ADMIN).await;
    let Job::SlackSetup(job) = slack_job(&h, T1, "slack-setup") else {
        unreachable!()
    };
    gitnotify::slack::setup::run_setup(&h.slack, &job)
        .await
        .unwrap();
    hooked(&h, 1).await;
    let id = seed_incident(&h.db).await;
    interact(&h, &click_payload(&h, &format!("own:take:{id}"), T1, ADMIN)).await;
    hooked(&h, 2).await;
    event(
        &h,
        &json!({"type": "url_verification", "challenge": "challenge-xyz"}),
    )
    .await;
    event(&h, &json!({"type": "event_callback", "team_id": "T0000000101", "event": {"type": "app_uninstalled"}})).await;
    post_raw(
        &h,
        "/slack/commands",
        "application/x-www-form-urlencoded",
        b"text=x".to_vec(),
        Some("1".into()),
        Some("v0=00".into()),
    )
    .await;
    settle().await;
    let text = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    for wanted in [
        "slack-install",
        "slack-command",
        "slack-setup",
        "slack-interaction",
        "owner-changed",
        "slack-event",
        "removed",
        "bad-signature",
    ] {
        assert!(text.contains(wanted), "the {wanted} log line was captured");
    }
    for secret in [
        BOT_TOKEN,
        &signing(),
        CLIENT_SECRET,
        ADMIN_TOKEN,
        &master_key(),
        "the-code-123",
        &state,
        "Acme",
        "PingFlare",
        "SecretRepo",
        "gn-pingflare",
        "h1n054ur/",
        "/hooks/",
        &h.fake.base,
        "challenge-xyz",
        "Sign in with GitHub",
        "You own",
        "GitNotify is set up",
    ] {
        assert!(!text.contains(secret), "a log line holds {secret}");
    }
    CAPTURE.with(|c| *c.borrow_mut() = None);
    done(h).await;
}
