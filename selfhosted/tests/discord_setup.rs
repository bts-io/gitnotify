//! Everything a Discord server needs beyond card delivery, end to end through the axum router with signed
//! interactions (a fake Ed25519 key made here), the real queue and consumer on a manual clock, and a stateful fake
//! of Discord. Held to cloud/tests/integration/interactions.test.ts, commands.test.ts, setup.test.ts,
//! admin.test.ts and people.test.ts:117 to 135.
#[path = "support/discord_fake.rs"]
mod fake;
mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signer, SigningKey};
use fake::{APP, Fake, GUILD};
use gitnotify::config::Config;
use gitnotify::core::store::track_repo;
use gitnotify::core::types::RepoSettings;
use gitnotify::discord::app::DiscordApp;
use gitnotify::discord::client::{Discord, DiscordConfig};
use gitnotify::discord::commands::{
    can_manage, commands, forget_me, help, notice, permission_names, reply,
};
use gitnotify::discord::interactions::time_zones;
use gitnotify::discord::message::{Action, Card, Link, colours, message};
use gitnotify::discord::rest::SETUP_PERMISSIONS;
use gitnotify::discord::setup::{invite, overwrites, session_id, slug, text};
use gitnotify::discord::store::{
    NewWebhook, Notify, Person, Route, RouteKind, ensure_guild, save_person, save_route,
    save_webhook, webhook_url,
};
use gitnotify::github::GitHub;
use gitnotify::runtime::clock::{Clock, ManualClock};
use gitnotify::runtime::queue::{Job, RepairJob, Tag, WorkError};
use gitnotify::server::{AppState, Services, integrations, router, start_with};
use gitnotify::shared::connect::Links;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use support::{NOW, memory_db, settle};
use tower::ServiceExt;

const SECRET: &str = "test-webhook-secret";
const BOT_TOKEN: &str = "test-bot-token";
const ADMIN_TOKEN: &str = "test-admin-token";
const PUBLIC: &str = "https://gitnotify.test";
const G1: &str = "100000000000000001";
const ADMIN: &str = "u-admin";
const ALL: &str = "805391376";
const REPO_ID: i64 = 1_234_567_890;
const REPO: &str = "octo-org/hello-world";
const PINGFLARE: i64 = 4001;
const ROLE: &str = "123456789012345678";
const ROLE2: &str = "223456789012345678";

/// An obviously fake master key, made here: version 1, 32 bytes of 7.
fn master_key() -> String {
    format!("v1:{}", STANDARD.encode([7u8; 32]))
}

/// The interaction signing key, made here. Its public half is the app's `DISCORD_PUBLIC_KEY`.
fn signing_key() -> SigningKey {
    SigningKey::from_bytes(&[9u8; 32])
}

fn public_key() -> String {
    hex::encode(signing_key().verifying_key().to_bytes())
}

// ---------------------------------------------------------------------------------------------------------------
// Harness: the real server, queue, consumer and Discord work on a manual clock, against the fake Discord.

struct H {
    db: SqlitePool,
    manual: ManualClock,
    app: Router,
    services: Services,
    fake: Fake,
}

struct Options {
    public_key: Option<String>,
    admin_token: Option<String>,
    links: Option<Links>,
    public_url: Option<String>,
    with_discord: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            public_key: Some(public_key()),
            admin_token: Some(ADMIN_TOKEN.into()),
            links: Some(Links::new(
                GitHub::default(),
                Some("client-1".into()),
                Some("client-secret-1".into()),
                Some(PUBLIC.into()),
                Some("gitnotify".into()),
            )),
            public_url: Some(PUBLIC.into()),
            with_discord: true,
        }
    }
}

