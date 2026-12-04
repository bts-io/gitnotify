//! End to end: a signed GitHub webhook through the axum router, the queue on a manual clock, the entity path and
//! the fan-out marks, held to the Worker by the `core.route`, `core.apply` and `core.incident` goldens
//! (cloud/src/index.ts:51, cloud/src/queue.ts:40 to 158, cloud/tests/integration/github.test.ts).
mod support;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use gitnotify::config::Config;
use gitnotify::core::types::Intent;
use gitnotify::ingest::entity::{DeliverIntent, Pipeline, handle_queue, unconfigured_work};
use gitnotify::runtime::SendResult;
use gitnotify::runtime::actor::{Actors, CardTarget, DeliverCard, Deliverers, Platform};
use gitnotify::runtime::clock::{Clock, ManualClock};
use gitnotify::runtime::queue::{Batch, Job, MAX_BATCH_SIZE, Queue, finish_batch};
use gitnotify::server::{AppState, router, start};
use hmac::{Hmac, Mac};
use serde_json::{Map, Value, json};
use sha2::Sha256;
use sqlx::sqlite::SqliteRow;
use sqlx::{Column, Row, SqlitePool, TypeInfo, ValueRef};
use support::{NOW, eventually, memory_db, settle};
use tower::ServiceExt;

const SECRET: &str = "test-webhook-secret";
const REPO_ID: i64 = 1_234_567_890;
const DAY: i64 = 24 * 60 * 60 * 1000;

// ---------------------------------------------------------------------------------------------------------------
// Goldens

struct Case {
    name: String,
    input: Value,
    output: Value,
}

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/core")
}

/// The core cases whose file name starts with `prefix`, sorted by name.
fn goldens(prefix: &str) -> Vec<Case> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(golden_dir())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.extension().is_some_and(|x| x == "json")
                && p.file_name().unwrap().to_str().unwrap().starts_with(prefix)
        })
        .collect();
    files.sort();
    files
        .into_iter()
        .map(|f| {
            let mut c: Value = serde_json::from_str(&std::fs::read_to_string(f).unwrap()).unwrap();
            Case {
                name: c["name"].as_str().unwrap().to_string(),
                input: c["input"].take(),
                output: c["output"].take(),
            }
        })
        .collect()
}

fn golden(name: &str) -> Case {
    goldens(name)
        .into_iter()
        .find(|c| c.name == format!("core/{name}"))
        .unwrap_or_else(|| panic!("no golden {name}"))
}

/// Runs every case in its own task so one panic (a `todo!`) does not hide the other cases.
async fn each_case<F, Fut>(cases: Vec<Case>, f: F)
where
    F: Fn(Case) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    assert!(!cases.is_empty(), "no cases");
    let total = cases.len();
    let mut failures = Vec::new();
    for case in cases {
        let name = case.name.clone();
        if let Err(e) = tokio::spawn(f(case)).await {
            let text = if e.is_panic() {
                let p = e.into_panic();
                p.downcast_ref::<String>()
                    .cloned()
                    .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
                    .unwrap_or_else(|| "panic".into())
            } else {
                e.to_string()
            };
            failures.push(format!("{name}: {text}"));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {total} cases failed\n{}",
        failures.len(),
        failures.join("\n")
    );
}

// ---------------------------------------------------------------------------------------------------------------
// Fakes

type Call = (Platform, String, String, i64);
type IntentAnswer = Result<Vec<SendResult>, ()>;

/// Records every card target and answers sent.
#[derive(Clone, Default)]
struct Cards {
    calls: Arc<Mutex<Vec<Call>>>,
}

impl Cards {
    fn deliver(&self) -> DeliverCard {
        let me = self.clone();
        Arc::new(move |t: CardTarget| {
            let me = me.clone();
            Box::pin(async move {
                me.calls
                    .lock()
                    .unwrap()
                    .push((t.platform, t.space, t.entity, t.repo_id));
                Ok(SendResult::Sent { status: 200 })
            })
        })
    }

    fn deliverers(&self) -> Deliverers {
        Deliverers {
            discord: self.deliver(),
            slack: self.deliver(),
            telegram: self.deliver(),
        }
    }

    fn sorted(&self) -> Vec<Call> {
        let mut c = self.calls.lock().unwrap().clone();
        c.sort();
        c
    }
}

/// Records every intent and answers from a script (default: each integration sent).
#[derive(Clone, Default)]
struct Intents {
    seen: Arc<Mutex<Vec<Intent>>>,
    script: Arc<Mutex<VecDeque<IntentAnswer>>>,
}

impl Intents {
    fn deliver(&self) -> DeliverIntent {
        let me = self.clone();
        Arc::new(move |intent: Intent| {
            let me = me.clone();
            Box::pin(async move {
                me.seen.lock().unwrap().push(intent);
                me.script.lock().unwrap().pop_front().unwrap_or(Ok(vec![
                    SendResult::Sent {
                        status: 200
                    };
                    3
                ]))
            })
        })
    }

    fn seen_json(&self) -> Vec<Value> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .map(|i| serde_json::to_value(i).unwrap())
            .collect()
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Harness

struct Harness {
    db: SqlitePool,
    manual: ManualClock,
    app: Router,
    pipeline: Pipeline,
    cards: Cards,
    intents: Intents,
}

async fn harness_at(now: i64, secret: Option<&str>) -> Harness {
    let db = memory_db().await;
    let (clock, manual) = Clock::manual(now);
    let queue = Queue::new(db.clone(), clock.clone());
    let cards = Cards::default();
    let intents = Intents::default();
    let actors = Actors::new(db.clone(), clock.clone(), cards.deliverers());
    let pipeline = Pipeline {
        db: db.clone(),
        clock: clock.clone(),
        queue: queue.clone(),
        actors,
        deliver_intent: intents.deliver(),
        work: unconfigured_work(),
    };
    let app = router(AppState::new(
        db.clone(),
        clock,
        queue,
        secret.map(str::to_string),
    ));
    Harness {
        db,
        manual,
        app,
        pipeline,
        cards,
        intents,
    }
}

async fn harness() -> Harness {
    harness_at(NOW, Some(SECRET)).await
}

fn signature(secret: &str, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

struct Post<'a> {
    event: &'a str,
    delivery: Option<&'a str>,
    body: Vec<u8>,
    signature: Option<String>,
    content_length: bool,
}

impl<'a> Post<'a> {
    fn signed(event: &'a str, delivery: &'a str, body: Vec<u8>) -> Self {
        let signature = Some(signature(SECRET, &body));
        Self {
            event,
            delivery: Some(delivery),
            body,
            signature,
            content_length: false,
        }
    }

