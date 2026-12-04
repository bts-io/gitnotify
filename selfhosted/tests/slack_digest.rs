//! Slack digests (cloud/src/slack/digest.ts, admin.ts:8): every `/gitnotify digest` subcommand, the workspace
//! admin gate and limits, scheduled team, personal and email sends, and the admin run route, against the fake
//! Slack Web API, a local SMTP server and a fake relay. Held to cloud/tests/integration/slack-digest.test.ts and
//! cloud/tests/unit/slack-digest.test.ts.
#[path = "support/email_fake.rs"]
mod email;
#[path = "support/slack_fake.rs"]
mod fake;
mod support;

use std::time::Duration;

use axum::body::to_bytes;
use axum::http::{HeaderMap, Method, StatusCode};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use email::{RelayFake, capture_logs, mime_parts, smtp_server};
use fake::{Fake, Role};
use gitnotify::ingest::entity::{DeliverIntent, unconfigured_deliverers, unconfigured_work};
use gitnotify::runtime::SendResult;
use gitnotify::runtime::clock::Clock;
use gitnotify::runtime::queue::{DigestJob, Job, Queue, Tag};
use gitnotify::server::Integrations;
use gitnotify::shared::email::{Email, EmailConfig, SmtpSettings};
use gitnotify::slack::app::SlackApp;
use gitnotify::slack::client::{Slack, SlackConfig};
use gitnotify::slack::digest::{
    SlackReply, deliver_digest, digest_command, parse_digest_args, with_digests,
};
use gitnotify::slack::install::BOT_SCOPES;
use gitnotify::slack::store::{NewWorkspace, save_workspace};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use support::{NOW, memory_db};

const TEAM: &str = "T0000000001";
const BOT_TOKEN: &str = "xoxb-fake-token-made-here";
const ADMIN_TOKEN: &str = "test-admin-token";
const ADMIN: &str = "U00ADMIN";
const HANI: &str = "U00HANI";
const MARK: &str = "U00MARK";
const REPO_ID: i64 = 701;
const DAY: i64 = 24 * 60 * 60 * 1000;
const NOT_ADMIN: &str =
    "needs a Slack workspace admin or owner, or the person who installed GitNotify.";

fn master_key() -> String {
    format!("v1:{}", STANDARD.encode([7u8; 32]))
}

struct H {
    db: SqlitePool,
    fake: Fake,
    app: SlackApp,
    relay: RelayFake,
    mails: std::sync::Arc<std::sync::Mutex<Vec<email::Mail>>>,
}

async fn harness(smtp: bool) -> H {
    let db = memory_db().await;
    let (clock, _manual) = Clock::manual(NOW);
    let fake = Fake::start().await;
    let mut slack = Slack::new(
        db.clone(),
        clock.clone(),
        SlackConfig {
            api_base: fake.api(),
            master_key: Some(master_key()),
            timeout: Duration::from_secs(5),
        },
    );
    slack.hooks_base = fake.hooks();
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
    let app = SlackApp::new(
        slack,
        queue,
        None,
        None,
        None,
        Some(ADMIN_TOKEN.into()),
        Some("https://gitnotify.test".into()),
    )
    .with_email(email);
    save_workspace(
        &db,
        Some(&master_key()),
        &NewWorkspace {
            team_id: TEAM.into(),
            team_name: Some("Acme".into()),
            app_id: "A0000000001".into(),
            bot_user_id: "UBOT00001".into(),
            installed_by: ADMIN.into(),
            scopes: BOT_SCOPES.join(","),
            token: BOT_TOKEN.into(),
        },
        NOW,
    )
    .await
    .unwrap();
    sqlx::query("INSERT INTO slack_routes (team_id, repo_id, kind, channel_id, created_at) VALUES (?, ?, 'activity', 'C700', ?)").bind(TEAM).bind(REPO_ID).bind(NOW).execute(&db).await.unwrap();
    fake.role(MARK, Role::Member);
    fake.role(HANI, Role::Member);
    fake.role(ADMIN, Role::Member);
    H {
        db,
        fake,
        app,
        relay,
        mails,
    }
}

