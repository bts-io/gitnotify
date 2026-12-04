//! Discord digests (cloud/src/discord/digest.ts, admin.ts:61): every `/digest` subcommand, scheduled team,
//! personal and email sends, and the admin run route, against the fake Discord, a local SMTP server and a fake
//! relay. Held to cloud/tests/integration/digest.test.ts and email.test.ts.
#[path = "support/email_fake.rs"]
mod email;
#[path = "support/discord_fake.rs"]
mod fake;
mod support;

use std::time::Duration;

use axum::body::to_bytes;
use axum::http::{HeaderMap, Method, StatusCode};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use email::{RelayFake, capture_logs, email_vector, mime_parts, smtp_server};
use fake::{APP, Fake, GUILD};
use gitnotify::discord::app::DiscordApp;
use gitnotify::discord::client::{Discord, DiscordConfig};
use gitnotify::discord::digest::{DigestCall, deliver_digest, digest_command, with_digests};
use gitnotify::discord::message::DiscordMessage;
use gitnotify::ingest::entity::{DeliverIntent, unconfigured_deliverers, unconfigured_work};
use gitnotify::runtime::SendResult;
use gitnotify::runtime::clock::{Clock, ManualClock};
use gitnotify::runtime::queue::{DigestJob, Job, Queue, Tag};
use gitnotify::server::Integrations;
use gitnotify::shared::email::{Email, EmailConfig, SmtpSettings};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use support::{NOW, memory_db};

const BOT_TOKEN: &str = "test-bot-token";
const ADMIN_TOKEN: &str = "test-admin-token";
const HANI: &str = "300000000000000001";
const MARK: &str = "300000000000000002";
const REPO_ID: i64 = 701;
const DAY: i64 = 24 * 60 * 60 * 1000;

fn master_key() -> String {
    format!("v1:{}", STANDARD.encode([7u8; 32]))
}

struct H {
    db: SqlitePool,
    manual: ManualClock,
    fake: Fake,
    app: DiscordApp,
    relay: RelayFake,
    mails: std::sync::Arc<std::sync::Mutex<Vec<email::Mail>>>,
}