    fn json(event: &'a str, delivery: &'a str, payload: &Value) -> Self {
        Self::signed(event, delivery, serde_json::to_vec(payload).unwrap())
    }
}

async fn send(app: &Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into()))
    };
    (status, body)
}

async fn post(app: &Router, p: Post<'_>) -> (StatusCode, Value) {
    let mut b = Request::builder()
        .method("POST")
        .uri("/github")
        .header("content-type", "application/json")
        .header("x-github-event", p.event);
    if let Some(d) = p.delivery {
        b = b.header("x-github-delivery", d);
    }
    if let Some(s) = &p.signature {
        b = b.header("x-hub-signature-256", s);
    }
    if p.content_length {
        b = b.header("content-length", p.body.len().to_string());
    }
    send(app, b.body(Body::from(p.body)).unwrap()).await
}

async fn get(app: &Router, uri: &str) -> (StatusCode, Value) {
    send(
        app,
        Request::builder().uri(uri).body(Body::empty()).unwrap(),
    )
    .await
}

/// Claims one batch and runs the handler on it, as the consumer does. Returns how many messages it held.
async fn run_batch(h: &Harness) -> usize {
    let messages = h.pipeline.queue.claim(MAX_BATCH_SIZE).await.unwrap();
    let n = messages.len();
    if n > 0 {
        let batch = Batch::new(messages);
        let result = handle_queue(&h.pipeline, batch.clone()).await;
        finish_batch(&h.pipeline.queue, &batch, &result)
            .await
            .unwrap();
    }
    n
}

/// Runs batches until nothing is ready on the clock.
async fn drain(h: &Harness) {
    for _ in 0..50 {
        if run_batch(h).await == 0 {
            return;
        }
    }
    panic!("the queue never drained");
}

async fn queue_bodies(db: &SqlitePool) -> Vec<Value> {
    let rows: Vec<(String,)> = sqlx::query_as("SELECT body FROM runtime_queue ORDER BY id")
        .fetch_all(db)
        .await
        .unwrap();
    rows.into_iter()
        .map(|(b,)| serde_json::from_str(&b).unwrap())
        .collect()
}

async fn delivery_recorded(db: &SqlitePool, id: &str) -> bool {
    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM deliveries WHERE id = ?")
        .bind(id)
        .fetch_one(db)
        .await
        .unwrap()
        == 1
}

async fn stored_entity(db: &SqlitePool, key: &str) -> Option<(Value, i64)> {
    let row: Option<(String, i64)> =
        sqlx::query_as("SELECT state, version FROM entities WHERE key = ?")
            .bind(key)
            .fetch_optional(db)
            .await
            .unwrap();
    row.map(|(s, v)| (serde_json::from_str(&s).unwrap(), v))
}

async fn marks(db: &SqlitePool) -> Vec<(String, String, String, i64)> {
    sqlx::query_as(
        "SELECT platform, space, entity, repo_id FROM runtime_marks ORDER BY platform, space, entity",
    )
    .fetch_all(db)
    .await
    .unwrap()
}

