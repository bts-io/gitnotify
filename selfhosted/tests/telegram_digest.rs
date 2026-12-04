//! Telegram digests (cloud/src/telegram/digest.ts, webhook.ts:402, admin.ts:66): every `/digest` subcommand, the
//! group admin gate and limits, the relay secret sent only by private message, scheduled team digests through the
//! group's hold, personal and email sends, and the admin run route, against the fake Bot API, a local SMTP server
//! and a fake relay. Held to cloud/tests/integration/telegram-digest.test.ts.
#[path = "support/email_fake.rs"]
mod email;
#[path = "support/telegram_fake.rs"]
mod fake;
mod support;

use std::time::Duration;

use axum::body::to_bytes;
use axum::http::{HeaderMap, Method, StatusCode};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use email::{RelayFake, capture_logs, mime_parts, smtp_server};
use fake::Fake;
use gitnotify::ingest::entity::{DeliverIntent, unconfigured_deliverers, unconfigured_work};
use gitnotify::runtime::SendResult;
use gitnotify::runtime::clock::{Clock, ManualClock};
use gitnotify::runtime::queue::{DigestJob, Job, Queue, Tag, WorkError};
use gitnotify::server::Integrations;
use gitnotify::shared::connect::Links;
use gitnotify::shared::email::{Email, EmailConfig, SmtpSettings};
use gitnotify::telegram::app::TelegramApp;
use gitnotify::telegram::client::{Telegram, TelegramConfig};
use gitnotify::telegram::commands::{DM_FAILED, NOT_LINKED, UNKNOWN_ROLE};
use gitnotify::telegram::digest::{
    DigestCall, DigestReply, deliver_digest, digest_command, with_digests,
};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use support::{NOW, memory_db};

const BOT_TOKEN: &str = "123456789:fake-telegram-test-token";
const ADMIN_TOKEN: &str = "test-admin-token";
const BOT: &str = "gitnotify_app_bot";
const HANI: i64 = 5_000_000_001;
const MARK: i64 = 5_000_000_002;
const G1: i64 = -1_001_000_000_401;
const REPO_ID: i64 = 701;
const DAY: i64 = 24 * 60 * 60 * 1000;
const DIGEST_DM_BLOCKED: &str = "GitNotify can only send your digest privately. Open a chat with GitNotify and press Start, then try again here.";
const RELAY_BLOCKED: &str = "GitNotify can only send you the relay's secret privately. Open a chat with GitNotify and press Start, then run /digest email here again.";

fn secret() -> String {
    format!("fake-tg-secret-{}", "7".repeat(24))
}

fn master_key() -> String {
    format!("v1:{}", STANDARD.encode([7u8; 32]))
}

struct H {
    db: SqlitePool,
    manual: ManualClock,
    fake: Fake,
    app: TelegramApp,
    relay: RelayFake,
    mails: std::sync::Arc<std::sync::Mutex<Vec<email::Mail>>>,
}

async fn harness(smtp: bool) -> H {
    let db = memory_db().await;
    let (clock, manual) = Clock::manual(NOW);
    let fake = Fake::start().await;
    let telegram = Telegram::new(
        db.clone(),
        clock.clone(),
        TelegramConfig {
            api_base: fake.base.clone(),
            bot_token: Some(BOT_TOKEN.into()),
            timeout: Duration::from_secs(5),
        },
    );
    let relay = RelayFake::start().await;
    let (port, mails) = smtp_server(false).await;
    let email = Email::new(
        db.clone(),
        clock.clone(),
        EmailConfig {
            master_key: Some(master_key()),
            smtp: smtp.then(|| SmtpSettings {
                host: "127.0.0.1".into(),
                port,
                username: None,
                password: None,
                use_tls: false,
                from: "gitnotify@example.com".into(),
            }),
            recipients: Some(json!({"h1n054ur": "hani@example.com"}).to_string()),
            relay_timeout: Duration::from_millis(800),
            relay_test_timeout: Duration::from_millis(300),
            relay_base: Some(relay.base.clone()),
        },
    );
    let queue = Queue::new(db.clone(), clock.clone());
    let app = TelegramApp::new(
        telegram,
        queue,
        Some(secret()),
        BOT.into(),
        Some(ADMIN_TOKEN.into()),
        Some("https://gitnotify.test".into()),
    )
    .with_email(email);
    sqlx::query("INSERT INTO telegram_groups (chat_id, type, title, is_forum, status, bot_status, can_manage_topics, member_date, added_at, created_at, updated_at) VALUES (?, 'supergroup', 'Secret Title', 1, 'active', 'administrator', 1, 1, ?, ?, ?)")
        .bind(G1).bind(NOW).bind(NOW).bind(NOW).execute(&db).await.unwrap();
    sqlx::query("INSERT INTO telegram_routes (chat_id, repo_id, kind, thread_id, created_by, created_at, updated_at) VALUES (?, ?, 'activity', 1001, ?, ?, ?)")
        .bind(G1).bind(REPO_ID).bind(HANI).bind(NOW).bind(NOW).execute(&db).await.unwrap();
    H {
        db,
        manual,
        fake,
        app,
        relay,
        mails,
    }
}