async fn link(h: &H, user: &str, login: &str) {
    sqlx::query("INSERT INTO slack_people (team_id, slack_user_id, github_login, created_at) VALUES (?, ?, ?, ?)").bind(TEAM).bind(user).bind(login).bind(NOW).execute(&h.db).await.unwrap();
}

async fn incident(h: &H, owner: &str) {
    sqlx::query("INSERT INTO incidents (key, repo_id, repo, kind, scope, status, owner, first_run, last_run, failures, opened_at, updated_at) VALUES (?, ?, 'h1n054ur/PingFlare', 'ci', 'main', 'open', ?, 'r1', 'r1', 2, ?, ?)")
        .bind(format!("ci:{owner}")).bind(REPO_ID).bind(owner).bind(NOW - 7_200_000).bind(NOW).execute(&h.db).await.unwrap();
}

fn words(s: &str) -> Vec<String> {
    s.split_whitespace().map(String::from).collect()
}

async fn run(h: &H, user: &str, args: &str) -> SlackReply {
    digest_command(&h.app, TEAM, user, &words(args), NOW)
        .await
        .unwrap()
}

async fn say(h: &H, user: &str, args: &str) -> String {
    run(h, user, args).await.text
}

async fn row(
    h: &H,
    kind: &str,
    user: &str,
) -> Option<(String, String, String, Option<String>, Option<i64>)> {
    sqlx::query_as("SELECT via, tz, times, channel_id, next_at FROM slack_digests WHERE team_id = ? AND kind = ? AND slack_user_id = ?")
        .bind(TEAM).bind(kind).bind(user).fetch_optional(&h.db).await.unwrap()
}

async fn digest_id(h: &H, kind: &str, user: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT id FROM slack_digests WHERE team_id = ? AND kind = ? AND slack_user_id = ?",
    )
    .bind(TEAM)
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
            delivery_id: format!("slack-digest:{id}:{slot}"),
            event: "digest".into(),
            repo: "-".into(),
        },
    }
}

async fn targets(h: &H) -> Vec<String> {
    sqlx::query_scalar("SELECT target FROM sends ORDER BY rowid")
        .fetch_all(&h.db)
        .await
        .unwrap()
}

#[test]
fn a_slack_relay_link_is_unwrapped_from_its_label() {
    let p = parse_digest_args(&words(
        "email <https://relay.example.com|relay.example.com>",
    ));
    assert_eq!(p.url.as_deref(), Some("https://relay.example.com"));
    assert_eq!(
        parse_digest_args(&words("email <https://relay.example.com>"))
            .url
            .as_deref(),
        Some("https://relay.example.com")
    );
    assert_eq!(parse_digest_args(&words("email")).url, None);
}

#[tokio::test]
async fn usage_and_a_removed_workspace() {
    let h = harness(false).await;
    assert_eq!(
        say(&h, HANI, "").await,
        "*Digests*\n`/gitnotify digest team <time zone> [times]`: the team digest, in GitNotify's own private channel (workspace admin)\n`/gitnotify digest me <time zone> [times] [email]`: yours, by DM or email, only what involves you\n`/gitnotify digest email [relay address]`: email through your own relay (workspace admin)\n`/gitnotify digest off me|team|email` · `/gitnotify digest preview`\nTimes look like `09:00` or `09:00 21:00` (up to 4, 24-hour clock). Time zones look like `Etc/GMT-5` or `UTC`."
    );
    sqlx::query("UPDATE slack_workspaces SET status = 'removed'")
        .execute(&h.db)
        .await
        .unwrap();
    assert_eq!(
        say(&h, HANI, "preview").await,
        "GitNotify isn't installed in this workspace. Add it again: https://gitnotify.test/slack/install"
    );
}