/// Stores repository settings as `trackRepo` does (cloud/src/core/store.ts:74).
async fn seed_settings(db: &SqlitePool, settings: &Value) {
    let text = |k: &str| match &settings[k] {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    };
    sqlx::query(
        "INSERT INTO repo_settings (repo_id, full_name, ci_path, deploy_path, sites, branches, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(settings["repoId"].as_i64().unwrap())
    .bind(settings["fullName"].as_str().unwrap())
    .bind(text("ciPath"))
    .bind(text("deployPath"))
    .bind(text("sites"))
    .bind(text("branches"))
    .bind(NOW)
    .execute(db)
    .await
    .unwrap();
}

async fn seed_entity(db: &SqlitePool, key: &str, repo_id: i64, state: &Value) {
    sqlx::query(
        "INSERT INTO entities (key, repo_id, state, updated_at, version) VALUES (?, ?, ?, ?, 1)",
    )
    .bind(key)
    .bind(repo_id)
    .bind(state.to_string())
    .bind(NOW)
    .execute(db)
    .await
    .unwrap();
}

/// Inserts a row as it is: every member a column, JSON null as SQL NULL (as tests/golden_core.rs).
async fn insert(db: &SqlitePool, table: &str, row: &Map<String, Value>) {
    let columns: Vec<&str> = row.keys().map(String::as_str).collect();
    let marks = vec!["?"; columns.len()].join(", ");
    let sql = format!(
        "INSERT INTO {table} ({}) VALUES ({marks})",
        columns.join(", ")
    );
    let mut q = sqlx::query(&sql);
    for v in row.values() {
        q = match v {
            Value::Null => q.bind(None::<i64>),
            Value::Number(n) => q.bind(n.as_i64().expect("integer column value")),
            Value::String(s) => q.bind(s.clone()),
            other => panic!("unexpected column value {other}"),
        };
    }
    q.execute(db).await.unwrap();
}

fn row_json(row: &SqliteRow) -> Value {
    let mut out = Map::new();
    for (i, col) in row.columns().iter().enumerate() {
        let raw = row.try_get_raw(i).unwrap();
        let value = if raw.is_null() {
            Value::Null
        } else {
            match raw.type_info().name() {
                "INTEGER" => json!(row.get::<i64, _>(i)),
                "TEXT" => json!(row.get::<String, _>(i)),
                "REAL" => json!(row.get::<f64, _>(i)),
                other => panic!("unexpected column type {other}"),
            }
        };
        out.insert(col.name().to_string(), value);
    }
    Value::Object(out)
}

/// A queue message body as index.ts:128 to 132 builds it: the tag, the type, then the fact's or intent's members.
fn job_body(tag: &Value, kind: &str, members: &Value) -> Value {
    let mut out = tag.as_object().unwrap().clone();
    out.insert("type".into(), json!(kind));
    match kind {
        "fact" => {
            for (k, v) in members.as_object().unwrap() {
                out.insert(k.clone(), v.clone());
            }
        }
        _ => {
            out.insert("intent".into(), members.clone());
        }
    }
    Value::Object(out)
}

async fn enqueue(h: &Harness, body: Value) {
    let job: Job = serde_json::from_value(body).unwrap();
    h.pipeline.queue.send(&job).await.unwrap();
}

/// Discord servers G1 (two kinds) and G2 follow `REPO_ID`, G3 is paused. Slack T1 follows, T2's workspace is
/// removed. Telegram group -1001 follows, -1002 is removed.
async fn seed_routes(db: &SqlitePool) {
    for (guild, kind, channel, paused) in [
        ("100000000000000001", "activity", "c1", 0),
        ("100000000000000001", "deploys", "c2", 0),
        ("100000000000000002", "activity", "c3", 0),
        ("100000000000000003", "activity", "c4", 1),
    ] {
        sqlx::query(
            "INSERT INTO discord_routes (guild_id, repo_id, kind, channel_id, created_at, paused) VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(guild)
        .bind(REPO_ID)
        .bind(kind)
        .bind(channel)
        .bind(NOW)
        .bind(paused)
        .execute(db)
        .await
        .unwrap();
    }
    for (team, status) in [("T1", "active"), ("T2", "removed")] {
        sqlx::query(
            "INSERT INTO slack_workspaces (team_id, app_id, bot_user_id, installed_by, installed_at, scopes, status, created_at)
             VALUES (?, 'A1', 'B1', 'U1', ?, 'chat:write', ?, ?)",
        )
        .bind(team)
        .bind(NOW)
        .bind(status)
        .bind(NOW)
        .execute(db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO slack_routes (team_id, repo_id, kind, channel_id, created_at) VALUES (?, ?, 'activity', 'C1', ?)",
        )
        .bind(team)
        .bind(REPO_ID)
        .bind(NOW)
        .execute(db)
        .await
        .unwrap();
    }
    for (chat, status) in [(-1001_i64, "active"), (-1002, "removed")] {
        sqlx::query(
            "INSERT INTO telegram_groups (chat_id, type, status, bot_status, created_at, updated_at)
             VALUES (?, 'supergroup', ?, 'administrator', ?, ?)",
        )
        .bind(chat)
        .bind(status)
        .bind(NOW)
        .bind(NOW)
        .execute(db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO telegram_routes (chat_id, repo_id, kind, created_by, created_at, updated_at)
             VALUES (?, ?, 'activity', 1, ?, ?)",
        )
        .bind(chat)
        .bind(REPO_ID)
        .bind(NOW)
        .bind(NOW)
        .execute(db)
        .await
        .unwrap();
    }
}

fn following_marks(entity: &str) -> Vec<(String, String, String, i64)> {
    [
        ("discord", "100000000000000001"),
        ("discord", "100000000000000002"),
        ("slack", "T1"),
        ("telegram", "-1001"),
    ]
    .into_iter()
    .map(|(p, s)| (p.to_string(), s.to_string(), entity.to_string(), REPO_ID))
    .collect()
}

// ---------------------------------------------------------------------------------------------------------------
// Part 1: POST /github

#[tokio::test]
async fn a_missing_or_wrong_signature_is_refused_and_nothing_is_recorded() {
    let h = harness().await;
    let case = golden("route-pr-review-requested-user");
    let mut p = Post::json("pull_request", "g-nosig", &case.input["payload"]);
    p.signature = None;
    assert_eq!(
        post(&h.app, p).await,
        (
            StatusCode::UNAUTHORIZED,
            json!({"error": "invalid signature"})
        )
    );
    let body = serde_json::to_vec(&case.input["payload"]).unwrap();
    let mut p = Post::signed("pull_request", "g-wrong", body.clone());
    p.signature = Some(signature("wrong", &body));
    assert_eq!(
        post(&h.app, p).await,
        (
            StatusCode::UNAUTHORIZED,
            json!({"error": "invalid signature"})
        )
    );
    assert!(!delivery_recorded(&h.db, "g-nosig").await);
    assert!(!delivery_recorded(&h.db, "g-wrong").await);
    assert!(queue_bodies(&h.db).await.is_empty());
}

#[tokio::test]
async fn ping_answers_200() {
    let h = harness().await;
    let p = Post::json("ping", "g-ping", &json!({"zen": "hi", "hook_id": 1}));
    assert_eq!(post(&h.app, p).await, (StatusCode::OK, json!({"ok": true})));
    // Ping needs no delivery id: it is answered before that check (index.ts:69).
    let mut p = Post::json("ping", "", &json!({"zen": "hi"}));
    p.delivery = None;
    assert_eq!(post(&h.app, p).await, (StatusCode::OK, json!({"ok": true})));
}

#[tokio::test]
async fn a_missing_secret_answers_503() {
    for secret in [None, Some("")] {
        let h = harness_at(NOW, secret).await;
        let p = Post::json("ping", "g-503", &json!({"zen": "hi"}));
        assert_eq!(
            post(&h.app, p).await,
            (
                StatusCode::SERVICE_UNAVAILABLE,
                json!({"error": "not configured"})
            )
        );
    }
}

#[tokio::test]
async fn invalid_json_a_missing_delivery_and_large_bodies_are_refused() {
    let h = harness().await;
    assert_eq!(
        post(
            &h.app,
            Post::signed("pull_request", "g-json", b"{not json".to_vec())
        )
        .await,
        (StatusCode::BAD_REQUEST, json!({"error": "invalid JSON"}))
    );
    let payload = golden("route-pr-review-requested-user").input["payload"].clone();
    for delivery in [None, Some("")] {
        let mut p = Post::json("pull_request", "", &payload);
        p.delivery = delivery;
        assert_eq!(
            post(&h.app, p).await,
            (
                StatusCode::BAD_REQUEST,
                json!({"error": "missing X-GitHub-Delivery"})
            )
        );
    }
    let big = format!("\"{}\"", "x".repeat(1024 * 1024 + 10)).into_bytes();
    for content_length in [true, false] {
        let mut p = Post::signed("pull_request", "g-big", big.clone());
        p.content_length = content_length;
        assert_eq!(
            post(&h.app, p).await,
            (
                StatusCode::PAYLOAD_TOO_LARGE,
                json!({"error": "payload too large"})
            )
        );
    }
    // Exactly the limit is accepted (Hono refuses only `size > maxSize`): a JSON string with no repository.
    let exact = format!("\"{}\"", "x".repeat(1024 * 1024 - 2)).into_bytes();
    assert_eq!(exact.len(), 1024 * 1024);
    let mut p = Post::signed("pull_request", "g-exact", exact);
    p.content_length = true;
    assert_eq!(
        post(&h.app, p).await,
        (
            StatusCode::ACCEPTED,
            json!({"ok": true, "ignored": "unparsed"})
        )
    );
    assert!(queue_bodies(&h.db).await.is_empty());
}

#[tokio::test]
async fn a_large_body_is_refused_before_the_secret_check() {
    let h = harness_at(NOW, None).await;
    let mut p = Post::signed("pull_request", "g-big", vec![b' '; 1024 * 1024 + 1]);
    p.content_length = true;
    assert_eq!(post(&h.app, p).await.0, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn a_byte_order_mark_is_dropped_before_parsing() {
    // TextDecoder drops a leading BOM before JSON.parse (index.ts:77).
    let h = harness().await;
    let case = golden("route-pr-review-requested-user");
    seed_settings(&h.db, &case.input["settings"]).await;
    let mut body = "\u{feff}".as_bytes().to_vec();
    body.extend(serde_json::to_vec(&case.input["payload"]).unwrap());
    assert_eq!(
        post(&h.app, Post::signed("pull_request", "g-bom", body)).await,
        (StatusCode::ACCEPTED, json!({"ok": true, "queued": 2}))
    );
}

/// Every `core.route` golden through the server. The ping case is left out: ping is answered before routing.
#[tokio::test]
async fn route_goldens_through_the_server() {
    let cases: Vec<Case> = goldens("route-")
        .into_iter()
        .filter(|c| c.input["event"] != "ping")
        .collect();
    assert_eq!(cases.len(), 34);
    each_case(cases, |case| async move {
        let h = harness_at(case.input["now"].as_i64().unwrap(), Some(SECRET)).await;
        if !case.input["settings"].is_null() {
            seed_settings(&h.db, &case.input["settings"]).await;
        }
        let event = case.input["event"].as_str().unwrap();
        let delivery = case.input["delivery"].as_str().unwrap();
        let (status, body) =
            post(&h.app, Post::json(event, delivery, &case.input["payload"])).await;
        let out = &case.output;
        assert_eq!(status, StatusCode::ACCEPTED);
        if out["kind"] == "ignored" {
            assert_eq!(body, json!({"ok": true, "ignored": out["reason"]}));
            assert!(!delivery_recorded(&h.db, delivery).await);
            assert!(queue_bodies(&h.db).await.is_empty());
            return;
        }
        let tag = json!({"deliveryId": delivery, "event": event, "repo": out["repo"]["fullName"]});
        let mut want: Vec<Value> = out["facts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| job_body(&tag, "fact", f))
            .collect();
        want.extend(
            out["intents"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| job_body(&tag, "intent", i)),
        );
        assert_eq!(body, json!({"ok": true, "queued": want.len()}));
        assert_eq!(queue_bodies(&h.db).await, want);
        assert!(delivery_recorded(&h.db, delivery).await);
        // noteRepo (index.ts:116).
        let repo: (String, Option<i64>) =
            sqlx::query_as("SELECT full_name, installation_id FROM repos WHERE repo_id = ?")
                .bind(out["repo"]["id"].as_i64().unwrap())
                .fetch_one(&h.db)
                .await
                .unwrap();
        assert_eq!(
            repo,
            (
                out["repo"]["fullName"].as_str().unwrap().to_string(),
                out["repo"]["installationId"].as_i64()
            )
        );
    })
    .await;
}

#[tokio::test]
async fn a_repeated_delivery_is_refused() {
    let h = harness().await;
    let case = golden("route-pr-review-requested-user");
    seed_settings(&h.db, &case.input["settings"]).await;
    let payload = &case.input["payload"];
    assert_eq!(
        post(&h.app, Post::json("pull_request", "g-twice", payload)).await,
        (StatusCode::ACCEPTED, json!({"ok": true, "queued": 2}))
    );
    assert_eq!(
        post(&h.app, Post::json("pull_request", "g-twice", payload)).await,
        (StatusCode::ACCEPTED, json!({"ok": true, "duplicate": true}))
    );
    assert_eq!(queue_bodies(&h.db).await.len(), 2);
}

#[tokio::test]
async fn a_refused_enqueue_answers_500_and_forgets_the_delivery() {
    let h = harness().await;
    let case = golden("route-pr-review-requested-user");
    seed_settings(&h.db, &case.input["settings"]).await;
    sqlx::query(
        "CREATE TRIGGER refuse BEFORE INSERT ON runtime_queue BEGIN SELECT RAISE(FAIL, 'refused'); END",
    )
    .execute(&h.db)
    .await
    .unwrap();
    assert_eq!(
        post(
            &h.app,
            Post::json("pull_request", "g-retry", &case.input["payload"])
        )
        .await,
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": "could not queue"})
        )
    );
    assert!(!delivery_recorded(&h.db, "g-retry").await);
}

#[tokio::test]
async fn root_is_a_small_health_response_and_anything_else_is_404() {
    let h = harness().await;
    assert_eq!(
        get(&h.app, "/").await,
        (StatusCode::OK, json!({"service": "gitnotify", "ok": true}))
    );
    assert_eq!(
        get(&h.app, "/nope").await,
        (StatusCode::NOT_FOUND, json!({"error": "not found"}))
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

/// A thread default subscriber misses events here: with a single scoped dispatcher tracing-core caches each
/// callsite's interest from whichever thread hits it first, so a callsite another test reaches first is cached as
/// never. One global subscriber sees every callsite, and its writer keeps only this test's thread. The current
/// thread test runtime keeps every span of this test on that thread.
#[tokio::test]
async fn logs_hold_ids_and_outcomes_never_payload_text() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        tracing_subscriber::fmt()
            .with_writer(ThreadLogs)
            .with_ansi(false)
            .with_max_level(tracing::Level::TRACE)
            .init();
    });
    let logs = Logs::default();
    CAPTURE.with(|c| *c.borrow_mut() = Some(logs.clone()));
    let h = harness().await;
    let first = golden("route-pr-review-requested-user");
    seed_settings(&h.db, &first.input["settings"]).await;
    for case in [first, golden("route-run-ci-push-failure")] {
        let event = case.input["event"].as_str().unwrap();
        let delivery = case.input["delivery"].as_str().unwrap();
        post(&h.app, Post::json(event, delivery, &case.input["payload"])).await;
    }
    drain(&h).await;
    let text = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert!(text.contains("queued"), "the capture works: {text}");
    assert!(text.contains("saved"), "the entity path logs: {text}");
    for secret_text in [
        "must never reach logs",
        "Add the billing page",
        "Arsh1a",
        SECRET,
    ] {
        assert!(!text.contains(secret_text), "{secret_text:?} in logs");
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Part 2: the queue's entity and intent path

/// Every `core.apply` PR golden as queued facts: the stored state is the golden's output state, and a merged PR
/// records its merge (queue.ts:107).
#[tokio::test]
async fn pr_apply_goldens_through_the_queue() {
    let cases = goldens("apply-pr-");
    assert_eq!(cases.len(), 12);
    each_case(cases, |case| async move {
        let h = harness().await;
        let facts = case.input["facts"].as_array().unwrap().clone();
        let repo_id = facts[0]["pr"]["repoId"].as_i64().unwrap();
        let key = format!("pr:{repo_id}:{}", facts[0]["pr"]["number"]);
        if !case.input["state"].is_null() {
            seed_entity(&h.db, &key, repo_id, &case.input["state"]).await;
        }
        for f in &facts {
            let tag = json!({"deliveryId": f["id"], "event": "pull_request", "repo": "o/r"});
            enqueue(
                &h,
                job_body(
                    &tag,
                    "fact",
                    &json!({"entity": key, "repoId": repo_id, "fact": f}),
                ),
            )
            .await;
        }
        drain(&h).await;
        assert!(queue_bodies(&h.db).await.is_empty(), "every fact acked");
        let (state, version) = stored_entity(&h.db, &key).await.expect("saved");
        assert_eq!(state, case.output["state"]);
        assert!(version >= 1);
        let merged = state["pr"]["status"] == "merged"
            && state["pr"]["mergeSha"]
                .as_str()
                .is_some_and(|s| !s.is_empty());
        let merges: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM merges")
            .fetch_one(&h.db)
            .await
            .unwrap();
        assert_eq!(merges, i64::from(merged));
    })
    .await;
}

/// Every `core.incident` golden through the entity path: a fact the stored run already applied (so the state is
/// the golden's input) makes the consumer check the completed run. The stored state gains the view and
/// `incidentDone`, the incidents table is the golden's, and the follow-ups are queued under the incident tag
/// (queue.ts:108 to 120).
#[tokio::test]
async fn incident_goldens_through_the_queue() {
    let cases = goldens("incident-");
    assert_eq!(cases.len(), 13);
    each_case(cases, |case| async move {
        let i = &case.input;
        let h = harness_at(i["now"].as_i64().unwrap(), Some(SECRET)).await;
        for r in i["incidents"].as_array().unwrap() {
            insert(&h.db, "incidents", r.as_object().unwrap()).await;
        }
        for m in i["merges"].as_array().unwrap() {
            insert(&h.db, "merges", m.as_object().unwrap()).await;
        }
        let key = i["runKey"].as_str().unwrap();
        let parts: Vec<i64> = key.split(':').skip(1).map(|p| p.parse().unwrap()).collect();
        let state = &i["state"];
        seed_entity(&h.db, key, parts[0], state).await;
        let repo = state["run"]["repo"].clone();
        let applied = state["applied"].as_array().unwrap().last().unwrap().clone();
        let tag = json!({"deliveryId": applied, "event": "workflow_run", "repo": repo});
        enqueue(
            &h,
            job_body(
                &tag,
                "fact",
                &json!({
                    "entity": key, "repoId": parts[0], "runId": parts[1], "attempt": parts[2],
                    "fact": {"kind": "run", "id": applied, "at": i["now"]},
                }),
            ),
        )
        .await;
        assert_eq!(run_batch(&h).await, 1);

        let outcome = &case.output["outcome"];
        let mut want = state.clone();
        if let Some(view) = outcome.get("view") {
            want["incident"] = view.clone();
        }
        want["incidentDone"] = json!(true);
        let (stored, version) = stored_entity(&h.db, key).await.expect("saved");
        assert_eq!(stored, want);
        assert_eq!(version, 2, "saved over the stored version");

        let rows = sqlx::query("SELECT * FROM incidents ORDER BY id")
            .fetch_all(&h.db)
            .await
            .unwrap();
        assert_eq!(
            Value::Array(rows.iter().map(row_json).collect()),
            case.output["incidents"]
        );

        let follow_tag =
            json!({"deliveryId": format!("incident:{key}"), "event": "incident", "repo": repo});
        let mut follow: Vec<Value> = outcome["facts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| job_body(&follow_tag, "fact", f))
            .collect();
        follow.extend(
            outcome["intents"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| job_body(&follow_tag, "intent", x)),
        );
        assert_eq!(queue_bodies(&h.db).await, follow);
    })
    .await;
}

/// A run whose completion was already checked is not checked again: no second incident pass, no follow-ups.
#[tokio::test]
async fn a_checked_run_is_not_checked_again() {
    let case = golden("incident-ci-failure-opens-pusher-owns");
    let h = harness().await;
    let key = case.input["runKey"].as_str().unwrap();
    let mut state = case.input["state"].clone();
    state["incidentDone"] = json!(true);
    seed_entity(&h.db, key, REPO_ID, &state).await;
    let tag = json!({"deliveryId": "d-run-3-601", "event": "workflow_run", "repo": "o/r"});
    enqueue(
        &h,
        job_body(
            &tag,
            "fact",
            &json!({"entity": key, "repoId": REPO_ID, "runId": 601, "attempt": 1,
                    "fact": {"kind": "run", "id": "d-run-2-601", "at": NOW}}),
        ),
    )
    .await;
    assert_eq!(run_batch(&h).await, 1);
    let incidents: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM incidents")
        .fetch_one(&h.db)
        .await
        .unwrap();
    assert_eq!(incidents, 0);
    assert!(queue_bodies(&h.db).await.is_empty());
    assert_eq!(stored_entity(&h.db, key).await.unwrap().0, state);
}

#[tokio::test]
async fn a_saved_entity_marks_every_following_space_once() {
    let h = harness().await;
    seed_routes(&h.db).await;
    let case = golden("route-pr-review-requested-user");
    seed_settings(&h.db, &case.input["settings"]).await;
    post(
        &h.app,
        Post::json("pull_request", "g-fan", &case.input["payload"]),
    )
    .await;
    drain(&h).await;
    let key = format!("pr:{REPO_ID}:12");
    assert_eq!(marks(&h.db).await, following_marks(&key));
    // Marked, not delivered: the cards wait for each space's debounce.
    settle().await;
    assert!(h.cards.sorted().is_empty());
    h.manual.advance(Platform::Telegram.debounce_ms());
    eventually("every following space delivers", || async {
        h.cards.sorted().len() == 4
    })
    .await;
    assert_eq!(
        h.cards.sorted(),
        vec![
            (
                Platform::Discord,
                "100000000000000001".to_string(),
                key.clone(),
                REPO_ID
            ),
            (
                Platform::Discord,
                "100000000000000002".to_string(),
                key.clone(),
                REPO_ID
            ),
            (Platform::Slack, "T1".to_string(), key.clone(), REPO_ID),
            (
                Platform::Telegram,
                "-1001".to_string(),
                key.clone(),
                REPO_ID
            ),
        ]
    );
    h.pipeline.actors.shutdown().await;
}

/// queue.ts:89: incident lines for a PR nobody stored are acked and dropped, with nothing saved or marked.
#[tokio::test]
async fn only_if_exists_facts_without_an_entity_are_acked() {
    let h = harness().await;
    seed_routes(&h.db).await;
    let case = golden("apply-pr-incident-line-only-if-exists");
    let f = &case.input["facts"][0];
    let key = format!("pr:{REPO_ID}:12");
    let tag = json!({"deliveryId": "incident:x", "event": "incident", "repo": "o/r"});
    enqueue(
        &h,
        job_body(
            &tag,
            "fact",
            &json!({"entity": key, "repoId": REPO_ID, "fact": f}),
        ),
    )
    .await;
    assert_eq!(run_batch(&h).await, 1);
    assert!(queue_bodies(&h.db).await.is_empty());
    assert!(stored_entity(&h.db, &key).await.is_none());
    assert!(marks(&h.db).await.is_empty());
}

/// queue.ts:87 to 136: a save that never wins after five rounds retries every message of the entity with the
/// backoff of the highest attempt.
#[tokio::test]
async fn five_lost_saves_retry_the_entity_with_the_backoff() {
    let h = harness().await;
    let case = golden("apply-pr-review-flow");
    let facts = case.input["facts"].as_array().unwrap().clone();
    let key = format!("pr:{REPO_ID}:12");
    sqlx::query("CREATE TRIGGER lose BEFORE INSERT ON entities BEGIN SELECT RAISE(IGNORE); END")
        .execute(&h.db)
        .await
        .unwrap();
    for f in &facts[..2] {
        let tag = json!({"deliveryId": f["id"], "event": "pull_request", "repo": "o/r"});
        enqueue(
            &h,
            job_body(
                &tag,
                "fact",
                &json!({"entity": key, "repoId": REPO_ID, "fact": f}),
            ),
        )
        .await;
    }
    assert_eq!(run_batch(&h).await, 2);
    let rows: Vec<(i64, i64)> =
        sqlx::query_as("SELECT attempts, visible_at FROM runtime_queue ORDER BY id")
            .fetch_all(&h.db)
            .await
            .unwrap();
    assert_eq!(rows, vec![(1, NOW + 30_000), (1, NOW + 30_000)]);
    assert!(stored_entity(&h.db, &key).await.is_none());
}

/// queue.ts:139 to 158: an intent goes to the intent seam once and is settled by the combined result.
#[tokio::test]
async fn intents_reach_the_intent_seam_and_settle() {
    let h = harness().await;
    let case = golden("route-review-approved");
    seed_settings(&h.db, &case.input["settings"]).await;
    h.intents.script.lock().unwrap().extend([
        Ok(vec![
            SendResult::Sent { status: 200 },
            SendResult::Retry {
                status: 429,
                after: Some(6.2),
            },
            SendResult::Drop {
                status: 403,
                reason: "x".into(),
            },
        ]),
        Ok(vec![SendResult::Sent { status: 200 }; 3]),
    ]);
    post(
        &h.app,
        Post::json(
            "pull_request_review",
            case.input["delivery"].as_str().unwrap(),
            &case.input["payload"],
        ),
    )
    .await;
    assert_eq!(run_batch(&h).await, 2);
    assert_eq!(
        h.intents.seen_json(),
        case.output["intents"].as_array().unwrap().clone()
    );
    // The fact was saved and acked, the intent waits for the longest retry, rounded up.
    let rows: Vec<(String, i64)> =
        sqlx::query_as("SELECT body, visible_at FROM runtime_queue ORDER BY id")
            .fetch_all(&h.db)
            .await
            .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1, NOW + 7_000);
    assert!(
        stored_entity(&h.db, &format!("pr:{REPO_ID}:12"))
            .await
            .is_some()
    );
    h.manual.advance(7_000);
    assert_eq!(run_batch(&h).await, 1);
    assert_eq!(h.intents.seen_json().len(), 2);
    assert!(queue_bodies(&h.db).await.is_empty());
}

#[tokio::test]
async fn an_intent_delivery_error_retries_with_the_backoff() {
    let h = harness().await;
    let case = golden("route-pr-review-requested-user");
    seed_settings(&h.db, &case.input["settings"]).await;
    h.intents.script.lock().unwrap().push_back(Err(()));
    post(
        &h.app,
        Post::json("pull_request", "g-intent-error", &case.input["payload"]),
    )
    .await;
    assert_eq!(run_batch(&h).await, 2);
    let rows: Vec<(i64,)> = sqlx::query_as("SELECT visible_at FROM runtime_queue")
        .fetch_all(&h.db)
        .await
        .unwrap();
    assert_eq!(rows, vec![(NOW + 30_000,)]);
}

/// One webhook end to end: the stored PR is what core applies to the routed fact, the reviewer's intent reaches
/// the seam, and the facts of a burst on one entity are saved once.
#[tokio::test]
async fn a_burst_on_one_entity_is_saved_once_per_batch() {
    let h = harness().await;
    let opened = golden("route-pr-opened");
    let requested = golden("route-pr-review-requested-user");
    seed_settings(&h.db, &opened.input["settings"]).await;
    for case in [&opened, &requested] {
        let delivery = case.input["delivery"].as_str().unwrap();
        post(
            &h.app,
            Post::json("pull_request", delivery, &case.input["payload"]),
        )
        .await;
    }
    assert_eq!(run_batch(&h).await, 3);
    let key = format!("pr:{REPO_ID}:12");
    let (state, version) = stored_entity(&h.db, &key).await.unwrap();
    assert_eq!(version, 1, "one save for both facts");
    assert_eq!(
        state["applied"],
        json!(["delivery-pr-opened", "delivery-pr-review-requested-user"])
    );
    assert_eq!(state["reviewers"]["Arsh1a"]["state"], "requested");
    assert_eq!(
        h.intents.seen_json(),
        requested.output["intents"].as_array().unwrap().clone()
    );
}

// ---------------------------------------------------------------------------------------------------------------
// Part 3: wiring

#[tokio::test]
async fn services_consume_mark_and_deliver_on_the_clock_then_stop() {
    let db = memory_db().await;
    seed_routes(&db).await;
    let (clock, manual) = Clock::manual(NOW);
    let cards = Cards::default();
    let intents = Intents::default();
    let services = start(
        db.clone(),
        clock.clone(),
        cards.deliverers(),
        intents.deliver(),
    )
    .await
    .unwrap();
    let app = router(AppState::new(
        db.clone(),
        clock,
        services.queue.clone(),
        Some(SECRET.into()),
    ));
    let case = golden("route-pr-review-requested-user");
    seed_settings(&db, &case.input["settings"]).await;
    let (status, _) = post(
        &app,
        Post::json("pull_request", "g-live", &case.input["payload"]),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    // A batch of two waits for the batch timeout.
    settle().await;
    assert_eq!(services.queue.pending().await.unwrap(), 2);
    manual.advance(3_000);
    eventually("the consumer takes the batch", || async {
        services.queue.pending().await.unwrap() == 0
    })
    .await;
    assert_eq!(intents.seen_json().len(), 1);
    manual.advance(3_000);
    eventually("every following space delivers", || async {
        cards.sorted().len() == 4
    })
    .await;

    services.shutdown().await;
    let (status, _) = post(
        &app,
        Post::json("pull_request", "g-after", &case.input["payload"]),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    manual.advance(10_000);
    settle().await;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM runtime_queue")
            .fetch_one(&db)
            .await
            .unwrap(),
        2,
        "nothing consumes after shutdown"
    );
}

#[tokio::test]
async fn services_resume_leases_and_marks_left_by_a_previous_process() {
    let db = memory_db().await;
    let (clock, manual) = Clock::manual(NOW);
    seed_routes(&db).await;
    let key = format!("pr:{REPO_ID}:12");
    // A message leased by a process that died, and a pending Discord mark with its alarm.
    let case = golden("apply-pr-draft");
    let job = job_body(
        &json!({"deliveryId": "d1", "event": "pull_request", "repo": "o/r"}),
        "fact",
        &json!({"entity": key, "repoId": REPO_ID, "fact": case.input["facts"][0]}),
    );
    sqlx::query(
        "INSERT INTO runtime_queue (body, attempts, visible_at, leased_until, enqueued_at) VALUES (?, 1, ?, ?, ?)",
    )
    .bind(job.to_string())
    .bind(NOW)
    .bind(NOW + 15 * 60 * 1000)
    .bind(NOW - 5_000)
    .execute(&db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO runtime_spaces (platform, space, seq, alarm_at) VALUES ('discord', 'old', 1, ?)")
        .bind(NOW + 1_000)
        .execute(&db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO runtime_marks (platform, space, entity, repo_id, seq) VALUES ('discord', 'old', 'pr:1:1', 1, 1)")
        .execute(&db)
        .await
        .unwrap();
    let cards = Cards::default();
    let services = start(
        db.clone(),
        clock,
        cards.deliverers(),
        Intents::default().deliver(),
    )
    .await
    .unwrap();
    manual.advance(3_000);
    eventually("the recovered message is consumed", || async {
        services.queue.pending().await.unwrap() == 0
    })
    .await;
    assert_eq!(
        stored_entity(&db, &key).await.unwrap().0,
        case.output["state"]
    );
    manual.advance(3_000);
    eventually("the old mark and the new ones deliver", || async {
        cards.sorted().len() == 5
    })
    .await;
    services.shutdown().await;
}

#[tokio::test]
async fn services_run_the_daily_purge() {
    let db = memory_db().await;
    let (clock, manual) = Clock::manual(NOW);
    for (id, at) in [("old", NOW - 8 * DAY), ("new", NOW - DAY)] {
        sqlx::query("INSERT INTO deliveries (id, received_at) VALUES (?, ?)")
            .bind(id)
            .bind(at)
            .execute(&db)
            .await
            .unwrap();
    }
    let services = start(
        db.clone(),
        clock,
        Cards::default().deliverers(),
        Intents::default().deliver(),
    )
    .await
    .unwrap();
    // Let the scheduler read its start time before the clock moves.
    settle().await;
    // NOW is 12:00 UTC: the next daily fire is 03:17 the day after.
    manual.advance(15 * 60 * 60 * 1000 + 17 * 60 * 1000 - 1);
    settle().await;
    manual.advance(1);
    eventually("the daily purge forgets old deliveries", || async {
        !delivery_recorded(&db, "old").await
    })
    .await;
    assert!(delivery_recorded(&db, "new").await);
    services.shutdown().await;
}

#[test]
fn config_reads_the_webhook_secret() {
    let config = Config::from_map([("GITHUB_WEBHOOK_SECRET", "s3cret")]).unwrap();
    assert_eq!(config.github_webhook_secret.as_deref(), Some("s3cret"));
    let config = Config::from_map([("GITHUB_WEBHOOK_SECRET", "")]).unwrap();
    assert_eq!(config.github_webhook_secret, None);
    let config = Config::from_map(Vec::<(String, String)>::new()).unwrap();
    assert_eq!(config.github_webhook_secret, None);
}

// ---------------------------------------------------------------------------------------------------------------
// Part 4: installation and authorization events

use gitnotify::core::installations::AccessChange;
use gitnotify::core::store::StoreError;
use gitnotify::ingest::github::{AccessHooks, PlatformAccess};

#[derive(Clone, Debug, PartialEq, Eq)]
enum AccessCall {
    Apply(Platform, AccessChange),
    Remove(Platform, i64, String),
}

#[derive(Clone, Default)]
struct AccessCalls(Arc<Mutex<Vec<AccessCall>>>);

impl AccessCalls {
    fn platform(&self, platform: Platform, affected: i64) -> PlatformAccess {
        let apply = self.clone();
        let remove = self.clone();
        PlatformAccess {
            apply_access: Arc::new(move |change| {
                let calls = apply.clone();
                Box::pin(async move {
                    calls
                        .0
                        .lock()
                        .unwrap()
                        .push(AccessCall::Apply(platform, change));
                    Ok(affected)
                })
            }),
            remove_github_user: Arc::new(move |id, login| {
                let calls = remove.clone();
                Box::pin(async move {
                    calls
                        .0
                        .lock()
                        .unwrap()
                        .push(AccessCall::Remove(platform, id, login));
                    Ok(affected)
                })
            }),
        }
    }

    fn hooks(&self) -> AccessHooks {
        AccessHooks {
            discord: self.platform(Platform::Discord, 1),
            slack: self.platform(Platform::Slack, 2),
            telegram: self.platform(Platform::Telegram, 3),
        }
    }

    fn seen(&self) -> Vec<AccessCall> {
        self.0.lock().unwrap().clone()
    }
}

async fn harness_with_access(access: AccessHooks) -> Harness {
    let db = memory_db().await;
    let (clock, manual) = Clock::manual(NOW);
    let queue = Queue::new(db.clone(), clock.clone());
    let cards = Cards::default();
    let intents = Intents::default();
    let actors = Actors::new(db.clone(), clock.clone(), cards.deliverers());
    let pipeline = Pipeline {
        db: db.clone(),
        clock: clock.clone(),
        queue: queue.clone(),
        actors,
        deliver_intent: intents.deliver(),
        work: unconfigured_work(),
    };
    let app =
        router(AppState::new(db.clone(), clock, queue, Some(SECRET.into())).with_access(access));
    Harness {
        db,
        manual,
        app,
        pipeline,
        cards,
        intents,
    }
}

#[tokio::test]
async fn installation_events_reach_core_and_every_platform() {
    let calls = AccessCalls::default();
    let h = harness_with_access(calls.hooks()).await;
    for (id, name) in [(1, "o/a"), (2, "o/b")] {
        sqlx::query(
            "INSERT INTO repos (repo_id, full_name, installation_id, updated_at) VALUES (?, ?, 42, ?)",
        )
        .bind(id)
        .bind(name)
        .bind(NOW)
        .execute(&h.db)
        .await
        .unwrap();
    }
    let suspended = json!({
        "action": "suspend", "installation": {"id": 42, "account": {"login": "o"}}
    });
    assert_eq!(
        post(
            &h.app,
            Post::json("installation", "access-suspend", &suspended)
        )
        .await,
        (
            StatusCode::ACCEPTED,
            json!({"ok": true, "access": "suspended"})
        )
    );
    let status: String =
        sqlx::query_scalar("SELECT status FROM installations WHERE installation_id = 42")
            .fetch_one(&h.db)
            .await
            .unwrap();
    assert_eq!(status, "suspended");
    let removed = json!({
        "action": "removed", "installation": {"id": 42},
        "repositories_removed": [{"id": 5, "full_name": "o/x"}]
    });
    assert_eq!(
        post(
            &h.app,
            Post::json("installation_repositories", "access-remove", &removed)
        )
        .await,
        (
            StatusCode::ACCEPTED,
            json!({"ok": true, "access": "removed"})
        )
    );
    assert_eq!(
        post(
            &h.app,
            Post::json("installation", "access-none", &json!({}))
        )
        .await,
        (StatusCode::ACCEPTED, json!({"ok": true, "access": "none"}))
    );
    let expected: Vec<AccessCall> = [
        AccessChange::Suspended {
            installation_id: 42,
            repo_ids: vec![1, 2],
        },
        AccessChange::Removed {
            installation_id: 42,
            repo_ids: vec![5],
        },
        AccessChange::None {
            installation_id: None,
        },
    ]
    .into_iter()
    .flat_map(|change| {
        [Platform::Discord, Platform::Slack, Platform::Telegram]
            .map(|platform| AccessCall::Apply(platform, change.clone()))
    })
    .collect();
    assert_eq!(calls.seen(), expected);
    assert!(queue_bodies(&h.db).await.is_empty());
    let deliveries: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM deliveries")
        .fetch_one(&h.db)
        .await
        .unwrap();
    assert_eq!(deliveries, 0);
}

#[tokio::test]
async fn a_revoked_authorization_removes_the_person_everywhere() {
    let calls = AccessCalls::default();
    let h = harness_with_access(calls.hooks()).await;
    let payload = json!({"action": "revoked", "sender": {"id": 9, "login": "u"}});
    assert_eq!(
        post(
            &h.app,
            Post::json("github_app_authorization", "auth-revoke", &payload)
        )
        .await,
        (StatusCode::ACCEPTED, json!({"ok": true}))
    );
    assert_eq!(
        calls.seen(),
        [Platform::Discord, Platform::Slack, Platform::Telegram]
            .map(|platform| AccessCall::Remove(platform, 9, "u".into()))
    );
}

#[tokio::test]
async fn a_self_revoke_is_only_acknowledged() {
    let calls = AccessCalls::default();
    let h = harness_with_access(calls.hooks()).await;
    sqlx::query("INSERT INTO self_revokes (github_user_id, at) VALUES (9, ?)")
        .bind(NOW - 120_000)
        .execute(&h.db)
        .await
        .unwrap();
    let payload = json!({"action": "revoked", "sender": {"id": 9, "login": "u"}});
    assert_eq!(
        post(
            &h.app,
            Post::json("github_app_authorization", "auth-self", &payload)
        )
        .await,
        (StatusCode::ACCEPTED, json!({"ok": true}))
    );
    assert!(calls.seen().is_empty());
    sqlx::query("UPDATE self_revokes SET at = ? WHERE github_user_id = 9")
        .bind(NOW - 120_001)
        .execute(&h.db)
        .await
        .unwrap();
    assert_eq!(
        post(
            &h.app,
            Post::json("github_app_authorization", "auth-expired", &payload)
        )
        .await,
        (StatusCode::ACCEPTED, json!({"ok": true}))
    );
    assert_eq!(
        calls.seen(),
        [Platform::Discord, Platform::Slack, Platform::Telegram]
            .map(|platform| AccessCall::Remove(platform, 9, "u".into()))
    );
}

#[tokio::test]
async fn other_authorization_actions_are_ignored() {
    let calls = AccessCalls::default();
    let h = harness_with_access(calls.hooks()).await;
    let payload = json!({"action": "created", "sender": {"id": 9, "login": "u"}});
    assert_eq!(
        post(
            &h.app,
            Post::json("github_app_authorization", "auth-created", &payload)
        )
        .await,
        (StatusCode::ACCEPTED, json!({"ok": true}))
    );
    assert!(calls.seen().is_empty());
}

#[tokio::test]
async fn a_failing_access_hook_answers_500() {
    let calls = AccessCalls::default();
    let mut hooks = calls.hooks();
    hooks.slack.apply_access =
        Arc::new(|_| Box::pin(async { Err(StoreError::Db(sqlx::Error::RowNotFound)) }));
    let h = harness_with_access(hooks).await;
    let payload = json!({
        "action": "suspend", "installation": {"id": 42, "account": {"login": "o"}}
    });
    assert_eq!(
        post(&h.app, Post::json("installation", "access-error", &payload)).await,
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            json!("Internal Server Error")
        )
    );
    assert_eq!(
        calls.seen(),
        vec![AccessCall::Apply(
            Platform::Discord,
            AccessChange::Suspended {
                installation_id: 42,
                repo_ids: vec![],
            }
        )]
    );
}