async fn link(h: &H, user: i64, login: &str) {
    sqlx::query("INSERT INTO telegram_people (chat_id, telegram_user_id, github_login, created_at) VALUES (?, ?, ?, ?)").bind(G1).bind(user).bind(login).bind(NOW).execute(&h.db).await.unwrap();
}

async fn incident(h: &H, owner: &str) {
    sqlx::query("INSERT INTO incidents (key, repo_id, repo, kind, scope, status, owner, first_run, last_run, failures, opened_at, updated_at) VALUES (?, ?, 'h1n054ur/PingFlare', 'ci', 'main', 'open', ?, 'r1', 'r1', 2, ?, ?)")
        .bind(format!("ci:{owner}")).bind(REPO_ID).bind(owner).bind(NOW - 7_200_000).bind(NOW).execute(&h.db).await.unwrap();
}

fn call(user: i64, thread: Option<i64>, args: &str) -> DigestCall {
    DigestCall {
        chat_id: G1,
        user_id: user,
        thread_id: thread,
        title: Some("Secret <Title>".into()),
        args: args.split_whitespace().map(String::from).collect(),
    }
}

async fn run(h: &H, user: i64, args: &str) -> DigestReply {
    digest_command(&h.app, &call(user, None, args), h.manual.now())
        .await
        .unwrap()
}

async fn say(h: &H, user: i64, args: &str) -> String {
    run(h, user, args).await.text
}

async fn row(h: &H, kind: &str, user: i64) -> Option<(String, String, Option<i64>, Option<i64>)> {
    sqlx::query_as("SELECT via, tz, thread_id, next_at FROM telegram_digests WHERE chat_id = ? AND kind = ? AND telegram_user_id = ?")
        .bind(G1).bind(kind).bind(user).fetch_optional(&h.db).await.unwrap()
}

async fn digest_id(h: &H, kind: &str, user: i64) -> i64 {
    sqlx::query_scalar(
        "SELECT id FROM telegram_digests WHERE chat_id = ? AND kind = ? AND telegram_user_id = ?",
    )
    .bind(G1)
    .bind(kind)
    .bind(user)
    .fetch_one(&h.db)
    .await
    .unwrap()
}

fn job(id: i64, slot: i64) -> DigestJob {
    DigestJob {
        id,
        slot,
        tag: Tag {
            delivery_id: format!("telegram-digest:{id}:{slot}"),
            event: "digest".into(),
            repo: "-".into(),
        },
    }
}

fn start_button() -> Value {
    json!({"inline_keyboard": [[{"text": "Open GitNotify", "url": format!("https://t.me/{BOT}?start=digest")}]]})
}

fn private_sends(h: &H) -> Vec<Value> {
    h.fake
        .bodies("sendMessage")
        .into_iter()
        .filter(|b| b["chat_id"].as_i64().unwrap_or(0) > 0)
        .collect()
}

#[tokio::test]
async fn usage_lists_the_subcommands() {
    let h = harness(false).await;
    assert_eq!(
        say(&h, HANI, "").await,
        "<b>Digests</b>\n/digest team &lt;time zone&gt; [times]: the team digest, in this group or the topic you run it in (group admin)\n/digest me &lt;time zone&gt; [times] [email]: yours, by private message or email, only what involves you\n/digest email [relay address]: email through your own relay (group admin)\n/digest off me|team|email · /digest preview\nTimes look like <code>09:00</code> or <code>09:00 21:00</code> (up to 4, 24-hour clock). Time zones look like <code>Etc/GMT-5</code> or <code>UTC</code>."
    );
    assert!(h.fake.calls().is_empty());
}

