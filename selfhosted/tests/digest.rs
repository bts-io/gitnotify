//! The shared digest and email code (cloud/src/shared/digest.ts, cloud/src/shared/email.ts,
//! cloud/relay/src/render.ts): the schedule run decided from stored state, the Worker's email bytes, built-in
//! email over a local SMTP server, the relay protocol against a fake relay, and logs without addresses, titles or
//! secrets. Held to cloud/tests/unit/shared-digest.test.ts, cloud/tests/integration/email.test.ts and
//! cloud/tests/integration/digest.test.ts (the scheduling cases), with vectors from scripts/email-vectors.ts.
#[path = "support/email_fake.rs"]
mod email;
mod support;

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use email::{RelayFake, capture_logs, email_vector, mime_parts, smtp_server, vectors};
use gitnotify::config::Config;
use gitnotify::core::schedule::next_occurrence;
use gitnotify::runtime::SendResult;
use gitnotify::runtime::clock::{Clock, ManualClock};
use gitnotify::runtime::queue::{DigestJob, Job, Queue, Tag};
use gitnotify::shared::digest::{
    DAY, DigestSub, DigestTable, SpaceId, canonical_zone, parse_digest_args, queue_due_digests,
    run_now,
};
use gitnotify::shared::email::{
    Email, EmailConfig, PayloadKind, Platform, RelayAnswer, RelayPayload, RelaySpace, RelayTable,
    SmtpSettings, explain_relay, random_relay_secret, relay_signature, relay_url_problem,
};
use gitnotify::shared::email_render::render_email;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use support::{NOW, memory_db};

const HOUR: i64 = 3_600_000;
const MINUTE: i64 = 60_000;

/// An obviously fake master key, made here.
fn master_key() -> String {
    format!("v1:{}", STANDARD.encode([7u8; 32]))
}

fn recipients() -> String {
    json!({"H1N054UR": "hani@example.com", "mark": "mark@example.com", "bad": "not an address"})
        .to_string()
}

fn smtp(port: u16) -> SmtpSettings {
    SmtpSettings {
        host: "127.0.0.1".into(),
        port,
        username: Some("digest-user".into()),
        password: Some("fake-smtp-password-made-here".into()),
        use_tls: false,
        from: "gitnotify@example.com".into(),
    }
}

fn email_with(
    db: &SqlitePool,
    clock: &Clock,
    smtp: Option<SmtpSettings>,
    relay: Option<&RelayFake>,
) -> Email {
    Email::new(
        db.clone(),
        clock.clone(),
        EmailConfig {
            master_key: Some(master_key()),
            smtp,
            recipients: Some(recipients()),
            relay_timeout: Duration::from_millis(800),
            relay_test_timeout: Duration::from_millis(300),
            relay_base: relay.map(|r| r.base.clone()),
        },
    )
}

fn payload(name: &str) -> RelayPayload {
    serde_json::from_value(email_vector(name).0).unwrap()
}

/// A Discord schedule row, written as the command's save does.
#[allow(clippy::too_many_arguments)]
async fn schedule(
    db: &SqlitePool,
    guild: &str,
    kind: &str,
    user: &str,
    via: &str,
    tz: &str,
    times: &[&str],
    next_at: Option<i64>,
) -> i64 {
    sqlx::query("INSERT INTO discord_digests (guild_id, kind, discord_user_id, channel_id, via, tz, times, next_at, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")
        .bind(guild).bind(kind).bind(user).bind(if kind == "team" { Some("900") } else { None })
        .bind(via).bind(tz).bind(serde_json::to_string(times).unwrap()).bind(next_at).bind(NOW).bind(NOW)
        .execute(db).await.unwrap().last_insert_rowid()
}

async fn next_at(db: &SqlitePool, id: i64) -> Option<i64> {
    sqlx::query_scalar("SELECT next_at FROM discord_digests WHERE id = ?")
        .bind(id)
        .fetch_one(db)
        .await
        .unwrap()
}

/// Every job waiting in the queue, oldest first.
async fn queued(db: &SqlitePool) -> Vec<Job> {
    let bodies: Vec<String> = sqlx::query_scalar("SELECT body FROM runtime_queue ORDER BY id")
        .fetch_all(db)
        .await
        .unwrap();
    bodies
        .iter()
        .map(|b| serde_json::from_str(b).unwrap())
        .collect()
}

async fn setup() -> (SqlitePool, Clock, ManualClock, Queue) {
    let db = memory_db().await;
    let (clock, manual) = Clock::manual(NOW);
    let queue = Queue::new(db.clone(), clock.clone());
    (db, clock, manual, queue)
}

// ---------------------------------------------------------------------------------------------------------------
// Settings and parsing

