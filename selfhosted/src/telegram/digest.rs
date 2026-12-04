//! Telegram digest rendering, commands, schedules and delivery, as in cloud/src/telegram/digest.ts.

use super::cards::TelegramMessage;
use crate::core::digest::Digest;

/// digest.ts:71 renderTelegramDigest. `slot` is the scheduled instant (UTC ms) the digest is for, shown in `tz`.
pub fn render_telegram_digest(d: &Digest, tz: &str, slot: i64) -> TelegramMessage {
    use super::cards::{TelegramCard, card};
    use super::render::{h, plural};
    let personal = d.reader.as_deref().is_some_and(|s| !s.is_empty());
    let mut counts = vec![];
    if !d.open.is_empty() {
        counts.push(format!("🔴 {} broken", d.open.len()));
    }
    if !d.reviews.is_empty() {
        counts.push(format!("👀 {} waiting for review", d.reviews.len()));
    }
    if !d.changes.is_empty() {
        counts.push(format!(
            "🔧 {} with changes requested",
            plural(d.changes.len() as i64, "PR")
        ));
    }
    if !d.resolved.is_empty() {
        counts.push(format!("✅ {} fixed", d.resolved.len()));
    }
    let sections = [
        section(
            if personal {
                "🔴 Broken, and yours to fix"
            } else {
                "🔴 Broken"
            },
            &d.open,
            |i| incident(i, d.at),
        ),
        section(
            if personal {
                "👀 Waiting for your review"
            } else {
                "👀 Waiting for review"
            },
            &d.reviews,
            |p| pr(p, d.at, if personal { "asked" } else { "waiting on" }),
        ),
        section(
            if personal {
                "🔧 Your PRs with changes requested"
            } else {
                "🔧 Changes requested"
            },
            &d.changes,
            |p| pr(p, d.at, "by"),
        ),
        section("✅ Fixed since the last digest", &d.resolved, fixed),
    ]
    .into_iter()
    .flatten()
    .map(|s| neutralize(&s))
    .collect();
    let local = crate::core::schedule::local_label(slot, tz)
        .or_else(|| crate::core::schedule::local_label(slot, "UTC"))
        .unwrap_or_default();
    card(&TelegramCard {
        heading: format!(
            "📬 {} · {local}",
            if personal {
                "Your GitNotify digest"
            } else {
                "GitNotify digest"
            }
        ),
        lines: vec![counts.join(" · ")],
        sections,
        footer: Some(format!(
            "{} · /digest {} changes it",
            h(tz),
            if personal { "me" } else { "team" }
        )),
        ..Default::default()
    })
}

use super::render::{h, label, plural, since};
use crate::core::digest::{DigestIncident, DigestPr};
fn section<T>(title: &str, items: &[T], line: impl Fn(&T) -> String) -> Option<String> {
    if items.is_empty() {
        return None;
    }
    let mut v = vec![format!("<b>{title}</b>")];
    v.extend(items.iter().take(8).map(|i| format!("• {}", line(i))));
    if items.len() > 8 {
        v.push(format!("<i>… and {} more</i>", items.len() - 8));
    }
    Some(v.join("\n"))
}
fn incident(i: &DigestIncident, now: i64) -> String {
    format!(
        "{} in {}{} · broken {} · {}{}",
        label(&i.kind, &i.scope, i.label.as_deref()),
        h(&i.repo),
        super::render::truth(i.owner.as_deref())
            .map_or(String::new(), |s| format!(" · owner {}", h(s))),
        since(i.opened_at, now),
        plural(i.failures, "failed run"),
        i.pr.filter(|n| *n != 0)
            .map_or(String::new(), |n| format!(" · from #{n}"))
    )
}
fn fixed(i: &DigestIncident) -> String {
    format!(
        "{} in {}{}",
        label(&i.kind, &i.scope, i.label.as_deref()),
        h(&i.repo),
        i.resolved_number
            .filter(|n| *n != 0)
            .map_or(String::new(), |n| format!(" · fixed by run #{n}"))
    )
}
fn pr(p: &DigestPr, now: i64, who: &str) -> String {
    format!(
        "{} #{} {} · by {} · {who} {} · {}",
        h(&p.repo),
        p.number,
        super::text::html(&p.title, 90),
        h(&p.author),
        p.people.iter().map(|s| h(s)).collect::<Vec<_>>().join(", "),
        since(p.since, now)
    )
}
fn neutralize(s: &str) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < s.len() {
        if s[i..]
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("tg://"))
        {
            out.push_str("tg:\u{2060}//");
            i += 5;
        } else {
            let c = s[i..].chars().next().unwrap();
            out.push(c);
            i += c.len_utf8();
        }
    }
    out
}