#[tokio::test]
async fn team_needs_a_group_admin_and_posts_in_the_topic_it_was_run_in() {
    let h = harness(false).await;
    assert_eq!(
        say(&h, MARK, "team UTC").await,
        "/digest team needs a group admin."
    );
    assert_eq!(
        say(&h, MARK, "off email").await,
        "/digest off email needs a group admin."
    );
    h.fake.world().member_error = Some("Bad Request: chat not found".into());
    assert_eq!(say(&h, MARK, "team UTC").await, UNKNOWN_ROLE);
    h.fake.world().member_error = None;
    h.fake.set_role(MARK, "administrator");
    assert_eq!(
        say(&h, MARK, "team Mars/Olympus").await,
        "<code>Mars/Olympus</code> isn't a time zone. Use one like <code>Etc/GMT-5</code> or <code>UTC</code>."
    );
    assert_eq!(
        say(&h, MARK, "team UTC 25:00").await,
        "Times look like <code>09:00</code> or <code>09:00 21:00</code> (up to 4, 24-hour clock)."
    );
    let on = digest_command(&h.app, &call(MARK, Some(1001), "team etc/gmt-5 17:30"), NOW)
        .await
        .unwrap()
        .text;
    assert!(
        on.starts_with("<b>Team digest on</b>\nIn this topic, at 17:30 (Etc/GMT-5). Next: "),
        "{on}"
    );
    assert_eq!(
        row(&h, "team", 0).await.unwrap(),
        (
            "group".into(),
            "Etc/GMT-5".into(),
            Some(1001),
            Some(NOW + 30 * 60_000)
        )
    );
    let audit: (String, String, String) =
        sqlx::query_as("SELECT actor, action, subject FROM audit ORDER BY id DESC LIMIT 1")
            .fetch_one(&h.db)
            .await
            .unwrap();
    assert_eq!(
        audit,
        (
            format!("telegram:{MARK}"),
            "digest.team".into(),
            format!("{G1}:1001")
        )
    );
    h.manual.advance(61_000);
    assert!(
        say(&h, MARK, "team UTC")
            .await
            .starts_with("<b>Team digest on</b>\nIn this group, at 09:00 (UTC).")
    );
    assert_eq!(row(&h, "team", 0).await.unwrap().2, None);
}

#[tokio::test]
async fn team_and_email_slow_down_after_five_a_minute() {
    let h = harness(false).await;
    for _ in 0..5 {
        say(&h, MARK, "team UTC").await;
    }
    assert_eq!(
        say(&h, MARK, "email").await,
        "Slow down a little. Try again in a minute."
    );
    assert!(!h.app.too_fast("telegram:digest:other", NOW));
}

#[tokio::test]
async fn me_confirms_privately_first_and_offers_start_when_blocked() {
    let h = harness(false).await;
    assert_eq!(say(&h, HANI, "me UTC").await, NOT_LINKED);
    link(&h, HANI, "h1n054ur").await;
    h.fake.world().dm_blocked = true;
    let blocked = run(&h, HANI, "me UTC").await;
    assert_eq!(
        blocked,
        DigestReply {
            text: DIGEST_DM_BLOCKED.into(),
            reply_markup: Some(start_button())
        }
    );
    assert!(row(&h, "person", HANI).await.is_none());
    h.fake.world().dm_blocked = false;
    h.fake.world().dm_error = Some("Bad Request: whatever".into());
    assert_eq!(say(&h, HANI, "me UTC").await, DM_FAILED);
    h.fake.world().dm_error = None;
    let on = say(&h, HANI, "me UTC").await;
    assert!(
        on.starts_with("<b>Your digest is on</b>\nBy private message, at 09:00 (UTC). Next: "),
        "{on}"
    );
    assert!(on.ends_with("\n<i>It holds only what involves you: incidents you own, reviews asked of you, your PRs with changes requested.</i>"));
    let dm = private_sends(&h).pop().unwrap();
    assert_eq!(
        dm,
        json!({"chat_id": HANI, "text": "GitNotify will send your digest from <b>Secret &lt;Title&gt;</b> here. Run /digest off me in that group to stop it.", "parse_mode": "HTML", "link_preview_options": {"is_disabled": true}})
    );
    assert_eq!(row(&h, "person", HANI).await.unwrap().0, "dm");
}

