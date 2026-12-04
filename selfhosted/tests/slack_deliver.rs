//! Slack delivery end to end: a signed GitHub webhook through the router, the queue and the per-workspace actor on
//! a manual clock, out to a local fake of the Slack Web API that records every call. Held to the Worker's
//! cloud/tests/integration/slack-cards.test.ts, slack-people.test.ts (intents), slack-events.test.ts (removed
//! workspaces), cloud/tests/unit/slack-names.test.ts and the `slack/` render goldens.
mod support;

use std::collections::{BTreeMap, VecDeque};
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
use gitnotify::ingest::entity::{DeliverIntent, unconfigured_deliverers};
use gitnotify::runtime::SendResult;
use gitnotify::runtime::actor::Deliverers;
use gitnotify::runtime::clock::{Clock, ManualClock};
use gitnotify::runtime::queue::{IntentJob, Job, Tag};
use gitnotify::server::{AppState, Services, router, start};
use gitnotify::slack::api::{DEFAULT_MAX_WAIT, RetryLater, SlackResult, slack_api};
use gitnotify::slack::client::{API_BASE, HTTP_TIMEOUT, Slack, SlackConfig};
use gitnotify::slack::deliver::{BROKEN_CHANNEL, deliver_to_workspace, deliverer};
use gitnotify::slack::health::{DAY, daily_job, purge_removed_workspaces};
use gitnotify::slack::intents::{SlackRenderOptions, render_slack_intent};
use gitnotify::slack::names::{MAX_CHANNEL_NAME, NAME_ATTEMPTS, RouteKind, channel_name};
use gitnotify::slack::notify::{deliver_intent, mention_text};
use gitnotify::slack::people::{
    Notify, Person, is_slack_user_id, people_in, person_for, save_person,
};
use gitnotify::slack::render::{render_slack_pr, render_slack_run};
use gitnotify::slack::store::{
    NewWorkspace, Route, mark_workspace_removed, routes_for_repo, save_route, save_workspace,
    workspace_token,
};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use sqlx::SqlitePool;
use support::{NOW, eventually, memory_db, settle};
use tower::ServiceExt;

const SECRET: &str = "test-webhook-secret";
/// An obviously fake bot token, made here. Never a real one.
const BOT_TOKEN: &str = "xoxb-0000-0000-fake-test-token";
const REPO_ID: i64 = 1_234_567_890;
const T1: &str = "T0000000001";
const T2: &str = "T0000000002";
const T3: &str = "T0000000003";
const ARSH: i64 = 42_667_460;

/// An obviously fake master key, made here: version 1, 32 bytes of 9.
fn master_key() -> String {
    format!("v1:{}", STANDARD.encode([9u8; 32]))
}

// ---------------------------------------------------------------------------------------------------------------
// Fake Slack: an axum server on 127.0.0.1 that records every Web API call and answers from a responder.

#[derive(Debug, Clone)]
struct Call {
    /// The Web API method: the path after `/api/`.
    method: String,
    http_method: String,
    /// The form body as sent.
    raw: String,
    args: BTreeMap<String, String>,
    authorization: Option<String>,
    content_type: Option<String>,
}

struct Reply {
    status: u16,
    body: Option<Value>,
    /// A body that is not JSON.
    raw: Option<&'static str>,
    retry_after: Option<&'static str>,
    delay_ms: u64,
}

fn reply(status: u16, body: Value) -> Reply {
    Reply {
        status,
        body: Some(body),
        raw: None,
        retry_after: None,
        delay_ms: 0,
    }
}

fn ok(body: Value) -> Reply {
    reply(200, body)
}

fn refused(error: &str) -> Reply {
    ok(json!({"ok": false, "error": error}))
}