#[tokio::test]
async fn team_needs_a_workspace_admin_and_makes_a_private_gn_digest_channel() {
    let h = harness(false).await;
    assert_eq!(
        say(&h, MARK, "team UTC").await,
        format!("`/gitnotify digest team` {NOT_ADMIN}")
    );
    assert_eq!(
        say(&h, MARK, "off team").await,
        format!("`/gitnotify digest off team` {NOT_ADMIN}")
    );
    h.fake.role(MARK, Role::Admin);
    assert_eq!(
        say(&h, MARK, "team Mars/Olympus").await,
        "`Mars/Olympus` isn't a time zone. Use one like `Etc/GMT-5` or `UTC`."
    );
    assert_eq!(
        say(&h, MARK, "team UTC 9am").await,
        "Times look like `09:00` or `09:00 21:00` (up to 4, 24-hour clock)."
    );
    h.fake.world().taken.insert("gn-digest".into());
    let on = say(&h, MARK, "team europe/london 9:00 17:30").await;
    let created = h.fake.calls_to("conversations.create");
    assert_eq!(
        created
            .iter()
            .map(|c| c.args["name"].clone())
            .collect::<Vec<_>>(),
        ["gn-digest", "gn-digest-2"]
    );
    assert_eq!(created[1].args["is_private"], "true");
    let channel = h.fake.world().channels.keys().last().unwrap().clone();
    assert!(
        on.starts_with(&format!(
            "*Team digest on*\nIn <#{channel}>, at 09:00 and 17:30 (Europe/London). Next: "
        )),
        "{on}"
    );
    assert!(
        on.ends_with(". Skipped when there's nothing to say."),
        "{on}"
    );
    assert_eq!(
        h.fake.calls_to("conversations.invite")[0].args["users"],
        MARK
    );
    assert_eq!(
        h.fake.calls_to("conversations.setPurpose")[0].args["purpose"],
        "GitNotify: the team digest of what needs attention"
    );
    let (via, tz, times, ch, _) = row(&h, "team", "").await.unwrap();
    assert_eq!(
        (via.as_str(), tz.as_str(), times.as_str(), ch.as_deref()),
        (
            "channel",
            "Europe/London",
            "[\"09:00\",\"17:30\"]",
            Some(channel.as_str())
        )
    );
    // The installer passes the gate too, and the recorded private channel is reused.
    say(&h, ADMIN, "team UTC").await;
    assert_eq!(h.fake.calls_to("conversations.create").len(), 2);
}

#[tokio::test]
async fn team_and_email_slow_down_after_five_a_minute() {
    let h = harness(false).await;
    for _ in 0..5 {
        say(&h, HANI, "email").await;
    }
    assert_eq!(
        say(&h, HANI, "team UTC").await,
        "Slow down a little. Try again in a minute."
    );
    assert_ne!(
        say(&h, HANI, "preview").await,
        "Slow down a little. Try again in a minute."
    );
}