#[test]
fn config_reads_the_smtp_and_email_settings() {
    let c = Config::from_map([
        ("SMTP_HOST", "smtp.example.com"),
        ("SMTP_PORT", "2525"),
        ("SMTP_USERNAME", "u"),
        ("SMTP_PASSWORD", "p"),
        ("SMTP_USE_TLS", "false"),
        ("EMAIL_FROM", "gitnotify@example.com"),
        ("EMAIL_RECIPIENTS", "{}"),
    ])
    .unwrap();
    assert_eq!(c.smtp_host.as_deref(), Some("smtp.example.com"));
    assert_eq!(c.smtp_port, 2525);
    assert_eq!(c.smtp_username.as_deref(), Some("u"));
    assert_eq!(c.smtp_password.as_deref(), Some("p"));
    assert!(!c.smtp_use_tls);
    assert_eq!(c.email_from.as_deref(), Some("gitnotify@example.com"));
    assert_eq!(c.email_recipients.as_deref(), Some("{}"));
    let debug = format!("{c:?}");
    assert!(
        !debug.contains("smtp.example.com") && !debug.contains("\"p\""),
        "{debug}"
    );
    let d = Config::from_map([
        ("SMTP_HOST", "h"),
        ("SMTP_PORT", "nope"),
        ("SMTP_USE_TLS", "0"),
        ("SMTP_PASSWORD", ""),
    ])
    .unwrap();
    assert_eq!(d.smtp_port, 587);
    assert!(!d.smtp_use_tls);
    assert_eq!(d.smtp_password, None);
    let e = Config::from_map(Vec::<(String, String)>::new()).unwrap();
    assert!(
        e.smtp_use_tls && e.smtp_host.is_none() && e.email_from.is_none() && e.smtp_port == 587
    );
    // Built-in email needs both the host and the sender.
    assert!(EmailConfig::from_config(&c).smtp.is_some());
    assert!(EmailConfig::from_config(&d).smtp.is_none());
    let only_from = Config::from_map([("EMAIL_FROM", "gitnotify@example.com")]).unwrap();
    assert!(EmailConfig::from_config(&only_from).smtp.is_none());
    let full = EmailConfig::from_config(&c);
    let s = full.smtp.unwrap();
    assert_eq!(
        (s.host.as_str(), s.port, s.use_tls, s.from.as_str()),
        ("smtp.example.com", 2525, false, "gitnotify@example.com")
    );
    assert_eq!(full.relay_timeout, Duration::from_millis(8000));
    assert_eq!(full.relay_test_timeout, Duration::from_millis(2500));
    assert!(full.relay_base.is_none());
}

#[test]
fn digest_words_parse_as_the_worker() {
    for case in vectors()["args"].as_array().unwrap() {
        let args: Vec<String> = serde_json::from_value(case["args"].clone()).unwrap();
        let want = &case["parsed"];
        let got = parse_digest_args(&args);
        let sub = match got.sub {
            DigestSub::Team => "team",
            DigestSub::Me => "me",
            DigestSub::Email => "email",
            DigestSub::Off => "off",
            DigestSub::Preview => "preview",
            DigestSub::Usage => "usage",
        };
        assert_eq!(sub, want["sub"], "{args:?}");
        assert_eq!(got.tz, want["tz"].as_str().unwrap(), "{args:?}");
        assert_eq!(
            got.times.map(|t| json!(t)),
            want.get("times").cloned(),
            "{args:?}"
        );
        assert_eq!(got.email, want["via"] == "email", "{args:?}");
        assert_eq!(
            got.which.map(Value::from),
            want.get("which").cloned(),
            "{args:?}"
        );
        assert_eq!(
            got.url.map(Value::from),
            want.get("url").cloned(),
            "{args:?}"
        );
    }
}

#[test]
fn time_zones_are_spelled_as_the_database_does() {
    for case in vectors()["zones"].as_array().unwrap() {
        let tz = case["tz"].as_str().unwrap();
        assert_eq!(
            canonical_zone(tz).map(Value::from).unwrap_or(Value::Null),
            case["canonical"],
            "{tz:?}"
        );
    }
}

#[test]
fn relay_addresses_and_answers_are_explained_as_the_worker() {
    for case in vectors()["urls"].as_array().unwrap() {
        let url = case["url"].as_str().unwrap();
        assert_eq!(
            relay_url_problem(url)
                .map(Value::from)
                .unwrap_or(Value::Null),
            case["problem"],
            "{url}"
        );
    }
    for case in vectors()["answers"].as_array().unwrap() {
        let a = &case["answer"];
        let answer = RelayAnswer {
            status: a["status"].as_u64().unwrap() as u16,
            error: a["error"].as_str().map(String::from),
            reason: a["reason"].as_str().map(String::from),
        };
        assert_eq!(explain_relay(&answer), case["text"].as_str().unwrap());
    }
}