fn limited(after: Option<&'static str>) -> Reply {
    Reply {
        status: 429,
        body: Some(json!({"ok": false, "error": "ratelimited"})),
        raw: None,
        retry_after: after,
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

/// slack-cards.test.ts:32 slackOk and slack-people.test.ts:44: a post gets a fresh ts `1700000000.<n>` (n counts
/// calls), an update and a delete succeed, a DM opens as `D<user without its first letter>`.
fn default_reply(call: &Call, n: usize) -> Reply {
    let channel = call.args.get("channel").cloned().unwrap_or_default();
    match call.method.as_str() {
        "chat.postMessage" => ok(json!({
            "ok": true,
            "channel": channel,
            "ts": format!("1700000000.{n:06}"),
        })),
        "chat.update" | "chat.delete" => ok(json!({
            "ok": true,
            "channel": channel,
            "ts": call.args.get("ts"),
        })),
        "conversations.open" => {
            let user = call.args.get("users").cloned().unwrap_or_default();
            ok(json!({"ok": true, "channel": {"id": format!("D{}", &user[1..])}}))
        }
        _ => refused("unknown_method"),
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
                    let raw = String::from_utf8_lossy(&body).to_string();
                    let call = Call {
                        method: uri.path().trim_start_matches("/api/").to_string(),
                        http_method: method.to_string(),
                        args: url::form_urlencoded::parse(raw.as_bytes())
                            .into_owned()
                            .collect(),
                        raw,
                        authorization: header("authorization"),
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
                    let status = StatusCode::from_u16(answer.status).unwrap();
                    let mut res: Response = match (answer.body, answer.raw) {
                        (_, Some(raw)) => (status, raw).into_response(),
                        (Some(b), None) => (status, axum::Json(b)).into_response(),
                        (None, None) => status.into_response(),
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
        format!("{}/api", self.base)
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

    fn posts(&self) -> Vec<Call> {
        self.calls()
            .into_iter()
            .filter(|c| c.method == "chat.postMessage")
            .collect()
    }

    fn posts_to(&self, channel: &str) -> Vec<Call> {
        self.posts()
            .into_iter()
            .filter(|c| c.args.get("channel").map(String::as_str) == Some(channel))
            .collect()
    }
}

/// What the Worker sends on every call: the bot token as a Bearer header, a form body, never a `token` or `blocks`
/// field, mention parsing off on posts and edits, link and media unfurls off on posts, and `<@` only in the top-level
/// text of an intended mention.
fn assert_calls_safe(calls: &[Call], intended: &[&str]) {
    for c in calls {
        let what = format!("{} {:?}", c.method, c.args.get("channel"));
        assert_eq!(c.http_method, "POST", "{what}");
        assert_eq!(
            c.authorization.as_deref(),
            Some(format!("Bearer {BOT_TOKEN}").as_str()),
            "{what}"
        );
        assert_eq!(
            c.content_type.as_deref(),
            Some("application/x-www-form-urlencoded"),
            "{what}"
        );
        assert!(!c.args.contains_key("token"), "{what}: token in the body");
        assert!(!c.args.contains_key("blocks"), "{what}: top-level blocks");
        match c.method.as_str() {
            "chat.postMessage" => {
                assert_eq!(c.args["unfurl_links"], "false", "{what}");
                assert_eq!(c.args["unfurl_media"], "false", "{what}");
                assert_eq!(c.args["link_names"], "false", "{what}");
            }
            "chat.update" => {
                assert_eq!(c.args["link_names"], "false", "{what}");
                assert!(!c.args.contains_key("text"), "{what}: an edit has no text");
            }
            _ => {}
        }
        for (key, value) in &c.args {
            if key == "text" {
                let user = value
                    .strip_prefix("<@")
                    .and_then(|v| v.strip_suffix('>'))
                    .unwrap_or_else(|| panic!("{what}: text {value:?} is not a mention"));
                assert!(
                    intended.contains(&user),
                    "{what}: unintended mention {user}"
                );
            } else {
                assert!(!value.contains("<@"), "{what}: a mention in {key}");
            }
        }
    }
}

/// The form fields of a call in the order they were sent.
fn order(call: &Call) -> Vec<String> {
    url::form_urlencoded::parse(call.raw.as_bytes())
        .map(|(k, _)| k.into_owned())
        .collect()
}

/// The attachments a call carried, parsed.
fn attachments(call: &Call) -> Value {
    serde_json::from_str(&call.args["attachments"]).unwrap()
}

// ---------------------------------------------------------------------------------------------------------------
// Harness: the real server, queue, actors and Slack deliverer on a manual clock. Discord and Telegram stay
// unconfigured, so it compiles without the Discord row.

struct H {
    db: SqlitePool,
    manual: ManualClock,
    app: Router,
    services: Services,
    fake: Fake,
    slack: Slack,
}

fn config(fake: &Fake, timeout: Duration) -> SlackConfig {
    SlackConfig {
        api_base: fake.api(),
        master_key: Some(master_key()),
        timeout,
    }
}

/// Slack's intent delivery alone, as `server::with_slack` adds it after Discord's (part 5).
fn slack_intents(slack: Slack) -> DeliverIntent {
    Arc::new(move |intent: Intent| {
        let s = slack.clone();
        Box::pin(async move {
            deliver_intent(&s, &intent)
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
    let slack = Slack::new(
        db.clone(),
        clock.clone(),
        config(&fake, Duration::from_secs(5)),
    );
    let deliverers = Deliverers {
        slack: deliverer(slack.clone()),
        ..unconfigured_deliverers()
    };
    let services = start(
        db.clone(),
        clock.clone(),
        deliverers,
        slack_intents(slack.clone()),
    )
    .await
    .unwrap();
    let app = router(AppState::new(
        db.clone(),
        clock,
        services.queue.clone(),
        Some(SECRET.into()),
    ));
    settle().await;
    H {
        db,
        manual,
        app,
        services,
        fake,
        slack,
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

/// An installed workspace with its bot token sealed, as slack-helpers.ts:77 seedWorkspace.
async fn seed_workspace(h: &H, team: &str) {
    save_workspace(
        &h.db,
        Some(&master_key()),
        &NewWorkspace {
            team_id: team.into(),
            team_name: Some("Acme".into()),
            app_id: "A0000000001".into(),
            bot_user_id: format!("B{team}"),
            installed_by: "U0000000001".into(),
            scopes: "chat:write,commands,im:write,groups:read,groups:write,users:read".into(),
            token: BOT_TOKEN.into(),
        },
        NOW,
    )
    .await
    .unwrap();
}

/// A workspace following `repo_id` (slack-cards.test.ts:67 follow): installed when new, then its routes.
async fn follow(h: &H, team: &str, repo_id: i64, channels: &[(RouteKind, &str)]) {
    let known: Option<i64> = sqlx::query_scalar("SELECT 1 FROM slack_workspaces WHERE team_id = ?")
        .bind(team)
        .fetch_optional(&h.db)
        .await
        .unwrap();
    if known.is_none() {
        seed_workspace(h, team).await;
    }
    for (kind, channel) in channels {
        save_route(
            &h.db,
            &Route {
                team_id: team.into(),
                repo_id,
                kind: *kind,
                channel_id: (*channel).into(),
            },
            NOW,
        )
        .await
        .unwrap();
    }
}

async fn link(h: &H, team: &str, user: &str, login: &str, id: Option<i64>, notify: Notify) {
    save_person(
        &h.db,
        &Person {
            team_id: team.into(),
            slack_user_id: user.into(),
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

async fn message_row(
    db: &SqlitePool,
    team: &str,
    entity: &str,
    channel: &str,
) -> Option<(String, i64)> {
    sqlx::query_as(
        "SELECT ts, updated_at FROM slack_messages WHERE team_id = ? AND entity = ? AND channel_id = ?",
    )
    .bind(team)
    .bind(entity)
    .bind(channel)
    .fetch_optional(db)
    .await
    .unwrap()
}

async fn route_flags(db: &SqlitePool, team: &str, channel: &str) -> (i64, i64) {
    sqlx::query_as(
        "SELECT paused, needs_repair FROM slack_routes WHERE team_id = ? AND channel_id = ?",
    )
    .bind(team)
    .bind(channel)
    .fetch_one(db)
    .await
    .unwrap()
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

fn route_intent(case: &str) -> Intent {
    serde_json::from_value(golden(&format!("core/{case}"))["output"]["intents"][0].clone()).unwrap()
}

fn golden_intent(case: &str) -> Intent {
    serde_json::from_value(golden(&format!("slack/{case}"))["input"]["intent"].clone()).unwrap()
}

fn options(people: &[&str]) -> SlackRenderOptions {
    SlackRenderOptions {
        interactive: true,
        people: people.iter().map(|s| s.to_string()).collect(),
    }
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
// Settings, names, ids and the Web API client

#[test]
fn config_reads_the_master_key() {
    let c = Config::from_map([("GITNOTIFY_MASTER_KEY", "v1:ZmFrZQ==")]).unwrap();
    let s = SlackConfig::from_config(&c);
    assert_eq!(s.api_base, API_BASE);
    assert_eq!(API_BASE, "https://slack.com/api");
    assert_eq!(s.timeout, HTTP_TIMEOUT);
    assert_eq!(HTTP_TIMEOUT, Duration::from_secs(10));
    assert_eq!(s.master_key.as_deref(), Some("v1:ZmFrZQ=="));
    let empty = Config::from_map([("GITNOTIFY_MASTER_KEY", "")]).unwrap();
    assert_eq!(SlackConfig::from_config(&empty).master_key, None);
}

/// cloud/tests/unit/slack-names.test.ts, case for case.
#[test]
fn channel_names_match_the_worker() {
    use RouteKind::{Activity, Deploys};
    assert_eq!(Activity.as_str(), "activity");
    assert_eq!(Deploys.as_str(), "deploys");
    assert_eq!(RouteKind::parse("deploys"), Some(Deploys));
    assert_eq!(RouteKind::parse("other"), None);

    assert_eq!(
        channel_name("h1n054ur/PingFlare", Activity, 1),
        "gn-pingflare-activity"
    );
    assert_eq!(
        channel_name("h1n054ur/PingFlare", Deploys, 1),
        "gn-pingflare-deploys"
    );
    assert_eq!(
        channel_name("justname", Activity, 1),
        "gn-justname-activity"
    );

    assert_eq!(
        channel_name("o/My.Repo_Name", Activity, 1),
        "gn-my-repo_name-activity"
    );
    assert_eq!(channel_name("o/a..b--c", Deploys, 1), "gn-a-b-c-deploys");
    assert_eq!(
        channel_name("o/.hidden.", Activity, 1),
        "gn-hidden-activity"
    );

    assert_eq!(channel_name("o/Café", Activity, 1), "gn-cafe-activity");
    assert_eq!(channel_name("o/日本", Activity, 1), "gn-repo-activity");
    assert_eq!(channel_name("o/___", Activity, 1), "gn-repo-activity");

    let long = channel_name(&format!("o/{}", "a".repeat(200)), Activity, 1);
    assert_eq!(long.len(), MAX_CHANNEL_NAME);
    assert!(long.starts_with("gn-a"));
    assert!(long.ends_with("aaa-activity"));
    assert_eq!(
        channel_name(&format!("o/{}-yyyy", "x".repeat(67)), Activity, 1),
        format!("gn-{}-activity", "x".repeat(67))
    );

    assert_eq!(
        channel_name("o/PingFlare", Activity, 2),
        "gn-pingflare-2-activity"
    );
    assert_eq!(
        channel_name("o/PingFlare", Deploys, NAME_ATTEMPTS),
        format!("gn-pingflare-{NAME_ATTEMPTS}-deploys")
    );
    let long = channel_name(&format!("o/{}", "b".repeat(200)), Deploys, 3);
    assert!(long.len() <= MAX_CHANNEL_NAME);
    assert!(long.ends_with("b-3-deploys"));

    let valid = |n: &str| {
        !n.is_empty()
            && n.len() <= 80
            && n.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    };
    let z90 = format!("o/{}", "z".repeat(90));
    for n in [
        "o/A B C",
        "o/-x-",
        "o/🚀rocket",
        "O/UPPER",
        "o/a/b",
        "",
        z90.as_str(),
        "o/x_y-z.1",
    ] {
        for kind in [Activity, Deploys] {
            for attempt in 1..=NAME_ATTEMPTS {
                let name = channel_name(n, kind, attempt);
                assert!(valid(&name), "{n:?} {kind:?} {attempt}: {name}");
            }
        }
    }
}

#[tokio::test]
async fn mentions_are_built_only_for_valid_slack_user_ids() {
    let h = harness().await;
    let longest = format!("U{}", "A".repeat(30));
    let too_long = format!("U{}", "A".repeat(31));
    for good in ["U0REVIEW01", "W012", "U12", longest.as_str()] {
        assert!(is_slack_user_id(good), "{good}");
        assert_eq!(mention_text(good), Some(format!("<@{good}>")));
    }
    for bad in [
        "",
        "U",
        "U1",
        "u0review01",
        "B0123",
        "U0review",
        "<!channel>",
        "U0A>x",
        too_long.as_str(),
    ] {
        assert!(!is_slack_user_id(bad), "{bad}");
        assert_eq!(mention_text(bad), None, "{bad}");
    }
    assert!(
        h.slack
            .is_response_url("https://hooks.slack.com/actions/T1/1/x")
    );
    assert!(
        !h.slack
            .is_response_url("https://evil.example/hooks.slack.com/")
    );
    assert!(!h.slack.is_response_url("http://hooks.slack.com/actions"));
}

#[tokio::test]
async fn the_api_posts_a_form_with_the_bearer_token() {
    let h = harness().await;
    let got = slack_api(
        &h.slack,
        BOT_TOKEN,
        "chat.postMessage",
        &[
            ("channel", "C1".into()),
            ("token", "never-sent".into()),
            ("text", "a b&c".into()),
            ("link_names", "false".into()),
        ],
        DEFAULT_MAX_WAIT,
    )
    .await
    .unwrap();
    assert!(got.ok);
    assert_eq!(got.error, None);
    assert_eq!(got.body["ts"], "1700000000.000001");
    let calls = h.fake.take();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].method, "chat.postMessage");
    assert_eq!(calls[0].raw, "channel=C1&text=a+b%26c&link_names=false");
    assert_eq!(
        calls[0].authorization.as_deref(),
        Some("Bearer xoxb-0000-0000-fake-test-token")
    );
    assert_eq!(
        calls[0].content_type.as_deref(),
        Some("application/x-www-form-urlencoded")
    );

    h.fake
        .respond(|_, _| reply(400, json!({"ok": false, "error": "invalid_arguments"})));
    let got = slack_api(&h.slack, BOT_TOKEN, "chat.update", &[], 0.0)
        .await
        .unwrap();
    assert_eq!(
        (got.ok, got.error.as_deref()),
        (false, Some("invalid_arguments"))
    );

    h.fake.respond(|_, _| Reply {
        status: 200,
        body: None,
        raw: Some("<html>not json</html>"),
        retry_after: None,
        delay_ms: 0,
    });
    assert_eq!(
        slack_api(&h.slack, BOT_TOKEN, "chat.update", &[], 0.0)
            .await
            .unwrap(),
        SlackResult {
            ok: false,
            error: Some("bad_response".into()),
            body: json!({"ok": false, "error": "bad_response"}),
        }
    );
}

/// A scripted run of answers, the max wait, what `slack_api` gives (`ok` or the wait), and how many calls it made.
type ApiCase = (Vec<Reply>, f64, Result<bool, RetryLater>, usize);

#[tokio::test]
async fn the_api_waits_out_short_429s_and_asks_to_retry_long_ones() {
    let h = harness().await;
    let cases: Vec<ApiCase> = vec![
        (
            vec![limited(Some("7"))],
            5.0,
            Err(RetryLater { after: 7.0 }),
            1,
        ),
        (vec![limited(None)], 0.0, Err(RetryLater { after: 5.0 }), 1),
        (
            vec![limited(Some(""))],
            0.0,
            Err(RetryLater { after: 5.0 }),
            1,
        ),
        (
            vec![limited(Some("soon"))],
            0.0,
            Err(RetryLater { after: 5.0 }),
            1,
        ),
        (
            vec![limited(Some("-1"))],
            0.0,
            Err(RetryLater { after: 5.0 }),
            1,
        ),
        (
            vec![limited(Some(" 2 "))],
            0.0,
            Err(RetryLater { after: 2.0 }),
            1,
        ),
        (
            vec![limited(Some("1.5"))],
            0.0,
            Err(RetryLater { after: 1.5 }),
            1,
        ),
        (
            vec![limited(Some("0")), ok(json!({"ok": true}))],
            0.0,
            Ok(true),
            2,
        ),
        (
            vec![
                limited(Some("0")),
                limited(Some("0")),
                limited(Some("0")),
                limited(Some("0")),
            ],
            0.0,
            Err(RetryLater { after: 0.0 }),
            4,
        ),
        (
            vec![reply(503, json!({}))],
            5.0,
            Err(RetryLater { after: 30.0 }),
            1,
        ),
        (
            vec![reply(500, json!({}))],
            5.0,
            Err(RetryLater { after: 30.0 }),
            1,
        ),
    ];
    for (i, (script, max_wait, expected, calls)) in cases.into_iter().enumerate() {
        let script = Arc::new(Mutex::new(VecDeque::from(script)));
        h.fake
            .respond(move |_, _| script.lock().unwrap().pop_front().unwrap());
        let got = slack_api(&h.slack, BOT_TOKEN, "chat.update", &[], max_wait)
            .await
            .map(|r| r.ok);
        assert_eq!(got, expected, "case {i}");
        assert_eq!(h.fake.take().len(), calls, "case {i}");
    }
}

#[tokio::test]
async fn a_stalled_or_unreachable_slack_is_retried_later() {
    let db = memory_db().await;
    let (clock, _manual) = Clock::manual(NOW);
    let fake = Fake::start().await;
    fake.respond(|_, _| Reply {
        status: 200,
        body: Some(json!({"ok": true})),
        raw: None,
        retry_after: None,
        delay_ms: 5_000,
    });
    let slack = Slack::new(
        db.clone(),
        clock.clone(),
        config(&fake, Duration::from_millis(200)),
    );
    let started = Instant::now();
    assert_eq!(
        slack_api(&slack, BOT_TOKEN, "chat.postMessage", &[], 5.0).await,
        Err(RetryLater { after: 30.0 })
    );
    assert!(started.elapsed() < Duration::from_secs(2));

    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api", closed.local_addr().unwrap());
    drop(closed);
    let gone = Slack::new(
        db,
        clock,
        SlackConfig {
            api_base: base,
            master_key: Some(master_key()),
            timeout: Duration::from_millis(500),
        },
    );
    assert_eq!(
        slack_api(&gone, BOT_TOKEN, "chat.postMessage", &[], 5.0).await,
        Err(RetryLater { after: 30.0 })
    );
}

#[tokio::test]
async fn store_reads_tokens_routes_and_people_like_the_worker() {
    let h = harness().await;
    follow(
        &h,
        T1,
        REPO_ID,
        &[(RouteKind::Activity, "C1-A"), (RouteKind::Deploys, "C1-D")],
    )
    .await;
    let sealed: (Option<String>, Option<String>, Option<i64>) = sqlx::query_as(
        "SELECT token_ciphertext, token_iv, key_version FROM slack_workspaces WHERE team_id = ?",
    )
    .bind(T1)
    .fetch_one(&h.db)
    .await
    .unwrap();
    assert!(
        !sealed.0.as_deref().unwrap().contains(BOT_TOKEN),
        "sealed at rest"
    );
    assert_eq!(sealed.2, Some(1));
    assert_eq!(
        workspace_token(&h.db, T1, Some(&master_key()))
            .await
            .unwrap()
            .as_deref(),
        Some(BOT_TOKEN)
    );
    assert_eq!(
        workspace_token(&h.db, "T-none", Some(&master_key()))
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        routes_for_repo(&h.db, REPO_ID).await.unwrap(),
        vec![
            Route {
                team_id: T1.into(),
                repo_id: REPO_ID,
                kind: RouteKind::Activity,
                channel_id: "C1-A".into()
            },
            Route {
                team_id: T1.into(),
                repo_id: REPO_ID,
                kind: RouteKind::Deploys,
                channel_id: "C1-D".into()
            },
        ]
    );

    link(&h, T1, "U0OLD00001", "Arsh1a", None, Notify::Mention).await;
    link(&h, T1, "U0ZED00001", "zed", Some(7), Notify::Dm).await;
    // The same GitHub account linked again by someone else moves to them.
    link(&h, T1, "U0NEW00001", "arsh1a", Some(ARSH), Notify::Off).await;
    let people = people_in(&h.db, T1).await.unwrap();
    let users: Vec<&str> = people.iter().map(|p| p.slack_user_id.as_str()).collect();
    assert_eq!(users, vec!["U0NEW00001", "U0ZED00001"]);
    let gh = |login: &str, id: Option<i64>| gitnotify::core::types::Person {
        login: login.into(),
        id,
    };
    let found = person_for(&h.db, T1, &gh("renamed", Some(ARSH)))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found.slack_user_id, "U0NEW00001");
    assert_eq!(found.notify, Notify::Off);
    assert_eq!(
        person_for(&h.db, T1, &gh("ZED", None))
            .await
            .unwrap()
            .unwrap()
            .github_user_id,
        Some(7)
    );
    assert_eq!(
        person_for(&h.db, T1, &gh("stranger", Some(1)))
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        person_for(&h.db, T2, &gh("zed", Some(7))).await.unwrap(),
        None
    );
    // A stored 0 reads as no GitHub id (people.ts:24).
    sqlx::query("UPDATE slack_people SET github_user_id = 0, notify = 'weird' WHERE slack_user_id = 'U0ZED00001'")
        .execute(&h.db)
        .await
        .unwrap();
    let zed = person_for(&h.db, T1, &gh("zed", None))
        .await
        .unwrap()
        .unwrap();
    assert_eq!((zed.github_user_id, zed.notify), (None, Notify::Mention));
    assert_eq!(Notify::Dm.as_str(), "dm");
    assert_eq!(Notify::Mention.as_str(), "mention");
    assert_eq!(Notify::Off.as_str(), "off");
}

// ---------------------------------------------------------------------------------------------------------------
// Cards: webhook in, queue, actor, Slack out (slack-cards.test.ts)

#[tokio::test]
async fn a_pr_card_is_posted_once_then_edited() {
    let h = harness().await;
    seed_settings(&h.db).await;
    follow(
        &h,
        T1,
        REPO_ID,
        &[(RouteKind::Activity, "C1-A"), (RouteKind::Deploys, "C1-D")],
    )
    .await;
    webhook(&h, "route-pr-opened", "c1").await;
    flush(&h).await;
    let calls = h.fake.take();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].method, "chat.postMessage");
    assert_eq!(calls[0].args["channel"], "C1-A");
    assert_eq!(
        order(&calls[0]),
        [
            "channel",
            "attachments",
            "link_names",
            "unfurl_links",
            "unfurl_media"
        ]
    );
    let card = render_slack_pr(&stored_pr(&h.db, &pr_entity()).await);
    assert_eq!(
        attachments(&calls[0]),
        serde_json::to_value(&card.attachments).unwrap()
    );
    let (ts, posted_at) = message_row(&h.db, T1, &pr_entity(), "C1-A").await.unwrap();
    assert_eq!(ts, "1700000000.000001");
    assert_calls_safe(&calls, &[]);

    webhook(&h, "route-pr-synchronize", "c2").await;
    flush(&h).await;
    let calls = h.fake.take();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].method, "chat.update");
    assert_eq!(
        order(&calls[0]),
        ["channel", "attachments", "link_names", "ts"]
    );
    assert_eq!(calls[0].args["channel"], "C1-A");
    assert_eq!(calls[0].args["ts"], ts);
    let card = render_slack_pr(&stored_pr(&h.db, &pr_entity()).await);
    assert_eq!(
        attachments(&calls[0]),
        serde_json::to_value(&card.attachments).unwrap()
    );
    let (again, edited_at) = message_row(&h.db, T1, &pr_entity(), "C1-A").await.unwrap();
    assert_eq!(again, ts);
    assert!(edited_at > posted_at, "an edit renews the card's retention");
    assert_calls_safe(&calls, &[]);
}

#[tokio::test]
async fn two_workspaces_get_one_card_each_and_others_none() {
    let h = harness().await;
    seed_settings(&h.db).await;
    follow(&h, T1, REPO_ID, &[(RouteKind::Activity, "C1-A")]).await;
    follow(&h, T2, REPO_ID, &[(RouteKind::Activity, "C2-A")]).await;
    follow(&h, T3, 777, &[(RouteKind::Activity, "C3-other")]).await;
    // Removed, without a token, and paused: none of them gets a card (slack-cards.test.ts:347).
    follow(&h, "T0000000004", REPO_ID, &[(RouteKind::Activity, "C4-A")]).await;
    sqlx::query("UPDATE slack_workspaces SET status = 'removed', removed_at = ?, token_ciphertext = NULL, token_iv = NULL, key_version = NULL WHERE team_id = 'T0000000004'")
        .bind(NOW)
        .execute(&h.db)
        .await
        .unwrap();
    follow(&h, "T0000000005", REPO_ID, &[(RouteKind::Activity, "C5-A")]).await;
    sqlx::query("UPDATE slack_workspaces SET token_ciphertext = NULL, token_iv = NULL, key_version = NULL WHERE team_id = 'T0000000005'")
        .execute(&h.db)
        .await
        .unwrap();
    follow(&h, "T0000000006", REPO_ID, &[(RouteKind::Activity, "C6-A")]).await;
    sqlx::query("UPDATE slack_routes SET paused = 1 WHERE team_id = 'T0000000006'")
        .execute(&h.db)
        .await
        .unwrap();
    webhook(&h, "route-pr-opened", "c3").await;
    flush(&h).await;
    let mut channels: Vec<String> = h
        .fake
        .posts()
        .iter()
        .map(|c| c.args["channel"].clone())
        .collect();
    channels.sort();
    assert_eq!(channels, vec!["C1-A", "C2-A"]);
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
async fn a_burst_is_coalesced_into_one_post() {
    let h = harness().await;
    seed_settings(&h.db).await;
    follow(&h, T1, REPO_ID, &[(RouteKind::Activity, "C1-A")]).await;
    webhook(&h, "route-pr-opened", "b1").await;
    webhook(&h, "route-pr-synchronize", "b2").await;
    webhook(&h, "route-pr-ready-for-review", "b3").await;
    flush(&h).await;
    assert_eq!(h.fake.methods(), vec!["chat.postMessage"]);
    let card = render_slack_pr(&stored_pr(&h.db, &pr_entity()).await);
    assert_eq!(
        attachments(&h.fake.calls()[0]),
        serde_json::to_value(&card.attachments).unwrap(),
        "the card shows the latest state"
    );
}

#[tokio::test]
async fn a_deleted_card_is_posted_again() {
    let h = harness().await;
    seed_settings(&h.db).await;
    follow(&h, T1, REPO_ID, &[(RouteKind::Activity, "C1-A")]).await;
    webhook(&h, "route-pr-opened", "r1").await;
    flush(&h).await;
    let (first, _) = message_row(&h.db, T1, &pr_entity(), "C1-A").await.unwrap();
    h.fake.take();
    h.fake.respond(|c, n| {
        if c.method == "chat.update" {
            refused("message_not_found")
        } else {
            default_reply(c, n)
        }
    });
    webhook(&h, "route-pr-reopened", "r2").await;
    flush(&h).await;
    assert_eq!(h.fake.methods(), vec!["chat.update", "chat.postMessage"]);
    let (again, _) = message_row(&h.db, T1, &pr_entity(), "C1-A").await.unwrap();
    assert_ne!(again, first);
    assert_eq!(again, "1700000000.000002");
    assert_calls_safe(&h.fake.calls(), &[]);
}

#[tokio::test]
async fn a_429_holds_the_workspace_until_retry_after_then_retries() {
    let h = harness().await;
    seed_settings(&h.db).await;
    follow(&h, T1, REPO_ID, &[(RouteKind::Activity, "C1-A")]).await;
    webhook(&h, "route-pr-opened", "l1").await;
    flush(&h).await;
    h.fake.take();
    h.fake.respond(|c, n| {
        if c.method == "chat.update" {
            limited(Some("7"))
        } else {
            default_reply(c, n)
        }
    });
    webhook(&h, "route-pr-synchronize", "l2").await;
    // The batch timeout, then the workspace's debounce.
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
    // Held for Retry-After: 7 s (workspace-do.ts:27), no wait in place (maxWait 0).
    h.manual.advance(6_999);
    settle().await;
    assert_eq!(h.fake.calls().len(), 1, "nothing before Retry-After");
    h.fake.respond(default_reply);
    h.manual.advance(1);
    eventually("the edit is retried", || async {
        h.fake.calls().len() == 2
    })
    .await;
    let calls = h.fake.take();
    assert_eq!(calls[1].method, "chat.update");
    assert_eq!(calls[0].args, calls[1].args);
    flush(&h).await;
    assert!(h.fake.calls().is_empty());
    assert!(h.services.queue.dead_letters().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_429_in_one_workspace_does_not_hold_up_another() {
    let h = harness().await;
    seed_settings(&h.db).await;
    follow(&h, T1, REPO_ID, &[(RouteKind::Activity, "C1-A")]).await;
    follow(&h, T2, REPO_ID, &[(RouteKind::Activity, "C2-A")]).await;
    h.fake.respond(|c, n| {
        if c.args.get("channel").map(String::as_str) == Some("C1-A") {
            limited(Some("30"))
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
    eventually("the second workspace gets its card", || async {
        message_row(&h.db, T2, &pr_entity(), "C2-A").await.is_some()
    })
    .await;
    assert_eq!(h.fake.posts_to("C2-A").len(), 1);
    assert_eq!(h.fake.posts_to("C1-A").len(), 1);
    assert!(message_row(&h.db, T1, &pr_entity(), "C1-A").await.is_none());
    assert_eq!(
        count(
            &h.db,
            "SELECT COUNT(*) FROM runtime_marks WHERE platform = 'slack' AND space = 'T0000000001'"
        )
        .await,
        1,
        "the held workspace keeps its card pending"
    );
    assert!(h.services.queue.dead_letters().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_5xx_is_retried_later_not_dropped() {
    let h = harness().await;
    follow(&h, T1, REPO_ID, &[(RouteKind::Activity, "C1-A")]).await;
    seed_entity_golden(&h, &pr_entity(), "slack/pr-open").await;
    h.fake.respond(|_, _| reply(503, json!({})));
    assert_eq!(
        deliver_to_workspace(&h.slack, T1, &pr_entity(), REPO_ID)
            .await
            .unwrap(),
        SendResult::Retry {
            status: 0,
            after: Some(30.0)
        }
    );
    assert!(message_row(&h.db, T1, &pr_entity(), "C1-A").await.is_none());
    assert_eq!(route_flags(&h.db, T1, "C1-A").await, (0, 0));
    h.fake.respond(default_reply);
    assert_eq!(
        deliver_to_workspace(&h.slack, T1, &pr_entity(), REPO_ID)
            .await
            .unwrap(),
        SendResult::Sent { status: 0 }
    );
    assert!(message_row(&h.db, T1, &pr_entity(), "C1-A").await.is_some());
}

#[tokio::test]
async fn a_broken_channel_pauses_its_route_for_repair_and_other_refusals_do_not() {
    let h = harness().await;
    assert_eq!(
        BROKEN_CHANNEL,
        ["channel_not_found", "not_in_channel", "is_archived"]
    );
    seed_entity_golden(&h, &pr_entity(), "slack/pr-open").await;
    for (i, error) in BROKEN_CHANNEL.iter().enumerate() {
        let team = format!("T00000001{i:02}");
        let channel = format!("C-broken-{i}");
        follow(&h, &team, REPO_ID, &[(RouteKind::Activity, &channel)]).await;
        let e = error.to_string();
        h.fake.respond(move |c, n| {
            if c.method == "chat.postMessage" {
                refused(&e)
            } else {
                default_reply(c, n)
            }
        });
        assert_eq!(
            deliver_to_workspace(&h.slack, &team, &pr_entity(), REPO_ID)
                .await
                .unwrap(),
            SendResult::Drop {
                status: 0,
                reason: error.to_string()
            },
            "{error}"
        );
        assert_eq!(route_flags(&h.db, &team, &channel).await, (1, 1), "{error}");
        h.fake.take();
        assert_eq!(
            deliver_to_workspace(&h.slack, &team, &pr_entity(), REPO_ID)
                .await
                .unwrap(),
            SendResult::Sent { status: 0 },
            "{error}: a paused route is not called again"
        );
        assert!(h.fake.calls().is_empty(), "{error}");
    }
    follow(&h, T1, REPO_ID, &[(RouteKind::Activity, "C1-A")]).await;
    for error in ["invalid_attachments", "token_revoked", "account_inactive"] {
        let e = error.to_string();
        h.fake.respond(move |_, _| refused(&e));
        assert_eq!(
            deliver_to_workspace(&h.slack, T1, &pr_entity(), REPO_ID)
                .await
                .unwrap(),
            SendResult::Drop {
                status: 0,
                reason: error.into()
            }
        );
        assert_eq!(route_flags(&h.db, T1, "C1-A").await, (0, 0), "{error}");
    }
    // A post without a ts is refused as a bad response.
    h.fake.respond(|_, _| ok(json!({"ok": true})));
    assert_eq!(
        deliver_to_workspace(&h.slack, T1, &pr_entity(), REPO_ID)
            .await
            .unwrap(),
        SendResult::Drop {
            status: 0,
            reason: "bad_response".into()
        }
    );
    assert!(message_row(&h.db, T1, &pr_entity(), "C1-A").await.is_none());
}

#[tokio::test]
async fn a_removed_or_uninstalled_workspace_gets_nothing() {
    let h = harness().await;
    seed_entity_golden(&h, &pr_entity(), "slack/pr-open").await;
    // Installed, then the token went missing: dropped without a call.
    follow(&h, T1, REPO_ID, &[(RouteKind::Activity, "C1-A")]).await;
    sqlx::query("UPDATE slack_workspaces SET token_ciphertext = NULL WHERE team_id = ?")
        .bind(T1)
        .execute(&h.db)
        .await
        .unwrap();
    assert_eq!(
        deliver_to_workspace(&h.slack, T1, &pr_entity(), REPO_ID)
            .await
            .unwrap(),
        SendResult::Drop {
            status: 0,
            reason: "no-token".into()
        }
    );
    // A workspace with no route for this kind: nothing to do, not even the token read.
    follow(&h, T2, REPO_ID, &[(RouteKind::Deploys, "C2-D")]).await;
    assert_eq!(
        deliver_to_workspace(&h.slack, T2, &pr_entity(), REPO_ID)
            .await
            .unwrap(),
        SendResult::Sent { status: 0 }
    );
    // No entity: nothing to draw.
    assert_eq!(
        deliver_to_workspace(&h.slack, T2, "pr:1:404", 1)
            .await
            .unwrap(),
        SendResult::Sent { status: 0 }
    );
    assert!(h.fake.calls().is_empty());

    // Uninstalled (app_uninstalled or tokens_revoked): removed once, token wiped, audited once.
    follow(&h, T3, REPO_ID, &[(RouteKind::Activity, "C3-A")]).await;
    mark_workspace_removed(&h.db, T3, NOW + 5).await.unwrap();
    mark_workspace_removed(&h.db, T3, NOW + 9).await.unwrap();
    let row: (String, Option<i64>, Option<String>, Option<String>, Option<i64>) = sqlx::query_as(
        "SELECT status, removed_at, token_ciphertext, token_iv, key_version FROM slack_workspaces WHERE team_id = ?",
    )
    .bind(T3)
    .fetch_one(&h.db)
    .await
    .unwrap();
    assert_eq!(row, ("removed".into(), Some(NOW + 5), None, None, None));
    let audits: Vec<(i64, String, String, String)> =
        sqlx::query_as("SELECT at, actor, action, subject FROM audit ORDER BY id")
            .fetch_all(&h.db)
            .await
            .unwrap();
    assert_eq!(
        audits,
        vec![(
            NOW + 5,
            "slack".into(),
            "workspace.removed".into(),
            T3.into()
        )]
    );
    assert!(
        routes_for_repo(&h.db, REPO_ID)
            .await
            .unwrap()
            .iter()
            .all(|r| r.team_id != T3)
    );
    assert_eq!(
        workspace_token(&h.db, T3, Some(&master_key()))
            .await
            .unwrap(),
        None
    );
    // Reinstalling makes it active again with a fresh token.
    seed_workspace(&h, T3).await;
    assert_eq!(
        workspace_token(&h.db, T3, Some(&master_key()))
            .await
            .unwrap()
            .as_deref(),
        Some(BOT_TOKEN)
    );
}

#[tokio::test]
async fn golden_cards_go_out_exactly_as_rendered() {
    let h = harness().await;
    follow(
        &h,
        T1,
        REPO_ID,
        &[(RouteKind::Activity, "C1-A"), (RouteKind::Deploys, "C1-D")],
    )
    .await;
    // The golden's people, linked in Slack user id order (the primary key order the Worker's query reads).
    for (i, login) in ["Arsh1a", "h1n054ur", "mark", "dana", "eve", "frank"]
        .iter()
        .enumerate()
    {
        link(
            &h,
            T1,
            &format!("U0PERSON{:02}", i + 1),
            login,
            None,
            Notify::Dm,
        )
        .await;
    }
    seed_entity_golden(&h, &pr_entity(), "slack/pr-open").await;
    let run = format!("run:{REPO_ID}:555:1");
    seed_entity_golden(&h, &run, "slack/run-ci-incident-interactive").await;
    for (entity, channel, case) in [
        (pr_entity(), "C1-A", "slack/pr-open"),
        (run.clone(), "C1-D", "slack/run-ci-incident-interactive"),
    ] {
        assert_eq!(
            deliver_to_workspace(&h.slack, T1, &entity, REPO_ID)
                .await
                .unwrap(),
            SendResult::Sent { status: 0 },
            "{case}"
        );
        let calls = h.fake.take();
        assert_eq!(calls.len(), 1, "{case}");
        assert_eq!(calls[0].method, "chat.postMessage", "{case}");
        assert_eq!(calls[0].args["channel"], channel, "{case}");
        let fixture = golden(case);
        let expected = if case == "slack/run-ci-incident-interactive" {
            let state = serde_json::from_value(fixture["input"]["state"].clone()).unwrap();
            let mut options: SlackRenderOptions =
                serde_json::from_value(fixture["input"]["options"].clone()).unwrap();
            // SQLite returns linked people in github_login byte order.
            options.people.sort();
            serde_json::to_value(render_slack_run(&state, &options).unwrap()).unwrap()
        } else {
            fixture["output"].clone()
        };
        assert_eq!(attachments(&calls[0]), expected["attachments"], "{case}");
        assert_calls_safe(&calls, &[]);
    }
    // The renderer agrees with what was sent (interactive, the workspace's people).
    let state = match load_entity(&h.db, &run).await.unwrap().unwrap().state {
        EntityState::Run(s) => s,
        EntityState::Pr(_) => unreachable!(),
    };
    let rendered = render_slack_run(
        &state,
        &options(&["Arsh1a", "h1n054ur", "mark", "dana", "eve", "frank"]),
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(&rendered).unwrap(),
        golden("slack/run-ci-incident-interactive")["output"]
    );
}

#[tokio::test]
async fn a_hidden_run_takes_its_card_down() {
    let h = harness().await;
    follow(&h, T1, REPO_ID, &[(RouteKind::Deploys, "C1-D")]).await;
    let run = format!("run:{REPO_ID}:555:1");
    seed_entity_golden(&h, &run, "slack/run-skipped-hidden").await;
    let (db, entity) = (&h.db, &run);
    let seed_card = || async move {
        sqlx::query(
            "INSERT OR REPLACE INTO slack_messages (team_id, entity, channel_id, ts, updated_at) VALUES (?, ?, 'C1-D', '1690000000.000001', 0)",
        )
        .bind(T1)
        .bind(entity)
        .execute(db)
        .await
        .unwrap();
    };
    seed_card().await;
    assert_eq!(
        deliver_to_workspace(&h.slack, T1, &run, REPO_ID)
            .await
            .unwrap(),
        SendResult::Sent { status: 0 }
    );
    let calls = h.fake.take();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].method, "chat.delete");
    assert_eq!(order(&calls[0]), ["channel", "ts"]);
    assert_eq!(
        calls[0].args,
        BTreeMap::from([
            ("channel".to_string(), "C1-D".to_string()),
            ("ts".to_string(), "1690000000.000001".to_string()),
        ])
    );
    assert!(message_row(&h.db, T1, &run, "C1-D").await.is_none());
    assert_calls_safe(&calls, &[]);

    // Nothing up: nothing to take down.
    assert_eq!(
        deliver_to_workspace(&h.slack, T1, &run, REPO_ID)
            .await
            .unwrap(),
        SendResult::Sent { status: 0 }
    );
    assert!(h.fake.take().is_empty());

    // Already gone in Slack: forgotten too.
    seed_card().await;
    h.fake.respond(|_, _| refused("message_not_found"));
    assert_eq!(
        deliver_to_workspace(&h.slack, T1, &run, REPO_ID)
            .await
            .unwrap(),
        SendResult::Sent { status: 0 }
    );
    assert!(message_row(&h.db, T1, &run, "C1-D").await.is_none());

    // Refused: dropped, and the card stays remembered.
    seed_card().await;
    h.fake.respond(|_, _| refused("cant_delete_message"));
    assert_eq!(
        deliver_to_workspace(&h.slack, T1, &run, REPO_ID)
            .await
            .unwrap(),
        SendResult::Drop {
            status: 0,
            reason: "cant_delete_message".into()
        }
    );
    assert!(message_row(&h.db, T1, &run, "C1-D").await.is_some());
}

// ---------------------------------------------------------------------------------------------------------------
// Intents (slack-people.test.ts:566)

#[tokio::test]
async fn a_mention_pings_only_that_linked_person_in_the_activity_channel() {
    let h = harness().await;
    seed_settings(&h.db).await;
    follow(
        &h,
        T1,
        REPO_ID,
        &[(RouteKind::Activity, "C1-A"), (RouteKind::Deploys, "C1-D")],
    )
    .await;
    link(&h, T1, "U0REVIEW01", "Arsh1a", Some(ARSH), Notify::Mention).await;
    link(&h, T1, "U0BYSTAND1", "h1n054ur", None, Notify::Mention).await;
    webhook(
        &h,
        "route-pr-review-requested-user",
        "delivery-pr-review-requested-user",
    )
    .await;
    flush(&h).await;
    let calls = h.fake.calls();
    assert!(!h.fake.methods().contains(&"conversations.open".to_string()));
    let mentions: Vec<&Call> = calls
        .iter()
        .filter(|c| c.args.contains_key("text"))
        .collect();
    assert_eq!(mentions.len(), 1, "one mention, the PR card has no text");
    let m = mentions[0];
    assert_eq!(m.method, "chat.postMessage");
    assert_eq!(m.args["channel"], "C1-A");
    assert_eq!(
        m.args["text"], "<@U0REVIEW01>",
        "the top-level text is just the mention"
    );
    assert_eq!(
        order(m),
        [
            "channel",
            "text",
            "attachments",
            "unfurl_links",
            "unfurl_media",
            "link_names"
        ]
    );
    let intent = route_intent("route-pr-review-requested-user");
    // Rendered for this workspace's people, in Slack user id order (U0BYSTAND1, U0REVIEW01).
    let card = render_slack_intent(&intent, &options(&["h1n054ur", "Arsh1a"]));
    assert_eq!(
        attachments(m),
        serde_json::to_value(&card.attachments).unwrap()
    );
    let all: String = calls.iter().map(|c| c.raw.clone()).collect();
    assert_eq!(all.matches("%3C%40").count(), 1, "one <@ across every call");
    assert_calls_safe(&calls, &["U0REVIEW01"]);
    assert_eq!(
        sends(&h.db, "delivery-pr-review-requested-user:review:Arsh1a").await,
        vec!["slack-mention:T0000000001:U0REVIEW01"]
    );

    // Redelivered: already sent, nobody pinged twice.
    h.fake.take();
    h.services.queue.send(&review_job(intent)).await.unwrap();
    flush(&h).await;
    assert!(h.fake.calls().is_empty());
}

#[tokio::test]
async fn a_dm_goes_once_per_workspace() {
    let h = harness().await;
    seed_settings(&h.db).await;
    follow(&h, T1, REPO_ID, &[(RouteKind::Activity, "C1-A")]).await;
    follow(&h, T2, REPO_ID, &[(RouteKind::Activity, "C2-A")]).await;
    follow(&h, T3, 888, &[(RouteKind::Activity, "C3-other")]).await;
    link(&h, T1, "U0DMME0001", "Arsh1a", Some(ARSH), Notify::Dm).await;
    link(&h, T2, "U0DMME0002", "arsh1a", None, Notify::Dm).await;
    link(&h, T3, "U0DMME0003", "Arsh1a", Some(ARSH), Notify::Dm).await;
    let intent = route_intent("route-pr-review-requested-user");
    assert_eq!(
        deliver_intent(&h.slack, &intent).await.unwrap(),
        SendResult::Sent { status: 200 }
    );
    let calls = h.fake.take();
    let shape: Vec<(&str, Option<&str>, Option<&str>)> = calls
        .iter()
        .map(|c| {
            (
                c.method.as_str(),
                c.args.get("users").map(String::as_str),
                c.args.get("channel").map(String::as_str),
            )
        })
        .collect();
    assert_eq!(
        shape,
        vec![
            ("conversations.open", Some("U0DMME0001"), None),
            ("chat.postMessage", None, Some("D0DMME0001")),
            ("conversations.open", Some("U0DMME0002"), None),
            ("chat.postMessage", None, Some("D0DMME0002")),
        ]
    );
    assert_eq!(
        calls[0].args,
        BTreeMap::from([("users".to_string(), "U0DMME0001".to_string())])
    );
    assert_eq!(
        order(&calls[1]),
        [
            "channel",
            "attachments",
            "unfurl_links",
            "unfurl_media",
            "link_names"
        ],
        "a DM has no mention text"
    );
    let card = render_slack_intent(&intent, &options(&["Arsh1a"]));
    assert_eq!(
        attachments(&calls[1]),
        serde_json::to_value(&card.attachments).unwrap()
    );
    assert_calls_safe(&calls, &[]);
    assert_eq!(
        sends(&h.db, "delivery-pr-review-requested-user:review:Arsh1a").await,
        vec![
            "slack-dm:T0000000001:U0DMME0001",
            "slack-dm:T0000000002:U0DMME0002"
        ]
    );

    // The same intent again: every workspace already has it.
    assert_eq!(
        deliver_intent(&h.slack, &intent).await.unwrap(),
        SendResult::Sent { status: 0 }
    );
    assert!(h.fake.calls().is_empty());
}

#[tokio::test]
async fn an_unlinked_or_silenced_person_is_never_messaged() {
    let h = harness().await;
    follow(&h, T1, REPO_ID, &[(RouteKind::Activity, "C1-A")]).await;
    link(&h, T1, "U0OFF00001", "Arsh1a", Some(ARSH), Notify::Off).await;
    let intent = route_intent("route-pr-review-requested-user");
    assert_eq!(
        deliver_intent(&h.slack, &intent).await.unwrap(),
        SendResult::Sent { status: 0 }
    );
    let mut stranger = serde_json::to_value(&intent).unwrap();
    stranger["to"] = json!({"login": "stranger", "id": 1});
    let stranger: Intent = serde_json::from_value(stranger).unwrap();
    assert_eq!(
        deliver_intent(&h.slack, &stranger).await.unwrap(),
        SendResult::Sent { status: 0 }
    );
    assert!(h.fake.calls().is_empty());
    assert_eq!(count(&h.db, "SELECT COUNT(*) FROM sends").await, 0);

    // Linked, but the workspace lost its token: dropped without a call.
    link(&h, T1, "U0OFF00001", "Arsh1a", Some(ARSH), Notify::Mention).await;
    sqlx::query("UPDATE slack_workspaces SET key_version = NULL")
        .execute(&h.db)
        .await
        .unwrap();
    assert_eq!(
        deliver_intent(&h.slack, &intent).await.unwrap(),
        SendResult::Drop {
            status: 0,
            reason: "no-token".into()
        }
    );
    assert!(h.fake.calls().is_empty());
}

#[tokio::test]
async fn an_incident_mention_uses_the_deploys_channel_else_any_route_and_finds_renamed_people() {
    let h = harness().await;
    follow(
        &h,
        T1,
        REPO_ID,
        &[(RouteKind::Activity, "C1-A"), (RouteKind::Deploys, "C1-D")],
    )
    .await;
    follow(&h, T2, REPO_ID, &[(RouteKind::Activity, "C2-A")]).await;
    for (team, prefix) in [(T1, "U0T1"), (T2, "U0T2")] {
        for (i, login) in ["Arsh1a", "h1n054ur", "mark"].iter().enumerate() {
            link(
                &h,
                team,
                &format!("{prefix}P{i}"),
                login,
                None,
                Notify::Mention,
            )
            .await;
        }
    }
    let intent = golden_intent("intent-incident-handed-interactive");
    assert_eq!(
        deliver_intent(&h.slack, &intent).await.unwrap(),
        SendResult::Sent { status: 200 }
    );
    let calls = h.fake.take();
    let shape: Vec<(&str, &str)> = calls
        .iter()
        .map(|c| (c.args["channel"].as_str(), c.args["text"].as_str()))
        .collect();
    assert_eq!(shape, vec![("C1-D", "<@U0T1P2>"), ("C2-A", "<@U0T2P2>")]);
    for c in &calls {
        assert_eq!(
            attachments(c),
            golden("slack/intent-incident-handed-interactive")["output"]["attachments"]
        );
    }
    assert_calls_safe(&calls[..1], &["U0T1P2"]);
    assert_calls_safe(&calls[1..], &["U0T2P2"]);

    // Found by GitHub id after a login change.
    link(
        &h,
        T1,
        "U0RENAMED1",
        "old-login",
        Some(ARSH),
        Notify::Mention,
    )
    .await;
    let review = route_intent("route-pr-review-requested-user");
    deliver_intent(&h.slack, &review).await.unwrap();
    let texts: Vec<String> = h
        .fake
        .take()
        .iter()
        .filter(|c| c.args["channel"] == "C1-A")
        .map(|c| c.args["text"].clone())
        .collect();
    assert_eq!(texts, vec!["<@U0RENAMED1>"]);
}

#[tokio::test]
async fn an_intent_retry_wins_with_the_longest_wait() {
    let h = harness().await;
    follow(&h, T1, REPO_ID, &[(RouteKind::Activity, "C1-A")]).await;
    follow(&h, T2, REPO_ID, &[(RouteKind::Activity, "C2-A")]).await;
    link(&h, T1, "U0RETRY001", "Arsh1a", Some(ARSH), Notify::Mention).await;
    link(&h, T2, "U0RETRY002", "Arsh1a", Some(ARSH), Notify::Mention).await;
    let intent = route_intent("route-pr-review-requested-user");
    let script: Arc<Mutex<VecDeque<Reply>>> = Arc::new(Mutex::new(VecDeque::from([
        limited(Some("1.5")),
        reply(503, json!({})),
    ])));
    h.fake
        .respond(move |_, _| script.lock().unwrap().pop_front().unwrap());
    // 429 for a Slack wait, 503 for a failure (RetryLater(30)), the first retry's status, the longest wait.
    assert_eq!(
        deliver_intent(&h.slack, &intent).await.unwrap(),
        SendResult::Retry {
            status: 429,
            after: Some(30.0)
        }
    );
    assert_eq!(count(&h.db, "SELECT COUNT(*) FROM sends").await, 0);
}

#[tokio::test]
async fn an_intent_retry_keeps_a_zero_wait() {
    let h = harness().await;
    follow(&h, T1, REPO_ID, &[(RouteKind::Activity, "C1-A")]).await;
    follow(&h, T2, REPO_ID, &[(RouteKind::Activity, "C2-A")]).await;
    link(&h, T1, "U0RETRY001", "Arsh1a", Some(ARSH), Notify::Mention).await;
    link(&h, T2, "U0RETRY002", "Arsh1a", Some(ARSH), Notify::Mention).await;
    let intent = route_intent("route-pr-review-requested-user");
    h.fake.respond(|c, n| {
        if c.args.get("channel").map(String::as_str) == Some("C1-A") {
            limited(Some("0"))
        } else {
            default_reply(c, n)
        }
    });
    // The retry wins over the other workspace's send and keeps zero for the queue's minimum wait.
    assert_eq!(
        deliver_intent(&h.slack, &intent).await.unwrap(),
        SendResult::Retry {
            status: 429,
            after: Some(0.0)
        }
    );
    // A zero wait is retried three times inside slack_api before it reaches the fold.
    assert_eq!(h.fake.calls().len(), 5);
    assert_eq!(
        sends(&h.db, &intent_key(&intent)).await,
        vec!["slack-mention:T0000000002:U0RETRY002"]
    );
    assert_calls_safe(&h.fake.calls()[..4], &["U0RETRY001"]);
    assert_calls_safe(&h.fake.calls()[4..], &["U0RETRY002"]);
}

#[tokio::test]
async fn a_429_on_an_intent_retries_the_queue_message_once_slack_allows() {
    let h = harness().await;
    follow(&h, T1, REPO_ID, &[(RouteKind::Activity, "C1-A")]).await;
    link(&h, T1, "U0LATER001", "Arsh1a", Some(ARSH), Notify::Mention).await;
    h.fake.respond(|_, _| limited(Some("12")));
    let intent = route_intent("route-pr-review-requested-user");
    h.services
        .queue
        .send(&review_job(intent.clone()))
        .await
        .unwrap();
    h.manual.advance(3_000);
    eventually("the first post is refused", || async {
        h.fake.calls().len() == 1
    })
    .await;
    h.fake.respond(default_reply);
    // Retried after Slack's 12 s, not before.
    h.manual.advance(11_000);
    settle().await;
    assert_eq!(h.fake.calls().len(), 1, "nothing before Retry-After");
    flush(&h).await;
    let posts = h.fake.posts();
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[1].args["text"], "<@U0LATER001>");
    assert_eq!(
        sends(&h.db, &intent_key(&intent)).await,
        vec!["slack-mention:T0000000001:U0LATER001"]
    );
    assert!(h.services.queue.dead_letters().await.unwrap().is_empty());
}

fn intent_key(intent: &Intent) -> String {
    serde_json::to_value(intent).unwrap()["key"]
        .as_str()
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn a_refused_dm_is_dropped_never_retried() {
    let h = harness().await;
    follow(&h, T1, REPO_ID, &[(RouteKind::Activity, "C1-A")]).await;
    link(&h, T1, "U0REFUSE01", "Arsh1a", Some(ARSH), Notify::Dm).await;
    let intent = route_intent("route-pr-review-requested-user");
    h.fake.respond(|_, _| refused("user_disabled"));
    assert_eq!(
        deliver_intent(&h.slack, &intent).await.unwrap(),
        SendResult::Drop {
            status: 0,
            reason: "user_disabled".into()
        }
    );
    assert_eq!(h.fake.methods(), vec!["conversations.open"]);
    h.fake.take();
    h.fake
        .respond(|_, _| ok(json!({"ok": true, "channel": {}})));
    assert_eq!(
        deliver_intent(&h.slack, &intent).await.unwrap(),
        SendResult::Drop {
            status: 0,
            reason: "bad_response".into()
        }
    );
    h.fake.take();
    h.fake.respond(|c, n| {
        if c.method == "chat.postMessage" {
            refused("not_in_channel")
        } else {
            default_reply(c, n)
        }
    });
    assert_eq!(
        deliver_intent(&h.slack, &intent).await.unwrap(),
        SendResult::Drop {
            status: 0,
            reason: "not_in_channel".into()
        }
    );
    assert_eq!(count(&h.db, "SELECT COUNT(*) FROM sends").await, 0);
    assert_eq!(
        route_flags(&h.db, T1, "C1-A").await,
        (0, 0),
        "an intent never pauses a route"
    );
}

// ---------------------------------------------------------------------------------------------------------------
// Removed workspaces after 30 days (slack-events.test.ts:141, slack-people.test.ts:716, slack-cards.test.ts:381)

async fn seed_removed(db: &SqlitePool, team: &str, status: &str, removed_at: Option<i64>) {
    sqlx::query(
        "INSERT INTO slack_workspaces (team_id, team_name, app_id, bot_user_id, installed_by, installed_at, scopes, status, removed_at, created_at)
         VALUES (?, 'Acme', 'A1', 'B1', 'U1', ?, 'chat:write', ?, ?, ?)",
    )
    .bind(team)
    .bind(NOW)
    .bind(status)
    .bind(removed_at)
    .bind(NOW)
    .execute(db)
    .await
    .unwrap();
    let rows = [
        "INSERT INTO slack_digests (team_id, kind, slack_user_id, via, tz, times, created_at, updated_at) VALUES (?1, 'team', '', 'channel', 'UTC', '[]', 0, 0)",
        "INSERT INTO slack_email_relays (team_id, secret_ciphertext, secret_iv, key_version, created_at, updated_at) VALUES (?1, 'c', 'i', 1, 0, 0)",
        "INSERT INTO slack_people (team_id, slack_user_id, github_login, notify, created_at) VALUES (?1, 'U0PURGE001', 'octo', 'mention', 0)",
        "INSERT INTO slack_messages (team_id, entity, channel_id, ts, updated_at) VALUES (?1, 'pr:1:1', 'C1', '1.1', ?2)",
        "INSERT INTO slack_routes (team_id, repo_id, kind, channel_id, created_at) VALUES (?1, 1, 'activity', 'C1', 0)",
        "INSERT INTO slack_layouts (team_id, repo_id, created_by, created_at) VALUES (?1, 1, 'U1', 0)",
        "INSERT INTO slack_workspace_repos (team_id, repo_id, installation_id, full_name, connected_by_slack, connected_by_github, created_at) VALUES (?1, 1, 11, 'o/r', 'U1', 1, 0)",
        "INSERT INTO link_sessions (nonce, platform, space_id, user_id, created_at, expires_at) VALUES ('slack-' || ?1, 'slack', ?1, 'U1', 0, ?2)",
        "INSERT INTO link_sessions (nonce, platform, space_id, user_id, created_at, expires_at) VALUES ('discord-' || ?1, 'discord', ?1, 'U1', 0, ?2)",
    ];
    for sql in rows {
        sqlx::query(sql)
            .bind(team)
            .bind(NOW)
            .execute(db)
            .await
            .unwrap();
    }
}

const PURGED_TABLES: [&str; 8] = [
    "slack_digests",
    "slack_email_relays",
    "slack_people",
    "slack_messages",
    "slack_routes",
    "slack_layouts",
    "slack_workspace_repos",
    "slack_workspaces",
];

async fn rows_for(db: &SqlitePool, team: &str) -> Vec<(String, i64)> {
    let mut out = Vec::new();
    for t in PURGED_TABLES {
        let n: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {t} WHERE team_id = ?"))
            .bind(team)
            .fetch_one(db)
            .await
            .unwrap();
        out.push((t.to_string(), n));
    }
    for platform in ["slack", "discord"] {
        let n: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM link_sessions WHERE platform = ? AND space_id = ?",
        )
        .bind(platform)
        .bind(team)
        .fetch_one(db)
        .await
        .unwrap();
        out.push((format!("link_sessions:{platform}"), n));
    }
    out
}

fn all_rows(n: i64) -> Vec<(String, i64)> {
    PURGED_TABLES
        .iter()
        .map(|t| (t.to_string(), n))
        .chain([
            ("link_sessions:slack".to_string(), n),
            ("link_sessions:discord".to_string(), 1),
        ])
        .collect()
}

#[tokio::test]
async fn removed_workspaces_are_purged_after_30_days_and_only_those() {
    let db = memory_db().await;
    seed_removed(&db, "T0000000401", "removed", Some(NOW - 31 * DAY)).await;
    seed_removed(&db, "T0000000402", "removed", Some(NOW - 29 * DAY)).await;
    seed_removed(&db, "T0000000403", "active", None).await;
    assert_eq!(purge_removed_workspaces(&db, NOW).await.unwrap(), 1);
    assert_eq!(rows_for(&db, "T0000000401").await, all_rows(0));
    assert_eq!(rows_for(&db, "T0000000402").await, all_rows(1));
    assert_eq!(rows_for(&db, "T0000000403").await, all_rows(1));
    let audits: Vec<(i64, String, String, String)> =
        sqlx::query_as("SELECT at, actor, action, subject FROM audit ORDER BY id")
            .fetch_all(&db)
            .await
            .unwrap();
    assert_eq!(
        audits,
        vec![(
            NOW,
            "purge".into(),
            "workspace.deleted".into(),
            "T0000000401".into()
        )]
    );
    assert_eq!(purge_removed_workspaces(&db, NOW).await.unwrap(), 0);
    // Exactly 30 days is not yet more than 30 days.
    assert_eq!(purge_removed_workspaces(&db, NOW + DAY).await.unwrap(), 0);
    assert_eq!(
        purge_removed_workspaces(&db, NOW + DAY + 1).await.unwrap(),
        1
    );
    assert_eq!(rows_for(&db, "T0000000402").await, all_rows(0));
}

#[tokio::test]
async fn the_daily_job_purges_removed_workspaces() {
    let h = harness().await;
    seed_removed(&h.db, "T0000000501", "removed", Some(NOW - 40 * DAY)).await;
    seed_removed(&h.db, "T0000000502", "active", None).await;
    let job = daily_job(h.slack.clone());
    job(NOW).await;
    assert_eq!(rows_for(&h.db, "T0000000501").await, all_rows(0));
    assert_eq!(rows_for(&h.db, "T0000000502").await, all_rows(1));
    assert!(h.fake.calls().is_empty(), "the purge calls no Slack API");
}

// ---------------------------------------------------------------------------------------------------------------
// Logs: ids and outcomes only (slack-cards.test.ts:359, slack-people.test.ts:667)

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
async fn logs_hold_ids_and_outcomes_never_payload_text_or_tokens() {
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
    follow(&h, T1, REPO_ID, &[(RouteKind::Activity, "C1-A")]).await;
    follow(&h, T2, REPO_ID, &[(RouteKind::Activity, "C2-A")]).await;
    link(&h, T1, "U0REVIEW01", "Arsh1a", Some(ARSH), Notify::Mention).await;
    link(&h, T2, "U0REVIEW02", "Arsh1a", Some(ARSH), Notify::Dm).await;
    h.fake
        .respond(|c, n| match c.args.get("channel").map(String::as_str) {
            Some("C1-A") => refused("channel_not_found"),
            _ if c.method == "conversations.open" => refused("user_disabled"),
            _ => default_reply(c, n),
        });
    webhook(
        &h,
        "route-pr-review-requested-user",
        "delivery-pr-review-requested-user",
    )
    .await;
    flush(&h).await;
    assert!(!h.fake.calls().is_empty());
    let text = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    for wanted in [
        "channel_not_found",
        "user_disabled",
        T1,
        T2,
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
        "U0REVIEW01",
        "U0REVIEW02",
        BOT_TOKEN,
        "xoxb",
        "attachments",
        "\"blocks\"",
        "mrkdwn",
        "<@",
        &master_key(),
    ] {
        assert!(!text.contains(secret_text), "{secret_text:?} in logs");
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Wiring with the Discord row: server::with_slack over server::integrations.
mod wiring {
    use super::*;
    use gitnotify::discord::client::{Discord, DiscordConfig};
    use gitnotify::server::{integrations, start_with, with_slack};

    async fn wired() -> (H, Discord) {
        let db = memory_db().await;
        let (clock, manual) = Clock::manual(NOW);
        let fake = Fake::start().await;
        let slack = Slack::new(
            db.clone(),
            clock.clone(),
            config(&fake, Duration::from_secs(5)),
        );
        // Discord points at the same fake: with no server seeded it is never called.
        let discord = Discord::new(
            db.clone(),
            clock.clone(),
            DiscordConfig {
                api_base: format!("{}/discord", fake.base),
                bot_token: Some("fake-discord-token".into()),
                application_id: Some("app-1".into()),
                master_key: Some(master_key()),
                interactive: false,
                timeout: Duration::from_secs(5),
            },
        );
        let services = start_with(
            db.clone(),
            clock.clone(),
            with_slack(integrations(discord.clone()), slack.clone()),
        )
        .await
        .unwrap();
        let app = router(AppState::new(
            db.clone(),
            clock,
            services.queue.clone(),
            Some(SECRET.into()),
        ));
        settle().await;
        (
            H {
                db,
                manual,
                app,
                services,
                fake,
                slack,
            },
            discord,
        )
    }

    #[tokio::test]
    async fn cards_and_intents_reach_slack_through_the_wired_server() {
        let (h, _discord) = wired().await;
        seed_settings(&h.db).await;
        follow(&h, T1, REPO_ID, &[(RouteKind::Activity, "C1-A")]).await;
        link(&h, T1, "U0WIRED001", "Arsh1a", Some(ARSH), Notify::Mention).await;
        webhook(
            &h,
            "route-pr-review-requested-user",
            "delivery-pr-review-requested-user",
        )
        .await;
        flush(&h).await;
        let posts = h.fake.posts();
        assert_eq!(posts.len(), 2, "the PR card and the mention");
        assert_eq!(
            posts.iter().filter(|c| c.args.contains_key("text")).count(),
            1
        );
        assert!(
            h.fake
                .calls()
                .iter()
                .all(|c| !c.method.starts_with("discord"))
        );
        assert_calls_safe(&h.fake.calls(), &["U0WIRED001"]);
    }

    #[tokio::test]
    async fn the_daily_cron_purges_removed_workspaces_next_to_the_other_jobs() {
        let (h, _discord) = wired().await;
        seed_removed(&h.db, "T0000000601", "removed", Some(NOW - 40 * DAY)).await;
        // NOW is 12:00 UTC: the next daily fire is 03:17 the day after.
        h.manual.advance(15 * 60 * 60 * 1000 + 17 * 60 * 1000 - 1);
        settle().await;
        assert_eq!(rows_for(&h.db, "T0000000601").await, all_rows(1));
        h.manual.advance(1);
        eventually("the removed workspace is purged", || async {
            count(
                &h.db,
                "SELECT COUNT(*) FROM slack_workspaces WHERE team_id = 'T0000000601'",
            )
            .await
                == 0
        })
        .await;
        assert_eq!(rows_for(&h.db, "T0000000601").await, all_rows(0));
    }
}
