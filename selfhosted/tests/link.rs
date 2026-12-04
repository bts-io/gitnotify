//! The GitHub sign-in web flow every platform shares, and GitHub revocation and access changes on each platform,
//! through the axum router against a local GitHub mock (cloud/src/shared/link.ts, page.ts, picker.ts,
//! self-revokes.ts, links.ts, discord/connect.ts, slack/connect.ts, telegram/connect.ts, index.ts:86 to 104,
//! and the tests in cloud/tests/integration/connect.test.ts, slack-connect.test.ts, telegram-connect.test.ts,
//! self-revokes.test.ts, people.test.ts, slack-people.test.ts and telegram-people.test.ts).
mod support;

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request as AxumRequest;
use axum::http::{Request, StatusCode};
use gitnotify::github::{GitHub, GitHubUser, ProvenRepo};
use gitnotify::runtime::clock::{Clock, ManualClock};
use gitnotify::runtime::queue::Queue;
use gitnotify::server::{AppState, access_hooks, router};
use gitnotify::shared::connect::Links;
use gitnotify::shared::link::{
    LINK_COOKIE, LINK_TTL_MS, Platform, Purpose, create_link_session, is_nonce, link_platform,
    link_purpose, live_link_session, new_nonce, prove_link_session, use_link_session,
};
use gitnotify::shared::page::{encode_uri_component, esc};
use gitnotify::shared::picker::REPO_PICKER;
use gitnotify::shared::self_revokes::{SELF_REVOKE_WINDOW_MS, is_self_revoke, note_self_revoke};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use sqlx::{Row, SqlitePool};
use support::{NOW, memory_db};
use tower::ServiceExt;

const BASE: &str = "https://api.gitnotify.app";
const CLIENT_ID: &str = "Iv-test-client";
const SLUG: &str = "gitnotify test";
const GH_ID: i64 = 78_293_294;
const GH_LOGIN: &str = "h1n054ur";
const GUILD: &str = "700000000000000007";
const TEAM: &str = "TWEBFLOW01";
const CHAT: i64 = -1_001_000_002_101;
const CHAT_2: i64 = -1_001_000_002_102;
const HANI: i64 = 329_848_092;

/// Fake values made for this run only, so no real credential can appear in the repository.
struct Fakes {
    secret: String,
    webhook: String,
    token: String,
    code: String,
}

fn fakes() -> Fakes {
    let seed = format!(
        "{:x}{:x}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    Fakes {
        secret: format!("cs-{seed}"),
        webhook: format!("wh-{seed}"),
        token: format!("gho_{seed}"),
        code: format!("code{seed}"),
    }
}

// ── The GitHub mock ─────────────────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct Call {
    method: String,
    path: String,
    authorization: Option<String>,
    body: Value,
    /// The self-revoke marker of `GH_ID` when the call arrived.
    marker: Option<i64>,
}

#[derive(Clone)]
struct Answers {
    token: Option<String>,
    user_status: u16,
    installations_status: u16,
    repositories: Value,
}