#[test]
fn a_new_relay_secret_is_32_random_bytes_url_safe() {
    let a = random_relay_secret();
    let b = random_relay_secret();
    assert_ne!(a, b);
    for s in [&a, &b] {
        assert_eq!(s.len(), 43);
        assert!(
            s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'),
            "{s}"
        );
        assert_eq!(
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(s)
                .unwrap()
                .len(),
            32
        );
    }
}

#[test]
fn relay_signatures_and_bodies_match_the_worker() {
    for case in vectors()["signatures"].as_array().unwrap() {
        let s = |k: &str| case[k].as_str().unwrap();
        assert_eq!(
            relay_signature(s("secret"), s("ts"), s("id"), s("body")),
            s("header")
        );
    }
    for name in [
        "team-four-sections",
        "slack-digest",
        "telegram-digest",
        "personal-sydney",
        "test-utc",
        "slack-test",
        "telegram-test",
        "missing-platform",
        "twelve-broken-and-more",
    ] {
        let (_, body, ..) = email_vector(name);
        assert_eq!(
            serde_json::to_string(&payload(name)).unwrap(),
            body,
            "{name}"
        );
    }
    assert_eq!(payload("test-utc").kind, PayloadKind::Test);
}

#[test]
fn relay_payload_platform_round_trips_and_stays_optional() {
    let slack = payload("slack-test");
    assert_eq!(slack.platform, Some(Platform::Slack));
    assert_eq!(
        serde_json::to_value(&slack).unwrap()["platform"],
        json!("slack")
    );

    let missing = payload("missing-platform");
    assert_eq!(missing.platform, None);
    assert!(
        serde_json::to_value(&missing)
            .unwrap()
            .get("platform")
            .is_none()
    );
}