// Schedules, commands and sends.

/// telegram/digest.ts:269 the command's input.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DigestCall {
    pub chat_id: i64,
    pub user_id: i64,
    /// The forum topic it was sent in, None outside one.
    pub thread_id: Option<i64>,
    pub title: Option<String>,
    pub args: Vec<String>,
}

/// digest.ts:65 TelegramDigestReply: HTML text, and the Start button when a private message was refused.
#[derive(Debug, Clone, PartialEq)]
pub struct DigestReply {
    pub text: String,
    pub reply_markup: Option<serde_json::Value>,
}

use std::sync::Arc;

use serde_json::{Value, json};
use sqlx::SqlitePool;

use super::{
    api::{TelegramResult, bot_api},
    app::TelegramApp,
    cards::{code, when},
    client::Telegram,
    commands::{DM_FAILED, NOT_LINKED, SLOW_DOWN, UNKNOWN_ROLE},
    gate::{Gate, may_manage_group},
    people, store,
    text::html,
};
use crate::{
    core::{digest::is_empty, schedule::next_occurrence, store::StoreError},
    runtime::{
        SendResult,
        queue::{DigestJob, Job, WorkError},
    },
    server::{Integrations, QuarterJob},
    shared::{
        audit::audit,
        digest::{
            DAY, DigestFailed, DigestSub, DigestTable, canonical_zone, digest_for_repos,
            parse_digest_args, queue_due_digests,
        },
        email::{
            Email, PayloadKind, Platform, RELAY_REPO, RelayPayload, RelaySpace, RelayTable,
            explain_relay, random_relay_secret, relay_url_problem,
        },
    },
};

const TIMES: &str =
    "Times look like <code>09:00</code> or <code>09:00 21:00</code> (up to 4, 24-hour clock).";
const DIGEST_DM_BLOCKED: &str = "GitNotify can only send your digest privately. Open a chat with GitNotify and press Start, then try again here.";
const RELAY_BLOCKED: &str = "GitNotify can only send you the relay's secret privately. Open a chat with GitNotify and press Start, then run /digest email here again.";

fn say(text: impl Into<String>) -> DigestReply {
    DigestReply {
        text: text.into(),
        reply_markup: None,
    }
}

fn relay_space(chat: i64) -> RelaySpace {
    RelaySpace {
        table: RelayTable::Telegram,
        id: chat.to_string(),
    }
}

async fn send_private(
    app: &TelegramApp,
    user: i64,
    text: &str,
    markup: Option<Value>,
) -> TelegramResult {
    let mut body = json!({"chat_id": user, "text": text, "parse_mode": "HTML", "link_preview_options": {"is_disabled": true}});
    if let Some(markup) = markup {
        body["reply_markup"] = markup;
    }
    bot_api(&app.telegram, "sendMessage", &body).await
}

fn private_refusal(app: &TelegramApp, blocked: bool, text: &str) -> DigestReply {
    if blocked {
        DigestReply {
            text: text.into(),
            reply_markup: Some(
                json!({"inline_keyboard": [[{"text": "Open GitNotify", "url": format!("https://t.me/{}?start=digest", app.bot_username)}]]}),
            ),
        }
    } else {
        say(DM_FAILED)
    }
}

fn scheduled_at(tz: &str, times: &[String], next: i64) -> String {
    format!(
        "at {} ({}). Next: {}. Skipped when there's nothing to say.",
        times.join(" and "),
        html(tz, 200),
        when(next)
    )
}