/// `smtp`: built-in email on (every space, no allowlist), else relays only.
async fn harness(smtp: bool) -> H {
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
    let app = DiscordApp::new(
        discord,
        queue,
        None,
        Some(ADMIN_TOKEN.into()),
        Some("https://gitnotify.test".into()),
    )
    .with_email(email);
    sqlx::query(
        "INSERT INTO discord_guilds (guild_id, status, created_at) VALUES (?, 'active', ?)",
    )
    .bind(GUILD)
    .bind(NOW)
    .execute(&db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO discord_routes (guild_id, repo_id, kind, channel_id, created_at) VALUES (?, ?, 'activity', '700', ?), (?, ?, 'deploys', '701', ?)")
        .bind(GUILD).bind(REPO_ID).bind(NOW).bind(GUILD).bind(REPO_ID).bind(NOW).execute(&db).await.unwrap();
    H {
        db,
        manual,
        fake,
        app,
        relay,
        mails,
    }
}

async fn link(h: &H, user: &str, login: &str) {
    sqlx::query("INSERT INTO discord_people (guild_id, discord_user_id, github_login, created_at) VALUES (?, ?, ?, ?)").bind(GUILD).bind(user).bind(login).bind(NOW).execute(&h.db).await.unwrap();
}

/// An open CI incident on the routed repository owned by `owner`, opened two hours ago.
async fn incident(h: &H, owner: &str) {
    sqlx::query("INSERT INTO incidents (key, repo_id, repo, kind, scope, status, owner, first_run, last_run, failures, opened_at, updated_at) VALUES (?, ?, 'h1n054ur/PingFlare', 'ci', 'main', 'open', ?, 'r1', 'r1', 2, ?, ?)")
        .bind(format!("ci:{REPO_ID}:main:{owner}")).bind(REPO_ID).bind(owner).bind(NOW - 2 * 3_600_000).bind(NOW).execute(&h.db).await.unwrap();
}

fn call(user: &str, manage: bool, sub: &str, options: &[(&str, &str)]) -> DigestCall {
    DigestCall {
        guild_id: GUILD.into(),
        user_id: user.into(),
        manage,
        sub: Some(sub.into()),
        options: options
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    }
}

/// Every text display's content in the message, joined with a newline.
fn text(m: &DiscordMessage) -> String {
    fn walk(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(o) => {
                if let Some(Value::String(s)) = o.get("content") {
                    out.push(s.clone());
                }
                for v in o.values() {
                    walk(v, out);
                }
            }
            Value::Array(a) => a.iter().for_each(|v| walk(v, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(&serde_json::to_value(m).unwrap(), &mut out);
    out.join("\n")
}

async fn run(h: &H, c: DigestCall) -> String {
    text(
        &digest_command(&h.app, &c, h.app.discord.clock.now_ms())
            .await
            .unwrap(),
    )
}

async fn row(
    h: &H,
    kind: &str,
    user: &str,
) -> Option<(String, String, String, Option<String>, Option<i64>)> {
    sqlx::query_as("SELECT via, tz, times, channel_id, next_at FROM discord_digests WHERE guild_id = ? AND kind = ? AND discord_user_id = ?")
        .bind(GUILD).bind(kind).bind(user).fetch_optional(&h.db).await.unwrap()
}

async fn audits(h: &H) -> Vec<(String, String, String)> {
    sqlx::query_as("SELECT actor, action, subject FROM audit ORDER BY id")
        .fetch_all(&h.db)
        .await
        .unwrap()
}

fn private_channel(h: &H, id: &str) {
    h.fake.world().channels.insert(
        id.into(),
        json!({"id": id, "guild_id": GUILD, "type": 0, "name": "team",
        "permission_overwrites": [{"id": GUILD, "type": 0, "deny": "1024", "allow": "0"}]}),
    );
}

fn job(id: i64, slot: i64) -> DigestJob {
    DigestJob {
        id,
        slot,
        tag: Tag {
            delivery_id: format!("digest:{id}:{slot}"),
            event: "digest".into(),
            repo: "-".into(),
        },
    }
}

async fn digest_id(h: &H, kind: &str, user: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT id FROM discord_digests WHERE guild_id = ? AND kind = ? AND discord_user_id = ?",
    )
    .bind(GUILD)
    .bind(kind)
    .bind(user)
    .fetch_one(&h.db)
    .await
    .unwrap()
}

async fn sends(h: &H) -> Vec<(String, String)> {
    sqlx::query_as("SELECT delivery_id, target FROM sends ORDER BY rowid")
        .fetch_all(&h.db)
        .await
        .unwrap()
}

// ---------------------------------------------------------------------------------------------------------------
// Commands

#[tokio::test]
async fn channel_needs_manage_server_a_time_zone_and_times() {
    let h = harness(false).await;
    assert_eq!(
        run(&h, call(HANI, false, "channel", &[("timezone", "UTC")])).await,
        "### Digest\nThe team digest needs the **Manage Server** permission."
    );
    let bad_zone = run(
        &h,
        call(HANI, true, "channel", &[("timezone", "Mars/Olympus")]),
    )
    .await;
    assert!(
        bad_zone.contains(
            "`Mars/Olympus` isn't a time zone. Pick one from the list, e.g. `Etc/GMT-5`."
        ),
        "{bad_zone}"
    );
    let no_zone = run(&h, call(HANI, true, "channel", &[])).await;
    assert!(no_zone.contains("`?` isn't a time zone."), "{no_zone}");
    let bad_times = run(
        &h,
        call(
            HANI,
            true,
            "channel",
            &[("timezone", "UTC"), ("times", "9am")],
        ),
    )
    .await;
    assert!(
        bad_times.contains("Times look like `09:00` or `09:00, 21:00` (up to 4, 24-hour clock)."),
        "{bad_times}"
    );
    assert!(row(&h, "team", "").await.is_none());
    assert!(
        h.fake.calls().is_empty(),
        "every refusal before any Discord call"
    );
}

#[tokio::test]
async fn channel_without_a_channel_makes_a_private_digest_channel_and_saves_the_schedule() {
    let h = harness(false).await;
    let reply = run(
        &h,
        call(
            HANI,
            true,
            "channel",
            &[("timezone", " Etc/GMT-5 "), ("times", "17:30, 9:00")],
        ),
    )
    .await;
    let created = h
        .fake
        .calls()
        .into_iter()
        .find(|c| c.method == "POST" && c.path.ends_with(&format!("/guilds/{GUILD}/channels")))
        .expect("a channel");
    assert_eq!(created.body["name"], "gitnotify-digest");
    assert_eq!(created.body["type"], 0);
    assert_eq!(
        created.body["topic"],
        "GitNotify: the team digest of what needs attention"
    );
    let channel = h.fake.channels().last().unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let (via, tz, times, channel_id, next_at) = row(&h, "team", "").await.unwrap();
    assert_eq!(
        (
            via.as_str(),
            tz.as_str(),
            times.as_str(),
            channel_id.as_deref()
        ),
        (
            "channel",
            "Etc/GMT-5",
            "[\"09:00\",\"17:30\"]",
            Some(channel.as_str())
        )
    );
    // 09:00 at GMT+5 is 04:00Z, so the next slot after 12:00Z is 17:30 local, 12:30Z.
    assert_eq!(next_at, Some(NOW + 30 * 60_000));
    assert!(reply.starts_with(&format!("### Team digest on\nIn <#{channel}>, at 09:00 and 17:30 (Etc/GMT-5). Next: Thursday 17:30, <t:{}:R>. Skipped when there's nothing to say.", (NOW + 30 * 60_000) / 1000)), "{reply}");
    assert!(
        h.fake
            .world()
            .webhooks
            .iter()
            .any(|(_, hook)| hook.channel == channel),
        "posting set up"
    );
    assert_eq!(
        audits(&h).await.last().unwrap(),
        &(
            format!("discord:{HANI}"),
            "digest.team".into(),
            format!("{GUILD}:{channel}")
        )
    );
    // Run again: the channel it made is reused.
    run(&h, call(HANI, true, "channel", &[("timezone", "UTC")])).await;
    assert_eq!(h.fake.channels().len(), 1);
}

#[tokio::test]
async fn channel_refuses_a_channel_that_is_public_hidden_or_not_text() {
    let h = harness(false).await;
    h.fake.world().channels.insert(
        "90001".into(),
        json!({"id": "90001", "guild_id": GUILD, "type": 0, "permission_overwrites": []}),
    );
    h.fake.world().channels.insert(
        "90002".into(),
        json!({"id": "90002", "guild_id": GUILD, "type": 2}),
    );
    h.fake.world().hidden.insert("90003".into());
    assert!(run(&h, call(HANI, true, "channel", &[("timezone", "UTC"), ("channel", "90001")])).await.contains("That channel is visible to everyone, and the digest includes private repositories' activity."));
    assert!(
        run(
            &h,
            call(
                HANI,
                true,
                "channel",
                &[("timezone", "UTC"), ("channel", "90002")]
            )
        )
        .await
        .contains("That isn't a text channel in this server.")
    );
    assert!(
        run(
            &h,
            call(
                HANI,
                true,
                "channel",
                &[("timezone", "UTC"), ("channel", "90003")]
            )
        )
        .await
        .contains("GitNotify can't see <#90003>: it's private and GitNotify isn't in it.")
    );
    assert!(
        run(
            &h,
            call(
                HANI,
                true,
                "channel",
                &[("timezone", "UTC"), ("channel", "x")]
            )
        )
        .await
        .contains("That isn't a text channel in this server.")
    );
    assert!(row(&h, "team", "").await.is_none());
    private_channel(&h, "90004");
    assert!(
        run(
            &h,
            call(
                HANI,
                true,
                "channel",
                &[("timezone", "UTC"), ("channel", "90004")]
            )
        )
        .await
        .contains("### Team digest on\nIn <#90004>, at 09:00 (UTC).")
    );
}

#[tokio::test]
async fn me_needs_a_link_and_email_tests_the_built_in_email_first() {
    let h = harness(true).await;
    assert!(
        run(&h, call(MARK, false, "me", &[("timezone", "UTC")]))
            .await
            .contains(
                "Link your GitHub account first with `/link`: your digest is about your work."
            )
    );
    link(&h, MARK, "mark").await;
    let no_address = run(
        &h,
        call(MARK, false, "me", &[("timezone", "UTC"), ("via", "email")]),
    )
    .await;
    assert!(no_address.contains("GitNotify has no email address for mark. Ask whoever runs this GitNotify to add you; until then, choose DM."), "{no_address}");
    assert!(row(&h, "person", MARK).await.is_none());
    link(&h, HANI, "h1n054ur").await;
    let on = run(
        &h,
        call(
            HANI,
            false,
            "me",
            &[("timezone", "Europe/London"), ("via", "email")],
        ),
    )
    .await;
    assert!(on.starts_with("### Your digest is on\nBy email, through this server's relay (to the address it has for your GitHub login), at 09:00 (Europe/London)."), "{on}");
    assert!(on.contains("-# It holds only what involves you: incidents you own, reviews asked of you, your PRs with changes requested."));
    let mails = h.mails.lock().unwrap().clone();
    assert_eq!(mails.len(), 1, "a test email first");
    assert_eq!(mails[0].rcpt, ["RCPT TO:<hani@example.com>"]);
    assert_eq!(
        mime_parts(&mails[0].data)[0].1.lines().next(),
        Some("Your GitNotify email digests work.")
    );
    assert_eq!(row(&h, "person", HANI).await.unwrap().0, "email");
    let dm = run(&h, call(HANI, false, "me", &[("timezone", "UTC")])).await;
    assert!(
        dm.starts_with("### Your digest is on\nBy DM, at 09:00 (UTC)."),
        "{dm}"
    );
    assert_eq!(
        audits(&h)
            .await
            .iter()
            .filter(|a| a.1 == "digest.person")
            .map(|a| a.2.clone())
            .collect::<Vec<_>>(),
        [format!("{GUILD}:email"), format!("{GUILD}:dm")]
    );
}

#[tokio::test]
async fn me_by_email_through_a_relay_needs_a_working_relay() {
    let h = harness(false).await;
    link(&h, HANI, "h1n054ur").await;
    assert!(run(&h, call(HANI, false, "me", &[("timezone", "UTC"), ("via", "email")])).await.contains("This server has no working email relay yet. An admin sets one up with `/digest email`; until then, choose DM."));
    assert!(row(&h, "person", HANI).await.is_none());
}

#[tokio::test]
async fn email_gives_a_new_secret_once_then_tests_the_relay_address() {
    let h = harness(false).await;
    assert!(
        run(&h, call(HANI, false, "email", &[]))
            .await
            .contains("Email digests are set up by someone with **Manage Server**.")
    );
    let secret_reply = run(&h, call(HANI, true, "email", &[])).await;
    assert!(
        secret_reply
            .starts_with("### Email digests: your own relay\nGitNotify doesn't send email itself"),
        "{secret_reply}"
    );
    let secret = secret_reply
        .split("```\n")
        .nth(1)
        .unwrap()
        .split('\n')
        .next()
        .unwrap()
        .to_string();
    assert_eq!(secret.len(), 43);
    let stored: String =
        sqlx::query_scalar("SELECT status FROM discord_email_relays WHERE guild_id = ?")
            .bind(GUILD)
            .fetch_one(&h.db)
            .await
            .unwrap();
    assert_eq!(stored, "pending");
    assert!(
        run(
            &h,
            call(HANI, true, "email", &[("url", "http://relay.example.com")])
        )
        .await
        .contains("The relay must use https://.")
    );
    assert!(run(&h, call(HANI, true, "email", &[("url", "https://relay.example.com")])).await.contains("Link your GitHub account with `/link` first: the test email goes to your address on the relay."));
    link(&h, HANI, "h1n054ur").await;
    h.relay.answer(401, json!({"error": "bad signature"}));
    let failed = run(
        &h,
        call(HANI, true, "email", &[("url", "https://relay.example.com")]),
    )
    .await;
    assert!(failed.contains("### Email relay didn't work\nThe test failed: the relay refused the signature\\: set GITNOTIFY\\_SECRET on it to the secret from \\`/digest email\\`.\nFix that and run this again."), "{failed}");
    let on = run(
        &h,
        call(
            HANI,
            true,
            "email",
            &[("url", " https://relay.example.com ")],
        ),
    )
    .await;
    assert!(on.contains("### Email digests on\nThe relay answered and sent you a test email. People can now choose email with `/digest me via: email`."), "{on}");
    let hit = h.relay.hits().pop().unwrap();
    assert_eq!(hit.id, format!("test:{GUILD}:{NOW}"));
    assert_eq!(
        serde_json::from_str::<Value>(&hit.body).unwrap(),
        json!({"version": 1, "platform": "discord", "kind": "test", "reader": "h1n054ur", "tz": "UTC", "slot": NOW})
    );
    let actions: Vec<String> = audits(&h).await.into_iter().map(|a| a.1).collect();
    assert_eq!(
        actions,
        [
            "digest.email.secret",
            "digest.email.failed",
            "digest.email.on"
        ]
    );
    // Built-in email needs no relay.
    let built = harness(true).await;
    assert!(run(&built, call(HANI, true, "email", &[])).await.contains("This server uses GitNotify's own email: no relay needed. People turn it on with `/digest me via: email`."));
}

#[tokio::test]
async fn off_stops_a_digest_and_email_off_forgets_the_relay_and_moves_people_to_dm() {
    let h = harness(false).await;
    link(&h, HANI, "h1n054ur").await;
    assert!(
        run(&h, call(HANI, false, "off", &[("which", "me")]))
            .await
            .contains("There was no digest to turn off.")
    );
    run(&h, call(HANI, false, "me", &[("timezone", "UTC")])).await;
    assert!(
        run(&h, call(HANI, false, "off", &[("which", "me")]))
            .await
            .contains("Off. Turn it on again any time.")
    );
    assert_eq!(row(&h, "person", HANI).await.unwrap().0, "off");
    assert!(
        run(&h, call(HANI, false, "off", &[("which", "team")]))
            .await
            .contains("That needs the **Manage Server** permission.")
    );
    run(&h, call(HANI, true, "email", &[])).await;
    sqlx::query("UPDATE discord_digests SET via = 'email' WHERE guild_id = ?")
        .bind(GUILD)
        .execute(&h.db)
        .await
        .unwrap();
    let off = run(&h, call(HANI, true, "off", &[("which", "email")])).await;
    assert!(off.contains("Email is off for this server and its secret is forgotten. 1 person's digest moved to DM."), "{off}");
    let relays: i64 = sqlx::query_scalar("SELECT count(*) FROM discord_email_relays")
        .fetch_one(&h.db)
        .await
        .unwrap();
    assert_eq!(relays, 0);
    assert_eq!(row(&h, "person", HANI).await.unwrap().0, "dm");
}

#[tokio::test]
async fn preview_shows_the_digest_now_or_says_nothing_involves_you() {
    let h = harness(false).await;
    assert!(
        run(&h, call(MARK, false, "preview", &[]))
            .await
            .contains("Link your GitHub account first with `/link`")
    );
    assert!(
        run(&h, call(MARK, true, "preview", &[]))
            .await
            .contains("Nothing to report right now.")
    );
    link(&h, HANI, "h1n054ur").await;
    assert!(
        run(&h, call(HANI, false, "preview", &[]))
            .await
            .contains("Nothing involves you right now, so your digest would be skipped.")
    );
    incident(&h, "h1n054ur").await;
    let mine = run(&h, call(HANI, false, "preview", &[])).await;
    assert!(
        mine.starts_with("### 📬 Your GitNotify digest · Thursday 12:00"),
        "{mine}"
    );
    assert!(mine.contains("UTC · `/digest me` changes it"), "{mine}");
    let team = run(&h, call(MARK, true, "preview", &[])).await;
    assert!(team.starts_with("### 📬 GitNotify digest · "), "{team}");
    assert!(
        run(&h, call(HANI, false, "weekly", &[]))
            .await
            .contains("That isn't a digest command.")
    );
}

// ---------------------------------------------------------------------------------------------------------------
// Scheduled sends

#[tokio::test]
async fn a_team_digest_posts_through_the_channel_webhook_once_per_slot() {
    let h = harness(false).await;
    private_channel(&h, "90004");
    run(
        &h,
        call(
            HANI,
            true,
            "channel",
            &[("timezone", "UTC"), ("channel", "90004")],
        ),
    )
    .await;
    let id = digest_id(&h, "team", "").await;
    let slot = NOW;
    let discord = &h.app.discord;
    // Nothing happened: skipped, but the slot counts as sent.
    assert_eq!(
        deliver_digest(discord, &h.app.email, &job(id, slot))
            .await
            .unwrap(),
        SendResult::Sent { status: 0 }
    );
    assert_eq!(
        sends(&h).await,
        [(format!("digest:{id}:{slot}"), "channel:90004".to_string())]
    );
    incident(&h, "mark").await;
    let next = slot + DAY;
    h.manual.set(next + 1000);
    let before = h.fake.calls().len();
    assert!(matches!(
        deliver_digest(discord, &h.app.email, &job(id, next))
            .await
            .unwrap(),
        SendResult::Sent { .. }
    ));
    let posted: Vec<_> = h.fake.calls()[before..]
        .iter()
        .filter(|c| c.method == "POST" && c.path.starts_with("/api/webhooks/"))
        .cloned()
        .collect();
    assert_eq!(posted.len(), 1);
    assert!(posted[0].body.to_string().contains("GitNotify digest"));
    let last: i64 = sqlx::query_scalar("SELECT last_sent_at FROM discord_digests WHERE id = ?")
        .bind(id)
        .fetch_one(&h.db)
        .await
        .unwrap();
    assert_eq!(last, next);
    // The same slot again (a retry or an overlapping run): already sent, nothing posted.
    let calls = h.fake.calls().len();
    assert_eq!(
        deliver_digest(discord, &h.app.email, &job(id, next))
            .await
            .unwrap(),
        SendResult::Sent { status: 0 }
    );
    assert_eq!(h.fake.calls().len(), calls);
    // A removed server or a stopped digest is dropped.
    sqlx::query("UPDATE discord_guilds SET status = 'removed'")
        .execute(&h.db)
        .await
        .unwrap();
    assert_eq!(
        deliver_digest(discord, &h.app.email, &job(id, next + DAY))
            .await
            .unwrap(),
        SendResult::Drop {
            status: 0,
            reason: "guild-removed".into()
        }
    );
    assert_eq!(
        deliver_digest(discord, &h.app.email, &job(999, next))
            .await
            .unwrap(),
        SendResult::Drop {
            status: 0,
            reason: "no-digest".into()
        }
    );
}

#[tokio::test]
async fn a_personal_digest_goes_by_dm_only_to_a_linked_person() {
    let h = harness(false).await;
    link(&h, HANI, "h1n054ur").await;
    run(&h, call(HANI, false, "me", &[("timezone", "UTC")])).await;
    let id = digest_id(&h, "person", HANI).await;
    incident(&h, "h1n054ur").await;
    incident(&h, "mark").await;
    let discord = &h.app.discord;
    assert!(matches!(
        deliver_digest(discord, &h.app.email, &job(id, NOW))
            .await
            .unwrap(),
        SendResult::Sent { .. }
    ));
    let dm = h
        .fake
        .calls()
        .into_iter()
        .find(|c| c.path == format!("/api/v10/channels/dm-{HANI}/messages"))
        .expect("a DM");
    let body = dm.body.to_string();
    assert!(
        body.contains("Your GitNotify digest") && body.contains("1 broken"),
        "{body}"
    );
    assert_eq!(sends(&h).await.last().unwrap().1, format!("dm:{HANI}"));
    // Unlinked (or /forget-me): the digest goes with them, nothing sent.
    sqlx::query("DELETE FROM discord_people")
        .execute(&h.db)
        .await
        .unwrap();
    assert_eq!(
        deliver_digest(discord, &h.app.email, &job(id, NOW + DAY))
            .await
            .unwrap(),
        SendResult::Drop {
            status: 0,
            reason: "not-linked".into()
        }
    );
    assert!(row(&h, "person", HANI).await.is_none());
}

#[tokio::test]
async fn an_email_digest_goes_over_smtp_with_the_workers_body() {
    let h = harness(true).await;
    link(&h, HANI, "h1n054ur").await;
    run(
        &h,
        call(HANI, false, "me", &[("timezone", "UTC"), ("via", "email")]),
    )
    .await;
    h.mails.lock().unwrap().clear();
    let id = digest_id(&h, "person", HANI).await;
    incident(&h, "h1n054ur").await;
    assert_eq!(
        deliver_digest(&h.app.discord, &h.app.email, &job(id, NOW))
            .await
            .unwrap(),
        SendResult::Sent { status: 202 }
    );
    let mail = h.mails.lock().unwrap()[0].clone();
    let parts = mime_parts(&mail.data);
    assert!(
        parts[0].1.starts_with("GitNotify afternoon digest")
            || parts[0].1.starts_with("GitNotify evening digest"),
        "{}",
        parts[0].1
    );
    assert!(parts[1].1.contains("One thing needs you."));
    assert_eq!(sends(&h).await.last().unwrap().1, format!("email:{HANI}"));
    let _ = email_vector;
}

// ---------------------------------------------------------------------------------------------------------------
// Admin and the queue

async fn admin(h: &H, path: &str, body: Value, token: &str) -> (StatusCode, Value) {
    let mut headers = HeaderMap::new();
    headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
    let r = gitnotify::discord::admin::handle(
        Some(&h.app),
        &Method::POST,
        path,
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
async fn the_admin_run_route_makes_a_servers_digests_due_and_queues_them() {
    let h = harness(false).await;
    link(&h, HANI, "h1n054ur").await;
    run(&h, call(HANI, false, "me", &[("timezone", "UTC")])).await;
    assert_eq!(
        admin(&h, "digests/run", json!({}), "wrong").await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        admin(&h, "digests/run", json!({}), ADMIN_TOKEN).await,
        (
            StatusCode::BAD_REQUEST,
            json!({"error": "guildId is required"})
        )
    );
    assert_eq!(
        admin(&h, "digests/run", json!({"guildId": "12"}), ADMIN_TOKEN)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        admin(&h, "digests/run", json!({"guildId": GUILD}), ADMIN_TOKEN).await,
        (StatusCode::ACCEPTED, json!({"queued": 1}))
    );
    let bodies: Vec<String> = sqlx::query_scalar("SELECT body FROM runtime_queue")
        .fetch_all(&h.db)
        .await
        .unwrap();
    let id = digest_id(&h, "person", HANI).await;
    assert_eq!(
        serde_json::from_str::<Job>(&bodies[0]).unwrap(),
        Job::Digest(job(id, NOW))
    );
    assert_eq!(
        audits(&h).await.last().unwrap(),
        &(
            "admin".to_string(),
            "digests.run".to_string(),
            GUILD.to_string()
        )
    );
}

#[tokio::test]
async fn with_digests_adds_the_quarter_hour_run_and_the_digest_jobs() {
    let h = harness(false).await;
    link(&h, HANI, "h1n054ur").await;
    run(&h, call(HANI, false, "me", &[("timezone", "UTC")])).await;
    let deliver_intent: DeliverIntent = std::sync::Arc::new(|_| Box::pin(async { Ok(Vec::new()) }));
    let base = Integrations {
        deliverers: unconfigured_deliverers(),
        deliver_intent,
        daily: Vec::new(),
        quarter: Vec::new(),
        work: unconfigured_work(),
    };
    let integrations = with_digests(base, h.app.discord.clone(), h.app.email.clone());
    assert_eq!(integrations.quarter.len(), 1);
    let id = digest_id(&h, "person", HANI).await;
    sqlx::query("UPDATE discord_digests SET next_at = ?")
        .bind(NOW - 1)
        .execute(&h.db)
        .await
        .unwrap();
    (integrations.quarter[0])(h.app.queue.clone(), NOW).await;
    let bodies: Vec<String> = sqlx::query_scalar("SELECT body FROM runtime_queue")
        .fetch_all(&h.db)
        .await
        .unwrap();
    assert_eq!(bodies.len(), 1);
    incident(&h, "h1n054ur").await;
    assert_eq!(
        (integrations.work)(Job::Digest(job(id, NOW - 1))).await,
        Ok(())
    );
    assert!(
        h.fake
            .calls()
            .iter()
            .any(|c| c.path == format!("/api/v10/channels/dm-{HANI}/messages"))
    );
    h.fake.world().blocked_dms.insert(HANI.into());
    assert_eq!(
        (integrations.work)(Job::Digest(job(id, NOW + DAY))).await,
        Ok(()),
        "a refused DM is permanent"
    );
}

#[tokio::test]
async fn digest_logs_hold_ids_and_outcomes_never_addresses_titles_or_secrets() {
    let logs = capture_logs();
    let h = harness(true).await;
    link(&h, HANI, "h1n054ur").await;
    run(
        &h,
        call(HANI, false, "me", &[("timezone", "UTC"), ("via", "email")]),
    )
    .await;
    run(
        &h,
        call(HANI, true, "email", &[("url", "https://relay.example.com")]),
    )
    .await;
    sqlx::query("INSERT INTO incidents (key, repo_id, repo, kind, scope, label, status, owner, first_run, last_run, failures, opened_at, updated_at) VALUES ('k', ?, 'h1n054ur/PingFlare', 'deploy', 'production', 'Secret Deploy Label', 'open', 'h1n054ur', 'r', 'r', 1, ?, ?)")
        .bind(REPO_ID).bind(NOW).bind(NOW).execute(&h.db).await.unwrap();
    let id = digest_id(&h, "person", HANI).await;
    deliver_digest(&h.app.discord, &h.app.email, &job(id, NOW))
        .await
        .unwrap();
    let text = logs.text();
    assert!(text.contains("digest"), "{text}");
    for secret in [
        "hani@example.com",
        "gitnotify@example.com",
        "Secret Deploy Label",
        "h1n054ur",
        "relay.example.com",
        BOT_TOKEN,
    ] {
        assert!(!text.contains(secret), "{secret} in logs: {text}");
    }
}