#[test]
fn email_bodies_are_byte_identical_to_the_worker() {
    for case in vectors()["emails"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let mail = render_email(&payload(name));
        assert_eq!(
            mail.subject,
            case["subject"].as_str().unwrap(),
            "{name} subject"
        );
        assert_eq!(mail.text, case["text"].as_str().unwrap(), "{name} text");
        assert_eq!(mail.html, case["html"].as_str().unwrap(), "{name} html");
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The quarter-hour run, from stored state

#[tokio::test]
async fn a_due_digest_is_queued_once_for_its_slot_and_moved_to_the_next() {
    let (db, _clock, _manual, queue) = setup().await;
    let slot = NOW - 5 * MINUTE;
    let due = schedule(
        &db,
        "800000000000000008",
        "team",
        "",
        "channel",
        "Etc/GMT-5",
        &["09:00", "17:00"],
        Some(slot),
    )
    .await;
    let later = schedule(
        &db,
        "800000000000000008",
        "person",
        "111",
        "dm",
        "UTC",
        &["09:00"],
        Some(NOW + HOUR),
    )
    .await;
    let off = schedule(
        &db,
        "800000000000000009",
        "team",
        "",
        "off",
        "UTC",
        &["09:00"],
        Some(slot),
    )
    .await;
    let never = schedule(
        &db,
        "800000000000000010",
        "team",
        "",
        "channel",
        "UTC",
        &["09:00"],
        None,
    )
    .await;
    assert_eq!(
        queue_due_digests(&db, &queue, DigestTable::Discord, NOW)
            .await
            .unwrap(),
        1
    );
    let jobs = queued(&db).await;
    assert_eq!(
        jobs,
        [Job::Digest(DigestJob {
            id: due,
            slot,
            tag: Tag {
                delivery_id: format!("digest:{due}:{slot}"),
                event: "digest".into(),
                repo: "-".into()
            },
        })]
    );
    let body: Value = serde_json::from_str(
        &sqlx::query_scalar::<_, String>("SELECT body FROM runtime_queue")
            .fetch_one(&db)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        body,
        json!({"type": "digest", "id": due, "slot": slot, "deliveryId": format!("digest:{due}:{slot}"), "event": "digest", "repo": "-"})
    );
    let times = vec!["09:00".to_string(), "17:00".to_string()];
    assert_eq!(
        next_at(&db, due).await,
        next_occurrence(NOW, "Etc/GMT-5", &times)
    );
    assert_eq!(next_at(&db, later).await, Some(NOW + HOUR));
    assert_eq!(next_at(&db, off).await, Some(slot));
    assert_eq!(next_at(&db, never).await, None);
    // A second run in the same quarter finds nothing due.
    assert_eq!(
        queue_due_digests(&db, &queue, DigestTable::Discord, NOW)
            .await
            .unwrap(),
        0
    );
    assert_eq!(queued(&db).await.len(), 1);
}

#[tokio::test]
async fn a_stall_sends_the_missed_slot_once_then_skips_to_the_next_future_one() {
    let (db, _clock, _manual, queue) = setup().await;
    // Due at 09:00 GMT-5 (04:00Z) two days ago: the scheduler was stopped since.
    let times = ["09:00"];
    let stale = NOW - 2 * DAY - 4 * HOUR;
    let id = schedule(
        &db,
        "800000000000000008",
        "team",
        "",
        "channel",
        "Etc/GMT-5",
        &times,
        Some(stale),
    )
    .await;
    sqlx::query("UPDATE discord_digests SET last_sent_at = ? WHERE id = ?")
        .bind(stale - DAY)
        .bind(id)
        .execute(&db)
        .await
        .unwrap();
    let after_restart = NOW + 7 * MINUTE;
    assert_eq!(
        queue_due_digests(&db, &queue, DigestTable::Discord, after_restart)
            .await
            .unwrap(),
        1
    );
    let Job::Digest(job) = &queued(&db).await[0] else {
        panic!("a digest job")
    };
    assert_eq!(
        job.slot, stale,
        "the slot it missed, so the send covers everything since the last one"
    );
    let next = next_at(&db, id).await.unwrap();
    assert!(next > after_restart, "no backlog of missed slots");
    assert_eq!(
        Some(next),
        next_occurrence(after_restart, "Etc/GMT-5", &["09:00".to_string()])
    );
    assert_eq!(
        queue_due_digests(
            &db,
            &queue,
            DigestTable::Discord,
            after_restart + 15 * MINUTE
        )
        .await
        .unwrap(),
        0
    );
}

#[tokio::test]
async fn the_next_slot_follows_local_time_across_a_daylight_saving_change() {
    let (db, _clock, _manual, queue) = setup().await;
    // 09:00 in Europe/London: Saturday 24 October 2026 is BST (08:00Z), Sunday the 25th is GMT (09:00Z).
    let saturday = 1_792_828_800_000; // 2026-10-24T08:00:00Z
    let sunday = 1_792_918_800_000; // 2026-10-25T09:00:00Z
    let id = schedule(
        &db,
        "800000000000000008",
        "person",
        "111",
        "dm",
        "Europe/London",
        &["09:00"],
        Some(saturday),
    )
    .await;
    assert_eq!(
        queue_due_digests(&db, &queue, DigestTable::Discord, saturday + MINUTE)
            .await
            .unwrap(),
        1
    );
    assert_eq!(next_at(&db, id).await, Some(sunday));
    assert_eq!(
        queue_due_digests(&db, &queue, DigestTable::Discord, sunday - 30 * MINUTE)
            .await
            .unwrap(),
        0,
        "08:30Z Sunday is 08:30 local, not yet"
    );
    assert_eq!(
        queue_due_digests(&db, &queue, DigestTable::Discord, sunday)
            .await
            .unwrap(),
        1
    );
    let slots: Vec<i64> = queued(&db)
        .await
        .iter()
        .map(|j| match j {
            Job::Digest(d) => d.slot,
            _ => panic!(),
        })
        .collect();
    assert_eq!(slots, [saturday, sunday]);
}

#[tokio::test]
async fn each_platform_queues_its_own_table_and_job() {
    let (db, _clock, _manual, queue) = setup().await;
    sqlx::query("INSERT INTO slack_digests (team_id, kind, slack_user_id, channel_id, via, tz, times, next_at, created_at, updated_at) VALUES ('T01', 'team', '', 'C1', 'channel', 'UTC', '[\"09:00\"]', ?, ?, ?)")
        .bind(NOW - MINUTE).bind(NOW).bind(NOW).execute(&db).await.unwrap();
    sqlx::query("INSERT INTO telegram_digests (chat_id, kind, telegram_user_id, thread_id, via, tz, times, next_at, created_at, updated_at) VALUES (-1001000000401, 'team', 0, NULL, 'group', 'UTC', '[\"09:00\"]', ?, ?, ?)")
        .bind(NOW - MINUTE).bind(NOW).bind(NOW).execute(&db).await.unwrap();
    assert_eq!(
        queue_due_digests(&db, &queue, DigestTable::Discord, NOW)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        queue_due_digests(&db, &queue, DigestTable::Slack, NOW)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        queue_due_digests(&db, &queue, DigestTable::Telegram, NOW)
            .await
            .unwrap(),
        1
    );
    let slot = NOW - MINUTE;
    let jobs = queued(&db).await;
    assert!(
        matches!(&jobs[0], Job::SlackDigest(d) if d.tag.delivery_id == format!("slack-digest:1:{slot}") && d.slot == slot)
    );
    assert!(
        matches!(&jobs[1], Job::TelegramDigest(d) if d.tag.delivery_id == format!("telegram-digest:1:{slot}"))
    );
    assert_eq!(DigestTable::Slack.table(), "slack_digests");
    assert_eq!(DigestTable::Telegram.prefix(), "telegram-digest");
    assert_eq!(DigestTable::Discord.log_msg(), "digests");
}

#[tokio::test]
async fn run_now_makes_every_active_schedule_of_one_space_due_now() {
    let (db, _clock, _manual, queue) = setup().await;
    let a = schedule(
        &db,
        "800000000000000008",
        "team",
        "",
        "channel",
        "UTC",
        &["09:00"],
        Some(NOW + 5 * HOUR),
    )
    .await;
    let b = schedule(
        &db,
        "800000000000000008",
        "person",
        "111",
        "email",
        "UTC",
        &["09:00"],
        None,
    )
    .await;
    let off = schedule(
        &db,
        "800000000000000008",
        "person",
        "222",
        "off",
        "UTC",
        &["09:00"],
        Some(NOW + HOUR),
    )
    .await;
    let other = schedule(
        &db,
        "800000000000000009",
        "team",
        "",
        "channel",
        "UTC",
        &["09:00"],
        Some(NOW + HOUR),
    )
    .await;
    assert_eq!(
        run_now(
            &db,
            &queue,
            DigestTable::Discord,
            SpaceId::Text("800000000000000008"),
            NOW
        )
        .await
        .unwrap(),
        2
    );
    let ids: Vec<i64> = queued(&db)
        .await
        .iter()
        .map(|j| match j {
            Job::Digest(d) => {
                assert_eq!(d.slot, NOW);
                d.id
            }
            _ => panic!(),
        })
        .collect();
    assert_eq!(ids, [a, b]);
    assert_eq!(next_at(&db, off).await, Some(NOW + HOUR));
    assert_eq!(next_at(&db, other).await, Some(NOW + HOUR));
    sqlx::query("INSERT INTO telegram_digests (chat_id, kind, telegram_user_id, via, tz, times, next_at, created_at, updated_at) VALUES (-1001000000401, 'team', 0, 'group', 'UTC', '[\"09:00\"]', NULL, ?, ?)")
        .bind(NOW).bind(NOW).execute(&db).await.unwrap();
    assert_eq!(
        run_now(
            &db,
            &queue,
            DigestTable::Telegram,
            SpaceId::Int(-1_001_000_000_401),
            NOW
        )
        .await
        .unwrap(),
        1
    );
}

// ---------------------------------------------------------------------------------------------------------------
// Built-in email over SMTP

#[tokio::test]
async fn built_in_email_goes_over_smtp_to_the_recipient_with_the_workers_parts() {
    let (db, clock, _manual, _queue) = setup().await;
    let (port, mails) = smtp_server(false).await;
    let email = email_with(&db, &clock, Some(smtp(port)), None);
    assert!(email.built_in());
    assert_eq!(
        email.built_in_address("h1n054ur").as_deref(),
        Some("hani@example.com")
    );
    assert_eq!(email.built_in_address("bad"), None, "not an address");
    assert_eq!(email.built_in_address("nobody"), None);
    let p = payload("personal-sydney");
    assert_eq!(
        email.send_built_in(&p, None).await,
        SendResult::Sent { status: 202 }
    );
    let m = mails.lock().unwrap()[0].clone();
    assert!(m.auth.unwrap().starts_with("AUTH PLAIN"));
    assert!(m.from.contains("<gitnotify@example.com>"));
    assert_eq!(m.rcpt, ["RCPT TO:<hani@example.com>"]);
    let (_, _, subject, html, text) = email_vector("personal-sydney");
    assert!(m.data.contains("From: gitnotify@example.com"), "{}", m.data);
    assert!(m.data.contains("To: hani@example.com"), "{}", m.data);
    assert!(m.data.contains("Subject: "), "{}", m.data);
    assert_eq!(
        mime_parts(&m.data),
        [
            ("text/plain".to_string(), text),
            ("text/html".to_string(), html)
        ]
    );
    let _ = subject;
    // Nobody to send to: dropped without a connection.
    let mut nobody = payload("test-utc");
    nobody.reader = "nobody".into();
    assert_eq!(
        email.send_built_in(&nobody, None).await,
        SendResult::Drop {
            status: 0,
            reason: "no-recipient".into()
        }
    );
    assert_eq!(mails.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn an_smtp_refusal_retries_and_without_smtp_there_is_no_built_in_email() {
    let (db, clock, _manual, _queue) = setup().await;
    let (port, mails) = smtp_server(true).await;
    let email = email_with(&db, &clock, Some(smtp(port)), None);
    assert_eq!(
        email.send_built_in(&payload("test-utc"), None).await,
        SendResult::Retry {
            status: 502,
            after: None
        }
    );
    assert!(mails.lock().unwrap().is_empty());
    let none = email_with(&db, &clock, None, None);
    assert!(!none.built_in());
    // Nothing listens on port 9: unreachable is a retry too.
    let closed = email_with(
        &db,
        &clock,
        Some(SmtpSettings {
            port: 9,
            ..smtp(port)
        }),
        None,
    );
    assert_eq!(
        closed.send_built_in(&payload("test-utc"), None).await,
        SendResult::Retry {
            status: 502,
            after: None
        }
    );
}

#[tokio::test]
async fn a_silent_smtp_server_retries_before_the_interaction_deadline() {
    let (db, clock, _manual, _queue) = setup().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let email = email_with(
        &db,
        &clock,
        Some(smtp(listener.local_addr().unwrap().port())),
        None,
    );
    let stalled = tokio::spawn(async move {
        let (_connection, _) = listener.accept().await.unwrap();
        std::future::pending::<()>().await;
    });
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        email.send_built_in(&payload("test-utc"), Some(email.config.relay_test_timeout)),
    )
    .await;
    stalled.abort();
    assert_eq!(
        result.expect("SMTP test exceeded the interaction deadline"),
        SendResult::Retry {
            status: 502,
            after: None,
        }
    );
    assert!(started.elapsed() < Duration::from_secs(3));
}

// ---------------------------------------------------------------------------------------------------------------
// The relay

async fn relay_row(db: &SqlitePool) -> (Option<String>, String, String, i64, i64, Option<i64>) {
    sqlx::query_as("SELECT url, secret_ciphertext, status, failures, key_version, verified_at FROM telegram_email_relays WHERE chat_id = -1001000000401")
        .fetch_one(db).await.unwrap()
}

fn space() -> RelaySpace {
    RelaySpace {
        table: RelayTable::Telegram,
        id: "-1001000000401".into(),
    }
}

#[tokio::test]
async fn a_relay_secret_is_sealed_and_a_signed_test_turns_the_relay_on() {
    let (db, clock, _manual, _queue) = setup().await;
    let relay = RelayFake::start().await;
    let email = email_with(&db, &clock, None, Some(&relay));
    assert!(email.load_relay(&space()).await.unwrap().is_none());
    let secret = email
        .new_relay_secret(
            &space(),
            NOW,
            Some("fake-relay-secret-made-for-tests".into()),
        )
        .await
        .unwrap();
    assert_eq!(secret, "fake-relay-secret-made-for-tests");
    let (url, ciphertext, status, failures, version, verified) = relay_row(&db).await;
    assert_eq!(
        (url, status.as_str(), failures, version, verified),
        (None, "pending", 0, 1, None)
    );
    assert!(!ciphertext.contains("fake-relay-secret"), "sealed at rest");
    let loaded = email.load_relay(&space()).await.unwrap().unwrap();
    assert_eq!(
        (loaded.secret.as_str(), loaded.status.as_str(), loaded.url),
        ("fake-relay-secret-made-for-tests", "pending", None)
    );

    let test = RelayPayload {
        version: 1,
        platform: Some(Platform::Telegram),
        kind: PayloadKind::Test,
        reader: "h1n054ur".into(),
        tz: "UTC".into(),
        slot: NOW,
        digest: None,
    };
    let answer = email
        .post_relay(
            "https://relay.example.com/base/",
            &secret,
            &format!("test:-1001000000401:{NOW}"),
            &test,
            Duration::from_millis(300),
        )
        .await;
    assert_eq!(
        answer,
        RelayAnswer {
            status: 202,
            error: None,
            reason: None
        }
    );
    let hit = relay.hits().pop().unwrap();
    assert_eq!(
        (hit.method.as_str(), hit.path.as_str()),
        ("POST", "/base/digest")
    );
    assert_eq!(hit.timestamp, (NOW / 1000).to_string());
    assert_eq!(hit.id, format!("test:-1001000000401:{NOW}"));
    assert_eq!(hit.body, serde_json::to_string(&test).unwrap());
    assert_eq!(
        hit.signature,
        relay_signature(&secret, &hit.timestamp, &hit.id, &hit.body)
    );
    assert_eq!(hit.user_agent, "GitNotify (+https://api.gitnotify.app)");
    assert_eq!(hit.content_type, "application/json");
    email
        .save_relay_test(&space(), "https://relay.example.com/base/", true, NOW + 1)
        .await
        .unwrap();
    let (url, _, status, failures, _, verified) = relay_row(&db).await;
    assert_eq!(
        (url.as_deref(), status.as_str(), failures, verified),
        (
            Some("https://relay.example.com/base/"),
            "active",
            0,
            Some(NOW + 1)
        )
    );
    email
        .save_relay_test(&space(), "https://relay.example.com", false, NOW + 2)
        .await
        .unwrap();
    let (_, _, status, _, _, verified) = relay_row(&db).await;
    assert_eq!((status.as_str(), verified), ("pending", None));
    // A new secret keeps the address but must be tested again.
    email
        .save_relay_test(&space(), "https://relay.example.com", true, NOW + 3)
        .await
        .unwrap();
    let again = email
        .new_relay_secret(&space(), NOW + 4, None)
        .await
        .unwrap();
    assert_eq!(again.len(), 43);
    let (url, _, status, ..) = relay_row(&db).await;
    assert_eq!(
        (url.as_deref(), status.as_str()),
        (Some("https://relay.example.com"), "pending")
    );
}

#[tokio::test]
async fn relay_answers_keep_redirects_timeouts_and_its_own_words() {
    let (db, clock, _manual, _queue) = setup().await;
    let relay = RelayFake::start().await;
    let email = email_with(&db, &clock, None, Some(&relay));
    let p = payload("test-utc");
    relay.answer(302, json!({}));
    assert_eq!(
        email
            .post_relay(
                "https://relay.example.com",
                "s",
                "i",
                &p,
                Duration::from_millis(300)
            )
            .await
            .status,
        302
    );
    assert_eq!(relay.hits().len(), 1, "the redirect is not followed");
    relay.answer(
        502,
        json!({"error": "send failed", "reason": "x".repeat(250)}),
    );
    let a = email
        .post_relay(
            "https://relay.example.com",
            "s",
            "i",
            &p,
            Duration::from_millis(300),
        )
        .await;
    assert_eq!(
        (a.status, a.error.as_deref(), a.reason.map(|r| r.len())),
        (502, Some("send failed"), Some(200))
    );
    relay.answer(404, json!({"error": 7}));
    assert_eq!(
        email
            .post_relay(
                "https://relay.example.com",
                "s",
                "i",
                &p,
                Duration::from_millis(300)
            )
            .await,
        RelayAnswer {
            status: 404,
            error: None,
            reason: None
        }
    );
    *relay.delay_ms.lock().unwrap() = 600;
    let slow = email
        .post_relay(
            "https://relay.example.com",
            "s",
            "i",
            &p,
            Duration::from_millis(200),
        )
        .await;
    assert_eq!(
        slow,
        RelayAnswer {
            status: 0,
            error: Some("timeout".into()),
            reason: None
        }
    );
    let nowhere = email_with(&db, &clock, None, None);
    let closed = Email::new(
        db.clone(),
        clock.clone(),
        EmailConfig {
            relay_base: Some("http://127.0.0.1:9".into()),
            ..EmailConfig::default()
        },
    );
    let _ = nowhere;
    assert_eq!(
        closed
            .post_relay(
                "https://relay.example.com",
                "s",
                "i",
                &p,
                Duration::from_millis(300)
            )
            .await,
        RelayAnswer {
            status: 0,
            error: Some("unreachable".into()),
            reason: None
        }
    );
}

#[tokio::test]
async fn scheduled_relay_email_counts_failures_and_pauses_the_relay() {
    let (db, clock, _manual, _queue) = setup().await;
    let relay = RelayFake::start().await;
    let email = email_with(&db, &clock, None, Some(&relay));
    let p = payload("personal-sydney");
    // No relay, or one not tested yet: dropped, nothing posted.
    assert_eq!(
        email
            .send_email_digest(&space(), "telegram-digest:1:2", &p)
            .await
            .unwrap(),
        SendResult::Drop {
            status: 0,
            reason: "no-relay".into()
        }
    );
    email
        .new_relay_secret(
            &space(),
            NOW,
            Some("fake-relay-secret-made-for-tests".into()),
        )
        .await
        .unwrap();
    assert_eq!(
        email
            .send_email_digest(&space(), "telegram-digest:1:2", &p)
            .await
            .unwrap(),
        SendResult::Drop {
            status: 0,
            reason: "no-relay".into()
        }
    );
    email
        .save_relay_test(&space(), "https://relay.example.com", true, NOW)
        .await
        .unwrap();
    assert!(relay.hits().is_empty());

    assert_eq!(
        email
            .send_email_digest(&space(), "telegram-digest:1:2", &p)
            .await
            .unwrap(),
        SendResult::Sent { status: 202 }
    );
    let hit = relay.hits().pop().unwrap();
    assert_eq!(hit.id, "telegram-digest:1:2");
    assert_eq!(hit.body, email_vector("personal-sydney").1);
    relay.answer(409, json!({"error": "duplicate"}));
    assert_eq!(
        email
            .send_email_digest(&space(), "telegram-digest:1:2", &p)
            .await
            .unwrap(),
        SendResult::Sent { status: 409 }
    );
    relay.answer(404, json!({"error": "no recipient"}));
    assert_eq!(
        email.send_email_digest(&space(), "x", &p).await.unwrap(),
        SendResult::Drop {
            status: 404,
            reason: "no recipient".into()
        }
    );
    relay.answer(429, json!({}));
    assert_eq!(
        email.send_email_digest(&space(), "x", &p).await.unwrap(),
        SendResult::Drop {
            status: 429,
            reason: "refused".into()
        }
    );

    for (n, status) in [(1, 500), (2, 0)] {
        if status == 0 {
            *relay.delay_ms.lock().unwrap() = 1200;
        } else {
            relay.answer(500, json!({}));
        }
        assert_eq!(
            email.send_email_digest(&space(), "x", &p).await.unwrap(),
            SendResult::Retry {
                status,
                after: None
            }
        );
        assert_eq!(relay_row(&db).await.3, n);
        *relay.delay_ms.lock().unwrap() = 0;
    }
    // A success in between resets the count.
    assert_eq!(
        email.send_email_digest(&space(), "x", &p).await.unwrap(),
        SendResult::Sent { status: 202 }
    );
    assert_eq!(relay_row(&db).await.3, 0);
    for n in 1..=3 {
        relay.answer(503, json!({}));
        let r = email.send_email_digest(&space(), "x", &p).await.unwrap();
        if n < 3 {
            assert_eq!(
                r,
                SendResult::Retry {
                    status: 503,
                    after: None
                }
            );
        } else {
            assert_eq!(
                r,
                SendResult::Drop {
                    status: 503,
                    reason: "relay-paused".into()
                }
            );
        }
    }
    let (_, _, status, failures, ..) = relay_row(&db).await;
    assert_eq!((status.as_str(), failures), ("paused", 3));
    // A refused signature pauses at once.
    email
        .save_relay_test(&space(), "https://relay.example.com", true, NOW)
        .await
        .unwrap();
    relay.answer(401, json!({"error": "bad signature"}));
    assert_eq!(
        email.send_email_digest(&space(), "x", &p).await.unwrap(),
        SendResult::Drop {
            status: 401,
            reason: "relay-paused".into()
        }
    );
    assert_eq!(relay_row(&db).await.2, "paused");
}

#[tokio::test]
async fn built_in_email_wins_over_a_relay_for_every_space() {
    let (db, clock, _manual, _queue) = setup().await;
    let relay = RelayFake::start().await;
    let (port, mails) = smtp_server(false).await;
    let email = email_with(&db, &clock, Some(smtp(port)), Some(&relay));
    email.new_relay_secret(&space(), NOW, None).await.unwrap();
    email
        .save_relay_test(&space(), "https://relay.example.com", true, NOW)
        .await
        .unwrap();
    for space in [
        space(),
        RelaySpace {
            table: RelayTable::Discord,
            id: "800000000000000008".into(),
        },
        RelaySpace {
            table: RelayTable::Slack,
            id: "T01".into(),
        },
    ] {
        assert_eq!(
            email
                .send_email_digest(&space, "x", &payload("personal-sydney"))
                .await
                .unwrap(),
            SendResult::Sent { status: 202 }
        );
    }
    assert_eq!(mails.lock().unwrap().len(), 3);
    assert!(relay.hits().is_empty());
    assert_eq!(RelayTable::Discord.table(), "discord_email_relays");
    assert_eq!(RelayTable::Slack.column(), "team_id");
}

#[tokio::test]
async fn email_logs_hold_outcomes_never_addresses_titles_or_secrets() {
    let logs = capture_logs();
    let (db, clock, _manual, _queue) = setup().await;
    let relay = RelayFake::start().await;
    let (port, _mails) = smtp_server(true).await;
    let email = email_with(&db, &clock, Some(smtp(port)), Some(&relay));
    let p = payload("personal-sydney");
    email.send_built_in(&p, None).await;
    let plain = email_with(&db, &clock, None, Some(&relay));
    plain
        .new_relay_secret(
            &space(),
            NOW,
            Some("fake-relay-secret-made-for-tests".into()),
        )
        .await
        .unwrap();
    plain
        .save_relay_test(&space(), "https://relay.example.com", true, NOW)
        .await
        .unwrap();
    relay.answer(
        502,
        json!({"error": "send failed", "reason": "mailbox hani@example.com refused"}),
    );
    plain
        .send_email_digest(&space(), "telegram-digest:1:2", &p)
        .await
        .unwrap();
    let text = logs.text();
    assert!(text.contains("send-failed"), "{text}");
    for secret in [
        "hani@example.com",
        "someone@example.com",
        "gitnotify@example.com",
        "fake-relay-secret-made-for-tests",
        "fake-smtp-password-made-here",
        "digest-user",
        "Add the billing page",
        "relay.example.com",
        "h1n054ur",
    ] {
        assert!(!text.contains(secret), "{secret} in logs: {text}");
    }
}