#[tokio::test]
async fn me_by_dm_or_by_email_built_in_or_through_the_relay() {
    let h = harness(false).await;
    assert_eq!(
        say(&h, HANI, "me UTC").await,
        "Link your GitHub account first with `/gitnotify link`: your digest is about your work."
    );
    link(&h, HANI, "h1n054ur").await;
    assert_eq!(
        say(&h, HANI, "me UTC email").await,
        "This workspace has no working email relay yet. An admin sets one up with `/gitnotify digest email`. Until then, choose DM."
    );
    let dm = say(&h, HANI, "me Etc/GMT-5 dm").await;
    assert!(
        dm.starts_with("*Your digest is on*\nBy DM, at 09:00 (Etc/GMT-5). Next: "),
        "{dm}"
    );
    assert!(dm.ends_with("\n_It holds only what involves you: incidents you own, reviews asked of you, your PRs with changes requested._"), "{dm}");
    let built = harness(true).await;
    link(&built, HANI, "h1n054ur").await;
    link(&built, MARK, "mark").await;
    assert_eq!(
        say(&built, MARK, "me UTC email").await,
        "GitNotify has no email address for mark. Ask whoever runs this GitNotify to add you. Until then, choose DM."
    );
    let by_email = say(&built, HANI, "me UTC email").await;
    assert!(
        by_email.starts_with("*Your digest is on*\nBy email, at 09:00 (UTC)."),
        "{by_email}"
    );
    assert_eq!(built.mails.lock().unwrap().len(), 1, "a test email first");
    assert_eq!(row(&built, "person", HANI).await.unwrap().0, "email");
    assert_eq!(
        say(&built, ADMIN, "email").await,
        "This workspace uses GitNotify's own email: no relay needed. People turn it on with `/gitnotify digest me <time zone> email`."
    );
}

#[tokio::test]
async fn email_gives_the_secret_once_and_tests_the_relay() {
    let h = harness(false).await;
    h.fake.role(ADMIN, Role::Owner);
    let secret = say(&h, ADMIN, "email").await;
    assert!(
        secret.starts_with("*Email digests: your own relay*\n"),
        "{secret}"
    );
    assert!(
        secret.ends_with(
            "<https://github.com/bts-io/gitnotify/tree/main/cloud/relay|The relay and its README>"
        ),
        "{secret}"
    );
    assert_eq!(
        say(
            &h,
            ADMIN,
            "email <https://relay.example.com|relay.example.com>"
        )
        .await,
        "Link your GitHub account with `/gitnotify link` first: the test email goes to your address on the relay."
    );
    link(&h, ADMIN, "h1n054ur").await;
    h.relay.answer(401, json!({}));
    assert_eq!(
        say(&h, ADMIN, "email https://relay.example.com").await,
        "*Email relay didn't work*\nThe test failed: the relay refused the signature: set GITNOTIFY_SECRET on it to the secret from `/gitnotify digest email`.\nFix that and run this again."
    );
    h.relay.answer(429, json!({}));
    assert!(
        say(&h, ADMIN, "email https://relay.example.com")
            .await
            .contains("the relay's daily cap for you is reached: try tomorrow.")
    );
    assert_eq!(
        say(&h, ADMIN, "email https://relay.example.com").await,
        "*Email digests on*\nThe relay answered and sent you a test email. People can now choose email with `/gitnotify digest me <time zone> email`."
    );
    assert_eq!(
        h.relay.hits().last().unwrap().id,
        format!("test:{TEAM}:{NOW}")
    );
    assert_eq!(
        serde_json::from_str::<Value>(&h.relay.hits().last().unwrap().body).unwrap()["platform"],
        json!("slack")
    );
}

#[tokio::test]
async fn off_and_preview() {
    let h = harness(false).await;
    link(&h, HANI, "h1n054ur").await;
    assert_eq!(
        say(&h, HANI, "off").await,
        "Say which: `/gitnotify digest off me`, `/gitnotify digest off team` or `/gitnotify digest off email`."
    );
    assert_eq!(
        say(&h, HANI, "off me").await,
        "There was no digest to turn off."
    );
    say(&h, HANI, "me UTC").await;
    assert_eq!(
        say(&h, HANI, "off me").await,
        "Off. Turn it on again any time."
    );
    h.fake.role(ADMIN, Role::Admin);
    say(&h, ADMIN, "email").await;
    sqlx::query("UPDATE slack_digests SET via = 'email'")
        .execute(&h.db)
        .await
        .unwrap();
    assert_eq!(
        say(&h, ADMIN, "off email").await,
        "Email is off for this workspace and its secret is forgotten. 1 person's digest moved to DM."
    );
    assert_eq!(
        say(&h, MARK, "preview").await,
        "Link your GitHub account first with `/gitnotify link`: your digest is about your work."
    );
    assert_eq!(
        say(&h, HANI, "preview").await,
        "Nothing involves you right now, so your digest would be skipped."
    );
    assert_eq!(
        say(&h, ADMIN, "preview").await,
        "Nothing to report right now."
    );
    incident(&h, "h1n054ur").await;
    let preview = run(&h, HANI, "preview").await;
    assert_eq!(preview.text, "*Preview*, only you can see this.");
    let attachments = preview.attachments.unwrap();
    assert!(
        attachments.to_string().contains("Your GitNotify digest"),
        "{attachments}"
    );
}