async fn harness_with(o: Options) -> H {
    let db = memory_db().await;
    let (clock, manual) = Clock::manual(NOW);
    let fake = Fake::start().await;
    let mut discord = Discord::new(
        db.clone(),
        clock.clone(),
        DiscordConfig {
            api_base: fake.api(),
            bot_token: Some(BOT_TOKEN.into()),
            application_id: Some(APP.into()),
            master_key: Some(master_key()),
            interactive: false,
            timeout: Duration::from_secs(5),
        },
    );
    discord.cdn_base = fake.base.clone();
    let services = start_with(db.clone(), clock.clone(), integrations(discord.clone()))
        .await
        .unwrap();
    let mut state = AppState::new(
        db.clone(),
        clock,
        services.queue.clone(),
        Some(SECRET.into()),
    );
    if let Some(links) = o.links {
        state = state.with_links(links);
    }
    if o.with_discord {
        state = state.with_discord(DiscordApp::new(
            discord.clone(),
            services.queue.clone(),
            o.public_key,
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
        fake,
    }
}

async fn harness() -> H {
    harness_with(Options::default()).await
}

async fn done(h: H) {
    h.services.shutdown().await;
    h.db.close().await;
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

fn sign(ts: &str, raw: &[u8]) -> String {
    let signed = [ts.as_bytes(), raw].concat();
    hex::encode(signing_key().sign(&signed).to_bytes())
}

/// Sends raw bytes to `path` with the given timestamp and signature headers.
async fn send_raw(
    h: &H,
    path: &str,
    raw: Vec<u8>,
    ts: Option<String>,
    signature: Option<String>,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json");
    if let Some(ts) = ts {
        request = request.header("x-signature-timestamp", ts);
    }
    if let Some(signature) = signature {
        request = request.header("x-signature-ed25519", signature);
    }
    let response = h
        .app
        .clone()
        .oneshot(request.body(Body::from(raw)).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into()))
    };
    (status, body)
}

/// A correctly signed request at the clock's current second.
async fn signed(h: &H, path: &str, body: &Value) -> (StatusCode, Value) {
    let raw = serde_json::to_vec(body).unwrap();
    let ts = (h.manual.now() / 1000).to_string();
    let signature = sign(&ts, &raw);
    send_raw(h, path, raw, Some(ts), Some(signature)).await
}

async fn interact(h: &H, body: &Value) -> Value {
    let (status, body) = signed(h, "/discord/interactions", body).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// commands.test.ts:28 command.
fn command(name: &str, sub: Option<&str>, user: &str, permissions: &str, guild: &str) -> Value {
    let mut data = json!({"name": name});
    if let Some(sub) = sub {
        data["options"] = json!([{"name": sub, "type": 1}]);
    }
    json!({
        "id": "i1",
        "type": 2,
        "token": "itoken",
        "guild_id": guild,
        "app_permissions": "0",
        "member": {"user": {"id": user}, "permissions": permissions},
        "data": data,
    })
}

/// A button click, in a server or (no guild) in a DM.
fn click(custom_id: &str, user: &str, guild: Option<&str>) -> Value {
    let mut v = json!({
        "id": format!("i-{custom_id}"),
        "type": 3,
        "data": {"custom_id": custom_id, "component_type": 2},
    });
    match guild {
        Some(g) => {
            v["guild_id"] = json!(g);
            v["member"] = json!({"user": {"id": user}});
        }
        None => v["user"] = json!({"id": user}),
    }
    v
}

/// commands.test.ts:36 text: a private type 4 reply's text displays, joined.
fn text_of(v: &Value) -> String {
    assert_eq!(v["type"], 4, "{v}");
    assert_eq!(v["data"]["flags"].as_u64().unwrap() & 64, 64, "{v}");
    v["data"]["components"][0]["components"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["type"] == 10)
        .map(|c| c["content"].as_str().unwrap().to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The reply the Worker sends for a card: the message with the ephemeral flag added.
fn expected_reply(card: Card) -> Value {
    let mut data = serde_json::to_value(message(&card)).unwrap();
    data["flags"] = json!(32768 | 64);
    json!({"type": 4, "data": data})
}

fn notice_reply(line: &str) -> Value {
    expected_reply(Card {
        accent: colours::NEUTRAL,
        heading: "GitNotify".into(),
        lines: vec![line.into()],
        ..Default::default()
    })
}

fn private_content(content: &str) -> Value {
    json!({"type": 4, "data": {"content": content, "flags": 64, "allowed_mentions": {"parse": []}}})
}

async fn seed_repo(db: &SqlitePool, repo_id: i64, full_name: &str) {
    track_repo(
        db,
        &RepoSettings {
            repo_id,
            full_name: full_name.into(),
            ci_path: None,
            deploy_path: None,
            sites: None,
            branches: None,
        },
        NOW,
    )
    .await
    .unwrap();
}

/// A server following a repository, as cloud/tests/integration/helpers.ts:40 seedGuild.
async fn seed_guild(
    h: &H,
    guild: &str,
    repo_id: i64,
    full_name: &str,
    channels: &[(RouteKind, &str)],
    people: &[(&str, Option<i64>, &str, Notify)],
) {
    seed_repo(&h.db, repo_id, full_name).await;
    ensure_guild(&h.db, guild, NOW).await.unwrap();
    for (kind, channel) in channels {
        save_webhook(
            &h.db,
            Some(&master_key()),
            &NewWebhook {
                guild_id: guild.into(),
                channel_id: (*channel).into(),
                webhook_id: (*channel).into(),
                url: h.fake.hook_url(channel, &format!("token-{channel}")),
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

fn h1(guild: &str) -> String {
    format!("{guild}:h1n054ur")
}

fn arsh(guild: &str) -> String {
    format!("{guild}:Arsh1a")
}

/// G1 follows `REPO`, with h1n054ur (DM) and Arsh1a (DM) linked, as `beforeAll(() => seedGuild(G1))`.
async fn seed_g1(h: &H) {
    let (a, b) = (h1(G1), arsh(G1));
    seed_guild(
        h,
        G1,
        REPO_ID,
        REPO,
        &[(RouteKind::Activity, "7001"), (RouteKind::Deploys, "7002")],
        &[
            ("h1n054ur", Some(78_293_294), &a, Notify::Dm),
            ("Arsh1a", Some(42_667_460), &b, Notify::Dm),
        ],
    )
    .await;
}

// ---------------------------------------------------------------------------------------------------------------
// Part 1: the endpoint, its signature check, the work seam and incident ownership.

#[test]
fn config_reads_the_public_key_and_admin_token() {
    let c = Config::from_map([
        ("DISCORD_PUBLIC_KEY", "abcd"),
        ("ADMIN_TOKEN", "admin-secret-value"),
    ])
    .unwrap();
    assert_eq!(c.discord_public_key.as_deref(), Some("abcd"));
    assert_eq!(c.admin_token.as_deref(), Some("admin-secret-value"));
    let debug = format!("{c:?}");
    assert!(debug.contains("discord_public_key: true"));
    assert!(debug.contains("admin_token: true"));
    assert!(!debug.contains("admin-secret-value"));
    let empty = Config::from_map([("DISCORD_PUBLIC_KEY", ""), ("ADMIN_TOKEN", "")]).unwrap();
    assert_eq!(empty.discord_public_key, None);
    assert_eq!(empty.admin_token, None);
}

#[tokio::test]
async fn forged_stale_and_unsigned_requests_are_refused_before_anything_is_read() {
    let h = harness().await;
    let refused = json!({"error": "invalid request signature"});
    for path in ["/discord/interactions", "/discord/events"] {
        let ping = serde_json::to_vec(&json!({"type": 1})).unwrap();
        let now_s = (h.manual.now() / 1000).to_string();
        // Unsigned, no timestamp, a stale one, another key, another body.
        assert_eq!(
            send_raw(&h, path, ping.clone(), Some(now_s.clone()), None).await,
            (StatusCode::UNAUTHORIZED, refused.clone())
        );
        assert_eq!(
            send_raw(&h, path, ping.clone(), None, Some(sign(&now_s, &ping))).await,
            (StatusCode::UNAUTHORIZED, refused.clone())
        );
        let stale = (h.manual.now() / 1000 - 600).to_string();
        assert_eq!(
            send_raw(
                &h,
                path,
                ping.clone(),
                Some(stale.clone()),
                Some(sign(&stale, &ping))
            )
            .await,
            (StatusCode::UNAUTHORIZED, refused.clone())
        );
        let other = hex::encode(
            SigningKey::from_bytes(&[3u8; 32])
                .sign(&[now_s.as_bytes(), &ping].concat())
                .to_bytes(),
        );
        assert_eq!(
            send_raw(&h, path, ping.clone(), Some(now_s.clone()), Some(other)).await,
            (StatusCode::UNAUTHORIZED, refused.clone())
        );
        assert_eq!(
            send_raw(
                &h,
                path,
                b"{\"type\":2}".to_vec(),
                Some(now_s.clone()),
                Some(sign(&now_s, &ping))
            )
            .await,
            (StatusCode::UNAUTHORIZED, refused.clone())
        );
        // A forged body that is not even JSON is refused as unsigned, not as bad JSON.
        assert_eq!(
            send_raw(
                &h,
                path,
                b"not json".to_vec(),
                Some(now_s.clone()),
                Some("00".repeat(64))
            )
            .await,
            (StatusCode::UNAUTHORIZED, refused.clone())
        );
        // Signed but not JSON.
        assert_eq!(
            send_raw(
                &h,
                path,
                b"not json".to_vec(),
                Some(now_s.clone()),
                Some(sign(&now_s, b"not json"))
            )
            .await,
            (StatusCode::BAD_REQUEST, json!({"error": "invalid JSON"}))
        );
    }
    assert_eq!(
        signed(&h, "/discord/interactions", &json!({"type": 1})).await,
        (StatusCode::OK, json!({"type": 1}))
    );
    assert!(h.fake.calls().is_empty(), "nothing reached Discord");
    assert_eq!(count(&h.db, "SELECT COUNT(*) FROM audit").await, 0);
    assert!(queued(&h).await.is_empty());
    done(h).await;
}

#[tokio::test]
async fn without_a_public_key_both_routes_answer_503_and_large_bodies_413() {
    let none = harness_with(Options {
        with_discord: false,
        ..Default::default()
    })
    .await;
    let no_key = harness_with(Options {
        public_key: None,
        ..Default::default()
    })
    .await;
    for h in [&none, &no_key] {
        for path in ["/discord/interactions", "/discord/events"] {
            assert_eq!(
                signed(h, path, &json!({"type": 1})).await,
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    json!({"error": "not configured"})
                )
            );
        }
    }
    let h = no_key;
    for path in ["/discord/interactions", "/discord/events"] {
        let big = vec![b' '; 64 * 1024 + 1];
        assert_eq!(
            send_raw(&h, path, big, None, None).await,
            (
                StatusCode::PAYLOAD_TOO_LARGE,
                json!({"error": "payload too large"})
            )
        );
        let get = h
            .app
            .clone()
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(get.status(), StatusCode::NOT_FOUND);
    }
    done(none).await;
    done(h).await;
}

#[tokio::test]
async fn unsupported_interaction_types_are_refused() {
    let h = harness().await;
    assert_eq!(
        signed(&h, "/discord/interactions", &json!({"id": "x", "type": 9})).await,
        (
            StatusCode::BAD_REQUEST,
            json!({"error": "unsupported interaction"})
        )
    );
    done(h).await;
}

/// interactions.test.ts:52: an open CI incident on `REPO`, owned by Arsh1a, first run 1 and last run 2.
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

#[tokio::test]
async fn taking_an_incident_changes_its_owner_and_queues_the_card_updates() {
    let h = harness().await;
    seed_g1(&h).await;
    let id = seed_incident(&h.db).await;
    let user = h1(G1);
    let custom = format!("own:take:{id}");
    let answer = interact(&h, &click(&custom, &user, Some(G1))).await;
    assert_eq!(
        answer,
        private_content("🔧 You own CI on main now. The cards will update in a moment.")
    );
    assert_eq!(owner(&h.db, id).await, "h1n054ur");
    let jobs = queued(&h).await;
    let entities: Vec<&str> = jobs.iter().map(|j| j["entity"].as_str().unwrap()).collect();
    assert_eq!(
        entities,
        [
            format!("run:{REPO_ID}:1:1"),
            format!("run:{REPO_ID}:2:1"),
            format!("pr:{REPO_ID}:42")
        ]
    );
    for j in &jobs {
        assert_eq!(j["type"], "fact");
        assert_eq!(j["deliveryId"], format!("own:i-{custom}"));
        assert_eq!(j["event"], "interaction");
        assert_eq!(j["repo"], REPO);
    }
    assert_eq!(
        audits(&h.db).await,
        [(
            format!("discord:{user}"),
            "incident.owner".into(),
            format!("{id}:h1n054ur")
        )]
    );
    done(h).await;
}

#[tokio::test]
async fn handing_an_incident_goes_only_to_someone_linked_in_this_server() {
    let h = harness().await;
    seed_g1(&h).await;
    let id = seed_incident(&h.db).await;
    let answer = interact(
        &h,
        &click(&format!("own:give:H1N054UR:{id}"), &arsh(G1), Some(G1)),
    )
    .await;
    assert_eq!(
        answer,
        private_content("👉 Handed CI on main to h1n054ur; they'll get a DM if they're linked.")
    );
    assert_eq!(
        owner(&h.db, id).await,
        "h1n054ur",
        "the stored login, not the typed case"
    );
    let jobs = queued(&h).await;
    let intent = jobs.iter().find(|j| j["type"] == "intent").unwrap();
    assert_eq!(intent["intent"]["kind"], "incident_handed");
    assert_eq!(intent["intent"]["to"]["login"], "h1n054ur");
    assert_eq!(intent["intent"]["by"], "Arsh1a");
    let nobody = interact(
        &h,
        &click(&format!("own:give:stranger:{id}"), &arsh(G1), Some(G1)),
    )
    .await;
    assert_eq!(
        nobody,
        private_content("That person isn't linked in this server.")
    );
    done(h).await;
}

#[tokio::test]
async fn a_click_from_a_dm_finds_the_person_in_a_server_following_the_repository() {
    let h = harness().await;
    seed_g1(&h).await;
    let id = seed_incident(&h.db).await;
    interact(&h, &click(&format!("own:take:{id}"), &h1(G1), None)).await;
    assert_eq!(owner(&h.db, id).await, "h1n054ur");
    done(h).await;
}

#[tokio::test]
async fn unlinked_people_other_servers_resolved_incidents_and_unknown_buttons_are_refused() {
    let h = harness().await;
    seed_g1(&h).await;
    let id = seed_incident(&h.db).await;
    let take = format!("own:take:{id}");
    assert_eq!(
        interact(&h, &click(&take, "999", Some(G1))).await,
        private_content(
            "Only people linked to GitNotify in this server can change who owns an incident."
        )
    );
    let other = "500000000000000005";
    let other_user = h1(other);
    seed_guild(
        &h,
        other,
        4242,
        "a/b",
        &[(RouteKind::Activity, "7101")],
        &[("h1n054ur", Some(78_293_294), &other_user, Notify::Dm)],
    )
    .await;
    assert_eq!(
        interact(&h, &click(&take, &other_user, Some(other))).await,
        private_content("This server doesn't follow that repository.")
    );
    assert_eq!(owner(&h.db, id).await, "Arsh1a");
    sqlx::query("UPDATE incidents SET status = 'resolved' WHERE id = ?")
        .bind(id)
        .execute(&h.db)
        .await
        .unwrap();
    assert_eq!(
        interact(&h, &click(&take, &h1(G1), Some(G1))).await,
        private_content("This incident is already resolved, so there's nothing to own.")
    );
    assert_eq!(
        interact(&h, &click("delete:everything", &h1(G1), Some(G1))).await,
        private_content("This button isn't recognised.")
    );
    assert!(queued(&h).await.is_empty());
    done(h).await;
}

#[tokio::test]
async fn setup_and_repair_jobs_run_through_the_queue_and_wait_when_discord_asks() {
    let db = memory_db().await;
    let (clock, manual) = Clock::manual(NOW);
    let fake = Fake::start().await;
    let discord = Discord::new(
        db.clone(),
        clock.clone(),
        DiscordConfig {
            api_base: fake.api(),
            bot_token: Some(BOT_TOKEN.into()),
            application_id: Some(APP.into()),
            master_key: Some(master_key()),
            interactive: false,
            timeout: Duration::from_secs(5),
        },
    );
    let runs: Arc<Mutex<Vec<String>>> = Arc::default();
    let mut i = integrations(discord);
    let seen = runs.clone();
    i.work = Arc::new(move |job: Job| {
        let seen = seen.clone();
        Box::pin(async move {
            let Job::Repair(r) = job else {
                return Ok(());
            };
            let n = {
                let mut all = seen.lock().unwrap();
                all.push(r.guild_id.clone());
                all.len()
            };
            match n {
                1 => Err(WorkError::RetryLater(3.2)),
                2 => Err(WorkError::Failed),
                _ => Ok(()),
            }
        })
    });
    let services = start_with(db.clone(), clock, i).await.unwrap();
    services
        .queue
        .send(&Job::Repair(RepairJob {
            guild_id: GUILD.into(),
            user_id: String::new(),
            token: None,
            tag: Tag {
                delivery_id: "r-1".into(),
                event: "repair".into(),
                repo: "-".into(),
            },
        }))
        .await
        .unwrap();
    let visible = || async {
        sqlx::query_scalar::<_, i64>("SELECT visible_at FROM runtime_queue")
            .fetch_optional(&db)
            .await
            .unwrap()
    };
    let wait_for = |n: usize| {
        let runs = runs.clone();
        let manual = manual.clone();
        async move {
            for _ in 0..200 {
                if runs.lock().unwrap().len() >= n {
                    settle().await;
                    return;
                }
                manual.advance(500);
                settle().await;
            }
            panic!("the job never ran {n} times");
        }
    };
    wait_for(1).await;
    let first = manual.now();
    assert_eq!(
        visible().await,
        Some(first + 4_000),
        "Discord's wait, rounded up"
    );
    wait_for(2).await;
    let second = manual.now();
    assert_eq!(
        visible().await,
        Some(second + 60_000),
        "the backoff of attempt 2"
    );
    wait_for(3).await;
    support::eventually("the job is acked", || async { visible().await.is_none() }).await;
    assert_eq!(*runs.lock().unwrap(), [GUILD, GUILD, GUILD]);
    services.shutdown().await;
    db.close().await;
}

// ---------------------------------------------------------------------------------------------------------------
// Part 2: commands.

#[test]
fn the_command_set_and_permission_helpers_match_the_worker() {
    let tz = json!({"type": 3, "name": "timezone", "description": "e.g. Etc/GMT-5", "required": true, "autocomplete": true});
    let times = json!({"type": 3, "name": "times", "description": "Local times, e.g. 09:00, 21:00 (default 09:00)"});
    let expected = json!([
        {"name": "gitnotify", "description": "GitNotify in this server", "type": 1, "contexts": [0], "integration_types": [0], "options": [
            {"type": 1, "name": "status", "description": "What this server follows, who is linked, and the bot's permissions (Manage Server)"},
            {"type": 1, "name": "help", "description": "What GitNotify does and how to use it"},
            {"type": 1, "name": "repair", "description": "Recreate or put back channels and webhooks GitNotify set up (Manage Server)"},
            {"type": 1, "name": "access", "description": "Change which roles can see the channels GitNotify set up (Manage Server)"},
            {"type": 1, "name": "people", "description": "Who is linked in this server and how each is notified (Manage Server)"}
        ]},
        {"name": "setup", "description": "Create private channels for connected repositories (Manage Server)", "type": 1, "contexts": [0], "integration_types": [0], "default_member_permissions": "32"},
        {"name": "github", "description": "Connect GitHub to this server", "type": 1, "contexts": [0], "integration_types": [0], "default_member_permissions": "32", "options": [
            {"type": 1, "name": "connect", "description": "Sign in to GitHub and choose repositories you administer (Manage Server)"}
        ]},
        {"name": "link", "description": "Link your GitHub account in this server (sign in with GitHub)", "type": 1, "contexts": [0], "integration_types": [0]},
        {"name": "notify", "description": "How GitNotify reaches you in this server", "type": 1, "contexts": [0], "integration_types": [0], "options": [
            {"type": 3, "name": "how", "description": "A mention in the repository's channel, a DM, or nothing", "required": true, "choices": [
                {"name": "mention me in the channel", "value": "mention"},
                {"name": "DM me", "value": "dm"},
                {"name": "don't notify me", "value": "off"}
            ]}
        ]},
        {"name": "digest", "description": "A scheduled summary of what needs attention", "type": 1, "contexts": [0], "integration_types": [0], "options": [
            {"type": 1, "name": "channel", "description": "The team digest, in a private channel (Manage Server)", "options": [
                tz.clone(), times.clone(),
                {"type": 7, "name": "channel", "description": "A private channel GitNotify is in (leave empty: GitNotify makes its own)", "channel_types": [0]}
            ]},
            {"type": 1, "name": "me", "description": "Your own digest, by DM or email: only what involves you", "options": [
                tz, times,
                {"type": 3, "name": "via", "description": "DM (default), or email through this server's relay", "choices": [
                    {"name": "DM", "value": "dm"}, {"name": "email", "value": "email"}
                ]}
            ]},
            {"type": 1, "name": "off", "description": "Stop a digest", "options": [
                {"type": 3, "name": "which", "description": "Which digest", "required": true, "choices": [
                    {"name": "my digest", "value": "me"},
                    {"name": "the team digest (Manage Server)", "value": "team"},
                    {"name": "email for this server (Manage Server)", "value": "email"}
                ]}
            ]},
            {"type": 1, "name": "email", "description": "Email digests through your own relay (Manage Server)", "options": [
                {"type": 3, "name": "url", "description": "The relay's address, once it's deployed"}
            ]},
            {"type": 1, "name": "preview", "description": "Your digest right now, privately"}
        ]},
        {"name": "forget-me", "description": "Remove your GitNotify link and notification records in this server", "type": 1, "contexts": [0], "integration_types": [0]}
    ]);
    assert_eq!(commands(), expected);
    assert_eq!(commands().to_string().matches("e.g. Etc/GMT-5").count(), 2);
    assert_eq!(permission_names(Some("0")), Vec::<&str>::new());
    assert_eq!(permission_names(None), Vec::<&str>::new());
    assert_eq!(permission_names(Some("x")), Vec::<&str>::new());
    assert_eq!(
        permission_names(Some("8")),
        ["Administrator"],
        "only the bits held, Administrator does not imply the others here"
    );
    assert_eq!(
        permission_names(Some(&SETUP_PERMISSIONS.to_string())),
        [
            "Manage Channels",
            "Manage Roles",
            "Manage Webhooks",
            "View Channel",
            "Send Messages",
            "Embed Links",
            "Read Message History"
        ]
    );
    for (bits, ok) in [
        (Some("32"), true),
        (Some("8"), true),
        (Some("40"), true),
        (Some("2048"), false),
        (Some("0"), false),
        (Some(""), false),
        (Some("nope"), false),
        (None, false),
    ] {
        assert_eq!(can_manage(bits), ok, "{bits:?}");
    }
}

fn help_lines() -> Vec<String> {
    [
        "Live cards for pull requests, CI and deploys, edited in place instead of a stream of messages. CI or deploy breakages get an **owner** (whoever merged the change), with buttons to take or hand them over.",
        "",
        "**Commands**",
        "`/github connect`: sign in to GitHub and connect repositories you administer (Manage Server)",
        "`/setup`: create private channels for connected repositories (Manage Server)",
        "`/gitnotify access`: change which roles can see GitNotify's channels (Manage Server)",
        "`/gitnotify repair`: recreate anything GitNotify set up that was deleted or moved (Manage Server)",
        "`/gitnotify status`: what this server follows and who is linked (Manage Server)",
        "`/link`: link your GitHub account here · `/notify`: mention, DM, or off",
        "`/digest channel`: a team digest in a private channel (Manage Server) · `/digest me`: yours, by DM · `/digest preview`",
        "`/gitnotify people`: who is linked here (Manage Server)",
        "`/forget-me`: remove your link and notification records here",
        "",
    ]
    .map(String::from)
    .to_vec()
}

#[tokio::test]
async fn help_answers_anyone_privately() {
    let h = harness().await;
    let expected = expected_reply(Card {
        accent: colours::NEUTRAL,
        heading: "GitNotify".into(),
        lines: help_lines(),
        ..Default::default()
    });
    assert_eq!(serde_json::to_value(help()).unwrap()["flags"], 32768);
    assert_eq!(reply(&help()), expected);
    assert_eq!(
        interact(&h, &command("gitnotify", Some("help"), "u1", "0", G1)).await,
        expected
    );
    done(h).await;
}

#[tokio::test]
async fn status_lists_routes_pending_repositories_and_people_for_manage_server_only() {
    let h = harness().await;
    seed_g1(&h).await;
    seed_guild(
        &h,
        G1,
        4242,
        "octo-org/side",
        &[(RouteKind::Activity, "7003")],
        &[],
    )
    .await;
    sqlx::query("UPDATE discord_routes SET paused = 1 WHERE channel_id = '7003'")
        .execute(&h.db)
        .await
        .unwrap();
    sqlx::query("UPDATE discord_routes SET paused = 1, needs_repair = 1 WHERE channel_id = '7002'")
        .execute(&h.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO discord_guild_repos (guild_id, repo_id, installation_id, full_name, connected_by_discord, connected_by_github, created_at)
         VALUES (?, 4343, 11, 'octo-org/new', 'u', 1, 0)",
    )
    .bind(G1)
    .execute(&h.db)
    .await
    .unwrap();
    let out = interact(&h, &command("gitnotify", Some("status"), &h1(G1), "32", G1)).await;
    assert_eq!(
        out,
        expected_reply(Card {
            accent: colours::NEUTRAL,
            heading: "GitNotify status".into(),
            lines: [
                "**Follows 2 repositories**",
                "• octo\\-org/hello\\-world: activity <#7001> · deploys <#7002> ⚠️ needs `/gitnotify repair`",
                "• octo\\-org/side: activity <#7003> ⏸️ paused (GitHub access suspended)",
                "",
                "**Connected, not set up yet** (run `/setup`)",
                "• octo\\-org/new",
                "",
                "**People linked:** 2 (including you, as h1n054ur, notified by DM)",
                "**Digests:** no team digest (`/digest channel`) · 0 personal · email off (`/digest email`)",
                "**Bot permissions here:** none (it only posts through webhooks and DMs)",
            ]
            .map(String::from)
            .to_vec(),
            ..Default::default()
        })
    );
    assert_eq!(
        interact(
            &h,
            &command("gitnotify", Some("status"), &h1(G1), "2048", G1)
        )
        .await,
        notice_reply("`/gitnotify status` needs the **Manage Server** permission.")
    );
    let empty =
        text_of(&interact(&h, &command("gitnotify", Some("status"), "u1", "8", "901")).await);
    assert!(empty.contains("**Follows nothing yet.** Run `/github connect`, then `/setup`."));
    assert!(empty.contains("**People linked:** 0 (you aren't linked: `/link`)"));
    assert!(!empty.contains("hello"), "no other server's data");
    done(h).await;
}

#[tokio::test]
async fn status_shows_digests_the_relay_and_the_bots_permissions() {
    let h = harness().await;
    seed_g1(&h).await;
    sqlx::query(
        "INSERT INTO discord_digests (guild_id, kind, discord_user_id, channel_id, via, tz, times, created_at, updated_at)
         VALUES (?, 'team', '', '7009', 'channel', 'Etc/GMT-5', '[\"09:00\",\"21:00\"]', 0, 0),
                (?, 'person', 'p1', NULL, 'dm', 'UTC', '[\"09:00\"]', 0, 0),
                (?, 'person', 'p2', NULL, 'off', 'UTC', '[\"09:00\"]', 0, 0)",
    )
    .bind(G1)
    .bind(G1)
    .bind(G1)
    .execute(&h.db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO discord_email_relays (guild_id, url, secret_ciphertext, secret_iv, key_version, status, created_at, updated_at)
         VALUES (?, NULL, 'c', 'i', 1, 'paused', 0, 0)",
    )
    .bind(G1)
    .execute(&h.db)
    .await
    .unwrap();
    let mut c = command("gitnotify", Some("status"), "u-x", "32", G1);
    c["app_permissions"] = json!(SETUP_PERMISSIONS.to_string());
    let out = text_of(&interact(&h, &c).await);
    assert!(out.contains("**Follows 1 repository**"));
    assert!(out.contains("**People linked:** 2 (you aren't linked: `/link`)"));
    assert!(out.contains(
        "**Digests:** team digest in <#7009> at 09:00, 21:00 (Etc/GMT-5) · 1 personal · email ⏸️ paused after failures (test it again with `/digest email url:`)"
    ));
    assert!(out.contains("**Bot permissions here:** Manage Channels, Manage Roles, Manage Webhooks, View Channel, Send Messages, Embed Links, Read Message History"));
    sqlx::query("UPDATE discord_email_relays SET status = 'active'")
        .execute(&h.db)
        .await
        .unwrap();
    let out = text_of(&interact(&h, &c).await);
    assert!(out.contains(" · 1 personal · email on\n"));
    done(h).await;
}

/// The nonce in a sign-in button's URL `{PUBLIC}/connect/{nonce}`.
fn button_nonce(v: &Value) -> String {
    let s = v.to_string();
    let at = s
        .find(&format!("{PUBLIC}/connect/"))
        .expect("a sign-in button")
        + PUBLIC.len()
        + 9;
    s[at..at + 43].to_string()
}

#[tokio::test]
async fn link_and_github_connect_hand_out_a_ten_minute_sign_in_link() {
    let h = harness().await;
    let user = "u-link";
    let out = interact(&h, &command("link", None, user, "0", G1)).await;
    let nonce = button_nonce(&out);
    assert_eq!(
        out,
        expected_reply(Card {
            accent: colours::WAITING,
            heading: "Link your GitHub account".into(),
            lines: vec![
                "Sign in with GitHub so GitNotify knows which pull requests, reviews and incidents are yours in this server.".into(),
                "-# The link works once, for 10 minutes, only for you. GitNotify reads your GitHub id and login, nothing else, and revokes the token straight away.".into(),
            ],
            buttons: vec![Link {
                label: "Sign in with GitHub".into(),
                url: format!("{PUBLIC}/connect/{nonce}"),
            }],
            ..Default::default()
        })
    );
    let row: (String, String, String, String, i64, i64) = sqlx::query_as(
        "SELECT platform, space_id, user_id, purpose, created_at, expires_at FROM link_sessions WHERE nonce = ?",
    )
    .bind(&nonce)
    .fetch_one(&h.db)
    .await
    .unwrap();
    assert_eq!(
        row,
        (
            "discord".into(),
            G1.into(),
            user.into(),
            "link".into(),
            NOW,
            NOW + 600_000
        )
    );
    assert!(audits(&h.db).await.is_empty(), "/link writes no audit row");

    assert_eq!(
        interact(&h, &command("github", Some("connect"), ADMIN, "2048", G1)).await,
        notice_reply("`/github connect` needs the **Manage Server** permission.")
    );
    let out = interact(&h, &command("github", Some("connect"), ADMIN, "32", G1)).await;
    let nonce = button_nonce(&out);
    assert_eq!(
        out,
        expected_reply(Card {
            accent: colours::WAITING,
            heading: "Connect GitHub".into(),
            lines: vec![
                "Sign in to GitHub and choose repositories. Only repositories **you administer** and GitNotify is installed on are offered.".into(),
                "-# The link works once, for 10 minutes, only for you, only for this server. Nothing is shared in the channel.".into(),
            ],
            buttons: vec![Link {
                label: "Sign in with GitHub".into(),
                url: format!("{PUBLIC}/connect/{nonce}"),
            }],
            ..Default::default()
        })
    );
    let purpose: String = sqlx::query_scalar("SELECT purpose FROM link_sessions WHERE nonce = ?")
        .bind(&nonce)
        .fetch_one(&h.db)
        .await
        .unwrap();
    assert_eq!(purpose, "connect");
    assert_eq!(
        audits(&h.db).await,
        [(
            format!("discord:{ADMIN}"),
            "connect.start".into(),
            G1.into()
        )]
    );
    done(h).await;
}

#[tokio::test]
async fn sign_in_commands_say_when_github_sign_in_is_not_configured() {
    for options in [
        Options {
            links: Some(Links::unconfigured()),
            ..Default::default()
        },
        Options {
            public_url: None,
            ..Default::default()
        },
    ] {
        let h = harness_with(options).await;
        let not = notice_reply("GitHub sign-in isn't configured on this GitNotify yet.");
        assert_eq!(
            interact(&h, &command("link", None, "u", "0", G1)).await,
            not
        );
        assert_eq!(
            interact(&h, &command("github", Some("connect"), "u", "32", G1)).await,
            not
        );
        assert_eq!(count(&h.db, "SELECT COUNT(*) FROM link_sessions").await, 0);
        done(h).await;
    }
}

#[tokio::test]
async fn notify_changes_how_per_server_and_unlinked_people_are_told_to_link() {
    let h = harness().await;
    seed_g1(&h).await;
    let user = h1(G1);
    let how = |v: &str| {
        let mut c = command("notify", None, &user, "0", G1);
        c["data"]["options"] = json!([{"name": "how", "type": 3, "value": v}]);
        c
    };
    for (value, line, dm) in [
        (
            "mention",
            "Done: GitNotify will **mention you** in the repository's channel about your reviews and incidents.",
            0,
        ),
        (
            "dm",
            "Done: GitNotify will **DM you** about your reviews and incidents in this server.",
            1,
        ),
        (
            "off",
            "Done: GitNotify **won't notify you** in this server. The cards still update in the channels.",
            0,
        ),
    ] {
        assert_eq!(interact(&h, &how(value)).await, notice_reply(line));
        let row: (String, i64) = sqlx::query_as(
            "SELECT notify, dm_opt_in FROM discord_people WHERE guild_id = ? AND discord_user_id = ?",
        )
        .bind(G1)
        .bind(&user)
        .fetch_one(&h.db)
        .await
        .unwrap();
        assert_eq!(row, (value.into(), dm));
    }
    assert_eq!(
        audits(&h.db).await.last().unwrap(),
        &(
            format!("discord:{user}"),
            "person.notify".into(),
            format!("{G1}:off")
        )
    );
    assert_eq!(
        interact(&h, &how("loud")).await,
        notice_reply("Pick how you'd like to be notified.")
    );
    let mut nobody = how("dm");
    nobody["member"]["user"]["id"] = json!("nobody");
    assert_eq!(
        interact(&h, &nobody).await,
        notice_reply("You aren't linked in this server yet. Run `/link` first.")
    );
    done(h).await;
}

#[tokio::test]
async fn people_lists_who_is_linked_for_manage_server_only() {
    let h = harness().await;
    seed_g1(&h).await;
    sqlx::query("UPDATE discord_people SET notify = 'mention' WHERE github_login = 'h1n054ur'")
        .execute(&h.db)
        .await
        .unwrap();
    assert_eq!(
        interact(&h, &command("gitnotify", Some("people"), "u", "32", G1)).await,
        expected_reply(Card {
            accent: colours::NEUTRAL,
            heading: "People linked in this server".into(),
            lines: vec![
                format!("• <@{}> → Arsh1a · DM", arsh(G1)),
                format!("• <@{}> → h1n054ur · mention", h1(G1)),
            ],
            ..Default::default()
        })
    );
    assert_eq!(
        interact(&h, &command("gitnotify", Some("people"), "u", "32", "902")).await,
        expected_reply(Card {
            accent: colours::NEUTRAL,
            heading: "People linked in this server".into(),
            lines: vec!["Nobody yet. Anyone can run `/link`.".into()],
            ..Default::default()
        })
    );
    assert_eq!(
        interact(&h, &command("gitnotify", Some("people"), "u", "0", G1)).await,
        notice_reply("`/gitnotify people` needs the **Manage Server** permission.")
    );
    done(h).await;
}

#[tokio::test]
async fn forget_me_asks_first_and_only_the_caller_can_answer() {
    let h = harness().await;
    seed_g1(&h).await;
    let user = arsh(G1);
    sqlx::query("INSERT INTO sends (delivery_id, target, sent_at) VALUES ('x', ?, 1), ('y', 'dm:someone-else', 1)")
        .bind(format!("dm:{user}"))
        .execute(&h.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO discord_digests (guild_id, kind, discord_user_id, via, tz, times, created_at, updated_at)
         VALUES (?, 'person', ?, 'dm', 'UTC', '[\"09:00\"]', 0, 0)",
    )
    .bind(G1)
    .bind(&user)
    .execute(&h.db)
    .await
    .unwrap();
    let ask = interact(&h, &command("forget-me", None, &user, "0", G1)).await;
    assert_eq!(
        ask,
        expected_reply(Card {
            accent: colours::WAITING,
            heading: "Forget you in this server?".into(),
            lines: vec!["This removes your GitNotify link here and your notification records. GitNotify won't notify you here until you `/link` again.".into()],
            actions: vec![
                Action {
                    label: "Yes, forget me".into(),
                    custom_id: format!("forget:yes:{user}"),
                    primary: true,
                },
                Action {
                    label: "Cancel".into(),
                    custom_id: format!("forget:no:{user}"),
                    primary: false,
                },
            ],
            ..Default::default()
        })
    );
    assert_eq!(
        interact(
            &h,
            &click(&format!("forget:yes:{user}"), "intruder", Some(G1))
        )
        .await,
        private_content("Only the person who ran `/forget-me` can answer this.")
    );
    assert_eq!(
        interact(&h, &click(&format!("forget:yes:{user}"), &user, None)).await,
        private_content("Only the person who ran `/forget-me` can answer this."),
        "a DM has no server to forget in"
    );
    let updated = |card: Card| {
        let m = serde_json::to_value(message(&card)).unwrap();
        json!({"type": 7, "data": {"components": m["components"], "allowed_mentions": {"parse": []}}})
    };
    assert_eq!(
        interact(&h, &click(&format!("forget:no:{user}"), &user, Some(G1))).await,
        updated(Card {
            accent: colours::NEUTRAL,
            heading: "GitNotify".into(),
            lines: vec!["Nothing removed.".into()],
            ..Default::default()
        })
    );
    assert_eq!(count(&h.db, "SELECT COUNT(*) FROM discord_people").await, 2);
    let line = "Done: your GitNotify link in this server and 1 notification record(s) are gone. GitNotify won't notify you here unless you link again.";
    assert_eq!(
        interact(&h, &click(&format!("forget:yes:{user}"), &user, Some(G1))).await,
        updated(Card {
            accent: colours::NEUTRAL,
            heading: "GitNotify".into(),
            lines: vec![line.into()],
            ..Default::default()
        })
    );
    let left: Vec<String> =
        sqlx::query_scalar("SELECT github_login FROM discord_people WHERE guild_id = ?")
            .bind(G1)
            .fetch_all(&h.db)
            .await
            .unwrap();
    assert_eq!(left, ["h1n054ur"]);
    let sends: Vec<String> = sqlx::query_scalar("SELECT target FROM sends")
        .fetch_all(&h.db)
        .await
        .unwrap();
    assert_eq!(sends, ["dm:someone-else"]);
    assert_eq!(
        count(&h.db, "SELECT COUNT(*) FROM discord_digests").await,
        0
    );
    assert_eq!(
        audits(&h.db).await,
        [(format!("discord:{user}"), "person.forget".into(), G1.into())]
    );
    assert_eq!(
        forget_me(&h.db, G1, &user, NOW).await.unwrap(),
        notice(
            "Nothing to forget: GitNotify holds no link or notification records for you in this server."
        )
    );
    done(h).await;
}

#[tokio::test]
async fn commands_outside_a_server_and_unknown_commands_are_refused() {
    let h = harness().await;
    let mut dm = command("gitnotify", Some("help"), "u1", "0", G1);
    dm.as_object_mut().unwrap().remove("guild_id");
    assert_eq!(
        interact(&h, &dm).await,
        notice_reply("GitNotify commands work inside a server.")
    );
    assert_eq!(
        interact(&h, &command("nope", None, "u1", "0", G1)).await,
        notice_reply("That command isn't recognised.")
    );
    assert_eq!(
        interact(&h, &command("gitnotify", Some("nope"), "u1", "32", G1)).await,
        notice_reply("That command isn't recognised.")
    );
    done(h).await;
}

#[tokio::test]
async fn sign_in_and_setup_commands_slow_down_after_five_a_minute() {
    let h = harness().await;
    let slow =
        notice_reply("That's a lot of requests in a short time. Give it a minute and try again.");
    for _ in 0..5 {
        assert_ne!(
            interact(&h, &command("link", None, "u1", "0", G1)).await,
            slow
        );
    }
    assert_eq!(
        interact(&h, &command("link", None, "u1", "0", G1)).await,
        slow
    );
    assert_eq!(count(&h.db, "SELECT COUNT(*) FROM link_sessions").await, 5);
    assert_ne!(
        interact(&h, &command("link", None, "u2", "0", G1)).await,
        slow,
        "per person"
    );
    assert_ne!(
        interact(&h, &command("link", None, "u1", "0", "902")).await,
        slow,
        "per server"
    );
    assert_ne!(
        interact(&h, &command("github", Some("connect"), "u1", "32", G1)).await,
        slow,
        "per command"
    );
    for _ in 0..3 {
        assert_ne!(
            interact(&h, &command("gitnotify", Some("help"), "u1", "0", G1)).await,
            slow,
            "help is not limited"
        );
    }
    h.manual.advance(60_000);
    assert_ne!(
        interact(&h, &command("link", None, "u1", "0", G1)).await,
        slow
    );
    done(h).await;
}

#[tokio::test]
async fn the_digest_command_and_its_time_zone_autocomplete_are_routed() {
    let h = harness().await;
    let mut c = command("digest", Some("me"), "u1", "0", G1);
    c["data"]["options"][0]["options"] = json!([{"name": "timezone", "value": "UTC"}]);
    let routed = interact(&h, &c).await;
    assert_eq!(routed["type"], 4);
    assert_eq!(
        routed["data"]["components"][0]["components"][0]["content"],
        "### Digest\nLink your GitHub account first with `/link`: your digest is about your work."
    );
    let auto = |typed: &str| {
        json!({
            "id": "a1",
            "type": 4,
            "guild_id": G1,
            "data": {"name": "digest", "options": [{"name": "me", "type": 1, "options": [
                {"name": "timezone", "value": typed, "focused": true}
            ]}]},
        })
    };
    let out = interact(&h, &auto("gmt-5")).await;
    assert_eq!(out["type"], 8);
    let choices = out["data"]["choices"].as_array().unwrap();
    assert!(choices.contains(&json!({"name": "Etc/GMT-5", "value": "Etc/GMT-5"})));
    assert!(
        choices
            .iter()
            .all(|c| c["name"].as_str().unwrap().to_lowercase().contains("gmt-5"))
    );
    let all = interact(&h, &auto("")).await;
    let all = all["data"]["choices"].as_array().unwrap();
    assert_eq!(all.len(), 25);
    assert_eq!(all[0], json!({"name": "UTC", "value": "UTC"}));
    assert_eq!(time_zones("  new york "), time_zones("new_york"));
    assert!(
        time_zones("new_york")
            .contains(&json!({"name": "America/New_York", "value": "America/New_York"}))
    );
    assert!(time_zones("no-such-zone-anywhere").is_empty());
    done(h).await;
}

// ---------------------------------------------------------------------------------------------------------------
// Part 3: the setup and access wizards, building, the bot's picture and the spinner.

/// setup.test.ts:154: PingFlare is connected to `GUILD` by `ADMIN`.
async fn seed_connected(db: &SqlitePool, repo_id: i64, full_name: &str) {
    sqlx::query(
        "INSERT INTO discord_guild_repos (guild_id, repo_id, installation_id, full_name, connected_by_discord, connected_by_github, created_at)
         VALUES (?, ?, 11, ?, ?, 1, 0)",
    )
    .bind(GUILD)
    .bind(repo_id)
    .bind(full_name)
    .bind(ADMIN)
    .execute(db)
    .await
    .unwrap();
}

/// setup.test.ts:100 interact: an admin's interaction in `GUILD`, with the setup permissions and a reply token.
async fn wizard(h: &H, body: Value) -> Value {
    let mut v = json!({
        "id": "i",
        "token": "itoken",
        "guild_id": GUILD,
        "app_permissions": ALL,
        "member": {"user": {"id": ADMIN}, "permissions": "32"},
    });
    for (k, x) in body.as_object().unwrap() {
        v[k] = x.clone();
    }
    interact(h, &v).await
}

async fn setup_command(h: &H, perms: &str) -> Value {
    wizard(
        h,
        json!({"type": 2, "app_permissions": perms, "data": {"name": "setup"}}),
    )
    .await
}

async fn wizard_click(h: &H, custom_id: &str, values: Option<&[&str]>, user: &str) -> Value {
    let mut data =
        json!({"custom_id": custom_id, "component_type": if values.is_some() { 3 } else { 2 }});
    if let Some(values) = values {
        data["values"] = json!(values);
    }
    wizard(
        h,
        json!({"type": 3, "member": {"user": {"id": user}, "permissions": "32"}, "data": data}),
    )
    .await
}

async fn gitnotify_sub(h: &H, sub: &str) -> Value {
    wizard(
        h,
        json!({"type": 2, "data": {"name": "gitnotify", "options": [{"name": sub, "type": 1}]}}),
    )
    .await
}

/// The 16 character session id in a wizard's custom ids.
fn id_of(v: &Value) -> String {
    let s = v.to_string();
    let at = s.find("setup:").expect("a wizard custom id") + 6;
    s[at..at + 16].to_string()
}

/// Runs the whole wizard for PingFlare with the given roles, then the setup job.
async fn set_up(h: &H, roles: &[&str]) -> String {
    let sid = id_of(&setup_command(h, ALL).await);
    wizard_click(h, &format!("setup:{sid}:roles"), Some(roles), ADMIN).await;
    wizard_click(h, &format!("setup:{sid}:create"), None, ADMIN).await;
    flush(h).await;
    sid
}

fn strings(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

/// setup.ts:910 text, plus the flag an edit of a deferred reply carries.
fn edited(heading: &str, lines: &[&str], accent: u32) -> Value {
    let mut v = text(heading, &strings(lines), accent, &[]);
    v["flags"] = json!(32768);
    v
}

fn ow(roles: &[&str]) -> Value {
    let mut list = vec![
        json!({"id": GUILD, "type": 0, "allow": "0", "deny": ((1u64 << 10) | (1 << 11)).to_string()}),
        json!({"id": APP, "type": 1, "allow": ((1u64 << 10) | (1 << 11) | (1 << 14) | (1 << 16) | (1 << 29)).to_string(), "deny": "0"}),
    ];
    for r in roles {
        list.push(json!({"id": r, "type": 0, "allow": ((1u64 << 10) | (1 << 16)).to_string(), "deny": "0"}));
    }
    Value::Array(list)
}

#[test]
fn the_pure_setup_helpers_match_the_worker() {
    assert_eq!(
        invite(APP),
        format!(
            "https://discord.com/oauth2/authorize?client_id={APP}&scope=bot%20applications.commands&permissions=805391376&integration_type=0"
        )
    );
    assert_eq!(overwrites(GUILD, APP, &strings(&[ROLE])), ow(&[ROLE]));
    assert_eq!(overwrites(GUILD, APP, &[]), ow(&[]));
    for (input, out) in [
        ("PingFlare", "pingflare"),
        ("My Repo.rs", "my-repo-rs"),
        ("--a__b--", "a-b"),
        ("___", "repo"),
        ("", "repo"),
    ] {
        assert_eq!(slug(input), out, "{input}");
    }
    assert_eq!(slug(&"a".repeat(100)), "a".repeat(80));
    let id = session_id();
    assert_eq!(id.len(), 16);
    assert!(
        id.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    );
    assert_ne!(session_id(), id);
    assert_eq!(
        text(
            "Heading",
            &strings(&["a", "b"]),
            colours::WAITING,
            &[("Go", "https://x.test/")]
        ),
        json!({
            "components": [{"type": 17, "accent_color": colours::WAITING, "components": [
                {"type": 10, "content": "### Heading\na\nb"},
                {"type": 1, "components": [{"type": 2, "style": 5, "label": "Go", "url": "https://x.test/"}]}
            ]}],
            "allowed_mentions": {"parse": []}
        })
    );
}

#[tokio::test]
async fn setup_without_the_setup_permissions_says_which_are_missing() {
    let h = harness().await;
    seed_connected(&h.db, PINGFLARE, "h1n054ur/PingFlare").await;
    let mut expected = text(
        "GitNotify needs more permissions here",
        &strings(&[
            "To build channels it needs: **Manage Channels, Manage Roles, Manage Webhooks**. It never needs Administrator, and it never reads messages.",
            "Re-invite it with the setup permissions (you stay in control; you can review them on the next screen):",
        ]),
        colours::WAITING,
        &[("Re-invite with setup permissions", &invite(APP))],
    );
    expected["flags"] = json!(64 | 32768);
    assert_eq!(
        setup_command(&h, "84992").await,
        json!({"type": 4, "data": expected})
    );
    let mut c = command("setup", None, ADMIN, "0", GUILD);
    c["app_permissions"] = json!(ALL);
    assert_eq!(
        interact(&h, &c).await,
        notice_reply("`/setup` needs the **Manage Server** permission.")
    );
    assert_eq!(count(&h.db, "SELECT COUNT(*) FROM setup_sessions").await, 0);
    done(h).await;
}

#[tokio::test]
async fn nothing_connected_means_nothing_to_set_up() {
    let h = harness().await;
    let mut expected = text(
        "Nothing to set up",
        &strings(&["Connect repositories first with `/github connect`."]),
        colours::NEUTRAL,
        &[],
    );
    expected["flags"] = json!(64 | 32768);
    assert_eq!(
        setup_command(&h, ALL).await,
        json!({"type": 4, "data": expected})
    );
    done(h).await;
}

/// The setup wizard for PingFlare (setup.ts:294), without flags.
fn expected_wizard(sid: &str, roles: &[&str], layout: &str, problem: Option<&str>) -> Value {
    let mut intro = "### Set up GitNotify\nPick repositories, a layout, and who can see the channels. They are **private by default**: only server admins (and anyone in the roles you pick, read-only) can see them.".to_string();
    if let Some(p) = problem {
        intro.push_str(&format!("\n**{p}**"));
    }
    json!({
        "components": [{"type": 17, "accent_color": colours::NEUTRAL, "components": [
            {"type": 10, "content": intro},
            {"type": 14, "divider": true, "spacing": 1},
            {"type": 1, "components": [{
                "type": 3, "custom_id": format!("setup:{sid}:repos"), "placeholder": "Repositories",
                "min_values": 1, "max_values": 1,
                "options": [{"label": "h1n054ur/PingFlare", "value": "4001", "default": true}]
            }]},
            {"type": 1, "components": [
                {"type": 2, "style": if layout == "repo" { 1 } else { 2 }, "label": "📁 A category per repository", "custom_id": format!("setup:{sid}:layout:repo")},
                {"type": 2, "style": if layout == "shared" { 1 } else { 2 }, "label": "🗂️ One shared category", "custom_id": format!("setup:{sid}:layout:shared")}
            ]},
            {"type": 1, "components": [{
                "type": 6, "custom_id": format!("setup:{sid}:roles"),
                "placeholder": "Who else can see them (optional, read-only)",
                "min_values": 0, "max_values": 10,
                "default_values": roles.iter().map(|r| json!({"id": r, "type": "role"})).collect::<Vec<_>>()
            }]},
            {"type": 10, "content": format!(
                "-# Will create for h1n054ur/PingFlare · {} · {}",
                if layout == "repo" { "📁 one category each, with #activity and #deploys" } else { "🗂️ one GitNotify category" },
                if roles.is_empty() { "private".to_string() } else { format!("{} role(s) can read", roles.len()) }
            )},
            {"type": 1, "components": [
                {"type": 2, "style": 3, "label": "Create", "custom_id": format!("setup:{sid}:create"), "disabled": false},
                {"type": 2, "style": 2, "label": "Cancel", "custom_id": format!("setup:{sid}:cancel")}
            ]}
        ]}],
        "allowed_mentions": {"parse": []}
    })
}

#[tokio::test]
async fn the_wizard_builds_a_private_category_channels_overwrites_and_webhooks() {
    let h = harness().await;
    seed_connected(&h.db, PINGFLARE, "h1n054ur/PingFlare").await;
    let start = setup_command(&h, ALL).await;
    let sid = id_of(&start);
    let mut first = expected_wizard(&sid, &[], "repo", None);
    first["flags"] = json!(64 | 32768);
    assert_eq!(start, json!({"type": 4, "data": first}));
    let session: (String, String, String, String, String, String, i64, i64) = sqlx::query_as(
        "SELECT guild_id, discord_user_id, repos, roles, layout, status, created_at, expires_at FROM setup_sessions WHERE id = ?",
    )
    .bind(&sid)
    .fetch_one(&h.db)
    .await
    .unwrap();
    assert_eq!(
        session,
        (
            GUILD.into(),
            ADMIN.into(),
            "[4001]".into(),
            "[]".into(),
            "repo".into(),
            "open".into(),
            NOW,
            NOW + 15 * 60 * 1000
        )
    );

    assert_eq!(
        wizard_click(
            &h,
            &format!("setup:{sid}:roles"),
            Some(&[ROLE, "everyone-not-a-role", GUILD]),
            ADMIN
        )
        .await,
        json!({"type": 7, "data": expected_wizard(&sid, &[ROLE], "repo", None)})
    );
    assert_eq!(
        wizard_click(&h, &format!("setup:{sid}:layout:shared"), None, ADMIN).await,
        json!({"type": 7, "data": expected_wizard(&sid, &[ROLE], "shared", None)})
    );
    assert_eq!(
        wizard_click(&h, &format!("setup:{sid}:layout:repo"), None, ADMIN).await,
        json!({"type": 7, "data": expected_wizard(&sid, &[ROLE], "repo", None)})
    );
    let stored: (String, String, String) =
        sqlx::query_as("SELECT repos, roles, layout FROM setup_sessions WHERE id = ?")
            .bind(&sid)
            .fetch_one(&h.db)
            .await
            .unwrap();
    assert_eq!(
        stored,
        ("[4001]".into(), format!("[\"{ROLE}\"]"), "repo".into())
    );
    // Someone else can't drive this wizard.
    assert_eq!(
        wizard_click(&h, &format!("setup:{sid}:create"), None, "intruder").await,
        private_content("Only the person who ran `/setup` can use this.")
    );
    assert!(h.fake.calls().is_empty(), "nothing reached Discord yet");

    let created = wizard_click(&h, &format!("setup:{sid}:create"), None, ADMIN).await;
    assert_eq!(
        created,
        json!({"type": 7, "data": text(
            "<a:gitnotify_loading:5000> Creating channels…",
            &strings(&["This takes a few seconds; this message will update when it's done."]),
            colours::WAITING,
            &[]
        )})
    );
    assert_eq!(
        queued(&h).await,
        [
            json!({"type": "setup", "sessionId": sid, "token": "itoken", "deliveryId": format!("setup:{sid}"), "event": "setup", "repo": "-"})
        ]
    );
    flush(&h).await;

    let channels = h.fake.channels();
    assert_eq!(channels.len(), 3);
    let (category, activity, deploys) = (&channels[0], &channels[1], &channels[2]);
    assert_eq!(
        category,
        &json!({"id": category["id"], "name": "PingFlare", "type": 4, "permission_overwrites": ow(&[ROLE])})
    );
    assert_eq!(
        activity,
        &json!({"id": activity["id"], "name": "activity", "type": 0, "parent_id": category["id"],
            "topic": "GitNotify: live pull request cards for h1n054ur/PingFlare", "permission_overwrites": ow(&[ROLE])})
    );
    assert_eq!(
        deploys,
        &json!({"id": deploys["id"], "name": "deploys", "type": 0, "parent_id": category["id"],
            "topic": "GitNotify: live CI and deploy cards for h1n054ur/PingFlare", "permission_overwrites": ow(&[ROLE])})
    );
    let (a, d) = (
        activity["id"].as_str().unwrap().to_string(),
        deploys["id"].as_str().unwrap().to_string(),
    );
    let hooks = h.fake.world().webhooks.clone();
    assert_eq!(hooks.len(), 2);
    assert_eq!(hooks[0].1.channel, a);
    assert_eq!(hooks[1].1.channel, d);
    let (hook_id, _) = &hooks[0];
    assert_eq!(
        webhook_url(&h.db, Some(&master_key()), GUILD, &a)
            .await
            .unwrap(),
        Some(h.fake.hook_url(hook_id, &format!("tok{hook_id}")))
    );
    let routes: Vec<(String, String, i64, i64)> = sqlx::query_as(
        "SELECT kind, channel_id, paused, needs_repair FROM discord_routes WHERE guild_id = ? ORDER BY kind",
    )
    .bind(GUILD)
    .fetch_all(&h.db)
    .await
    .unwrap();
    assert_eq!(
        routes,
        [
            ("activity".into(), a.clone(), 0, 0),
            ("deploys".into(), d.clone(), 0, 0)
        ]
    );
    let layout: (String, String, Option<String>, Option<String>, String) = sqlx::query_as(
        "SELECT layout, category_id, activity_channel_id, deploys_channel_id, roles FROM discord_layouts WHERE guild_id = ? AND repo_id = 4001",
    )
    .bind(GUILD)
    .fetch_one(&h.db)
    .await
    .unwrap();
    assert_eq!(
        layout,
        (
            "repo".into(),
            category["id"].as_str().unwrap().into(),
            Some(a.clone()),
            Some(d.clone()),
            format!("[\"{ROLE}\"]")
        )
    );
    assert_eq!(
        count(&h.db, "SELECT COUNT(*) FROM repo_settings WHERE repo_id = 4001 AND full_name = 'h1n054ur/PingFlare'").await,
        1
    );
    let edit = h.fake.last_edit();
    assert_eq!(
        edit,
        edited(
            "GitNotify is set up",
            &[
                &format!("✅ h1n054ur/PingFlare: <#{a}> · <#{d}>"),
                "",
                "New pull requests and runs will appear there. `/gitnotify status` shows everything; `/gitnotify repair` fixes anything deleted later.",
            ],
            colours::SUCCESS
        )
    );
    let edit_call = h
        .fake
        .calls()
        .into_iter()
        .find(|c| c.path.ends_with("/messages/@original"))
        .unwrap();
    assert_eq!(edit_call.method, "PATCH");
    assert_eq!(
        edit_call.path,
        format!("/api/v10/webhooks/{APP}/itoken/messages/@original")
    );
    let status: String = sqlx::query_scalar("SELECT status FROM setup_sessions WHERE id = ?")
        .bind(&sid)
        .fetch_one(&h.db)
        .await
        .unwrap();
    assert_eq!(status, "done");
    assert_eq!(
        audits(&h.db).await,
        [
            (
                format!("discord:{ADMIN}"),
                "setup.start".into(),
                format!("{GUILD}:4001")
            ),
            (
                format!("discord:{ADMIN}"),
                "setup.done".into(),
                format!("{GUILD}:4001")
            ),
        ]
    );
    // Every bot call carried the bot token and the bot's user agent.
    for c in h
        .fake
        .calls()
        .iter()
        .filter(|c| c.path.starts_with("/api/v10/") && !c.path.contains("/messages/@original"))
    {
        assert_eq!(
            c.authorization.as_deref(),
            Some("Bot test-bot-token"),
            "{}",
            c.path
        );
    }
    done(h).await;
}

#[tokio::test]
async fn a_shared_layout_puts_every_repository_in_one_gitnotify_category() {
    let h = harness().await;
    seed_connected(&h.db, PINGFLARE, "h1n054ur/PingFlare").await;
    seed_connected(&h.db, 4002, "h1n054ur/Other.Repo").await;
    let sid = id_of(&setup_command(&h, ALL).await);
    wizard_click(
        &h,
        &format!("setup:{sid}:repos"),
        Some(&["4001", "4002", "999"]),
        ADMIN,
    )
    .await;
    wizard_click(&h, &format!("setup:{sid}:layout:shared"), None, ADMIN).await;
    wizard_click(&h, &format!("setup:{sid}:create"), None, ADMIN).await;
    flush(&h).await;
    let names: Vec<(String, i64)> = h
        .fake
        .channels()
        .iter()
        .map(|c| {
            (
                c["name"].as_str().unwrap().to_string(),
                c["type"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        names,
        [
            ("GitNotify".into(), 4),
            ("other-repo-activity".into(), 0),
            ("other-repo-deploys".into(), 0),
            ("pingflare-activity".into(), 0),
            ("pingflare-deploys".into(), 0),
        ],
        "connected_repos order (by full name), one shared category"
    );
    let categories: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT category_id FROM discord_layouts WHERE guild_id = ? AND layout = 'shared'",
    )
    .bind(GUILD)
    .fetch_all(&h.db)
    .await
    .unwrap();
    assert_eq!(categories.len(), 1);
    done(h).await;
}

#[tokio::test]
async fn a_server_follows_at_most_50_repositories() {
    let h = harness().await;
    seed_connected(&h.db, PINGFLARE, "h1n054ur/PingFlare").await;
    for n in 0..50 {
        sqlx::query("INSERT INTO discord_routes (guild_id, repo_id, kind, channel_id, created_at) VALUES (?, ?, 'activity', ?, 0)")
            .bind(GUILD)
            .bind(9000 + n)
            .bind(format!("c{n}"))
            .execute(&h.db)
            .await
            .unwrap();
    }
    let sid = id_of(&setup_command(&h, ALL).await);
    assert_eq!(
        wizard_click(&h, &format!("setup:{sid}:create"), None, ADMIN).await,
        json!({"type": 7, "data": expected_wizard(&sid, &[], "repo", Some("A server can follow up to 50 repositories (Discord's 500-channel limit). Pick fewer."))})
    );
    assert!(queued(&h).await.is_empty());
    done(h).await;
}

#[tokio::test]
async fn cancel_expiry_and_unknown_buttons_end_the_wizard() {
    let h = harness().await;
    seed_connected(&h.db, PINGFLARE, "h1n054ur/PingFlare").await;
    let sid = id_of(&setup_command(&h, ALL).await);
    let update = |heading: &str, lines: &[&str]| json!({"type": 7, "data": text(heading, &strings(lines), colours::NEUTRAL, &[])});
    assert_eq!(
        wizard_click(&h, &format!("setup:{sid}:cancel"), None, ADMIN).await,
        update("Setup cancelled", &["Nothing was created."])
    );
    assert_eq!(
        wizard_click(&h, &format!("setup:{sid}:create"), None, ADMIN).await,
        update(
            "This setup has finished or expired",
            &["Run `/setup` again."]
        )
    );
    assert_eq!(
        wizard_click(&h, "setup:short:create", None, ADMIN).await,
        update("This button isn't recognised.", &[])
    );
    assert_eq!(
        wizard_click(&h, &format!("setup:{sid}:explode"), None, ADMIN).await,
        update("This button isn't recognised.", &[])
    );
    let sid = id_of(&setup_command(&h, ALL).await);
    h.manual.advance(15 * 60 * 1000);
    assert_eq!(
        wizard_click(&h, &format!("setup:{sid}:create"), None, ADMIN).await,
        update(
            "This setup has finished or expired",
            &["Run `/setup` again."]
        )
    );
    let mut no_token = json!({"type": 3, "data": {"custom_id": "x", "component_type": 2}});
    no_token["data"]["custom_id"] = json!(format!(
        "setup:{}:create",
        id_of(&setup_command(&h, ALL).await)
    ));
    let mut v = json!({"id": "i", "guild_id": GUILD, "app_permissions": ALL, "member": {"user": {"id": ADMIN}, "permissions": "32"}});
    for (k, x) in no_token.as_object().unwrap() {
        v[k] = x.clone();
    }
    assert_eq!(
        interact(&h, &v).await,
        update(
            "Discord didn't send a reply token; run `/setup` again.",
            &[]
        )
    );
    assert!(queued(&h).await.is_empty());
    done(h).await;
}

#[tokio::test]
async fn a_refused_channel_shows_why_and_keeps_what_was_made() {
    let h = harness().await;
    seed_connected(&h.db, PINGFLARE, "h1n054ur/PingFlare").await;
    let sid = id_of(&setup_command(&h, ALL).await);
    h.fake.world().refuse_channels = true;
    wizard_click(&h, &format!("setup:{sid}:create"), None, ADMIN).await;
    flush(&h).await;
    assert_eq!(
        h.fake.last_edit(),
        edited(
            "Setup finished with problems",
            &[
                "❌ h1n054ur/PingFlare: Discord refused creating PingFlare \\(missing permission\\).",
                "",
                "Run `/setup` again after fixing the problem; what was created is kept.",
            ],
            colours::FAILURE
        )
    );
    let status: String = sqlx::query_scalar("SELECT status FROM setup_sessions WHERE id = ?")
        .bind(&sid)
        .fetch_one(&h.db)
        .await
        .unwrap();
    assert_eq!(status, "failed");
    assert_eq!(
        audits(&h.db).await.last().unwrap(),
        &(
            format!("discord:{ADMIN}"),
            "setup.partial".into(),
            format!("{GUILD}:4001")
        )
    );
    done(h).await;
}

#[tokio::test]
async fn everything_set_up_points_to_access_repair_and_connect() {
    let h = harness().await;
    seed_connected(&h.db, PINGFLARE, "h1n054ur/PingFlare").await;
    set_up(&h, &[]).await;
    let mut expected = text(
        "Nothing to set up",
        &strings(&[
            "Every connected repository already has its channels.",
            "",
            "To change who can see them: `/gitnotify access`.",
            "If channels or categories were deleted or moved: `/gitnotify repair`.",
            "To add repositories: `/github connect`.",
        ]),
        colours::NEUTRAL,
        &[],
    );
    expected["flags"] = json!(64 | 32768);
    assert_eq!(
        setup_command(&h, ALL).await,
        json!({"type": 4, "data": expected})
    );
    done(h).await;
}

#[tokio::test]
async fn access_changes_which_roles_can_read_never_everyone_only_for_the_admin_who_ran_it() {
    let h = harness().await;
    seed_connected(&h.db, PINGFLARE, "h1n054ur/PingFlare").await;
    set_up(&h, &[ROLE]).await;
    h.fake.take();
    let start = gitnotify_sub(&h, "access").await;
    assert_eq!(start["type"], 4);
    assert_eq!(start["data"]["flags"], 64 | 32768);
    let sid = id_of(&start);
    let shown = start.to_string();
    assert!(shown.contains(&format!("• h1n054ur/PingFlare: <@&{ROLE}> can read")));
    assert!(
        shown.contains(&format!("{{\"id\":\"{ROLE}\",\"type\":\"role\"}}")),
        "today's roles preselected"
    );
    let mode: (String, String, String) =
        sqlx::query_as("SELECT mode, roles, repos FROM setup_sessions WHERE id = ?")
            .bind(&sid)
            .fetch_one(&h.db)
            .await
            .unwrap();
    assert_eq!(
        mode,
        ("access".into(), format!("[\"{ROLE}\"]"), "[4001]".into())
    );
    assert_eq!(
        wizard_click(&h, &format!("setup:{sid}:create"), None, "intruder").await,
        private_content("Only the person who ran `/setup` can use this.")
    );
    wizard_click(
        &h,
        &format!("setup:{sid}:roles"),
        Some(&[ROLE2, GUILD]),
        ADMIN,
    )
    .await;
    let apply = wizard_click(&h, &format!("setup:{sid}:create"), None, ADMIN).await;
    assert_eq!(
        apply,
        json!({"type": 7, "data": text(
            "<a:gitnotify_loading:5000> Updating access…",
            &strings(&["This message will update when it's done."]),
            colours::WAITING,
            &[]
        )})
    );
    assert_eq!(
        queued(&h).await,
        [
            json!({"type": "setup", "sessionId": sid, "token": "itoken", "deliveryId": format!("access:{sid}"), "event": "access", "repo": "-"})
        ]
    );
    flush(&h).await;
    for ch in h.fake.channels() {
        let ids: Vec<String> = ch["permission_overwrites"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["id"].as_str().unwrap().to_string())
            .collect();
        assert!(ids.contains(&ROLE2.to_string()));
        assert!(!ids.contains(&ROLE.to_string()));
        assert_eq!(ids.iter().filter(|i| *i == GUILD).count(), 1);
    }
    let calls = h.fake.calls();
    assert_eq!(calls.iter().filter(|c| c.method == "DELETE").count(), 3);
    let put = calls.iter().find(|c| c.method == "PUT").unwrap();
    assert_eq!(
        put.body,
        json!({"type": 0, "allow": ((1u64 << 10) | (1 << 16)).to_string(), "deny": "0"})
    );
    let roles: String = sqlx::query_scalar("SELECT roles FROM discord_layouts WHERE guild_id = ?")
        .bind(GUILD)
        .fetch_one(&h.db)
        .await
        .unwrap();
    assert_eq!(roles, format!("[\"{ROLE2}\"]"));
    assert_eq!(
        h.fake.last_edit(),
        edited(
            "Access updated",
            &[&format!("✅ h1n054ur/PingFlare: <@&{ROLE2}> can read")],
            colours::SUCCESS
        )
    );
    assert_eq!(
        audits(&h.db).await[2..].to_vec(),
        [
            (
                format!("discord:{ADMIN}"),
                "access.start".into(),
                format!("{GUILD}:4001")
            ),
            (
                format!("discord:{ADMIN}"),
                "access.done".into(),
                format!("{GUILD}:{ROLE2}")
            ),
        ]
    );
    // And repair now restores the new access, not the old.
    let activity = h.fake.channels()[1]["id"].as_str().unwrap().to_string();
    h.fake.world().channels[&activity]["permission_overwrites"] = json!([]);
    gitnotify_sub(&h, "repair").await;
    flush(&h).await;
    let ids = h.fake.world().channels[&activity]["permission_overwrites"].to_string();
    assert!(ids.contains(ROLE2));
    done(h).await;
}

#[tokio::test]
async fn access_with_nothing_set_up_has_nothing_to_change() {
    let h = harness().await;
    let mut expected = text(
        "Nothing to change",
        &strings(&["Nothing here was set up by `/setup` yet."]),
        colours::NEUTRAL,
        &[],
    );
    expected["flags"] = json!(64 | 32768);
    assert_eq!(
        gitnotify_sub(&h, "access").await,
        json!({"type": 4, "data": expected})
    );
    done(h).await;
}

#[tokio::test]
async fn webhooks_carry_the_bots_picture_and_working_messages_show_the_spinner() {
    let h = harness().await;
    h.fake.world().avatar = true;
    seed_connected(&h.db, PINGFLARE, "h1n054ur/PingFlare").await;
    let sid = id_of(&setup_command(&h, ALL).await);
    let created = wizard_click(&h, &format!("setup:{sid}:create"), None, ADMIN).await;
    let emojis = h.fake.world().emojis.clone();
    assert_eq!(emojis, [json!({"id": "5000", "name": "gitnotify_loading"})]);
    assert!(
        created
            .to_string()
            .contains("<a:gitnotify_loading:5000> Creating channels")
    );
    flush(&h).await;
    let hooks = h.fake.world().webhooks.clone();
    let avatars: Vec<Option<String>> = hooks.iter().map(|(_, h)| h.avatar.clone()).collect();
    assert_eq!(
        avatars,
        [
            Some("data:image/png;base64,iVBORw==".to_string()),
            Some("data:image/png;base64,iVBORw==".to_string())
        ]
    );
    let calls = h.fake.calls();
    let cdn: Vec<_> = calls
        .iter()
        .filter(|c| c.path.starts_with("/avatars/"))
        .collect();
    assert_eq!(cdn.len(), 1, "the picture is fetched once per process");
    assert_eq!(cdn[0].path, format!("/avatars/{APP}/abc123.png"));
    assert_eq!(cdn[0].query.as_deref(), Some("size=256"));
    assert_eq!(
        calls
            .iter()
            .filter(|c| c.path == "/api/v10/users/@me")
            .count(),
        1
    );
    assert_eq!(
        calls
            .iter()
            .filter(|c| c.path == "/api/v10/applications/@me")
            .count(),
        0
    );
    let made: Vec<_> = calls
        .iter()
        .filter(|c| c.method == "POST" && c.path.ends_with("/webhooks"))
        .collect();
    assert_eq!(
        made[0].body,
        json!({"name": "GitNotify", "avatar": "data:image/png;base64,iVBORw=="})
    );
    // A webhook made before pictures: repair adds it, and says so once.
    h.fake.world().webhooks[0].1.avatar = None;
    gitnotify_sub(&h, "repair").await;
    flush(&h).await;
    assert_eq!(h.fake.world().webhooks[0].1.avatar.as_deref(), Some("set"));
    let patch = h
        .fake
        .calls()
        .into_iter()
        .find(|c| c.method == "PATCH" && c.path == format!("/api/v10/webhooks/{}", hooks[0].0))
        .unwrap();
    assert_eq!(
        patch.body,
        json!({"avatar": "data:image/png;base64,iVBORw=="})
    );
    assert!(
        h.fake
            .last_edit()
            .to_string()
            .contains("🔧 h1n054ur/PingFlare: restored GitNotify's picture on #activity")
    );
    gitnotify_sub(&h, "repair").await;
    flush(&h).await;
    assert!(
        h.fake
            .last_edit()
            .to_string()
            .contains("✅ h1n054ur/PingFlare: fine")
    );
    done(h).await;
}

#[tokio::test]
async fn without_a_picture_webhooks_are_made_without_one() {
    let h = harness().await;
    seed_connected(&h.db, PINGFLARE, "h1n054ur/PingFlare").await;
    set_up(&h, &[]).await;
    let calls = h.fake.calls();
    assert_eq!(
        calls
            .iter()
            .filter(|c| c.path == "/api/v10/applications/@me")
            .count(),
        1
    );
    assert!(calls.iter().all(|c| !c.path.starts_with("/avatars/")));
    let made: Vec<_> = calls
        .iter()
        .filter(|c| c.method == "POST" && c.path.ends_with("/webhooks"))
        .collect();
    assert_eq!(made.len(), 2);
    assert_eq!(made[0].body, json!({"name": "GitNotify"}));
    done(h).await;
}

// ---------------------------------------------------------------------------------------------------------------
// Part 4: repair.

#[tokio::test]
async fn repair_needs_manage_server_and_a_reply_token() {
    let h = harness().await;
    let mut c = command("gitnotify", Some("repair"), ADMIN, "0", GUILD);
    assert_eq!(
        interact(&h, &c).await,
        notice_reply("`/gitnotify repair` needs the **Manage Server** permission.")
    );
    c["member"]["permissions"] = json!("32");
    c.as_object_mut().unwrap().remove("token");
    assert_eq!(
        interact(&h, &c).await,
        notice_reply("Discord didn't send a reply token; try again.")
    );
    assert!(queued(&h).await.is_empty());
    done(h).await;
}

#[tokio::test]
async fn repair_recreates_a_deleted_channel_with_the_recorded_access() {
    let h = harness().await;
    seed_connected(&h.db, PINGFLARE, "h1n054ur/PingFlare").await;
    set_up(&h, &[ROLE]).await;
    let channels = h.fake.channels();
    let category = channels[0]["id"].as_str().unwrap().to_string();
    let deploys = channels[2]["id"].as_str().unwrap().to_string();
    h.fake.world().channels.remove(&deploys);
    let answer = gitnotify_sub(&h, "repair").await;
    assert_eq!(answer, json!({"type": 5, "data": {"flags": 64}}));
    assert_eq!(
        queued(&h).await,
        [
            json!({"type": "repair", "guildId": GUILD, "userId": ADMIN, "token": "itoken", "deliveryId": format!("repair:{GUILD}"), "event": "repair", "repo": "-"})
        ]
    );
    flush(&h).await;
    let restored = h.fake.channels().last().unwrap().clone();
    assert_eq!(restored["name"], "deploys");
    assert_eq!(restored["parent_id"], json!(category));
    assert_eq!(restored["permission_overwrites"], ow(&[ROLE]));
    let route: (String, i64, i64) = sqlx::query_as(
        "SELECT channel_id, needs_repair, paused FROM discord_routes WHERE guild_id = ? AND kind = 'deploys'",
    )
    .bind(GUILD)
    .fetch_one(&h.db)
    .await
    .unwrap();
    assert_eq!(route, (restored["id"].as_str().unwrap().to_string(), 0, 0));
    assert_eq!(
        h.fake.last_edit(),
        edited(
            "GitNotify repair",
            &["🔧 h1n054ur/PingFlare: restored #deploys"],
            colours::NEUTRAL
        )
    );
    assert_eq!(
        audits(&h.db).await.last().unwrap(),
        &(format!("discord:{ADMIN}"), "repair".into(), GUILD.into())
    );
    // Nothing missing: repair changes nothing and says so.
    let before = h.fake.channels().len();
    gitnotify_sub(&h, "repair").await;
    flush(&h).await;
    assert_eq!(h.fake.channels().len(), before);
    assert_eq!(
        h.fake.last_edit(),
        edited(
            "GitNotify repair",
            &["✅ h1n054ur/PingFlare: fine"],
            colours::NEUTRAL
        )
    );
    done(h).await;
}

#[tokio::test]
async fn repair_recreates_a_deleted_category_puts_channels_back_and_restores_privacy() {
    let h = harness().await;
    seed_connected(&h.db, PINGFLARE, "h1n054ur/PingFlare").await;
    set_up(&h, &[ROLE]).await;
    let channels = h.fake.channels();
    let (category, activity, deploys) = (
        channels[0]["id"].as_str().unwrap().to_string(),
        channels[1]["id"].as_str().unwrap().to_string(),
        channels[2]["id"].as_str().unwrap().to_string(),
    );
    {
        let mut w = h.fake.world();
        w.channels.remove(&category);
        w.channels[&activity]["parent_id"] = Value::Null;
        w.channels[&deploys]["parent_id"] = Value::Null;
        w.channels[&activity]["permission_overwrites"] = json!([]);
    }
    gitnotify_sub(&h, "repair").await;
    flush(&h).await;
    let fresh = h
        .fake
        .channels()
        .into_iter()
        .find(|c| c["type"] == 4)
        .unwrap();
    assert_eq!(fresh["name"], "PingFlare");
    assert_eq!(fresh["permission_overwrites"], ow(&[ROLE]));
    let w = h.fake.world().channels.clone();
    assert_eq!(w[&activity]["parent_id"], fresh["id"]);
    assert_eq!(w[&deploys]["parent_id"], fresh["id"]);
    assert_eq!(w[&activity]["permission_overwrites"], ow(&[ROLE]));
    assert_eq!(
        w[&activity]["permission_overwrites"],
        w[&deploys]["permission_overwrites"]
    );
    let moved = h
        .fake
        .calls()
        .into_iter()
        .find(|c| {
            c.method == "PATCH"
                && c.path == format!("/api/v10/channels/{activity}")
                && c.body.get("parent_id").is_some()
        })
        .unwrap();
    assert_eq!(
        moved.body,
        json!({"parent_id": fresh["id"], "lock_permissions": false})
    );
    assert_eq!(
        h.fake.last_edit(),
        edited(
            "GitNotify repair",
            &[
                "🔧 h1n054ur/PingFlare: restored category, #activity's place in its category, #activity's privacy, #deploys's place in its category"
            ],
            colours::NEUTRAL
        )
    );
    let stored: String =
        sqlx::query_scalar("SELECT category_id FROM discord_layouts WHERE guild_id = ?")
            .bind(GUILD)
            .fetch_one(&h.db)
            .await
            .unwrap();
    assert_eq!(json!(stored), fresh["id"]);
    // Everything is where it was recorded: a second repair has nothing to do.
    gitnotify_sub(&h, "repair").await;
    flush(&h).await;
    assert_eq!(
        h.fake.last_edit(),
        edited(
            "GitNotify repair",
            &["✅ h1n054ur/PingFlare: fine"],
            colours::NEUTRAL
        )
    );
    done(h).await;
}

#[tokio::test]
async fn repair_never_widens_access_beyond_what_was_recorded() {
    let h = harness().await;
    seed_connected(&h.db, PINGFLARE, "h1n054ur/PingFlare").await;
    set_up(&h, &[]).await;
    let deploys = h.fake.channels()[2]["id"].as_str().unwrap().to_string();
    // Someone opened #deploys to @everyone and added a role by hand.
    h.fake.world().channels[&deploys]["permission_overwrites"] = json!([
        {"id": GUILD, "type": 0, "allow": "1024", "deny": "0"},
        {"id": ROLE, "type": 0, "allow": "1024", "deny": "0"}
    ]);
    gitnotify_sub(&h, "repair").await;
    flush(&h).await;
    assert_eq!(
        h.fake.world().channels[&deploys]["permission_overwrites"],
        ow(&[]),
        "exactly the recorded access, the hand-made role is gone"
    );
    let put = h
        .fake
        .calls()
        .into_iter()
        .find(|c| c.method == "PATCH" && c.path == format!("/api/v10/channels/{deploys}"))
        .unwrap();
    assert_eq!(put.body, json!({"permission_overwrites": ow(&[])}));
    assert!(
        h.fake
            .last_edit()
            .to_string()
            .contains("restored #deploys's privacy")
    );
    assert!(
        h.fake.calls().iter().all(|c| c.method != "PUT"),
        "repair never adds a role"
    );
    done(h).await;
}

#[tokio::test]
async fn kicked_and_re_added_repairs_by_itself_without_duplicates_and_an_admin_rebuilds() {
    let h = harness().await;
    seed_connected(&h.db, PINGFLARE, "h1n054ur/PingFlare").await;
    set_up(&h, &[]).await;
    {
        let mut w = h.fake.world();
        let ids: Vec<String> = w.channels.keys().cloned().collect();
        w.hidden.extend(ids);
    }
    let before = h.fake.channels().len();
    let edits = h.fake.world().edits.len();
    h.services
        .queue
        .send(&Job::Repair(RepairJob {
            guild_id: GUILD.into(),
            user_id: String::new(),
            token: None,
            tag: Tag {
                delivery_id: "r-auto".into(),
                event: "repair".into(),
                repo: "-".into(),
            },
        }))
        .await
        .unwrap();
    flush(&h).await;
    assert_eq!(h.fake.channels().len(), before);
    assert_eq!(
        h.fake.world().edits.len(),
        edits,
        "nothing to edit without a token"
    );
    let routes: Vec<(i64, i64)> =
        sqlx::query_as("SELECT paused, needs_repair FROM discord_routes WHERE guild_id = ?")
            .bind(GUILD)
            .fetch_all(&h.db)
            .await
            .unwrap();
    assert_eq!(routes, [(1, 1), (1, 1)]);
    assert_eq!(
        audits(&h.db).await.last().unwrap(),
        &("gitnotify".into(), "repair".into(), GUILD.into())
    );
    gitnotify_sub(&h, "repair").await;
    flush(&h).await;
    assert_eq!(h.fake.channels().len(), before + 3);
    let edit = h.fake.last_edit().to_string();
    assert!(edit.contains("could no longer see the old category, #activity, #deploys"));
    let routes: Vec<(i64, i64)> =
        sqlx::query_as("SELECT paused, needs_repair FROM discord_routes WHERE guild_id = ?")
            .bind(GUILD)
            .fetch_all(&h.db)
            .await
            .unwrap();
    assert_eq!(routes, [(0, 0), (0, 0)]);
    done(h).await;
}

#[tokio::test]
async fn repair_reports_hand_made_routes_and_an_empty_server() {
    let h = harness().await;
    gitnotify_sub(&h, "repair").await;
    flush(&h).await;
    assert_eq!(
        h.fake.last_edit(),
        edited(
            "GitNotify repair",
            &["Nothing set up by `/setup` in this server yet."],
            colours::NEUTRAL
        )
    );
    seed_repo(&h.db, 4242, "o/hand-made").await;
    sqlx::query("INSERT INTO discord_routes (guild_id, repo_id, kind, channel_id, created_at, paused, needs_repair) VALUES (?, 4242, 'activity', 'h1', 0, 1, 1), (?, 4242, 'deploys', 'h2', 0, 1, 1)")
        .bind(GUILD)
        .bind(GUILD)
        .execute(&h.db)
        .await
        .unwrap();
    gitnotify_sub(&h, "repair").await;
    flush(&h).await;
    assert_eq!(
        h.fake.last_edit(),
        edited(
            "GitNotify repair",
            &[
                "⚠️ o/hand\\-made: channels made by hand; re-add its webhook (not created by /setup)"
            ],
            colours::NEUTRAL
        )
    );
    done(h).await;
}

// ---------------------------------------------------------------------------------------------------------------
// Part 5: the admin API, Event Webhooks and the logs.

async fn admin(
    h: &H,
    method: &str,
    path: &str,
    body: Option<Value>,
    token: Option<&str>,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(format!("/admin{path}"))
        .header("content-type", "application/json");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let body = body
        .map(|b| Body::from(b.to_string()))
        .unwrap_or_else(Body::empty);
    let response = h
        .app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into())),
    )
}

#[tokio::test]
async fn admin_refuses_a_missing_or_wrong_token() {
    let h = harness().await;
    let unauthorized = (StatusCode::UNAUTHORIZED, json!({"error": "unauthorized"}));
    assert_eq!(
        admin(&h, "GET", "/discord/guilds/1", None, Some("nope")).await,
        unauthorized
    );
    assert_eq!(
        admin(&h, "GET", "/discord/guilds/1", None, None).await,
        unauthorized
    );
    assert_eq!(
        admin(&h, "POST", "/discord/commands", None, Some("")).await,
        unauthorized
    );
    let raw = h
        .app
        .clone()
        .oneshot(
            Request::get("/admin/discord/guilds/1")
                .header("authorization", ADMIN_TOKEN)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        raw.status(),
        StatusCode::OK,
        "a bare token passes, as the Worker's optional Bearer prefix"
    );
    let no_token = harness_with(Options {
        admin_token: None,
        ..Default::default()
    })
    .await;
    assert_eq!(
        admin(
            &no_token,
            "GET",
            "/discord/guilds/1",
            None,
            Some(ADMIN_TOKEN)
        )
        .await,
        unauthorized
    );
    let no_discord = harness_with(Options {
        with_discord: false,
        ..Default::default()
    })
    .await;
    assert_eq!(
        admin(
            &no_discord,
            "GET",
            "/discord/guilds/1",
            None,
            Some(ADMIN_TOKEN)
        )
        .await,
        unauthorized
    );
    assert_eq!(
        admin(&h, "GET", "/discord/nothing-here", None, Some(ADMIN_TOKEN)).await,
        (StatusCode::NOT_FOUND, json!({"error": "not found"}))
    );
    assert!(h.fake.calls().is_empty());
    done(h).await;
    done(no_token).await;
    done(no_discord).await;
}

#[tokio::test]
async fn admin_adds_an_encrypted_webhook_then_a_route_then_a_person() {
    let h = harness().await;
    h.fake.add_hook("600", "6001", "6000");
    let add = admin(
        &h,
        "POST",
        "/discord/webhooks",
        Some(json!({"url": "https://discord.com/api/webhooks/600/tok-en"})),
        Some(ADMIN_TOKEN),
    )
    .await;
    assert_eq!(
        add,
        (
            StatusCode::OK,
            json!({"guildId": "6000", "channelId": "6001", "webhookId": "600", "applicationOwned": true})
        )
    );
    let described = h.fake.calls();
    assert_eq!(described.len(), 1);
    assert_eq!(described[0].method, "GET");
    assert_eq!(described[0].path, "/api/webhooks/600/tok-en");
    let stored: String =
        sqlx::query_scalar("SELECT url_ciphertext FROM discord_webhooks WHERE channel_id = '6001'")
            .fetch_one(&h.db)
            .await
            .unwrap();
    assert!(!stored.contains("tok-en"));
    assert_eq!(
        webhook_url(&h.db, Some(&master_key()), "6000", "6001")
            .await
            .unwrap(),
        Some("https://discord.com/api/webhooks/600/tok-en".into())
    );
    assert_eq!(
        webhook_url(&h.db, Some(&master_key()), "other", "6001")
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        count(
            &h.db,
            "SELECT COUNT(*) FROM discord_guilds WHERE guild_id = '6000'"
        )
        .await,
        1
    );
    assert_eq!(
        admin(&h, "POST", "/discord/routes", Some(json!({"guildId": "6000", "channelId": "9999", "kind": "activity", "repoId": 1, "fullName": "o/r"})), Some(ADMIN_TOKEN)).await,
        (StatusCode::BAD_REQUEST, json!({"error": "add that channel's webhook first"}))
    );
    assert_eq!(
        admin(&h, "POST", "/discord/routes", Some(json!({"guildId": "6000", "channelId": "6001", "kind": "activity", "repoId": 1, "fullName": "o/r", "ciPath": ".github/workflows/ci.yml"})), Some(ADMIN_TOKEN)).await,
        (StatusCode::OK, json!({"ok": true}))
    );
    let ci: String = sqlx::query_scalar("SELECT ci_path FROM repo_settings WHERE repo_id = 1")
        .fetch_one(&h.db)
        .await
        .unwrap();
    assert_eq!(ci, ".github/workflows/ci.yml");
    assert_eq!(
        admin(
            &h,
            "POST",
            "/discord/people",
            Some(json!({"guildId": "6000", "discordUserId": "u1", "githubLogin": "someone"})),
            Some(ADMIN_TOKEN)
        )
        .await,
        (StatusCode::OK, json!({"ok": true}))
    );
    assert_eq!(
        admin(&h, "GET", "/discord/guilds/6000", None, Some(ADMIN_TOKEN)).await,
        (
            StatusCode::OK,
            json!({
                "guildId": "6000",
                "routes": [{"repo_id": 1, "full_name": "o/r", "kind": "activity", "channel_id": "6001"}],
                "people": [{"github": "someone", "discord": "u1", "notify": "dm"}]
            })
        )
    );
    assert_eq!(
        audits(&h.db).await,
        [
            ("admin".into(), "webhook.add".into(), "6000:6001".into()),
            ("admin".into(), "route.add".into(), "6000:1:activity".into()),
            ("admin".into(), "person.add".into(), "6000:someone".into()),
        ]
    );
    let text = add.1.to_string();
    assert!(!text.contains("tok-en"));
    done(h).await;
}

#[tokio::test]
async fn admin_rejects_anything_that_isnt_a_known_discord_webhook_or_a_complete_route() {
    let h = harness().await;
    for url in [
        "https://evil.example/hook",
        "http://discord.com/api/webhooks/600/tok",
        "https://discord.com/api/webhooks/abc/tok",
        "https://discord.com/api/webhooks/600/tok/extra",
    ] {
        assert_eq!(
            admin(
                &h,
                "POST",
                "/discord/webhooks",
                Some(json!({"url": url})),
                Some(ADMIN_TOKEN)
            )
            .await,
            (
                StatusCode::BAD_REQUEST,
                json!({"error": "a Discord webhook URL is required"})
            ),
            "{url}"
        );
    }
    assert!(
        h.fake.calls().is_empty(),
        "nothing is fetched for a refused URL"
    );
    assert_eq!(
        admin(
            &h,
            "POST",
            "/discord/webhooks",
            Some(json!({"url": "https://discordapp.com/api/webhooks/601/tok"})),
            Some(ADMIN_TOKEN)
        )
        .await,
        (
            StatusCode::BAD_REQUEST,
            json!({"error": "Discord does not know that webhook"})
        )
    );
    assert_eq!(
        admin(&h, "POST", "/discord/routes", Some(json!({"guildId": "6000", "channelId": "6001", "kind": "chat", "repoId": 1, "fullName": "o/r"})), Some(ADMIN_TOKEN)).await,
        (StatusCode::BAD_REQUEST, json!({"error": "guildId, channelId, kind (activity|deploys), repoId and fullName are required"}))
    );
    assert_eq!(
        admin(
            &h,
            "POST",
            "/discord/people",
            Some(json!({"guildId": "6000"})),
            Some(ADMIN_TOKEN)
        )
        .await,
        (
            StatusCode::BAD_REQUEST,
            json!({"error": "guildId, discordUserId and githubLogin are required"})
        )
    );
    assert_eq!(
        admin(
            &h,
            "DELETE",
            "/discord/messages",
            Some(json!({"guildId": "6000"})),
            Some(ADMIN_TOKEN)
        )
        .await,
        (
            StatusCode::BAD_REQUEST,
            json!({"error": "guildId, channelId and messageId are required"})
        )
    );
    assert_eq!(
        admin(
            &h,
            "DELETE",
            "/discord/messages",
            Some(json!({"guildId": "6000", "channelId": "6001", "messageId": "m"})),
            Some(ADMIN_TOKEN)
        )
        .await,
        (
            StatusCode::BAD_REQUEST,
            json!({"error": "no webhook for that channel"})
        )
    );
    done(h).await;
}

#[tokio::test]
async fn admin_registers_the_command_set_with_the_bot_token() {
    let h = harness().await;
    let (status, body) = admin(&h, "POST", "/discord/commands", None, Some(ADMIN_TOKEN)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"status": 200, "names": ["gitnotify", "setup", "github", "link", "notify", "digest", "forget-me"]})
    );
    let calls = h.fake.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].method, "PUT");
    assert_eq!(
        calls[0].path,
        format!("/api/v10/applications/{APP}/commands")
    );
    assert_eq!(
        calls[0].authorization.as_deref(),
        Some("Bot test-bot-token")
    );
    assert_eq!(calls[0].content_type.as_deref(), Some("application/json"));
    assert_eq!(calls[0].body, commands());
    assert_eq!(
        audits(&h.db).await,
        [(
            "admin".into(),
            "commands.register".into(),
            "gitnotify,setup,github,link,notify,digest,forget-me".into()
        )]
    );
    done(h).await;
}

#[tokio::test]
async fn admin_runs_health_and_repair_removes_cards_and_reads_layouts() {
    let h = harness().await;
    ensure_guild(&h.db, "6100", NOW).await.unwrap();
    assert_eq!(
        admin(
            &h,
            "POST",
            "/discord/health",
            Some(json!({"guildId": "6100"})),
            Some(ADMIN_TOKEN)
        )
        .await,
        (StatusCode::OK, json!({"checked": 1, "removed": []}))
    );
    h.fake.world().gone_guilds.insert("6100".into());
    assert_eq!(
        admin(&h, "POST", "/discord/health", None, Some(ADMIN_TOKEN)).await,
        (StatusCode::OK, json!({"checked": 1, "removed": ["6100"]}))
    );
    assert_eq!(
        admin(
            &h,
            "POST",
            "/discord/repair",
            Some(json!({"guildId": "12"})),
            Some(ADMIN_TOKEN)
        )
        .await,
        (
            StatusCode::BAD_REQUEST,
            json!({"error": "guildId is required"})
        )
    );
    assert_eq!(
        admin(
            &h,
            "POST",
            "/discord/repair",
            Some(json!({"guildId": GUILD})),
            Some(ADMIN_TOKEN)
        )
        .await,
        (StatusCode::ACCEPTED, json!({"queued": true}))
    );
    assert_eq!(
        queued(&h).await,
        [
            json!({"type": "repair", "guildId": GUILD, "userId": "", "deliveryId": format!("repair:{GUILD}:{}", h.manual.now()), "event": "repair", "repo": "-"})
        ]
    );
    flush(&h).await;

    seed_connected(&h.db, PINGFLARE, "h1n054ur/PingFlare").await;
    set_up(&h, &[ROLE]).await;
    let channels = h.fake.channels();
    let ids: Vec<String> = channels
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect();
    let layouts = admin(
        &h,
        "GET",
        &format!("/discord/guilds/{GUILD}/layouts"),
        None,
        Some(ADMIN_TOKEN),
    )
    .await;
    let channel = |id: &String, name: &str| json!({"id": id, "name": name, "exists": true, "everyoneCanView": false, "rolesThatCanView": [ROLE], "botMember": true});
    assert_eq!(
        layouts,
        (
            StatusCode::OK,
            json!([{"repoId": 4001, "channels": [channel(&ids[0], "PingFlare"), channel(&ids[1], "activity"), channel(&ids[2], "deploys")]}])
        )
    );

    sqlx::query("INSERT INTO discord_messages (entity, channel_id, guild_id, message_id, updated_at) VALUES ('pr:1:1', ?, ?, 'm-1', 0)")
        .bind(&ids[1])
        .bind(GUILD)
        .execute(&h.db)
        .await
        .unwrap();
    h.fake.take();
    assert_eq!(
        admin(
            &h,
            "DELETE",
            "/discord/messages",
            Some(json!({"guildId": GUILD, "channelId": ids[1], "messageId": "m-1"})),
            Some(ADMIN_TOKEN)
        )
        .await,
        (StatusCode::OK, json!({"outcome": "sent", "status": 204}))
    );
    let calls = h.fake.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].method, "DELETE");
    assert!(calls[0].path.ends_with("/messages/m-1"));
    assert_eq!(
        count(&h.db, "SELECT COUNT(*) FROM discord_messages").await,
        0
    );
    let actions: Vec<String> = audits(&h.db)
        .await
        .into_iter()
        .filter(|a| a.0 == "admin")
        .map(|a| a.1)
        .collect();
    assert_eq!(actions, ["repair.queued", "message.delete"]);
    done(h).await;
}

fn event(kind: &str, data: Value) -> Value {
    json!({"version": 1, "type": 1, "event": {"type": kind, "data": data}})
}

#[tokio::test]
async fn events_record_a_server_install_and_ignore_user_installs_and_deauthorizations() {
    let h = harness().await;
    assert_eq!(
        signed(&h, "/discord/events", &json!({"version": 1, "type": 0})).await,
        (StatusCode::NO_CONTENT, Value::Null)
    );
    assert_eq!(
        signed(&h, "/discord/events", &json!({"version": 1, "type": 7})).await,
        (StatusCode::NO_CONTENT, Value::Null)
    );
    assert_eq!(
        signed(
            &h,
            "/discord/events",
            &event("APPLICATION_AUTHORIZED", json!({"integration_type": 0, "scopes": ["bot", "applications.commands"], "user": {"id": "u9"}, "guild": {"id": "900"}}))
        )
        .await,
        (StatusCode::NO_CONTENT, Value::Null)
    );
    let row: (String, Option<String>, Option<String>, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT status, installed_by, scopes, installed_at, removed_at FROM discord_guilds WHERE guild_id = '900'",
    )
    .fetch_one(&h.db)
    .await
    .unwrap();
    assert_eq!(
        row,
        (
            "active".into(),
            Some("u9".into()),
            Some("bot applications.commands".into()),
            Some(NOW),
            None
        )
    );
    signed(
        &h,
        "/discord/events",
        &event(
            "APPLICATION_AUTHORIZED",
            json!({"integration_type": 1, "user": {"id": "u9"}}),
        ),
    )
    .await;
    signed(
        &h,
        "/discord/events",
        &event("APPLICATION_DEAUTHORIZED", json!({"user": {"id": "u9"}})),
    )
    .await;
    assert_eq!(count(&h.db, "SELECT COUNT(*) FROM discord_guilds").await, 1);
    assert_eq!(
        audits(&h.db).await,
        [("discord:u9".into(), "guild.installed".into(), "900".into())]
    );
    assert!(
        queued(&h).await.is_empty(),
        "a first install has nothing to repair"
    );
    done(h).await;
}

#[tokio::test]
async fn a_removed_server_re_adding_gitnotify_is_repaired_straight_away() {
    let h = harness().await;
    sqlx::query("INSERT INTO discord_guilds (guild_id, status, created_at, removed_at) VALUES ('903', 'removed', 0, 1)")
        .execute(&h.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO discord_routes (guild_id, repo_id, kind, channel_id, created_at, paused) VALUES ('903', 1, 'activity', 'c', 0, 1)")
        .execute(&h.db)
        .await
        .unwrap();
    let authorized = |guild: &str| {
        event(
            "APPLICATION_AUTHORIZED",
            json!({"integration_type": 0, "user": {"id": "u9"}, "guild": {"id": guild}}),
        )
    };
    signed(&h, "/discord/events", &authorized("903")).await;
    assert_eq!(
        queued(&h).await,
        [
            json!({"type": "repair", "guildId": "903", "userId": "u9", "deliveryId": format!("repair:903:{NOW}"), "event": "repair", "repo": "-"})
        ]
    );
    let paused: i64 =
        sqlx::query_scalar("SELECT paused FROM discord_routes WHERE guild_id = '903'")
            .fetch_one(&h.db)
            .await
            .unwrap();
    assert_eq!(paused, 0, "its paused routes are back");
    let scopes: Option<String> =
        sqlx::query_scalar("SELECT scopes FROM discord_guilds WHERE guild_id = '903'")
            .fetch_one(&h.db)
            .await
            .unwrap();
    assert_eq!(scopes.as_deref(), Some(""));
    // A first install, or a re-invite while active, has nothing to repair.
    signed(&h, "/discord/events", &authorized("904")).await;
    signed(&h, "/discord/events", &authorized("903")).await;
    assert_eq!(queued(&h).await.len(), 1);
    done(h).await;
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
    let h = harness().await;
    h.fake.world().avatar = true;
    seed_g1(&h).await;
    let id = seed_incident(&h.db).await;
    interact(&h, &click(&format!("own:take:{id}"), &h1(G1), Some(G1))).await;
    let link = interact(&h, &command("link", None, "u-log", "0", G1)).await;
    let nonce = button_nonce(&link);
    interact(&h, &command("gitnotify", Some("status"), &h1(G1), "32", G1)).await;
    seed_connected(&h.db, PINGFLARE, "h1n054ur/PingFlare").await;
    set_up(&h, &[ROLE]).await;
    gitnotify_sub(&h, "repair").await;
    flush(&h).await;
    h.fake.add_hook("600", "6001", "6000");
    admin(
        &h,
        "POST",
        "/discord/webhooks",
        Some(json!({"url": "https://discord.com/api/webhooks/600/tok-en"})),
        Some(ADMIN_TOKEN),
    )
    .await;
    signed(
        &h,
        "/discord/events",
        &event(
            "APPLICATION_AUTHORIZED",
            json!({"integration_type": 0, "user": {"id": "u9"}, "guild": {"id": "900"}}),
        ),
    )
    .await;
    send_raw(
        &h,
        "/discord/interactions",
        b"{}".to_vec(),
        Some("1".into()),
        Some("00".into()),
    )
    .await;
    flush(&h).await;
    let text = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    for wanted in [
        "interaction",
        "owner-changed",
        "answered",
        "setup",
        "repair",
        "discord-event",
        "bad-signature",
    ] {
        assert!(text.contains(wanted), "the {wanted} log line was captured");
    }
    let hook_tokens: Vec<String> = h
        .fake
        .world()
        .webhooks
        .iter()
        .map(|(i, _)| format!("tok{i}"))
        .collect();
    let mut forbidden: Vec<String> = vec![
        BOT_TOKEN.into(),
        ADMIN_TOKEN.into(),
        "itoken".into(),
        "tok-en".into(),
        nonce,
        master_key(),
        "PingFlare".into(),
        "h1n054ur".into(),
        "Arsh1a".into(),
        PUBLIC.into(),
        "iVBORw".into(),
        "Creating channels".into(),
        "You own".into(),
    ];
    forbidden.extend(hook_tokens);
    for f in &forbidden {
        assert!(
            !text.contains(f.as_str()),
            "a token, name, URL or reply text reached the log"
        );
    }
    done(h).await;
    CAPTURE.with(|c| *c.borrow_mut() = None);
}