#[tokio::test]
async fn me_by_email_uses_built_in_email_or_a_working_relay() {
    let h = harness(false).await;
    link(&h, HANI, "h1n054ur").await;
    assert_eq!(
        say(&h, HANI, "me UTC email").await,
        "This group has no working email relay yet. An admin sets one up with /digest email. Until then, choose DM."
    );
    let built = harness(true).await;
    link(&built, HANI, "h1n054ur").await;
    link(&built, MARK, "mark").await;
    assert_eq!(
        say(&built, MARK, "me UTC email").await,
        "GitNotify has no email address for mark. Ask whoever runs this GitNotify to add you. Until then, choose DM."
    );
    assert!(
        say(&built, HANI, "me UTC email")
            .await
            .starts_with("<b>Your digest is on</b>\nBy email, at 09:00 (UTC).")
    );
    assert_eq!(built.mails.lock().unwrap().len(), 1);
    assert!(
        private_sends(&built).is_empty(),
        "no private confirmation for email"
    );
    built.fake.set_role(HANI, "creator");
    assert_eq!(
        say(&built, HANI, "email").await,
        "This group uses GitNotify's own email: no relay needed. People turn it on with /digest me &lt;time zone&gt; email."
    );
}

#[tokio::test]
async fn the_relay_secret_goes_only_by_private_message_and_is_saved_after_it_arrives() {
    let h = harness(false).await;
    h.fake.set_role(HANI, "creator");
    h.fake.world().dm_blocked = true;
    assert_eq!(
        run(&h, HANI, "email").await,
        DigestReply {
            text: RELAY_BLOCKED.into(),
            reply_markup: Some(start_button())
        }
    );
    let relays: i64 = sqlx::query_scalar("SELECT count(*) FROM telegram_email_relays")
        .fetch_one(&h.db)
        .await
        .unwrap();
    assert_eq!(
        relays, 0,
        "nothing saved when the secret could not be delivered"
    );
    h.fake.world().dm_blocked = false;
    assert_eq!(
        say(&h, HANI, "email").await,
        "GitNotify sent you the relay's secret in a private message."
    );
    let dm = private_sends(&h).pop().unwrap();
    let text = dm["text"].as_str().unwrap();
    assert!(
        text.starts_with("<b>Email digests for Secret &lt;Title&gt;: your own relay</b>\n"),
        "{text}"
    );
    let secret = text
        .split("<pre>")
        .nth(1)
        .unwrap()
        .split("</pre>")
        .next()
        .unwrap();
    assert_eq!(secret.len(), 43);
    assert_eq!(
        dm["reply_markup"],
        json!({"inline_keyboard": [[{"text": "The relay and its README", "url": "https://github.com/bts-io/gitnotify/tree/main/cloud/relay"}]]})
    );
    let loaded = h
        .app
        .email
        .load_relay(&gitnotify::shared::email::RelaySpace {
            table: gitnotify::shared::email::RelayTable::Telegram,
            id: G1.to_string(),
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(loaded.secret, secret, "the secret sent is the one sealed");
    for b in h.fake.bodies("sendMessage") {
        if b["chat_id"].as_i64() == Some(G1) {
            assert!(!b.to_string().contains(secret), "never in the group");
        }
    }
    assert_eq!(
        say(&h, HANI, "email https://relay.example.com").await,
        "Link your GitHub account with /link first: the test email goes to your address on the relay."
    );
    link(&h, HANI, "h1n054ur").await;
    h.relay.answer(401, json!({}));
    assert_eq!(
        say(&h, HANI, "email https://relay.example.com").await,
        "<b>Email relay didn't work</b>\nThe test failed: the relay refused the signature: set GITNOTIFY_SECRET on it to the secret from /digest email.\nFix that and run this again."
    );
    assert_eq!(
        say(&h, HANI, "email https://relay.example.com").await,
        "<b>Email digests on</b>\nThe relay answered and sent you a test email. People can now choose email with /digest me &lt;time zone&gt; email."
    );
    assert_eq!(
        h.relay.hits().last().unwrap().id,
        format!("test:{G1}:{NOW}")
    );
    assert_eq!(
        serde_json::from_str::<Value>(&h.relay.hits().last().unwrap().body).unwrap()["platform"],
        json!("telegram")
    );
}

#[tokio::test]
async fn off_email_turns_email_digests_off_and_preview_goes_privately() {
    let h = harness(false).await;
    h.fake.set_role(HANI, "creator");
    link(&h, HANI, "h1n054ur").await;
    assert_eq!(
        say(&h, HANI, "off").await,
        "Say which: /digest off me, /digest off team or /digest off email."
    );
    say(&h, HANI, "me UTC").await;
    sqlx::query("UPDATE telegram_digests SET via = 'email'")
        .execute(&h.db)
        .await
        .unwrap();
    assert_eq!(
        say(&h, HANI, "off email").await,
        "Email digests are off. Turned off for 1 person, who can turn theirs back on with /digest me."
    );
    assert_eq!(row(&h, "person", HANI).await.unwrap().0, "off");
    assert_eq!(
        say(&h, HANI, "off me").await,
        "Off. Turn it on again any time."
    );
    assert_eq!(say(&h, MARK, "preview").await, NOT_LINKED);
    assert_eq!(
        say(&h, HANI, "preview").await,
        "Nothing involves you right now, so your digest would be skipped."
    );
    incident(&h, "h1n054ur").await;
    let before = private_sends(&h).len();
    assert_eq!(
        say(&h, HANI, "preview").await,
        "GitNotify sent you a preview of your digest in a private message."
    );
    let sent = private_sends(&h);
    assert_eq!(sent.len(), before + 1);
    assert!(
        sent.last().unwrap()["text"]
            .as_str()
            .unwrap()
            .contains("Your GitNotify digest")
    );
    // An admin who isn't linked sees the team digest in the group.
    h.fake.set_role(MARK, "administrator");
    assert!(say(&h, MARK, "preview").await.contains("GitNotify digest"));
}

#[tokio::test]
async fn the_webhook_answers_digest_commands_in_the_group() {
    let h = harness(false).await;
    link(&h, HANI, "h1n054ur").await;
    h.fake.world().dm_blocked = true;
    let update = json!({"update_id": 1, "message": {"message_id": 77, "date": 2, "chat": {"id": G1, "type": "supergroup", "title": "Secret Title", "is_forum": true},
        "from": {"id": HANI, "is_bot": false, "first_name": "H"}, "text": "/digest me UTC", "entities": [{"type": "bot_command", "offset": 0, "length": 7}]}});
    let mut headers = HeaderMap::new();
    headers.insert("x-telegram-bot-api-secret-token", secret().parse().unwrap());
    let r = gitnotify::telegram::webhook::handle_webhook(
        &h.app,
        &Links::unconfigured(),
        &headers,
        update.to_string().as_bytes(),
    )
    .await;
    assert_eq!(r.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(r.into_body(), 1 << 20).await.unwrap()).unwrap();
    assert_eq!(body["method"], "sendMessage");
    assert_eq!(body["text"], DIGEST_DM_BLOCKED);
    assert_eq!(body["reply_markup"], start_button());
    assert_eq!(body["reply_parameters"]["message_id"], 77);
}

#[tokio::test]
async fn a_team_digest_goes_through_the_groups_hold_and_shares_it_with_cards() {
    let h = harness(false).await;
    h.fake.set_role(HANI, "creator");
    digest_command(&h.app, &call(HANI, Some(1001), "team UTC"), NOW)
        .await
        .unwrap();
    let id = digest_id(&h, "team", 0).await;
    let telegram = &h.app.telegram;
    let email = &h.app.email;
    assert_eq!(
        deliver_digest(telegram, email, &job(id, NOW))
            .await
            .unwrap(),
        SendResult::Sent { status: 0 },
        "empty: skipped and claimed"
    );
    incident(&h, "mark").await;
    h.fake.world().limit_group_send = Some(17);
    let slot = NOW + DAY;
    assert_eq!(
        deliver_digest(telegram, email, &job(id, slot))
            .await
            .unwrap(),
        SendResult::Retry {
            status: 429,
            after: Some(17.0)
        }
    );
    let hold: Option<i64> = sqlx::query_scalar(
        "SELECT hold_until FROM runtime_spaces WHERE platform = 'telegram' AND space = ?",
    )
    .bind(G1.to_string())
    .fetch_one(&h.db)
    .await
    .unwrap();
    assert_eq!(
        hold,
        Some(NOW + 17_000),
        "the group is held for its cards too"
    );
    let calls = h.fake.calls().len();
    h.manual.set(NOW + 5_000);
    assert_eq!(
        deliver_digest(telegram, email, &job(id, slot))
            .await
            .unwrap(),
        SendResult::Retry {
            status: 429,
            after: Some(12.0)
        }
    );
    assert_eq!(h.fake.calls().len(), calls, "nothing sent while held");
    h.manual.set(NOW + 18_000);
    assert_eq!(
        deliver_digest(telegram, email, &job(id, slot))
            .await
            .unwrap(),
        SendResult::Sent { status: 200 }
    );
    let posted = h.fake.bodies("sendMessage").pop().unwrap();
    assert_eq!(posted["chat_id"], G1);
    assert_eq!(posted["message_thread_id"], 1001);
    assert_eq!(posted["parse_mode"], "HTML");
    assert!(
        posted["text"]
            .as_str()
            .unwrap()
            .contains("GitNotify digest")
    );
    let targets: Vec<String> = sqlx::query_scalar("SELECT target FROM sends ORDER BY rowid")
        .fetch_all(&h.db)
        .await
        .unwrap();
    assert_eq!(
        targets,
        [
            format!("telegram-group:{G1}:1001"),
            format!("telegram-group:{G1}:1001")
        ]
    );
    let last: i64 = sqlx::query_scalar("SELECT last_sent_at FROM telegram_digests WHERE id = ?")
        .bind(id)
        .fetch_one(&h.db)
        .await
        .unwrap();
    assert_eq!(last, slot);
    sqlx::query("UPDATE telegram_groups SET status = 'removed'")
        .execute(&h.db)
        .await
        .unwrap();
    assert_eq!(
        deliver_digest(telegram, email, &job(id, slot + DAY))
            .await
            .unwrap(),
        SendResult::Drop {
            status: 0,
            reason: "group-removed".into()
        }
    );
}

#[tokio::test]
async fn a_personal_digest_goes_privately_to_linked_people_only() {
    let h = harness(true).await;
    link(&h, HANI, "h1n054ur").await;
    say(&h, HANI, "me UTC").await;
    let id = digest_id(&h, "person", HANI).await;
    incident(&h, "h1n054ur").await;
    incident(&h, "mark").await;
    let (telegram, email) = (&h.app.telegram, &h.app.email);
    assert_eq!(
        deliver_digest(telegram, email, &job(id, NOW))
            .await
            .unwrap(),
        SendResult::Sent { status: 0 }
    );
    let dm = private_sends(&h).pop().unwrap();
    assert_eq!(dm["chat_id"], HANI);
    assert!(dm.get("message_thread_id").is_none());
    assert!(dm["text"].as_str().unwrap().contains("1 broken"));
    h.fake.world().dm_blocked = true;
    assert_eq!(
        deliver_digest(telegram, email, &job(id, NOW + DAY))
            .await
            .unwrap(),
        SendResult::Drop {
            status: 403,
            reason: "dm-blocked".into()
        }
    );
    h.fake.world().dm_blocked = false;
    sqlx::query("UPDATE telegram_digests SET via = 'email' WHERE id = ?")
        .bind(id)
        .execute(&h.db)
        .await
        .unwrap();
    h.mails.lock().unwrap().clear();
    assert_eq!(
        deliver_digest(telegram, email, &job(id, NOW + 2 * DAY))
            .await
            .unwrap(),
        SendResult::Sent { status: 202 }
    );
    assert!(
        mime_parts(&h.mails.lock().unwrap()[0].data)[1]
            .1
            .contains("One thing needs you.")
    );
    let targets: Vec<String> = sqlx::query_scalar("SELECT target FROM sends ORDER BY rowid")
        .fetch_all(&h.db)
        .await
        .unwrap();
    assert_eq!(
        targets,
        [
            format!("telegram-dm:{G1}:{HANI}"),
            format!("telegram-dm:{G1}:{HANI}"),
            format!("telegram-email:{G1}:{HANI}")
        ]
    );
    sqlx::query("DELETE FROM telegram_people")
        .execute(&h.db)
        .await
        .unwrap();
    assert_eq!(
        deliver_digest(telegram, email, &job(id, NOW + 3 * DAY))
            .await
            .unwrap(),
        SendResult::Drop {
            status: 0,
            reason: "not-linked".into()
        }
    );
    assert!(row(&h, "person", HANI).await.is_none());
}

async fn admin(h: &H, body: &str) -> (StatusCode, Value) {
    let mut headers = HeaderMap::new();
    headers.insert(
        "authorization",
        format!("Bearer {ADMIN_TOKEN}").parse().unwrap(),
    );
    let r = gitnotify::telegram::admin::handle(
        Some(&h.app),
        &Method::POST,
        "digests/run",
        &headers,
        body.as_bytes(),
    )
    .await;
    let status = r.status();
    (
        status,
        serde_json::from_slice(&to_bytes(r.into_body(), 1 << 20).await.unwrap())
            .unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn the_admin_run_route_and_the_queue() {
    let h = harness(false).await;
    link(&h, HANI, "h1n054ur").await;
    say(&h, HANI, "me UTC").await;
    for bad in [
        "{}",
        "{\"chatId\": \"-100\"}",
        "{\"chatId\": 5}",
        "{\"chatId\": 1.5}",
        "nope",
    ] {
        assert_eq!(
            admin(&h, bad).await,
            (
                StatusCode::BAD_REQUEST,
                json!({"error": "chatId is required"})
            ),
            "{bad}"
        );
    }
    assert_eq!(
        admin(&h, &json!({"chatId": G1}).to_string()).await,
        (StatusCode::ACCEPTED, json!({"queued": 1}))
    );
    let deliver_intent: DeliverIntent = std::sync::Arc::new(|_| Box::pin(async { Ok(Vec::new()) }));
    let base = Integrations {
        deliverers: unconfigured_deliverers(),
        deliver_intent,
        daily: Vec::new(),
        quarter: Vec::new(),
        work: unconfigured_work(),
    };
    let integrations = with_digests(base, h.app.telegram.clone(), h.app.email.clone());
    assert_eq!(integrations.quarter.len(), 1);
    incident(&h, "h1n054ur").await;
    let id = digest_id(&h, "person", HANI).await;
    assert_eq!(
        (integrations.work)(Job::TelegramDigest(job(id, NOW))).await,
        Ok(())
    );
    sqlx::query("UPDATE telegram_digests SET via = 'dm'")
        .execute(&h.db)
        .await
        .unwrap();
    // A group 429 for a team digest waits Telegram's seconds.
    h.fake.set_role(HANI, "creator");
    say(&h, HANI, "team UTC").await;
    let team = digest_id(&h, "team", 0).await;
    h.fake.world().limit_group_send = Some(9);
    assert_eq!(
        (integrations.work)(Job::TelegramDigest(job(team, NOW))).await,
        Err(WorkError::RetryLater(9.0))
    );
}

#[tokio::test]
async fn telegram_digest_logs_hold_ids_and_outcomes_only() {
    let logs = capture_logs();
    let h = harness(true).await;
    h.fake.set_role(HANI, "creator");
    link(&h, HANI, "h1n054ur").await;
    say(&h, HANI, "email").await;
    say(&h, HANI, "me UTC email").await;
    say(&h, HANI, "team UTC").await;
    sqlx::query("INSERT INTO incidents (key, repo_id, repo, kind, scope, label, status, owner, first_run, last_run, failures, opened_at, updated_at) VALUES ('k', ?, 'h1n054ur/PingFlare', 'deploy', 'production', 'Secret Deploy Label', 'open', 'h1n054ur', 'r', 'r', 1, ?, ?)")
        .bind(REPO_ID).bind(NOW).bind(NOW).execute(&h.db).await.unwrap();
    for kind in ["person", "team"] {
        let id = digest_id(&h, kind, if kind == "team" { 0 } else { HANI }).await;
        deliver_digest(&h.app.telegram, &h.app.email, &job(id, NOW))
            .await
            .unwrap();
    }
    let text = logs.text();
    assert!(text.contains("telegram-digest"), "{text}");
    for secret in [
        "hani@example.com",
        "Secret Deploy Label",
        "Secret",
        "h1n054ur",
        BOT_TOKEN,
        &HANI.to_string(),
    ] {
        assert!(!text.contains(secret), "{secret} in logs: {text}");
    }
}