struct Mock {
    url: url::Url,
    calls: Arc<Mutex<Vec<Call>>>,
    answers: Arc<Mutex<Answers>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The user administers repo 1 (installation 11) and only reads repo 2 (connect.test.ts:25).
fn default_repositories() -> Value {
    json!([
        {"id": 1, "full_name": "h1n054ur/admin-repo", "private": false, "permissions": {"admin": true}},
        {"id": 2, "full_name": "someone/read-only", "private": true, "permissions": {"admin": false, "pull": true}}
    ])
}

async fn mock(db: SqlitePool, token: &str) -> Mock {
    let calls: Arc<Mutex<Vec<Call>>> = Arc::default();
    let answers = Arc::new(Mutex::new(Answers {
        token: Some(token.to_string()),
        user_status: 200,
        installations_status: 200,
        repositories: default_repositories(),
    }));
    let (seen, given) = (calls.clone(), answers.clone());
    let app = Router::new().fallback(axum::routing::any(move |req: AxumRequest| {
        let (seen, given, db) = (seen.clone(), given.clone(), db.clone());
        async move {
            let (parts, body) = req.into_parts();
            let bytes = to_bytes(body, 64 * 1024).await.unwrap();
            let marker: Option<i64> =
                sqlx::query_scalar("SELECT at FROM self_revokes WHERE github_user_id = ?")
                    .bind(GH_ID)
                    .fetch_optional(&db)
                    .await
                    .unwrap_or(None);
            let path = parts.uri.to_string();
            seen.lock().unwrap().push(Call {
                method: parts.method.to_string(),
                path: path.clone(),
                authorization: parts
                    .headers
                    .get("authorization")
                    .map(|v| v.to_str().unwrap().to_string()),
                body: serde_json::from_slice(&bytes).unwrap_or_default(),
                marker,
            });
            let a = given.lock().unwrap().clone();
            let (status, body) = if path == "/login/oauth/access_token" {
                (
                    200,
                    a.token.map_or(
                        json!({"error": "bad_verification_code"}),
                        |t| json!({"access_token": t}),
                    ),
                )
            } else if path == "/user" {
                (a.user_status, json!({"id": GH_ID, "login": GH_LOGIN}))
            } else if path == "/user/installations?per_page=100" {
                (
                    a.installations_status,
                    json!({"installations": [{"id": 11}]}),
                )
            } else if path.starts_with("/user/installations/11/repositories") {
                (200, json!({"repositories": a.repositories}))
            } else if path.starts_with("/applications/") {
                (204, Value::Null)
            } else {
                (404, json!({}))
            };
            let body = if status == 204 {
                String::new()
            } else {
                body.to_string()
            };
            axum::response::Response::builder()
                .status(status)
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap()
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = url::Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Mock {
        url,
        calls,
        answers,
        task,
    }
}

impl Mock {
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
    fn paths(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .map(|c| format!("{} {}", c.method, c.path))
            .collect()
    }
    fn revokes(&self) -> Vec<Call> {
        self.calls()
            .into_iter()
            .filter(|c| c.method == "DELETE")
            .collect()
    }
    fn answer(&self, f: impl FnOnce(&mut Answers)) {
        f(&mut self.answers.lock().unwrap());
    }
}

// ── The harness ─────────────────────────────────────────────────────────────────────────────────────────────

struct Harness {
    db: SqlitePool,
    manual: ManualClock,
    app: Router,
    github: Mock,
    fakes: Fakes,
}

async fn harness_with(client_id: Option<&str>) -> Harness {
    let db = memory_db().await;
    let (clock, manual) = Clock::manual(NOW);
    let fakes = fakes();
    let github = mock(db.clone(), &fakes.token).await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let links = Links::new(
        GitHub::new(client, github.url.clone(), github.url.clone()),
        client_id.map(str::to_string),
        Some(fakes.secret.clone()),
        Some(BASE.to_string()),
        Some(SLUG.to_string()),
    );
    let queue = Queue::new(db.clone(), clock.clone());
    let app = router(
        AppState::new(
            db.clone(),
            clock.clone(),
            queue,
            Some(fakes.webhook.clone()),
        )
        .with_access(access_hooks(db.clone(), clock))
        .with_links(links),
    );
    Harness {
        db,
        manual,
        app,
        github,
        fakes,
    }
}

async fn harness() -> Harness {
    harness_with(Some(CLIENT_ID)).await
}

struct Resp {
    status: StatusCode,
    location: Option<String>,
    cookie: Option<String>,
    content_type: Option<String>,
    text: String,
}

async fn request(
    h: &Harness,
    method: &str,
    uri: &str,
    cookie: Option<&str>,
    form: Option<&str>,
) -> Resp {
    let mut b = Request::builder().method(method).uri(uri);
    if let Some(c) = cookie {
        b = b.header("cookie", format!("{LINK_COOKIE}={c}"));
    }
    let body = match form {
        Some(f) => {
            b = b.header("content-type", "application/x-www-form-urlencoded");
            Body::from(f.to_string())
        }
        None => Body::empty(),
    };
    let res = h.app.clone().oneshot(b.body(body).unwrap()).await.unwrap();
    let header = |name: &str| {
        res.headers()
            .get(name)
            .map(|v| v.to_str().unwrap().to_string())
    };
    let (status, location, cookie, content_type) = (
        res.status(),
        header("location"),
        header("set-cookie"),
        header("content-type"),
    );
    let bytes = to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
    Resp {
        status,
        location,
        cookie,
        content_type,
        text: String::from_utf8(bytes.to_vec()).unwrap(),
    }
}

async fn get(h: &Harness, uri: &str, cookie: Option<&str>) -> Resp {
    request(h, "GET", uri, cookie, None).await
}

async fn post(h: &Harness, uri: &str, cookie: Option<&str>, form: &str) -> Resp {
    request(h, "POST", uri, cookie, Some(form)).await
}

fn space(platform: Platform) -> String {
    match platform {
        Platform::Discord => GUILD.into(),
        Platform::Slack => TEAM.into(),
        Platform::Telegram => CHAT.to_string(),
    }
}

fn user(platform: Platform) -> String {
    match platform {
        Platform::Discord => "u-admin".into(),
        Platform::Slack => "UINSTWEB01".into(),
        Platform::Telegram => HANI.to_string(),
    }
}

fn name(platform: Platform) -> &'static str {
    match platform {
        Platform::Discord => "Discord",
        Platform::Slack => "Slack",
        Platform::Telegram => "Telegram",
    }
}

const PLATFORMS: [Platform; 3] = [Platform::Discord, Platform::Slack, Platform::Telegram];

async fn session(h: &Harness, platform: Platform, purpose: Purpose) -> String {
    create_link_session(
        &h.db,
        platform,
        &space(platform),
        &user(platform),
        purpose,
        h.manual.now(),
    )
    .await
    .unwrap()
}

fn callback_uri(h: &Harness, nonce: &str) -> String {
    format!("/oauth/github?code={}&state={nonce}", h.fakes.code)
}

/// The page a request answers with, exactly as page.ts builds it. Read from the Worker's source when this checkout
/// has it, so the two cannot drift.
fn page_of(title: &str, body: &str) -> Option<String> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../cloud/src/shared/page.ts");
    let source = std::fs::read_to_string(path).ok()?;
    let start = source.find("`<!doctype html>").unwrap() + 1;
    let end = source.find("</html>`").unwrap() + "</html>".len();
    Some(
        source[start..end]
            .replace("${esc(title)}", &esc(title))
            .replace("${body}", body),
    )
}

fn expired_body(platform: Platform, purpose: Purpose) -> String {
    let command = match purpose {
        Purpose::Connect => "connect",
        Purpose::Link => "link",
    };
    match platform {
        Platform::Discord => "<p>Links from <code>/github connect</code> last 10 minutes and work once. Run it again in Discord.</p>".into(),
        Platform::Slack => format!("<p>Links from <code>/gitnotify {command}</code> last 10 minutes and work once. Run it again in Slack.</p>"),
        Platform::Telegram => format!("<p>Links from <code>/{command}</code> last 10 minutes and work once. Run it again in your Telegram group.</p>"),
    }
}

fn mismatch_body(platform: Platform) -> String {
    format!(
        "<p>Open the link from {} again, in this browser.</p>",
        name(platform)
    )
}

fn assert_page(r: &Resp, status: StatusCode, title: &str, body: &str) {
    assert_eq!(r.status, status, "{}", r.text);
    assert_eq!(r.content_type.as_deref(), Some("text/html; charset=UTF-8"));
    if let Some(expected) = page_of(title, body) {
        assert_eq!(r.text, expected);
    } else {
        assert!(
            r.text
                .contains(&format!("<h1>{}</h1>{body}</main>", esc(title)))
        );
    }
}

fn row(id: i64, full_name: &str, private: bool, connected: bool) -> String {
    format!(
        "<label class=\"repo\" data-name=\"{}\"><input type=\"checkbox\" name=\"repo\" value=\"{id}\" {}>\n        <span>{}</span>{}{}</label>",
        esc(&full_name.to_lowercase()),
        if connected { "checked" } else { "" },
        esc(full_name),
        if private {
            "<small>private</small>"
        } else {
            ""
        },
        if connected {
            "<small>connected</small>"
        } else {
            ""
        },
    )
}

fn select_body(platform: Platform, nonce: &str, login: &str, rows: &[String]) -> String {
    let install = format!(
        "https://github.com/apps/{}/installations/new",
        encode_uri_component(SLUG)
    );
    let inner = if rows.is_empty() {
        "<p>None yet.</p>".to_string()
    } else {
        format!(
            "<form method=\"post\" action=\"{}/connect/{}\">\n     <div class=\"bar\" id=\"bar\" hidden><input type=\"search\" id=\"q\" placeholder=\"Search {} repositories\" autocomplete=\"off\" aria-label=\"Search repositories\"><span class=\"muted\" id=\"count\"></span></div>\n     <div id=\"list\">{}</div><p class=\"muted\" id=\"none\" hidden>No repository matches.</p>\n     <div class=\"submit\"><button type=\"submit\">Connect selected</button></div></form>{REPO_PICKER}",
            platform.prefix(),
            esc(nonce),
            rows.len(),
            rows.join("")
        )
    };
    format!(
        "<p>Signed in as <strong>{}</strong>. These are the repositories GitNotify is installed on <em>and</em> you administer.</p>\n     {inner}\n     <p class=\"muted\">Missing one? <a href=\"{}\">Install GitNotify on another account or repository</a>, then you'll come back here.</p>",
        esc(login),
        esc(&install)
    )
}

fn connected_body(platform: Platform, names: &[&str]) -> String {
    let list = if names.is_empty() {
        String::new()
    } else {
        format!(
            "<ul>{}</ul>",
            names
                .iter()
                .map(|n| format!("<li>{}</li>", esc(n)))
                .collect::<String>()
        )
    };
    let footer = match platform {
        Platform::Discord => {
            "\n     <p>Back in Discord, <code>/gitnotify status</code> lists connected repositories. Creating their channels comes with <code>/setup</code>.</p>"
        }
        Platform::Slack => {
            "\n     <p>Back in Slack, <code>/gitnotify status</code> lists connected repositories. Creating their channels comes with <code>/gitnotify setup</code>.</p>"
        }
        Platform::Telegram => {
            "\n     <p>Back in Telegram, <code>/status</code> lists connected repositories. <code>/setup</code> creates their topics.</p>"
        }
    };
    format!("{list}{footer}")
}

fn linked_body(platform: Platform, login: &str, notify: &str) -> String {
    let login = esc(login);
    match platform {
        Platform::Discord => {
            let how = match notify {
                "dm" => "DM you",
                "off" => "not notify you",
                _ => "mention you in the repository's channel",
            };
            format!(
                "<p>You're linked as <strong>{login}</strong> in this server. GitNotify will {how} about reviews you're asked for, reviews of your pull requests, and incidents you own.</p>\n       <p class=\"muted\">Change it in Discord with <code>/notify</code>. <code>/forget-me</code> removes the link.</p>"
            )
        }
        Platform::Slack => {
            let how = match notify {
                "dm" => "DM you",
                "off" => "not notify you",
                _ => "mention you in the repository's channel",
            };
            format!(
                "<p>You're linked as <strong>{login}</strong> in this workspace. GitNotify will {how} about reviews you're asked for, reviews of your pull requests, and incidents you own.</p>\n        <p class=\"muted\">Change it in Slack with <code>/gitnotify notify</code>. <code>/gitnotify forget-me</code> removes the link.</p>"
            )
        }
        Platform::Telegram => {
            let how = match notify {
                "dm" => "message you privately",
                "off" => "not notify you",
                _ => "mention you in the repository's topic",
            };
            format!(
                "<p>You're linked as <strong>{login}</strong> in this group. GitNotify will {how} about reviews you're asked for, reviews of your pull requests, and incidents you own.</p><p class=\"muted\">Change it in Telegram with <code>/notify</code>. <code>/forget_me</code> removes the link.</p>"
            )
        }
    }
}

fn cancelled_body(platform: Platform, purpose: Purpose) -> String {
    let command = match (platform, purpose) {
        (Platform::Discord, _) => "/github connect".to_string(),
        (Platform::Slack, Purpose::Link) => "/gitnotify link".into(),
        (Platform::Slack, Purpose::Connect) => "/gitnotify connect".into(),
        (Platform::Telegram, Purpose::Link) => "/link".into(),
        (Platform::Telegram, Purpose::Connect) => "/connect".into(),
    };
    format!("<p>GitHub didn't sign you in. Run <code>{command}</code> again to retry.</p>")
}

fn failed_body(platform: Platform, purpose: Purpose) -> String {
    let command = cancelled_body(platform, purpose);
    let command = command
        .split("<code>")
        .nth(1)
        .unwrap()
        .split("</code>")
        .next()
        .unwrap()
        .to_string();
    format!("<p>GitHub didn't accept the sign-in. Run <code>{command}</code> again.</p>")
}

/// The repositories a space has connected, as the connect tests read them.
async fn connected(h: &Harness, platform: Platform) -> Vec<Value> {
    let sql = match platform {
        Platform::Discord => {
            "SELECT repo_id, installation_id, full_name, connected_by_discord AS connected_by, connected_by_github FROM discord_guild_repos WHERE guild_id = ?"
        }
        Platform::Slack => {
            "SELECT repo_id, installation_id, full_name, connected_by_slack AS connected_by, connected_by_github FROM slack_workspace_repos WHERE team_id = ?"
        }
        Platform::Telegram => {
            "SELECT repo_id, installation_id, full_name, connected_by_telegram AS connected_by, connected_by_github FROM telegram_group_repos WHERE chat_id = CAST(? AS INTEGER)"
        }
    };
    sqlx::query(sql)
        .bind(space(platform))
        .fetch_all(&h.db)
        .await
        .unwrap()
        .iter()
        .map(|r| {
            let by = if platform == Platform::Telegram {
                r.get::<i64, _>("connected_by").to_string()
            } else {
                r.get::<String, _>("connected_by")
            };
            json!({
                "repo_id": r.get::<i64, _>("repo_id"),
                "installation_id": r.get::<i64, _>("installation_id"),
                "full_name": r.get::<String, _>("full_name"),
                "connected_by": by,
                "connected_by_github": r.get::<i64, _>("connected_by_github"),
            })
        })
        .collect()
}

/// The person linked for the session's user: (login, github id, notify).
async fn linked(h: &Harness, platform: Platform) -> Option<(String, Option<i64>, String)> {
    let sql = match platform {
        Platform::Discord => {
            "SELECT github_login, github_user_id, notify FROM discord_people WHERE guild_id = ? AND discord_user_id = ?"
        }
        Platform::Slack => {
            "SELECT github_login, github_user_id, notify FROM slack_people WHERE team_id = ? AND slack_user_id = ?"
        }
        Platform::Telegram => {
            "SELECT github_login, github_user_id, notify FROM telegram_people WHERE chat_id = CAST(? AS INTEGER) AND telegram_user_id = CAST(? AS INTEGER)"
        }
    };
    sqlx::query(sql)
        .bind(space(platform))
        .bind(user(platform))
        .fetch_optional(&h.db)
        .await
        .unwrap()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
}

async fn seed_person(h: &Harness, platform: Platform, login: &str, id: Option<i64>, notify: &str) {
    let sql = match platform {
        Platform::Discord => {
            "INSERT INTO discord_people (guild_id, discord_user_id, github_login, github_user_id, dm_opt_in, notify, created_at) VALUES (?, ?, ?, ?, 0, ?, 0)"
        }
        Platform::Slack => {
            "INSERT INTO slack_people (team_id, slack_user_id, github_login, github_user_id, notify, created_at) VALUES (?, ?, ?, ?, ?, 0)"
        }
        Platform::Telegram => {
            "INSERT INTO telegram_people (chat_id, telegram_user_id, github_login, github_user_id, notify, created_at) VALUES (CAST(? AS INTEGER), CAST(? AS INTEGER), ?, ?, ?, 0)"
        }
    };
    sqlx::query(sql)
        .bind(space(platform))
        .bind(user(platform))
        .bind(login)
        .bind(id)
        .bind(notify)
        .execute(&h.db)
        .await
        .unwrap();
}

async fn audits(h: &Harness, actor: &str, action: &str, subject: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM audit WHERE actor = ? AND action = ? AND subject = ?")
        .bind(actor)
        .bind(action)
        .bind(subject)
        .fetch_one(&h.db)
        .await
        .unwrap()
}

async fn used_at(h: &Harness, nonce: &str) -> Option<i64> {
    sqlx::query_scalar("SELECT used_at FROM link_sessions WHERE nonce = ?")
        .bind(nonce)
        .fetch_one(&h.db)
        .await
        .unwrap()
}

fn signature(secret: &str, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

async fn webhook(h: &Harness, event: &str, delivery: &str, payload: Value) -> (StatusCode, Value) {
    let body = serde_json::to_vec(&payload).unwrap();
    let req = Request::builder()
        .method("POST")
        .uri("/github")
        .header("content-type", "application/json")
        .header("x-github-event", event)
        .header("x-github-delivery", delivery)
        .header("x-hub-signature-256", signature(&h.fakes.webhook, &body))
        .body(Body::from(body))
        .unwrap();
    let res = h.app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = to_bytes(res.into_body(), 64 * 1024).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

// ── Pages and link sessions ─────────────────────────────────────────────────────────────────────────────────

#[test]
fn esc_and_uri_encoding_match_the_worker() {
    assert_eq!(esc(r#"a&b<c>d"e'f"#), "a&amp;b&lt;c&gt;d&quot;e&#39;f");
    assert_eq!(esc("plain/repo-1"), "plain/repo-1");
    assert_eq!(
        encode_uri_component("gitnotify test/é!~*'()_.-"),
        "gitnotify%20test%2F%C3%A9!~*'()_.-"
    );
}

#[test]
fn the_picker_script_is_the_workers() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../cloud/src/shared/picker.ts");
    if let Ok(source) = std::fs::read_to_string(path) {
        let start = source.find("REPO_PICKER = `").unwrap() + "REPO_PICKER = `".len();
        let end = source.rfind("`;").unwrap();
        assert_eq!(REPO_PICKER, source[start..end].replace("\\\\", "\\"));
    }
    assert!(REPO_PICKER.starts_with("<script>\n(() => {\n"));
    assert!(REPO_PICKER.contains(r#".replace(/\s+/g, "")"#));
    assert!(REPO_PICKER.ends_with("})();\n</script>"));
}

#[tokio::test]
async fn link_sessions_are_platform_neutral_single_use_and_last_ten_minutes() {
    let db = memory_db().await;
    let a = new_nonce();
    assert!(is_nonce(&a), "{a}");
    assert_ne!(a, new_nonce());
    for bad in [
        "",
        "not-a-real-link",
        &"a".repeat(42),
        &"a".repeat(44),
        &format!("{}=", "a".repeat(42)),
        &format!("{}+", "a".repeat(42)),
    ] {
        assert!(!is_nonce(bad), "{bad}");
    }
    assert_eq!(Platform::parse("discord"), Some(Platform::Discord));
    assert_eq!(Platform::parse("Slack"), None);
    assert_eq!(Platform::Telegram.connect_path("n"), "/telegram/connect/n");
    assert_eq!(Platform::Discord.connect_path("n"), "/connect/n");

    let nonce = create_link_session(&db, Platform::Slack, TEAM, "U1", Purpose::Link, NOW)
        .await
        .unwrap();
    assert!(is_nonce(&nonce));
    let row = sqlx::query("SELECT platform, space_id, user_id, purpose, created_at, expires_at, used_at, github_user_id, github_login, proven FROM link_sessions WHERE nonce = ?")
        .bind(&nonce)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(row.get::<String, _>(0), "slack");
    assert_eq!(row.get::<String, _>(1), TEAM);
    assert_eq!(row.get::<String, _>(2), "U1");
    assert_eq!(row.get::<String, _>(3), "link");
    assert_eq!(row.get::<i64, _>(4), NOW);
    assert_eq!(row.get::<i64, _>(5), NOW + LINK_TTL_MS);
    assert_eq!(row.get::<Option<i64>, _>(6), None);

    let live = live_link_session(&db, &nonce, NOW + LINK_TTL_MS - 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            live.platform,
            live.space_id.as_str(),
            live.user_id.as_str(),
            live.purpose,
            live.expires_at
        ),
        (
            Platform::Slack,
            TEAM,
            "U1",
            Purpose::Link,
            NOW + LINK_TTL_MS
        )
    );
    assert_eq!(
        (live.github_user_id, live.github_login, live.proven),
        (None, None, None)
    );
    assert_eq!(
        live_link_session(&db, &nonce, NOW + LINK_TTL_MS)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        live_link_session(&db, "not-a-real-link", NOW)
            .await
            .unwrap(),
        None
    );

    let proven = vec![ProvenRepo {
        repo_id: 1,
        full_name: "o/r".into(),
        installation_id: 11,
        private: true,
    }];
    let gh = GitHubUser {
        id: GH_ID as u64,
        login: GH_LOGIN.into(),
    };
    prove_link_session(&db, &nonce, &gh, &proven).await.unwrap();
    let stored: String = sqlx::query_scalar("SELECT proven FROM link_sessions WHERE nonce = ?")
        .bind(&nonce)
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(
        stored,
        r#"[{"repoId":1,"fullName":"o/r","installationId":11,"private":true}]"#
    );
    let live = live_link_session(&db, &nonce, NOW).await.unwrap().unwrap();
    assert_eq!(live.github_user_id, Some(GH_ID));
    assert_eq!(live.github_login.as_deref(), Some(GH_LOGIN));
    assert_eq!(live.proven, Some(proven.clone()));

    assert!(use_link_session(&db, &nonce, NOW + 5).await.unwrap());
    assert!(!use_link_session(&db, &nonce, NOW + 6).await.unwrap());
    assert_eq!(live_link_session(&db, &nonce, NOW).await.unwrap(), None);
    // A used link can no longer be proven.
    prove_link_session(
        &db,
        &nonce,
        &GitHubUser {
            id: 1,
            login: "other".into(),
        },
        &[],
    )
    .await
    .unwrap();
    let login: String =
        sqlx::query_scalar("SELECT github_login FROM link_sessions WHERE nonce = ?")
            .bind(&nonce)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(login, GH_LOGIN);

    // Wording lookups see used and expired links, by platform.
    assert_eq!(
        link_platform(&db, &nonce).await.unwrap(),
        Some(Platform::Slack)
    );
    assert_eq!(link_platform(&db, "short").await.unwrap(), None);
    assert_eq!(
        link_purpose(&db, &nonce, Platform::Slack).await.unwrap(),
        Some(Purpose::Link)
    );
    assert_eq!(
        link_purpose(&db, &nonce, Platform::Telegram).await.unwrap(),
        None
    );
    // A stored purpose other than `link` reads as connect (link.ts:79).
    sqlx::query("UPDATE link_sessions SET purpose = 'other', used_at = NULL WHERE nonce = ?")
        .bind(&nonce)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(
        live_link_session(&db, &nonce, NOW)
            .await
            .unwrap()
            .unwrap()
            .purpose,
        Purpose::Connect
    );
}

#[tokio::test]
async fn self_revoke_markers_include_120_seconds_and_prune_old_rows() {
    let db = memory_db().await;
    let now = 1_000_000;
    note_self_revoke(&db, 555, now).await;
    assert!(
        is_self_revoke(&db, 555, now + SELF_REVOKE_WINDOW_MS)
            .await
            .unwrap()
    );
    assert!(
        !is_self_revoke(&db, 555, now + SELF_REVOKE_WINDOW_MS + 1)
            .await
            .unwrap()
    );
    assert!(!is_self_revoke(&db, 556, now).await.unwrap());

    let now = NOW;
    note_self_revoke(&db, 556, now - SELF_REVOKE_WINDOW_MS - 1).await;
    note_self_revoke(&db, 555, now - SELF_REVOKE_WINDOW_MS).await;
    note_self_revoke(&db, 555, now).await;
    let at: i64 = sqlx::query_scalar("SELECT at FROM self_revokes WHERE github_user_id = 555")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(at, now);
    let old: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM self_revokes WHERE github_user_id = 556")
            .fetch_optional(&db)
            .await
            .unwrap();
    assert_eq!(old, None);
    // A failed write is swallowed (the table is gone here).
    sqlx::query("DROP TABLE self_revokes")
        .execute(&db)
        .await
        .unwrap();
    note_self_revoke(&db, 555, now).await;
}

// ── The web flow on each platform ───────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_connect_flow_proves_admin_offers_and_saves_only_proven_repositories_and_revokes_the_token()
 {
    for platform in PLATFORMS {
        let h = harness().await;
        let prefix = platform.prefix();
        let nonce = session(&h, platform, Purpose::Connect).await;

        let start = get(&h, &format!("{prefix}/connect/{nonce}"), None).await;
        assert_eq!(start.status, StatusCode::FOUND, "{platform:?}");
        assert_eq!(
            start.cookie.as_deref(),
            Some(
                format!("gn_link={nonce}; Max-Age=600; Path=/; HttpOnly; Secure; SameSite=Lax")
                    .as_str()
            )
        );
        assert_eq!(start.text, "");
        let to = url::Url::parse(start.location.as_deref().unwrap()).unwrap();
        assert_eq!(to.path(), "/login/oauth/authorize");
        assert_eq!(to.origin(), h.github.url.origin());
        assert_eq!(
            to.query_pairs().into_owned().collect::<Vec<_>>(),
            vec![
                ("client_id".into(), CLIENT_ID.into()),
                ("redirect_uri".into(), format!("{BASE}/oauth/github")),
                ("state".into(), nonce.clone()),
            ]
        );
        assert!(h.github.calls().is_empty());

        let back = get(&h, &callback_uri(&h, &nonce), Some(&nonce)).await;
        assert_eq!(back.status, StatusCode::FOUND, "{}", back.text);
        assert_eq!(
            back.location.as_deref(),
            Some(format!("{prefix}/connect/{nonce}/select").as_str())
        );
        assert_eq!(
            h.github.paths(),
            vec![
                "POST /login/oauth/access_token".to_string(),
                "GET /user".into(),
                "GET /user/installations?per_page=100".into(),
                "GET /user/installations/11/repositories?per_page=100&page=1".into(),
                format!("DELETE /applications/{CLIENT_ID}/token"),
            ]
        );
        let exchange = &h.github.calls()[0];
        assert_eq!(exchange.body["code"], json!(h.fakes.code));
        assert_eq!(
            exchange.body["redirect_uri"],
            json!(format!("{BASE}/oauth/github"))
        );
        let revoke = &h.github.revokes()[0];
        assert_eq!(revoke.body, json!({"access_token": h.fakes.token}));
        assert!(
            revoke
                .authorization
                .as_deref()
                .unwrap()
                .starts_with("Basic ")
        );
        // The self-revoke marker is written before the token is revoked.
        assert_eq!(revoke.marker, Some(NOW));

        let select = get(
            &h,
            &format!("{prefix}/connect/{nonce}/select"),
            Some(&nonce),
        )
        .await;
        assert_page(
            &select,
            StatusCode::OK,
            "Choose repositories",
            &select_body(
                platform,
                &nonce,
                GH_LOGIN,
                &[row(1, "h1n054ur/admin-repo", false, false)],
            ),
        );
        assert!(!select.text.contains("someone/read-only"));

        // A forged form adds repo 2 (not administered) and 999 (not seen): both ignored.
        h.manual.advance(1000);
        let save = post(
            &h,
            &format!("{prefix}/connect/{nonce}"),
            Some(&nonce),
            "repo=1&repo=2&repo=999",
        )
        .await;
        assert_page(
            &save,
            StatusCode::OK,
            "Connected",
            &connected_body(platform, &["h1n054ur/admin-repo"]),
        );
        assert_eq!(
            connected(&h, platform).await,
            vec![
                json!({"repo_id": 1, "installation_id": 11, "full_name": "h1n054ur/admin-repo", "connected_by": user(platform), "connected_by_github": GH_ID})
            ]
        );
        let actor = format!("{}:{}", platform.as_str(), user(platform));
        assert_eq!(
            audits(
                &h,
                &actor,
                "repo.connect",
                &format!("{}:1", space(platform))
            )
            .await,
            1
        );
        assert_eq!(used_at(&h, &nonce).await, Some(NOW + 1000));

        // Single use: every page of the flow now answers 410.
        for r in [
            get(&h, &format!("{prefix}/connect/{nonce}"), None).await,
            get(
                &h,
                &format!("{prefix}/connect/{nonce}/select"),
                Some(&nonce),
            )
            .await,
            post(
                &h,
                &format!("{prefix}/connect/{nonce}"),
                Some(&nonce),
                "repo=1",
            )
            .await,
        ] {
            assert_page(
                &r,
                StatusCode::GONE,
                "This link has expired",
                &expired_body(platform, Purpose::Connect),
            );
        }
        // Only this platform's table holds the repository.
        for other in PLATFORMS.into_iter().filter(|p| *p != platform) {
            let table = match other {
                Platform::Discord => "discord_guild_repos",
                Platform::Slack => "slack_workspace_repos",
                Platform::Telegram => "telegram_group_repos",
            };
            let n: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
                .fetch_one(&h.db)
                .await
                .unwrap();
            assert_eq!(n, 0, "{platform:?} wrote {table}");
        }
    }
}

#[tokio::test]
async fn connecting_again_updates_the_row_and_nothing_picked_connects_nothing() {
    for platform in PLATFORMS {
        let h = harness().await;
        let prefix = platform.prefix();
        for (round, form) in ["repo=1", "repo=1", "other=1"].into_iter().enumerate() {
            let nonce = session(&h, platform, Purpose::Connect).await;
            get(&h, &callback_uri(&h, &nonce), Some(&nonce)).await;
            let saved = post(&h, &format!("{prefix}/connect/{nonce}"), Some(&nonce), form).await;
            if round == 2 {
                assert_page(
                    &saved,
                    StatusCode::OK,
                    "Nothing connected",
                    &connected_body(platform, &[]),
                );
            }
        }
        assert_eq!(connected(&h, platform).await.len(), 1, "{platform:?}");
    }
}

#[tokio::test]
async fn the_link_flow_stores_the_person_keeps_their_choice_and_reads_no_repository() {
    for platform in PLATFORMS {
        let h = harness().await;
        let nonce = session(&h, platform, Purpose::Link).await;
        let back = get(&h, &callback_uri(&h, &nonce), Some(&nonce)).await;
        assert_page(
            &back,
            StatusCode::OK,
            "Linked",
            &linked_body(platform, GH_LOGIN, "mention"),
        );
        assert_eq!(
            linked(&h, platform).await,
            Some((GH_LOGIN.into(), Some(GH_ID), "mention".into()))
        );
        assert_eq!(
            h.github.paths(),
            vec![
                "POST /login/oauth/access_token".to_string(),
                "GET /user".into(),
                format!("DELETE /applications/{CLIENT_ID}/token"),
            ],
            "{platform:?}"
        );
        assert_eq!(h.github.revokes()[0].marker, Some(NOW));
        let actor = format!("{}:{}", platform.as_str(), user(platform));
        assert_eq!(
            audits(
                &h,
                &actor,
                "person.link",
                &format!("{}:{GH_ID}", space(platform))
            )
            .await,
            1
        );
        assert!(used_at(&h, &nonce).await.is_some());
        // The link is used: the callback cannot run twice.
        let again = get(&h, &callback_uri(&h, &nonce), Some(&nonce)).await;
        assert_page(
            &again,
            StatusCode::GONE,
            "This link has expired",
            &expired_body(platform, Purpose::Link),
        );
    }
    // Linking again keeps a chosen notify.
    for (platform, notify) in [
        (Platform::Discord, "dm"),
        (Platform::Slack, "off"),
        (Platform::Telegram, "dm"),
    ] {
        let h = harness().await;
        seed_person(&h, platform, "old-login", None, notify).await;
        let nonce = session(&h, platform, Purpose::Link).await;
        let back = get(&h, &callback_uri(&h, &nonce), Some(&nonce)).await;
        assert_page(
            &back,
            StatusCode::OK,
            "Linked",
            &linked_body(platform, GH_LOGIN, notify),
        );
        assert_eq!(
            linked(&h, platform).await,
            Some((GH_LOGIN.into(), Some(GH_ID), notify.into()))
        );
    }
}

#[tokio::test]
async fn a_forged_or_missing_state_is_refused_before_github_is_called() {
    for platform in PLATFORMS {
        let h = harness().await;
        let prefix = platform.prefix();
        let nonce = session(&h, platform, Purpose::Connect).await;
        let other = session(&h, platform, Purpose::Connect).await;
        for (uri, cookie) in [
            (callback_uri(&h, &nonce), Some(other.as_str())),
            (callback_uri(&h, &nonce), None),
            (callback_uri(&h, &nonce), Some("x".repeat(43).as_str())),
        ] {
            let r = get(&h, &uri, cookie).await;
            assert_page(
                &r,
                StatusCode::BAD_REQUEST,
                "Link mismatch",
                &mismatch_body(platform),
            );
        }
        assert!(h.github.calls().is_empty(), "{platform:?}");
        // No state at all: Discord's wording, as the Worker falls through to Discord's callback.
        let r = get(
            &h,
            &format!("/oauth/github?code={}", h.fakes.code),
            Some(""),
        )
        .await;
        assert_page(
            &r,
            StatusCode::BAD_REQUEST,
            "Link mismatch",
            &mismatch_body(Platform::Discord),
        );

        get(&h, &callback_uri(&h, &nonce), Some(&nonce)).await;
        for r in [
            get(
                &h,
                &format!("{prefix}/connect/{nonce}/select"),
                Some(&other),
            )
            .await,
            get(&h, &format!("{prefix}/connect/{nonce}/select"), None).await,
            post(
                &h,
                &format!("{prefix}/connect/{nonce}"),
                Some(&other),
                "repo=1",
            )
            .await,
        ] {
            assert_page(
                &r,
                StatusCode::BAD_REQUEST,
                "Link mismatch",
                &mismatch_body(platform),
            );
        }
        assert!(connected(&h, platform).await.is_empty());
    }
}

#[tokio::test]
async fn expired_unknown_and_other_platforms_links_are_refused() {
    for platform in PLATFORMS {
        let h = harness().await;
        let prefix = platform.prefix();
        let unknown = get(&h, &format!("{prefix}/connect/not-a-real-link"), None).await;
        assert_page(
            &unknown,
            StatusCode::GONE,
            "This link has expired",
            &expired_body(platform, Purpose::Connect),
        );
        let nonce = session(&h, platform, Purpose::Link).await;
        h.manual.advance(LINK_TTL_MS);
        let expired = get(&h, &format!("{prefix}/connect/{nonce}"), None).await;
        // Slack and Telegram name the command the expired link came from.
        assert_page(
            &expired,
            StatusCode::GONE,
            "This link has expired",
            &expired_body(platform, Purpose::Link),
        );
        assert!(expired.cookie.is_none());
        let back = get(&h, &callback_uri(&h, &nonce), Some(&nonce)).await;
        assert_eq!(back.status, StatusCode::GONE);
        assert!(h.github.calls().is_empty());
    }
    // Each platform's pages serve only its own links, even once proven through the shared callback.
    let h = harness().await;
    let nonces: Vec<(Platform, String)> = {
        let mut v = Vec::new();
        for p in PLATFORMS {
            v.push((p, session(&h, p, Purpose::Connect).await));
        }
        v
    };
    for (owner, nonce) in &nonces {
        let back = get(&h, &callback_uri(&h, nonce), Some(nonce)).await;
        assert_eq!(
            back.location.as_deref(),
            Some(format!("{}/connect/{nonce}/select", owner.prefix()).as_str())
        );
        for page in PLATFORMS.into_iter().filter(|p| p != owner) {
            let prefix = page.prefix();
            for r in [
                get(&h, &format!("{prefix}/connect/{nonce}"), None).await,
                get(&h, &format!("{prefix}/connect/{nonce}/select"), Some(nonce)).await,
                post(
                    &h,
                    &format!("{prefix}/connect/{nonce}"),
                    Some(nonce),
                    "repo=1",
                )
                .await,
            ] {
                assert_eq!(
                    r.status,
                    StatusCode::GONE,
                    "{owner:?} link on {page:?} pages"
                );
                assert!(
                    !r.text
                        .contains(&format!("Run it again in {}", name(*owner)))
                        || page == *owner
                );
            }
        }
        assert!(connected(&h, *owner).await.is_empty());
    }
    // A Slack or Telegram link the Worker never made (a link purpose) has no picker.
    for platform in PLATFORMS {
        let nonce = session(&h, platform, Purpose::Link).await;
        let r = get(
            &h,
            &format!("{}/connect/{nonce}/select", platform.prefix()),
            Some(&nonce),
        )
        .await;
        assert_eq!(r.status, StatusCode::GONE);
    }
}

#[tokio::test]
async fn cancelled_failed_and_broken_sign_ins() {
    for platform in PLATFORMS {
        for purpose in [Purpose::Connect, Purpose::Link] {
            let h = harness().await;
            let nonce = session(&h, platform, purpose).await;
            let cancelled = get(&h, &format!("/oauth/github?state={nonce}"), Some(&nonce)).await;
            assert_page(
                &cancelled,
                StatusCode::BAD_REQUEST,
                "Sign-in cancelled",
                &cancelled_body(platform, purpose),
            );
            assert!(h.github.calls().is_empty());

            h.github.answer(|a| a.token = None);
            let failed = get(&h, &callback_uri(&h, &nonce), Some(&nonce)).await;
            assert_page(
                &failed,
                StatusCode::BAD_GATEWAY,
                "GitHub sign-in failed",
                &failed_body(platform, purpose),
            );
            assert_eq!(
                h.github.paths(),
                vec!["POST /login/oauth/access_token".to_string()]
            );

            // GitHub cannot say who signed in: the token is still revoked, with no marker, and the link stays live.
            h.github.answer(|a| {
                a.token = Some(h.fakes.token.clone());
                a.user_status = 502;
            });
            let broken = get(&h, &callback_uri(&h, &nonce), Some(&nonce)).await;
            assert_eq!(broken.status, StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(broken.text, "Internal Server Error");
            let revokes = h.github.revokes();
            assert_eq!(revokes.len(), 1, "{platform:?} {purpose:?}");
            assert_eq!(revokes[0].marker, None);
            assert_eq!(used_at(&h, &nonce).await, None);
            assert_eq!(linked(&h, platform).await, None);
        }
        // Repository proof fails after the user is known: marker, then revoke, then 500.
        let h = harness().await;
        let nonce = session(&h, platform, Purpose::Connect).await;
        h.github.answer(|a| a.installations_status = 502);
        let broken = get(&h, &callback_uri(&h, &nonce), Some(&nonce)).await;
        assert_eq!(broken.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(h.github.revokes()[0].marker, Some(NOW));
        assert!(
            live_link_session(&h.db, &nonce, NOW)
                .await
                .unwrap()
                .unwrap()
                .proven
                .is_none()
        );
    }
}

#[tokio::test]
async fn sign_in_is_refused_until_the_github_app_is_configured() {
    let h = harness_with(None).await;
    for platform in PLATFORMS {
        let nonce = session(&h, platform, Purpose::Connect).await;
        let r = get(&h, &format!("{}/connect/{nonce}", platform.prefix()), None).await;
        assert_page(
            &r,
            StatusCode::SERVICE_UNAVAILABLE,
            "Not configured yet",
            "<p>GitHub sign-in isn't configured on this GitNotify yet.</p>",
        );
        assert!(r.cookie.is_none());
    }
}

#[tokio::test]
async fn the_picker_escapes_names_and_marks_repositories_already_connected() {
    let h = harness().await;
    h.github.answer(|a| {
        a.repositories = json!([
            {"id": 7, "full_name": "Acme/<b>&\"x'", "private": true, "permissions": {"admin": true}},
            {"id": 1, "full_name": "h1n054ur/Admin-Repo", "private": false, "permissions": {"admin": true}}
        ])
    });
    sqlx::query("INSERT INTO discord_guild_repos (guild_id, repo_id, installation_id, full_name, connected_by_discord, connected_by_github, created_at) VALUES (?, 1, 11, 'h1n054ur/Admin-Repo', 'u', 1, 0)")
        .bind(GUILD)
        .execute(&h.db)
        .await
        .unwrap();
    let nonce = session(&h, Platform::Discord, Purpose::Connect).await;
    get(&h, &callback_uri(&h, &nonce), Some(&nonce)).await;
    let select = get(&h, &format!("/connect/{nonce}/select"), Some(&nonce)).await;
    assert_page(
        &select,
        StatusCode::OK,
        "Choose repositories",
        &select_body(
            Platform::Discord,
            &nonce,
            GH_LOGIN,
            &[
                row(7, "Acme/<b>&\"x'", true, false),
                row(1, "h1n054ur/Admin-Repo", false, true),
            ],
        ),
    );
    assert!(
        select
            .text
            .contains("data-name=\"acme/&lt;b&gt;&amp;&quot;x&#39;\"")
    );
    assert!(!select.text.contains("<b>&"));
    assert!(
        select
            .text
            .contains("https://github.com/apps/gitnotify%20test/installations/new")
    );
    let saved = post(&h, &format!("/connect/{nonce}"), Some(&nonce), "repo=7").await;
    assert_page(
        &saved,
        StatusCode::OK,
        "Connected",
        &connected_body(Platform::Discord, &["Acme/<b>&\"x'"]),
    );

    // Nothing administered: "None yet." and no form.
    h.github.answer(|a| a.repositories = json!([]));
    let nonce = session(&h, Platform::Telegram, Purpose::Connect).await;
    get(&h, &callback_uri(&h, &nonce), Some(&nonce)).await;
    let empty = get(
        &h,
        &format!("/telegram/connect/{nonce}/select"),
        Some(&nonce),
    )
    .await;
    assert_page(
        &empty,
        StatusCode::OK,
        "Choose repositories",
        &select_body(Platform::Telegram, &nonce, GH_LOGIN, &[]),
    );
}

#[tokio::test]
async fn connect_installed_sends_each_platform_back() {
    let h = harness().await;
    for platform in PLATFORMS {
        let nonce = session(&h, platform, Purpose::Connect).await;
        let live = get(&h, "/connect/installed", Some(&nonce)).await;
        assert_eq!(live.status, StatusCode::FOUND);
        assert_eq!(
            live.location.as_deref(),
            Some(platform.connect_path(&nonce).as_str())
        );
        use_link_session(&h.db, &nonce, NOW).await.unwrap();
        let used = get(&h, "/connect/installed", Some(&nonce)).await;
        let body = match platform {
            Platform::Discord => {
                "<p>Return to Discord and run <code>/github connect</code> in your server to choose repositories.</p>"
            }
            Platform::Slack => {
                "<p>Return to Slack and run <code>/gitnotify connect</code> in your workspace to choose repositories.</p>"
            }
            Platform::Telegram => {
                "<p>Return to Telegram and run <code>/connect</code> in your group to choose repositories.</p>"
            }
        };
        assert_page(&used, StatusCode::OK, "GitNotify is installed", body);
    }
    let none = get(&h, "/connect/installed", None).await;
    assert_page(
        &none,
        StatusCode::OK,
        "GitNotify is installed",
        "<p>Return to Discord and run <code>/github connect</code> in your server to choose repositories.</p>",
    );
    // Other methods: POST is Discord's form post for the nonce `installed`, anything else is not found.
    let posted = post(&h, "/connect/installed", Some("installed"), "repo=1").await;
    assert_eq!(posted.status, StatusCode::GONE);
    let put = request(&h, "PUT", "/connect/installed", None, None).await;
    assert_eq!(put.status, StatusCode::NOT_FOUND);
    assert_eq!(put.text, r#"{"error":"not found"}"#);
    let put = request(&h, "PUT", "/oauth/github?state=x", None, None).await;
    assert_eq!(put.status, StatusCode::NOT_FOUND);
}

// ── GitHub revocation and access changes on each platform ───────────────────────────────────────────────────

async fn seed_all(h: &Harness) {
    for platform in PLATFORMS {
        seed_person(h, platform, GH_LOGIN, Some(GH_ID), "dm").await;
    }
    for (chat, user, login, id) in [
        (CHAT, 1, "Someone", None::<i64>),
        (CHAT_2, 2, "h1N054UR", None),
        (CHAT, 3, "renamed", Some(GH_ID)),
    ] {
        sqlx::query("INSERT INTO telegram_people (chat_id, telegram_user_id, github_login, github_user_id, notify, created_at) VALUES (?, ?, ?, ?, 'mention', 0)")
            .bind(chat)
            .bind(user)
            .bind(login)
            .bind(id)
            .execute(&h.db)
            .await
            .unwrap();
    }
    for user in [HANI, 1] {
        sqlx::query("INSERT INTO telegram_digests (chat_id, kind, telegram_user_id, via, tz, times, created_at, updated_at) VALUES (?, 'person', ?, 'dm', 'Etc/GMT-5', '[\"09:00\"]', 0, 0)")
            .bind(CHAT)
            .bind(user)
            .execute(&h.db)
            .await
            .unwrap();
    }
}

async fn count(h: &Harness, sql: &str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(&h.db).await.unwrap()
}

#[tokio::test]
async fn revoking_gitnotify_on_github_removes_the_person_on_every_platform() {
    let h = harness().await;
    seed_all(&h).await;
    let payload = json!({"action": "revoked", "sender": {"id": GH_ID, "login": GH_LOGIN}});
    let (status, body) = webhook(
        &h,
        "github_app_authorization",
        "d-revoke-1",
        payload.clone(),
    )
    .await;
    assert_eq!((status, body), (StatusCode::ACCEPTED, json!({"ok": true})));
    assert_eq!(count(&h, "SELECT count(*) FROM discord_people").await, 0);
    assert_eq!(count(&h, "SELECT count(*) FROM slack_people").await, 0);
    // By id, or by login (any case) only where no id is stored.
    let left: Vec<i64> = sqlx::query_scalar(
        "SELECT telegram_user_id FROM telegram_people ORDER BY telegram_user_id",
    )
    .fetch_all(&h.db)
    .await
    .unwrap();
    assert_eq!(left, vec![1]);
    let digests: Vec<i64> = sqlx::query_scalar("SELECT telegram_user_id FROM telegram_digests")
        .fetch_all(&h.db)
        .await
        .unwrap();
    assert_eq!(digests, vec![1]);
    assert_eq!(
        audits(&h, "github", "person.revoked", &GH_ID.to_string()).await,
        1
    );
}

#[tokio::test]
async fn a_self_revoke_inside_the_window_keeps_every_link() {
    for platform in PLATFORMS {
        for purpose in [Purpose::Link, Purpose::Connect] {
            let h = harness().await;
            if purpose == Purpose::Connect {
                seed_person(&h, platform, GH_LOGIN, Some(GH_ID), "dm").await;
            }
            let nonce = session(&h, platform, purpose).await;
            get(&h, &callback_uri(&h, &nonce), Some(&nonce)).await;
            let payload = json!({"action": "revoked", "sender": {"id": GH_ID, "login": GH_LOGIN}});
            h.manual.advance(SELF_REVOKE_WINDOW_MS);
            for delivery in ["d-self-1", "d-self-2"] {
                assert_eq!(
                    webhook(&h, "github_app_authorization", delivery, payload.clone())
                        .await
                        .0,
                    StatusCode::ACCEPTED
                );
                assert_eq!(
                    linked(&h, platform).await.map(|p| p.1),
                    Some(Some(GH_ID)),
                    "{platform:?} {purpose:?}"
                );
            }
            h.manual.advance(1);
            webhook(&h, "github_app_authorization", "d-self-3", payload).await;
            assert_eq!(linked(&h, platform).await, None);
        }
    }
}

async fn seed_routes(h: &Harness) {
    let stmts = [
        "INSERT INTO discord_guild_repos (guild_id, repo_id, installation_id, full_name, connected_by_discord, connected_by_github, created_at) VALUES ('G1', 1, 42, 'o/one', 'u', 1, 0), ('G2', 1, 42, 'o/one', 'u', 1, 0), ('G1', 2, 42, 'o/two', 'u', 1, 0), ('G1', 3, 43, 'o/three', 'u', 1, 0)",
        "INSERT INTO discord_routes (guild_id, repo_id, kind, channel_id, created_at) VALUES ('G1', 1, 'activity', 'c1', 0), ('G1', 2, 'activity', 'c2', 0), ('G1', 3, 'activity', 'c3', 0)",
        "INSERT INTO slack_workspace_repos (team_id, repo_id, installation_id, full_name, connected_by_slack, connected_by_github, created_at) VALUES ('T1', 1, 42, 'o/one', 'U1', 1, 0), ('T1', 2, 42, 'o/two', 'U1', 1, 0), ('T1', 3, 43, 'o/three', 'U1', 1, 0)",
        "INSERT INTO slack_routes (team_id, repo_id, kind, channel_id, needs_repair, created_at) VALUES ('T1', 1, 'activity', 'C1', 0, 0), ('T1', 2, 'activity', 'C2', 1, 0), ('T1', 3, 'activity', 'C3', 0, 0)",
        "INSERT INTO telegram_group_repos (chat_id, repo_id, installation_id, full_name, connected_by_telegram, connected_by_github, created_at) VALUES (-100, 1, 42, 'o/one', 9, 1, 0), (-100, 2, 42, 'o/two', 9, 1, 0), (-100, 3, 43, 'o/three', 9, 1, 0)",
        "INSERT INTO telegram_routes (chat_id, repo_id, kind, thread_id, needs_repair, created_by, created_at, updated_at) VALUES (-100, 1, 'activity', 5, 0, 9, 0, 0), (-100, 2, 'activity', 6, 1, 9, 0, 0), (-100, 3, 'activity', 7, 0, 9, 0, 0)",
        "INSERT INTO repos (repo_id, full_name, installation_id, updated_at) VALUES (1, 'o/one', 42, 0), (2, 'o/two', 42, 0), (3, 'o/three', 43, 0)",
        "INSERT INTO installations (installation_id, account_login, status, updated_at) VALUES (42, 'o', 'active', 0)",
    ];
    for sql in stmts {
        sqlx::query(sql).execute(&h.db).await.unwrap();
    }
}

async fn paused(h: &Harness, table: &str) -> Vec<(i64, i64)> {
    sqlx::query_as(&format!(
        "SELECT repo_id, paused FROM {table} ORDER BY repo_id"
    ))
    .fetch_all(&h.db)
    .await
    .unwrap()
}

#[tokio::test]
async fn installation_changes_pause_resume_and_remove_routes_on_every_platform() {
    let h = harness().await;
    seed_routes(&h).await;
    let installation = json!({"id": 42, "account": {"login": "o"}});
    let (status, body) = webhook(
        &h,
        "installation",
        "d-suspend",
        json!({"action": "suspend", "installation": installation}),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(body["access"], json!("suspended"));
    for table in ["discord_routes", "slack_routes", "telegram_routes"] {
        assert_eq!(
            paused(&h, table).await,
            vec![(1, 1), (2, 1), (3, 0)],
            "{table}"
        );
    }
    webhook(
        &h,
        "installation",
        "d-unsuspend",
        json!({"action": "unsuspend", "installation": installation}),
    )
    .await;
    assert_eq!(
        paused(&h, "discord_routes").await,
        vec![(1, 0), (2, 0), (3, 0)]
    );
    // A route waiting for repair stays paused on Slack and Telegram (store.ts:262).
    assert_eq!(
        paused(&h, "slack_routes").await,
        vec![(1, 0), (2, 1), (3, 0)]
    );
    assert_eq!(
        paused(&h, "telegram_routes").await,
        vec![(1, 0), (2, 1), (3, 0)]
    );
    assert_eq!(audits(&h, "github", "access.suspended", "42:1,2").await, 3);
    assert_eq!(
        audits(&h, "github", "access.unsuspended", "42:1,2").await,
        3
    );

    let (_, body) = webhook(
        &h,
        "installation_repositories",
        "d-removed",
        json!({"action": "removed", "installation": {"id": 42}, "repositories_removed": [{"id": 2, "full_name": "o/two"}, {"id": 2, "full_name": "o/two"}]}),
    )
    .await;
    assert_eq!(body["access"], json!("removed"));
    assert_eq!(
        count(&h, "SELECT count(*) FROM discord_routes WHERE repo_id = 2").await,
        0
    );
    assert_eq!(
        count(
            &h,
            "SELECT count(*) FROM slack_workspace_repos WHERE repo_id = 2"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            &h,
            "SELECT count(*) FROM telegram_group_repos WHERE repo_id = 2"
        )
        .await,
        0
    );
    assert_eq!(audits(&h, "github", "access.removed", "42:2").await, 3);

    // Removed with no repository named: everything connected through the installation goes, 43 stays.
    webhook(
        &h,
        "installation_repositories",
        "d-removed-all",
        json!({"action": "removed", "installation": {"id": 42}, "repositories_removed": []}),
    )
    .await;
    for table in [
        "discord_routes",
        "discord_guild_repos",
        "slack_routes",
        "slack_workspace_repos",
        "telegram_routes",
        "telegram_group_repos",
    ] {
        let left: Vec<i64> = sqlx::query_scalar(&format!("SELECT repo_id FROM {table}"))
            .fetch_all(&h.db)
            .await
            .unwrap();
        assert_eq!(left, vec![3], "{table}");
    }
    // Discord had repo 1 in two servers: the Worker lists it once per connection.
    assert_eq!(audits(&h, "github", "access.removed", "42:1,1").await, 1);
    assert_eq!(audits(&h, "github", "access.removed", "42:1").await, 2);
}

// ── Logs ────────────────────────────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl Logs {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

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

/// One global subscriber sees every callsite, and its writer keeps only this test's thread. The current thread
/// test runtime keeps every task of this test there.
#[tokio::test]
async fn logs_hold_ids_and_outcomes_never_a_token_code_nonce_login_or_repository() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        tracing_subscriber::fmt()
            .with_writer(ThreadLogs)
            .with_ansi(false)
            .with_env_filter(tracing_subscriber::EnvFilter::new("gitnotify=trace"))
            .init();
    });
    let logs = Logs::default();
    CAPTURE.with(|c| *c.borrow_mut() = Some(logs.clone()));
    let h = harness().await;
    let mut nonces = Vec::new();
    for platform in PLATFORMS {
        for purpose in [Purpose::Connect, Purpose::Link] {
            let nonce = session(&h, platform, purpose).await;
            let prefix = platform.prefix();
            get(&h, &format!("{prefix}/connect/{nonce}"), None).await;
            get(&h, &callback_uri(&h, &nonce), Some(&nonce)).await;
            get(
                &h,
                &format!("{prefix}/connect/{nonce}/select"),
                Some(&nonce),
            )
            .await;
            post(
                &h,
                &format!("{prefix}/connect/{nonce}"),
                Some(&nonce),
                "repo=1",
            )
            .await;
            nonces.push(nonce);
        }
    }
    // A failed marker write logs its fixed line and nothing else.
    sqlx::query("DROP TABLE self_revokes")
        .execute(&h.db)
        .await
        .unwrap();
    let nonce = session(&h, Platform::Slack, Purpose::Connect).await;
    let res = get(&h, &callback_uri(&h, &nonce), Some(&nonce)).await;
    assert_eq!(res.status, StatusCode::FOUND);
    assert_eq!(h.github.revokes().last().unwrap().marker, None);
    nonces.push(nonce);
    webhook(
        &h,
        "github_app_authorization",
        "d-log",
        json!({"action": "revoked", "sender": {"id": GH_ID, "login": GH_LOGIN}}),
    )
    .await;
    CAPTURE.with(|c| *c.borrow_mut() = None);

    let text = logs.text();
    for line in [
        "msg=\"connect\" guild=\"700000000000000007\" outcome=\"proven\" repos=1",
        "msg=\"connect\" guild=\"700000000000000007\" outcome=\"connected\" repos=1",
        "msg=\"link\" guild=\"700000000000000007\" outcome=\"linked\"",
        "msg=\"slack-connect\" team=\"TWEBFLOW01\" outcome=\"proven\" repos=1",
        "msg=\"slack-link\" team=\"TWEBFLOW01\" outcome=\"linked\"",
        "msg=\"telegram-connect\" chat=-1001000002101 outcome=\"connected\" repos=1",
        "msg=\"telegram-link\" chat=-1001000002101 outcome=\"linked\"",
        "msg=\"self-revoke\" outcome=\"note-failed\"",
    ] {
        assert!(text.contains(line), "missing {line} in\n{text}");
    }
    for secret in [
        h.fakes.token.as_str(),
        h.fakes.code.as_str(),
        h.fakes.secret.as_str(),
        GH_LOGIN,
        "admin-repo",
        "read-only",
    ]
    .into_iter()
    .chain(nonces.iter().map(String::as_str))
    {
        assert!(!text.contains(secret), "log holds {secret}:\n{text}");
    }
}

#[tokio::test]
async fn unserved_github_methods_return_the_workers_not_found_json() {
    let db = memory_db().await;
    let queue = Queue::new(db.clone(), Clock::System);
    let app = router(AppState::new(db.clone(), Clock::System, queue, None));
    for method in ["GET", "HEAD", "PUT", "PATCH", "DELETE", "OPTIONS"] {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri("/github")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND, "{method}");
        assert_eq!(res.headers()["content-type"], "application/json");
        let bytes = to_bytes(res.into_body(), 1024).await.unwrap();
        if method == "HEAD" {
            assert!(bytes.is_empty());
        } else {
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                json!({"error": "not found"})
            );
        }
    }
    db.close().await;
}