#[tokio::test]
async fn scheduled_team_personal_and_email_sends_claim_their_slot() {
    let h = harness(true).await;
    h.fake.role(ADMIN, Role::Admin);
    link(&h, HANI, "h1n054ur").await;
    say(&h, ADMIN, "team UTC").await;
    say(&h, HANI, "me UTC").await;
    incident(&h, "h1n054ur").await;
    let slack = &h.app.slack;
    let team = digest_id(&h, "team", "").await;
    let me = digest_id(&h, "person", HANI).await;
    assert_eq!(
        deliver_digest(slack, &h.app.email, &job(team, NOW))
            .await
            .unwrap(),
        SendResult::Sent { status: 0 }
    );
    let posted = h.fake.calls_to("chat.postMessage");
    let channel = row(&h, "team", "").await.unwrap().3.unwrap();
    assert_eq!(posted[0].args["channel"], channel);
    assert_eq!(
        (
            posted[0].args["link_names"].as_str(),
            posted[0].args["unfurl_links"].as_str(),
            posted[0].args["unfurl_media"].as_str()
        ),
        ("false", "false", "false")
    );
    assert!(
        serde_json::from_str::<Value>(&posted[0].args["attachments"])
            .unwrap()
            .to_string()
            .contains("GitNotify digest")
    );
    assert_eq!(
        deliver_digest(slack, &h.app.email, &job(me, NOW))
            .await
            .unwrap(),
        SendResult::Sent { status: 0 }
    );
    assert_eq!(h.fake.calls_to("conversations.open")[0].args["users"], HANI);
    assert_eq!(
        h.fake.calls_to("chat.postMessage")[1].args["channel"],
        format!("D{HANI}")
    );
    assert_eq!(
        targets(&h).await,
        [
            format!("slack-channel:{TEAM}:{channel}"),
            format!("slack-dm:{TEAM}:{HANI}")
        ]
    );
    // Again for the same slots: nothing posted.
    deliver_digest(slack, &h.app.email, &job(me, NOW))
        .await
        .unwrap();
    assert_eq!(h.fake.calls_to("chat.postMessage").len(), 2);
    sqlx::query("UPDATE slack_digests SET via = 'email' WHERE id = ?")
        .bind(me)
        .execute(&h.db)
        .await
        .unwrap();
    h.mails.lock().unwrap().clear();
    assert_eq!(
        deliver_digest(slack, &h.app.email, &job(me, NOW + DAY))
            .await
            .unwrap(),
        SendResult::Sent { status: 202 }
    );
    let parts = mime_parts(&h.mails.lock().unwrap()[0].data);
    assert!(parts[1].1.contains("One thing needs you."));
    // A refused DM is dropped and claimed, an unlinked person loses the digest.
    sqlx::query("UPDATE slack_digests SET via = 'dm' WHERE id = ?")
        .bind(me)
        .execute(&h.db)
        .await
        .unwrap();
    h.fake.world().dm_error = Some("cannot_dm_bot".into());
    assert_eq!(
        deliver_digest(slack, &h.app.email, &job(me, NOW + 2 * DAY))
            .await
            .unwrap(),
        SendResult::Drop {
            status: 0,
            reason: "cannot_dm_bot".into()
        }
    );
    sqlx::query("DELETE FROM slack_people")
        .execute(&h.db)
        .await
        .unwrap();
    assert_eq!(
        deliver_digest(slack, &h.app.email, &job(me, NOW + 3 * DAY))
            .await
            .unwrap(),
        SendResult::Drop {
            status: 0,
            reason: "not-linked".into()
        }
    );
    assert!(row(&h, "person", HANI).await.is_none());
}