async fn save(
    app: &TelegramApp,
    call: &DigestCall,
    via: &str,
    tz: &str,
    times: &[String],
    now: i64,
) -> Result<i64, DigestFailed> {
    let team = via == "group";
    let next = next_occurrence(now, tz, times).ok_or(DigestFailed)?;
    sqlx::query("INSERT INTO telegram_digests (chat_id, kind, telegram_user_id, thread_id, via, tz, times, next_at, created_at, updated_at)
    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
    ON CONFLICT (chat_id, kind, telegram_user_id) DO UPDATE SET thread_id = excluded.thread_id, via = excluded.via,
      tz = excluded.tz, times = excluded.times, next_at = excluded.next_at, updated_at = excluded.updated_at")
        .bind(call.chat_id).bind(if team { "team" } else { "person" })
        .bind(if team { 0 } else { call.user_id }).bind(if team { call.thread_id } else { None })
        .bind(via).bind(tz).bind(serde_json::to_string(times)?).bind(next).bind(now).bind(now)
        .execute(&app.telegram.db).await?;
    Ok(next)
}

/// digest.ts:267 telegramDigestCommand. Every refusal happens before its send or relay call.
pub async fn digest_command(
    app: &TelegramApp,
    call: &DigestCall,
    now: i64,
) -> Result<DigestReply, DigestFailed> {
    let db = &app.telegram.db;
    let chat = call.chat_id;
    let user = call.user_id;
    let actor = format!("telegram:{user}");
    let parsed = parse_digest_args(&call.args);
    let sub = parsed.sub;
    let which = parsed.which.as_deref();
    if matches!(sub, DigestSub::Team | DigestSub::Email)
        && app.too_fast(&format!("telegram:digest:{chat}:{user}"), now)
    {
        return Ok(say(SLOW_DOWN));
    }
    if matches!(sub, DigestSub::Team | DigestSub::Email)
        || (sub == DigestSub::Off && matches!(which, Some("team" | "email")))
    {
        match may_manage_group(&app.telegram, chat, user).await {
            Gate::NotAllowed => {
                let command = match sub {
                    DigestSub::Off => format!("off {}", which.unwrap_or_default()),
                    DigestSub::Team => "team".into(),
                    _ => "email".into(),
                };
                return Ok(say(format!("/digest {command} needs a group admin.")));
            }
            Gate::Unknown => return Ok(say(UNKNOWN_ROLE)),
            Gate::Ok => {}
        }
    }
    if matches!(sub, DigestSub::Team | DigestSub::Me) {
        let person = if sub == DigestSub::Me {
            people::person_by_user(db, chat, user).await?
        } else {
            None
        };
        if sub == DigestSub::Me && person.is_none() {
            return Ok(say(NOT_LINKED));
        }
        let Some(tz) = canonical_zone(&parsed.tz) else {
            return Ok(say(format!(
                "{} isn't a time zone. Use one like <code>Etc/GMT-5</code> or <code>UTC</code>.",
                code(
                    if parsed.tz.is_empty() {
                        "?"
                    } else {
                        &parsed.tz
                    },
                    100
                )
            )));
        };
        let Some(times) = parsed.times else {
            return Ok(say(TIMES));
        };
        if sub == DigestSub::Team {
            let next = save(app, call, "group", &tz, &times, now).await?;
            audit(
                db,
                &actor,
                "digest.team",
                &format!("{chat}:{}", call.thread_id.unwrap_or(0)),
                now,
            )
            .await?;
            return Ok(say(format!(
                "<b>Team digest on</b>\nIn this {}, {}",
                if call.thread_id.is_some() {
                    "topic"
                } else {
                    "group"
                },
                scheduled_at(&tz, &times, next)
            )));
        }
        let person = person.ok_or(DigestFailed)?;
        let via = if parsed.email { "email" } else { "dm" };
        if via == "dm" {
            let r = send_private(app, user, &format!("GitNotify will send your digest from <b>{}</b> here. Run /digest off me in that group to stop it.", html(call.title.as_deref().unwrap_or(""), 200)), None).await;
            if !r.ok {
                return Ok(private_refusal(
                    app,
                    r.error_code == Some(403),
                    DIGEST_DM_BLOCKED,
                ));
            }
        } else if app.email.built_in() {
            if app.email.built_in_address(&person.github_login).is_none() {
                return Ok(say(format!(
                    "GitNotify has no email address for {}. Ask whoever runs this GitNotify to add you. Until then, choose DM.",
                    html(&person.github_login, 200)
                )));
            }
            let r = app
                .email
                .send_built_in(
                    &RelayPayload {
                        version: 1,
                        platform: Some(Platform::Telegram),
                        kind: PayloadKind::Test,
                        reader: person.github_login.clone(),
                        tz: tz.clone(),
                        slot: now,
                        digest: None,
                    },
                    Some(app.email.config.relay_test_timeout),
                )
                .await;
            if !matches!(r, SendResult::Sent { .. }) {
                return Ok(say(
                    "The test email didn't go out. Try again in a minute, or choose DM.",
                ));
            }
        } else if !app
            .email
            .load_relay(&relay_space(chat))
            .await?
            .is_some_and(|r| r.status == "active")
        {
            return Ok(say(
                "This group has no working email relay yet. An admin sets one up with /digest email. Until then, choose DM.",
            ));
        }
        let next = save(app, call, via, &tz, &times, now).await?;
        audit(db, &actor, "digest.person", &format!("{chat}:{via}"), now).await?;
        let by = if via == "dm" {
            "By private message"
        } else if app.email.built_in() {
            "By email"
        } else {
            "By email, through this group's relay (to the address it has for your GitHub login)"
        };
        return Ok(say(format!(
            "<b>Your digest is on</b>\n{by}, {}\n<i>It holds only what involves you: incidents you own, reviews asked of you, your PRs with changes requested.</i>",
            scheduled_at(&tz, &times, next)
        )));
    }
    if sub == DigestSub::Email {
        if app.email.built_in() {
            return Ok(say(
                "This group uses GitNotify's own email: no relay needed. People turn it on with /digest me &lt;time zone&gt; email.",
            ));
        }
        let Some(url) = parsed.url else {
            let secret = random_relay_secret();
            let text = [
                format!("<b>Email digests for {}: your own relay</b>", html(call.title.as_deref().unwrap_or(""), 200)),
                "GitNotify doesn't send email itself: a small relay Worker in <b>your</b> Cloudflare account sends from <b>your</b> domain, only to the addresses <b>you</b> list.".into(),
                "".into(),
                "<b>1.</b> Deploy the relay (steps in its README). <b>2.</b> Set its <code>GITNOTIFY_SECRET</code> to this, shown only once:".into(),
                format!("<pre>{secret}</pre>"),
                "<b>3.</b> Run <code>/digest email &lt;address&gt;</code> in the group with the relay's address. GitNotify sends you a signed test email.".into(),
                "<i>A new secret replaces the old one: an existing relay stops until it has the new secret and passes the test.</i>".into(),
            ].join("\n");
            let r = send_private(app, user, &text, Some(json!({"inline_keyboard": [[{"text": "The relay and its README", "url": RELAY_REPO}]]}))).await;
            if !r.ok {
                return Ok(private_refusal(
                    app,
                    r.error_code == Some(403),
                    RELAY_BLOCKED,
                ));
            }
            app.email
                .new_relay_secret(&relay_space(chat), now, Some(secret))
                .await?;
            audit(db, &actor, "digest.email.secret", &chat.to_string(), now).await?;
            return Ok(say(
                "GitNotify sent you the relay's secret in a private message.",
            ));
        };
        if let Some(problem) = relay_url_problem(&url) {
            return Ok(say(problem));
        }
        let Some(relay) = app.email.load_relay(&relay_space(chat)).await? else {
            return Ok(say(
                "Run /digest email without an address first: GitNotify sends you the relay's secret privately.",
            ));
        };
        let Some(person) = people::person_by_user(db, chat, user).await? else {
            return Ok(say(
                "Link your GitHub account with /link first: the test email goes to your address on the relay.",
            ));
        };
        let r = app
            .email
            .post_relay(
                &url,
                &relay.secret,
                &format!("test:{chat}:{now}"),
                &RelayPayload {
                    version: 1,
                    platform: Some(Platform::Telegram),
                    kind: PayloadKind::Test,
                    reader: person.github_login,
                    tz: "UTC".into(),
                    slot: now,
                    digest: None,
                },
                app.email.config.relay_test_timeout,
            )
            .await;
        let ok = r.status == 202;
        app.email
            .save_relay_test(&relay_space(chat), &url, ok, now)
            .await?;
        audit(
            db,
            &actor,
            if ok {
                "digest.email.on"
            } else {
                "digest.email.failed"
            },
            &chat.to_string(),
            now,
        )
        .await?;
        return Ok(say(if ok {
            "<b>Email digests on</b>\nThe relay answered and sent you a test email. People can now choose email with /digest me &lt;time zone&gt; email.".into()
        } else {
            format!(
                "<b>Email relay didn't work</b>\nThe test failed: {}.\nFix that and run this again.",
                html(
                    &explain_relay(&r)
                        .replace('`', "")
                        .replace("; ", ": ")
                        .replace(';', ": "),
                    300
                )
            )
        }));
    }
    if sub == DigestSub::Off {
        let Some(which) = which else {
            return Ok(say(
                "Say which: /digest off me, /digest off team or /digest off email.",
            ));
        };
        if which == "email" {
            sqlx::query("DELETE FROM telegram_email_relays WHERE chat_id = ?")
                .bind(chat)
                .execute(db)
                .await?;
            let r = sqlx::query("UPDATE telegram_digests SET via = 'off', updated_at = ? WHERE chat_id = ? AND kind = 'person' AND via = 'email'").bind(now).bind(chat).execute(db).await?;
            audit(db, &actor, "digest.email.off", &chat.to_string(), now).await?;
            return Ok(say(format!(
                "Email digests are off. Turned off for {}, who can turn theirs back on with /digest me.",
                plural(r.rows_affected() as i64, "person")
            )));
        }
        let team = which == "team";
        let r = sqlx::query("UPDATE telegram_digests SET via = 'off', updated_at = ? WHERE chat_id = ? AND kind = ? AND telegram_user_id = ?").bind(now).bind(chat).bind(if team { "team" } else { "person" }).bind(if team { 0 } else { user }).execute(db).await?;
        return Ok(say(if r.rows_affected() > 0 {
            "Off. Turn it on again any time."
        } else {
            "There was no digest to turn off."
        }));
    }
    if sub == DigestSub::Preview {
        let person = people::person_by_user(db, chat, user).await?;
        if person.is_none() {
            match may_manage_group(&app.telegram, chat, user).await {
                Gate::NotAllowed => return Ok(say(NOT_LINKED)),
                Gate::Unknown => return Ok(say(UNKNOWN_ROLE)),
                Gate::Ok => {}
            }
        }
        let d = digest_for(
            db,
            chat,
            person.as_ref().map(|p| p.github_login.as_str()),
            now - DAY,
            now,
        )
        .await?;
        if is_empty(&d) {
            return Ok(say(if person.is_some() {
                "Nothing involves you right now, so your digest would be skipped."
            } else {
                "Nothing to report right now."
            }));
        }
        let saved: Option<String> = sqlx::query_scalar("SELECT tz FROM telegram_digests WHERE chat_id = ? AND kind = ? AND telegram_user_id = ?")
            .bind(chat).bind(if person.is_some() { "person" } else { "team" }).bind(if person.is_some() { user } else { 0 }).fetch_optional(db).await?;
        let message = render_telegram_digest(&d, saved.as_deref().unwrap_or("UTC"), now);
        if person.is_none() {
            return Ok(say(message.text));
        }
        let r = send_private(app, user, &message.text, None).await;
        return Ok(if r.ok {
            say("GitNotify sent you a preview of your digest in a private message.")
        } else {
            private_refusal(app, r.error_code == Some(403), DIGEST_DM_BLOCKED)
        });
    }
    Ok(say([
        "<b>Digests</b>",
        "/digest team &lt;time zone&gt; [times]: the team digest, in this group or the topic you run it in (group admin)",
        "/digest me &lt;time zone&gt; [times] [email]: yours, by private message or email, only what involves you",
        "/digest email [relay address]: email through your own relay (group admin)",
        "/digest off me|team|email · /digest preview",
        &format!("{TIMES} Time zones look like <code>Etc/GMT-5</code> or <code>UTC</code>."),
    ].join("\n")))
}

/// digest.ts:119 telegramDigestFor.
pub async fn digest_for(
    db: &SqlitePool,
    chat_id: i64,
    reader: Option<&str>,
    since: i64,
    now: i64,
) -> Result<Digest, StoreError> {
    let repos = sqlx::query_scalar(
        "SELECT DISTINCT repo_id FROM telegram_routes WHERE chat_id = ? AND paused = 0",
    )
    .bind(chat_id)
    .fetch_all(db)
    .await?;
    digest_for_repos(db, &repos, reader, since, now).await
}

#[derive(sqlx::FromRow)]
struct Schedule {
    id: i64,
    chat_id: i64,
    kind: String,
    telegram_user_id: i64,
    thread_id: Option<i64>,
    via: String,
    tz: String,
    last_sent_at: Option<i64>,
}

fn send_result(r: TelegramResult, team: bool) -> SendResult {
    if r.ok {
        return SendResult::Sent {
            status: if team { 200 } else { 0 },
        };
    }
    let status = u16::try_from(r.error_code.unwrap_or(0)).unwrap_or(0);
    if status == 429 {
        return SendResult::Retry {
            status,
            after: Some(r.retry_after.unwrap_or(30.0)),
        };
    }
    if status == 0 || status >= 500 {
        return SendResult::Retry {
            status,
            after: Some(30.0),
        };
    }
    let reason = if !team && status == 403 {
        "dm-blocked"
    } else if team && super::names::topic_gone(r.description.as_deref().unwrap_or("")) {
        "topic-gone"
    } else if team
        && r.description
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase()
            .contains("can't parse entities")
    {
        "bad-html"
    } else {
        "refused"
    };
    SendResult::Drop {
        status,
        reason: reason.into(),
    }
}

fn log_delivery(job: &DigestJob, row: &Schedule, outcome: &str, reason: Option<&str>) {
    if let Some(reason) = reason {
        tracing::info!(msg = "telegram-digest", digest = job.id, slot = job.slot, chat = row.chat_id, kind = %row.kind, outcome, reason);
    } else {
        tracing::info!(msg = "telegram-digest", digest = job.id, slot = job.slot, chat = row.chat_id, kind = %row.kind, outcome);
    }
}

/// digest.ts:173 deliverTelegramDigest. A team digest shares the group's hold with cards and mentions.
pub async fn deliver_digest(
    telegram: &Telegram,
    email: &Email,
    job: &DigestJob,
) -> Result<SendResult, DigestFailed> {
    let now = telegram.clock.now_ms();
    let db = &telegram.db;
    let Some(row) = sqlx::query_as::<_, Schedule>("SELECT * FROM telegram_digests WHERE id = ?")
        .bind(job.id)
        .fetch_optional(db)
        .await?
        .filter(|r| r.via != "off")
    else {
        return Ok(SendResult::Drop {
            status: 0,
            reason: "no-digest".into(),
        });
    };
    let team = row.kind == "team";
    let target = if team {
        format!(
            "telegram-group:{}:{}",
            row.chat_id,
            row.thread_id.unwrap_or(0)
        )
    } else {
        format!(
            "telegram-{}:{}:{}",
            row.via, row.chat_id, row.telegram_user_id
        )
    };
    if sqlx::query("SELECT 1 FROM sends WHERE delivery_id = ? AND target = ?")
        .bind(&job.tag.delivery_id)
        .bind(&target)
        .fetch_optional(db)
        .await?
        .is_some()
    {
        log_delivery(job, &row, "already-sent", None);
        return Ok(SendResult::Sent { status: 0 });
    }
    if !store::group_by_chat(db, row.chat_id)
        .await?
        .is_some_and(|g| g.status == "active")
    {
        return Ok(SendResult::Drop {
            status: 0,
            reason: "group-removed".into(),
        });
    }
    let reader = if row.kind == "person" {
        let Some(person) = people::person_by_user(db, row.chat_id, row.telegram_user_id).await?
        else {
            sqlx::query("DELETE FROM telegram_digests WHERE id = ?")
                .bind(row.id)
                .execute(db)
                .await?;
            return Ok(SendResult::Drop {
                status: 0,
                reason: "not-linked".into(),
            });
        };
        Some(person.github_login)
    } else {
        None
    };
    let digest = digest_for(
        db,
        row.chat_id,
        reader.as_deref(),
        row.last_sent_at.unwrap_or(job.slot - DAY),
        job.slot,
    )
    .await?;
    let result = if is_empty(&digest) {
        log_delivery(job, &row, "empty", None);
        SendResult::Sent { status: 0 }
    } else {
        let result = if row.via == "email" {
            email
                .send_email_digest(
                    &relay_space(row.chat_id),
                    &job.tag.delivery_id,
                    &RelayPayload {
                        version: 1,
                        platform: Some(Platform::Telegram),
                        kind: PayloadKind::Digest,
                        reader: reader.unwrap_or_default(),
                        tz: row.tz.clone(),
                        slot: job.slot,
                        digest: Some(digest),
                    },
                )
                .await?
        } else if telegram.config.bot_token.is_none() {
            SendResult::Drop {
                status: 0,
                reason: "no-token".into(),
            }
        } else {
            let mut params = json!({"chat_id": row.chat_id, "text": render_telegram_digest(&digest, &row.tz, job.slot).text, "parse_mode": "HTML", "link_preview_options": {"is_disabled": true}});
            if team && let Some(thread) = row.thread_id {
                params["message_thread_id"] = json!(thread);
            }
            if team {
                telegram
                    .groups
                    .telegram_notify(&row.chat_id.to_string(), || async {
                        send_result(bot_api(telegram, "sendMessage", &params).await, true)
                    })
                    .await?
            } else {
                params["chat_id"] = json!(row.telegram_user_id);
                send_result(bot_api(telegram, "sendMessage", &params).await, false)
            }
        };
        let (outcome, reason) = match &result {
            SendResult::Sent { .. } => ("sent", None),
            SendResult::Retry { .. } => ("retry", None),
            SendResult::Drop { reason, .. } => ("drop", Some(reason.as_str())),
        };
        log_delivery(job, &row, outcome, reason);
        result
    };
    if matches!(result, SendResult::Retry { .. }) {
        return Ok(result);
    }
    let mut tx = db.begin().await?;
    sqlx::query(
        "INSERT INTO sends (delivery_id, target, sent_at) VALUES (?, ?, ?) ON CONFLICT DO NOTHING",
    )
    .bind(&job.tag.delivery_id)
    .bind(target)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE telegram_digests SET last_sent_at = ? WHERE id = ?")
        .bind(job.slot)
        .bind(row.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(result)
}

/// Telegram's quarter-hour queueing and digest job delivery.
pub fn with_digests(
    mut integrations: Integrations,
    telegram: Telegram,
    email: Email,
) -> Integrations {
    let cron_telegram = telegram.clone();
    let quarter: QuarterJob = Arc::new(move |queue, _| {
        let telegram = cron_telegram.clone();
        Box::pin(async move {
            match queue_due_digests(
                &telegram.db,
                &queue,
                DigestTable::Telegram,
                telegram.clock.now_ms(),
            )
            .await
            {
                Ok(queued) => tracing::info!(msg = "telegram-digests", outcome = "queued", queued),
                Err(_) => tracing::error!(msg = "telegram-digests", outcome = "error"),
            }
        })
    });
    integrations.quarter.push(quarter);
    let before = integrations.work;
    integrations.work = Arc::new(move |job| {
        let (telegram, email, before) = (telegram.clone(), email.clone(), before.clone());
        Box::pin(async move {
            match job {
                Job::TelegramDigest(job) => match deliver_digest(&telegram, &email, &job)
                    .await
                    .map_err(|_| WorkError::Failed)?
                {
                    SendResult::Retry {
                        after: Some(after), ..
                    } => Err(WorkError::RetryLater(after)),
                    SendResult::Retry { after: None, .. } => Err(WorkError::Failed),
                    SendResult::Sent { .. } | SendResult::Drop { .. } => Ok(()),
                },
                other => before(other).await,
            }
        })
    });
    integrations
}