async fn admin(h: &H, body: Value) -> (StatusCode, Value) {
    let mut headers = HeaderMap::new();
    headers.insert(
        "authorization",
        format!("Bearer {ADMIN_TOKEN}").parse().unwrap(),
    );
    let r = gitnotify::slack::admin::handle(
        Some(&h.app),
        &Method::POST,
        "digests/run",
        &headers,
        body.to_string().as_bytes(),
    )
    .await;
    let status = r.status();
    let bytes = to_bytes(r.into_body(), 1 << 20).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn the_admin_run_route_and_the_queue() {
    let h = harness(false).await;
    link(&h, HANI, "h1n054ur").await;
    say(&h, HANI, "me UTC").await;
    assert_eq!(
        admin(&h, json!({"teamId": "nope"})).await,
        (
            StatusCode::BAD_REQUEST,
            json!({"error": "teamId is required"})
        )
    );
    assert_eq!(
        admin(&h, json!({"teamId": TEAM})).await,
        (StatusCode::ACCEPTED, json!({"queued": 1}))
    );
    let mut headers = HeaderMap::new();
    headers.insert("authorization", "Bearer wrong".parse().unwrap());
    assert_eq!(
        gitnotify::slack::admin::handle(
            Some(&h.app),
            &Method::POST,
            "digests/run",
            &headers,
            b"{}"
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        gitnotify::slack::admin::handle(
            Some(&h.app),
            &Method::GET,
            "nothing",
            &HeaderMap::new(),
            b""
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
    let deliver_intent: DeliverIntent = std::sync::Arc::new(|_| Box::pin(async { Ok(Vec::new()) }));
    let base = Integrations {
        deliverers: unconfigured_deliverers(),
        deliver_intent,
        daily: Vec::new(),
        quarter: Vec::new(),
        work: unconfigured_work(),
    };
    let integrations = with_digests(base, h.app.slack.clone(), h.app.email.clone());
    assert_eq!(integrations.quarter.len(), 1);
    incident(&h, "h1n054ur").await;
    let me = digest_id(&h, "person", HANI).await;
    assert_eq!(
        (integrations.work)(Job::SlackDigest(job(me, NOW))).await,
        Ok(())
    );
    assert_eq!(h.fake.calls_to("chat.postMessage").len(), 1);
}

#[tokio::test]
async fn slack_digest_logs_hold_ids_and_outcomes_only() {
    let logs = capture_logs();
    let h = harness(true).await;
    link(&h, HANI, "h1n054ur").await;
    say(&h, HANI, "me UTC email").await;
    sqlx::query("INSERT INTO incidents (key, repo_id, repo, kind, scope, label, status, owner, first_run, last_run, failures, opened_at, updated_at) VALUES ('k', ?, 'h1n054ur/PingFlare', 'deploy', 'production', 'Secret Deploy Label', 'open', 'h1n054ur', 'r', 'r', 1, ?, ?)")
        .bind(REPO_ID).bind(NOW).bind(NOW).execute(&h.db).await.unwrap();
    let me = digest_id(&h, "person", HANI).await;
    deliver_digest(&h.app.slack, &h.app.email, &job(me, NOW))
        .await
        .unwrap();
    let text = logs.text();
    assert!(text.contains("slack-digest"), "{text}");
    for secret in [
        "hani@example.com",
        "Secret Deploy Label",
        "h1n054ur",
        BOT_TOKEN,
    ] {
        assert!(!text.contains(secret), "{secret} in logs: {text}");
    }
}
