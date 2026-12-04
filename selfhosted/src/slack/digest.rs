//! Slack digest rendering, commands, schedules and delivery.
use std::sync::Arc;

use serde_json::json;
use sqlx::SqlitePool;

use super::{
    api::{RetryLater, slack_api},
    app::SlackApp,
    blocks::{colours::*, *},
    client::Slack,
    gate::{Gate, may_manage},
    names::NAME_ATTEMPTS,
    people::person_by_user,
    render::*,
    store::{workspace_by_team, workspace_token},
    text::mrkdwn,
};
use crate::{
    core::{
        digest::{Digest, DigestIncident, DigestPr, is_empty},
        schedule::{local_label, next_occurrence},
        store::StoreError,
    },
    runtime::{
        SendResult,
        queue::{DigestJob, Job, WorkError},
    },
    server::Integrations,
    shared::{
        audit::audit,
        digest::{
            DAY, DigestArgs, DigestFailed, DigestSub, DigestTable, canonical_zone,
            digest_for_repos, queue_due_digests,
        },
        email::{
            Email, PayloadKind, Platform, RELAY_REPO, RelayPayload, RelaySpace, RelayTable,
            explain_relay, relay_url_problem,
        },
    },
};
fn section<T>(title: &str, items: &[T], line: impl Fn(&T) -> String) -> String {
    if items.is_empty() {
        return String::new();
    }
    let mut lines = vec![format!("*{title}*")];
    lines.extend(items.iter().take(8).map(|i| format!("• {}", line(i))));
    if items.len() > 8 {
        lines.push(format!("_… and {} more_", items.len() - 8));
    }
    lines.join("\n")
}
fn pr_line(p: &DigestPr, now: i64, who: &str) -> String {
    format!(
        "{} #{} {} · by {} · {who} {} · {}",
        m(&p.repo),
        p.number,
        mrkdwn(&p.title, 90),
        m(&p.author),
        p.people.iter().map(|s| m(s)).collect::<Vec<_>>().join(", "),
        since(p.since, now)
    )
}
fn incident_line(i: &DigestIncident, now: i64) -> String {
    format!(
        "{} in {}{} · broken {} · {}{}",
        label(&i.kind, &i.scope, i.label.as_deref()),
        m(&i.repo),
        non(&i.owner)
            .map(|s| format!(" · owner {}", m(s)))
            .unwrap_or_default(),
        since(i.opened_at, now),
        plural(i.failures, "failed run"),
        i.pr.filter(|n| *n != 0)
            .map(|n| format!(" · from #{n}"))
            .unwrap_or_default()
    )
}
pub fn render_slack_digest(d: &Digest, tz: &str, slot: i64) -> SlackMessage {
    let personal = non(&d.reader).is_some();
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
    let sections = vec![
        section(
            if personal {
                "🔴 Broken, and yours to fix"
            } else {
                "🔴 Broken"
            },
            &d.open,
            |i| incident_line(i, d.at),
        ),
        section(
            if personal {
                "👀 Waiting for your review"
            } else {
                "👀 Waiting for review"
            },
            &d.reviews,
            |p| pr_line(p, d.at, if personal { "asked" } else { "waiting on" }),
        ),
        section(
            if personal {
                "🔧 Your PRs with changes requested"
            } else {
                "🔧 Changes requested"
            },
            &d.changes,
            |p| pr_line(p, d.at, "by"),
        ),
        section("✅ Fixed since the last digest", &d.resolved, |i| {
            format!(
                "{} in {}{}",
                label(&i.kind, &i.scope, i.label.as_deref()),
                m(&i.repo),
                i.resolved_number
                    .filter(|n| *n != 0)
                    .map(|n| format!(" · fixed by run #{n}"))
                    .unwrap_or_default()
            )
        }),
    ];
    card(&SlackCard {
        color: if !d.open.is_empty() {
            FAILURE
        } else if !d.reviews.is_empty() || !d.changes.is_empty() {
            WAITING
        } else {
            SUCCESS
        }
        .into(),
        heading: format!(
            "📬 {} · {}",
            if personal {
                "Your GitNotify digest"
            } else {
                "GitNotify digest"
            },
            local_label(slot, tz)
                .or_else(|| local_label(slot, "UTC"))
                .unwrap_or_default()
        ),
        lines: vec![counts.join(" · ")],
        sections,
        footer: Some(format!(
            "{} · `/gitnotify digest {}` changes it",
            m(tz),
            if personal { "me" } else { "team" }
        )),
        ..Default::default()
    })
}

/// digest.ts:68 SlackReply: mrkdwn text, and the digest's attachments for a preview.
#[derive(Debug, Clone, PartialEq)]
pub struct SlackReply {
    pub text: String,
    pub attachments: Option<serde_json::Value>,
}

impl From<super::client::SlackError> for crate::shared::digest::DigestFailed {
    fn from(_: super::client::SlackError) -> Self {
        Self
    }
}

/// digest.ts:72 parseDigestArgs: the shared parse, with Slack's `<url|label>` unwrapped from the address.
pub fn parse_digest_args(args: &[String]) -> DigestArgs {
    let mut parsed = crate::shared::digest::parse_digest_args(args);
    if let Some(url) = &mut parsed.url {
        let unwrapped = url.strip_prefix('<').unwrap_or(url);
        let unwrapped = unwrapped.strip_suffix('>').unwrap_or(unwrapped);
        *url = unwrapped.split('|').next().unwrap_or_default().into();
    }
    parsed
}

/// digest.ts:330 slackDigestCommand.
pub async fn digest_command(
    app: &SlackApp,
    team_id: &str,
    user_id: &str,
    args: &[String],
    now: i64,
) -> Result<SlackReply, DigestFailed> {
    let db = &app.slack.db;
    if !workspace_by_team(db, team_id)
        .await?
        .is_some_and(|w| w.active)
    {
        return Ok(say(super::commands::install_hint(app)));
    }
    let parsed = parse_digest_args(args);
    let sub = parsed.sub;
    let which = parsed.which.as_deref();
    if matches!(sub, DigestSub::Team | DigestSub::Email)
        && app.too_fast("digest", team_id, user_id, now)
    {
        return Ok(say("Slow down a little. Try again in a minute."));
    }
    if matches!(sub, DigestSub::Team | DigestSub::Email)
        || (sub == DigestSub::Off && matches!(which, Some("team" | "email")))
    {
        match may_manage(&app.slack, team_id, user_id).await? {
            Gate::NotInstalled => return Ok(say(super::commands::install_hint(app))),
            Gate::NotAllowed => {
                let command = match sub {
                    DigestSub::Off => format!("off {}", which.unwrap_or_default()),
                    DigestSub::Team => "team".into(),
                    _ => "email".into(),
                };
                return Ok(say(format!(
                    "`/gitnotify digest {command}` needs a Slack workspace admin or owner, or the person who installed GitNotify."
                )));
            }
            Gate::Unknown => {
                return Ok(say(
                    "GitNotify couldn't check your Slack role just now. Try again in a minute.",
                ));
            }
            Gate::Ok => {}
        }
    }
    let actor = format!("slack:{user_id}");
    if matches!(sub, DigestSub::Team | DigestSub::Me) {
        let person = if sub == DigestSub::Me {
            let Some(person) = person_by_user(db, team_id, user_id).await? else {
                return Ok(say(LINK_FIRST));
            };
            Some(person)
        } else {
            None
        };
        let Some(tz) = canonical_zone(&parsed.tz) else {
            return Ok(say(format!(
                "{} isn't a time zone. Use one like `Etc/GMT-5` or `UTC`.",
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
            let channel = match digest_channel(&app.slack, team_id, user_id, now).await {
                Ok(channel) => channel,
                Err(ChannelError::Problem(problem)) => {
                    return Ok(say(format!(
                        "GitNotify couldn't make its digest channel: {}",
                        mrkdwn(&problem, 200)
                    )));
                }
                Err(ChannelError::Internal) => return Err(DigestFailed),
            };
            let next = save(
                db,
                &Schedule {
                    team: team_id,
                    kind: "team",
                    user: "",
                    channel: Some(&channel),
                    via: "channel",
                    tz: &tz,
                    times: &times,
                },
                now,
            )
            .await?;
            audit(
                db,
                &actor,
                "digest.team",
                &format!("{team_id}:{channel}"),
                now,
            )
            .await?;
            return Ok(say(format!(
                "*Team digest on*\nIn <#{channel}>, {}",
                scheduled_at(&tz, &times, next)
            )));
        }
        let person = person.expect("personal digest has a linked person");
        if parsed.email && app.email.built_in() {
            if app.email.built_in_address(&person.github_login).is_none() {
                return Ok(say(format!(
                    "GitNotify has no email address for {}. Ask whoever runs this GitNotify to add you. Until then, choose DM.",
                    mrkdwn(&person.github_login, 200)
                )));
            }
            let test = app
                .email
                .send_built_in(
                    &RelayPayload {
                        version: 1,
                        platform: Some(Platform::Slack),
                        kind: PayloadKind::Test,
                        reader: person.github_login,
                        tz: tz.clone(),
                        slot: now,
                        digest: None,
                    },
                    Some(app.email.config.relay_test_timeout),
                )
                .await;
            if !matches!(test, SendResult::Sent { .. }) {
                return Ok(say(
                    "The test email didn't go out. Try again in a minute, or choose DM.",
                ));
            }
        } else if parsed.email
            && !app
                .email
                .load_relay(&space(team_id))
                .await?
                .is_some_and(|r| r.status == "active")
        {
            return Ok(say(
                "This workspace has no working email relay yet. An admin sets one up with `/gitnotify digest email`. Until then, choose DM.",
            ));
        }
        let via = if parsed.email { "email" } else { "dm" };
        let next = save(
            db,
            &Schedule {
                team: team_id,
                kind: "person",
                user: user_id,
                channel: None,
                via,
                tz: &tz,
                times: &times,
            },
            now,
        )
        .await?;
        audit(
            db,
            &actor,
            "digest.person",
            &format!("{team_id}:{via}"),
            now,
        )
        .await?;
        let by = if !parsed.email {
            "By DM"
        } else if app.email.built_in() {
            "By email"
        } else {
            "By email, through this workspace's relay (to the address it has for your GitHub login)"
        };
        return Ok(say(format!(
            "*Your digest is on*\n{by}, {}\n_It holds only what involves you: incidents you own, reviews asked of you, your PRs with changes requested._",
            scheduled_at(&tz, &times, next)
        )));
    }
    if sub == DigestSub::Email {
        if app.email.built_in() {
            return Ok(say(
                "This workspace uses GitNotify's own email: no relay needed. People turn it on with `/gitnotify digest me <time zone> email`.",
            ));
        }
        let Some(url) = parsed.url.as_deref().filter(|u| !u.is_empty()) else {
            let secret = app
                .email
                .new_relay_secret(&space(team_id), now, None)
                .await?;
            audit(db, &actor, "digest.email.secret", team_id, now).await?;
            return Ok(say([
                "*Email digests: your own relay*".into(),
                "GitNotify doesn't send email itself: a small relay Worker in *your* Cloudflare account sends from *your* domain, only to the addresses *you* list.".into(),
                String::new(),
                "*1.* Deploy the relay (steps in its README). *2.* Set its `GITNOTIFY_SECRET` to this, shown only once:".into(),
                format!("```\n{secret}\n```"),
                "*3.* Run `/gitnotify digest email <address>` with the relay's address. GitNotify sends you a signed test email.".into(),
                "_A new secret replaces the old one: an existing relay stops until it has the new secret and passes the test._".into(),
                format!("<{RELAY_REPO}|The relay and its README>"),
            ].join("\n")));
        };
        if let Some(problem) = relay_url_problem(url) {
            return Ok(say(problem));
        }
        let Some(relay) = app.email.load_relay(&space(team_id)).await? else {
            return Ok(say(
                "Run `/gitnotify digest email` without an address first: it gives you the relay's secret.",
            ));
        };
        let Some(person) = person_by_user(db, team_id, user_id).await? else {
            return Ok(say(
                "Link your GitHub account with `/gitnotify link` first: the test email goes to your address on the relay.",
            ));
        };
        let answer = app
            .email
            .post_relay(
                url,
                &relay.secret,
                &format!("test:{team_id}:{now}"),
                &RelayPayload {
                    version: 1,
                    platform: Some(Platform::Slack),
                    kind: PayloadKind::Test,
                    reader: person.github_login,
                    tz: "UTC".into(),
                    slot: now,
                    digest: None,
                },
                app.email.config.relay_test_timeout,
            )
            .await;
        let ok = answer.status == 202;
        app.email
            .save_relay_test(&space(team_id), url, ok, now)
            .await?;
        audit(
            db,
            &actor,
            if ok {
                "digest.email.on"
            } else {
                "digest.email.failed"
            },
            team_id,
            now,
        )
        .await?;
        return Ok(say(if ok {
            "*Email digests on*\nThe relay answered and sent you a test email. People can now choose email with `/gitnotify digest me <time zone> email`.".into()
        } else {
            let explanation = explain_relay(&answer)
                .replace("/digest email", "/gitnotify digest email")
                .replace("; ", ": ")
                .replace(';', ": ");
            format!(
                "*Email relay didn't work*\nThe test failed: {}.\nFix that and run this again.",
                mrkdwn(&explanation, 300)
            )
        }));
    }
    if sub == DigestSub::Off {
        let Some(which) = which else {
            return Ok(say(
                "Say which: `/gitnotify digest off me`, `/gitnotify digest off team` or `/gitnotify digest off email`.",
            ));
        };
        if which == "email" {
            sqlx::query("DELETE FROM slack_email_relays WHERE team_id = ?")
                .bind(team_id)
                .execute(db)
                .await?;
            let moved = sqlx::query("UPDATE slack_digests SET via = 'dm', updated_at = ? WHERE team_id = ? AND via = 'email'").bind(now).bind(team_id).execute(db).await?.rows_affected();
            audit(db, &actor, "digest.email.off", team_id, now).await?;
            return Ok(say(format!(
                "Email is off for this workspace and its secret is forgotten.{}",
                if moved > 0 {
                    format!(" {} moved to DM.", plural(moved as i64, "person's digest"))
                } else {
                    String::new()
                }
            )));
        }
        let changed = sqlx::query("UPDATE slack_digests SET via = 'off', updated_at = ? WHERE team_id = ? AND kind = ? AND slack_user_id = ?")
            .bind(now).bind(team_id).bind(if which == "team" { "team" } else { "person" }).bind(if which == "team" { "" } else { user_id }).execute(db).await?.rows_affected();
        return Ok(say(if changed > 0 {
            "Off. Turn it on again any time."
        } else {
            "There was no digest to turn off."
        }));
    }
    if sub == DigestSub::Preview {
        let person = person_by_user(db, team_id, user_id).await?;
        if person.is_none() && may_manage(&app.slack, team_id, user_id).await? != Gate::Ok {
            return Ok(say(LINK_FIRST));
        }
        let digest = digest_for(
            db,
            team_id,
            person.as_ref().map(|p| p.github_login.as_str()),
            now - DAY,
            now,
        )
        .await?;
        if is_empty(&digest) {
            return Ok(say(if person.is_some() {
                "Nothing involves you right now, so your digest would be skipped."
            } else {
                "Nothing to report right now."
            }));
        }
        let tz: Option<String> = sqlx::query_scalar(
            "SELECT tz FROM slack_digests WHERE team_id = ? AND kind = ? AND slack_user_id = ?",
        )
        .bind(team_id)
        .bind(if person.is_some() { "person" } else { "team" })
        .bind(if person.is_some() { user_id } else { "" })
        .fetch_optional(db)
        .await?;
        return Ok(SlackReply {
            text: "*Preview*, only you can see this.".into(),
            attachments: Some(json!(
                render_slack_digest(&digest, tz.as_deref().unwrap_or("UTC"), now).attachments
            )),
        });
    }
    Ok(say([
        "*Digests*",
        "`/gitnotify digest team <time zone> [times]`: the team digest, in GitNotify's own private channel (workspace admin)",
        "`/gitnotify digest me <time zone> [times] [email]`: yours, by DM or email, only what involves you",
        "`/gitnotify digest email [relay address]`: email through your own relay (workspace admin)",
        "`/gitnotify digest off me|team|email` · `/gitnotify digest preview`",
        &format!("{TIMES} Time zones look like `Etc/GMT-5` or `UTC`."),
    ].join("\n")))
}

/// digest.ts:130 slackDigestFor.
pub async fn digest_for(
    db: &SqlitePool,
    team_id: &str,
    reader: Option<&str>,
    since: i64,
    now: i64,
) -> Result<Digest, StoreError> {
    let repos: Vec<i64> = sqlx::query_scalar(
        "SELECT DISTINCT repo_id FROM slack_routes WHERE team_id = ? AND paused = 0",
    )
    .bind(team_id)
    .fetch_all(db)
    .await?;
    digest_for_repos(db, &repos, reader, since, now).await
}

/// digest.ts:182 deliverSlackDigest.
pub async fn deliver_digest(
    slack: &Slack,
    email: &Email,
    job: &DigestJob,
) -> Result<SendResult, DigestFailed> {
    let now = slack.clock.now_ms();
    let db = &slack.db;
    let Some(row) = sqlx::query_as::<_, DigestRow>("SELECT * FROM slack_digests WHERE id = ?")
        .bind(job.id)
        .fetch_optional(db)
        .await?
        .filter(|r| r.via != "off")
    else {
        return Ok(drop_send("no-digest"));
    };
    let target = if row.kind == "team" {
        format!(
            "slack-channel:{}:{}",
            row.team_id,
            row.channel_id.as_deref().unwrap_or("null")
        )
    } else {
        format!("slack-{}:{}:{}", row.via, row.team_id, row.slack_user_id)
    };
    if sqlx::query("SELECT 1 FROM sends WHERE delivery_id = ? AND target = ?")
        .bind(&job.tag.delivery_id)
        .bind(&target)
        .fetch_optional(db)
        .await?
        .is_some()
    {
        tracing::info!(
            msg = "slack-digest",
            digest = job.id,
            slot = job.slot,
            outcome = "already-sent"
        );
        return Ok(SendResult::Sent { status: 0 });
    }
    if !workspace_by_team(db, &row.team_id)
        .await?
        .is_some_and(|w| w.active)
    {
        return Ok(drop_send("workspace-removed"));
    }
    let reader = if row.kind == "person" {
        let Some(person) = person_by_user(db, &row.team_id, &row.slack_user_id).await? else {
            sqlx::query("DELETE FROM slack_digests WHERE id = ?")
                .bind(job.id)
                .execute(db)
                .await?;
            return Ok(drop_send("not-linked"));
        };
        Some(person.github_login)
    } else {
        None
    };
    let digest = digest_for(
        db,
        &row.team_id,
        reader.as_deref(),
        row.last_sent_at.unwrap_or(job.slot - DAY),
        job.slot,
    )
    .await?;
    let result = if is_empty(&digest) {
        tracing::info!(msg = "slack-digest", digest = job.id, slot = job.slot, team = %row.team_id, kind = %row.kind, outcome = "empty");
        SendResult::Sent { status: 0 }
    } else {
        let result = if row.via == "email" {
            email
                .send_email_digest(
                    &space(&row.team_id),
                    &job.tag.delivery_id,
                    &RelayPayload {
                        version: 1,
                        platform: Some(Platform::Slack),
                        kind: PayloadKind::Digest,
                        reader: reader.unwrap_or_default(),
                        tz: row.tz.clone(),
                        slot: job.slot,
                        digest: Some(digest),
                    },
                )
                .await?
        } else if let Some(token) =
            workspace_token(db, &row.team_id, slack.config.master_key.as_deref()).await?
        {
            match post_digest(slack, &token, &row, &digest, job.slot).await {
                Ok(result) => result,
                Err(wait) => SendResult::Retry {
                    status: 0,
                    after: Some(wait.after),
                },
            }
        } else {
            drop_send("no-token")
        };
        let (outcome, status) = match &result {
            SendResult::Sent { status } => ("sent", status),
            SendResult::Retry { status, .. } => ("retry", status),
            SendResult::Drop { status, .. } => ("drop", status),
        };
        if let SendResult::Drop { reason, .. } = &result
            && row.via != "email"
        {
            tracing::info!(msg = "slack-digest", digest = job.id, slot = job.slot, team = %row.team_id, kind = %row.kind, outcome, error = %reason, status);
        } else {
            tracing::info!(msg = "slack-digest", digest = job.id, slot = job.slot, team = %row.team_id, kind = %row.kind, outcome, status);
        }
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
    sqlx::query("UPDATE slack_digests SET last_sent_at = ? WHERE id = ?")
        .bind(job.slot)
        .bind(job.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(result)
}

/// Slack's quarter-hour job (`slack-digests`) and its digest jobs in `work` (queue.ts:53, index.ts:233).
pub fn with_digests(mut integrations: Integrations, slack: Slack, email: Email) -> Integrations {
    let scheduled = slack.clone();
    integrations.quarter.push(Arc::new(move |queue, _| {
        let slack = scheduled.clone();
        Box::pin(async move {
            match queue_due_digests(&slack.db, &queue, DigestTable::Slack, slack.clock.now_ms())
                .await
            {
                Ok(queued) => tracing::info!(msg = "slack-digests", outcome = "queued", queued),
                Err(_) => tracing::error!(msg = "slack-digests", outcome = "error"),
            }
        })
    }));
    let previous = integrations.work;
    integrations.work = Arc::new(move |job| {
        let slack = slack.clone();
        let email = email.clone();
        let previous = previous.clone();
        Box::pin(async move {
            let Job::SlackDigest(job) = job else {
                return previous(job).await;
            };
            match deliver_digest(&slack, &email, &job)
                .await
                .map_err(|_| WorkError::Failed)?
            {
                SendResult::Retry {
                    after: Some(after), ..
                } => Err(WorkError::RetryLater(after)),
                SendResult::Retry { after: None, .. } => Err(WorkError::Failed),
                SendResult::Sent { .. } | SendResult::Drop { .. } => Ok(()),
            }
        })
    });
    integrations
}

const LINK_FIRST: &str =
    "Link your GitHub account first with `/gitnotify link`: your digest is about your work.";
const TIMES: &str = "Times look like `09:00` or `09:00 21:00` (up to 4, 24-hour clock).";

fn say(text: impl Into<String>) -> SlackReply {
    SlackReply {
        text: text.into(),
        attachments: None,
    }
}

fn space(team: &str) -> RelaySpace {
    RelaySpace {
        table: RelayTable::Slack,
        id: team.into(),
    }
}

struct Schedule<'a> {
    team: &'a str,
    kind: &'a str,
    user: &'a str,
    channel: Option<&'a str>,
    via: &'a str,
    tz: &'a str,
    times: &'a [String],
}

async fn save(db: &SqlitePool, s: &Schedule<'_>, now: i64) -> Result<i64, DigestFailed> {
    let next = next_occurrence(now, s.tz, s.times).ok_or(DigestFailed)?;
    sqlx::query("INSERT INTO slack_digests (team_id, kind, slack_user_id, channel_id, via, tz, times, next_at, created_at, updated_at)
     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
     ON CONFLICT (team_id, kind, slack_user_id) DO UPDATE SET channel_id = excluded.channel_id, via = excluded.via,
       tz = excluded.tz, times = excluded.times, next_at = excluded.next_at, updated_at = excluded.updated_at")
        .bind(s.team).bind(s.kind).bind(s.user).bind(s.channel).bind(s.via).bind(s.tz).bind(serde_json::to_string(s.times)?).bind(next).bind(now).bind(now).execute(db).await?;
    Ok(next)
}

fn scheduled_at(tz: &str, times: &[String], next: i64) -> String {
    format!(
        "at {} ({tz}). Next: {}. Skipped when there's nothing to say.",
        times.join(" and "),
        when(next)
    )
}

enum ChannelError {
    Problem(String),
    Internal,
}
impl From<RetryLater> for ChannelError {
    fn from(_: RetryLater) -> Self {
        Self::Problem("Slack asked to wait. Try again in a minute.".into())
    }
}
impl From<sqlx::Error> for ChannelError {
    fn from(_: sqlx::Error) -> Self {
        Self::Internal
    }
}
impl From<super::client::SlackError> for ChannelError {
    fn from(_: super::client::SlackError) -> Self {
        Self::Internal
    }
}

async fn digest_channel(
    slack: &Slack,
    team: &str,
    user: &str,
    now: i64,
) -> Result<String, ChannelError> {
    let Some(token) = workspace_token(&slack.db, team, slack.config.master_key.as_deref()).await?
    else {
        return Err(ChannelError::Problem("no-token".into()));
    };
    let before: Option<String> = sqlx::query_scalar("SELECT channel_id FROM slack_digests WHERE team_id = ? AND kind = 'team' AND channel_id IS NOT NULL").bind(team).fetch_optional(&slack.db).await?;
    let mut channel = None;
    if let Some(before) = before {
        let info = slack_api(
            slack,
            &token,
            "conversations.info",
            &[("channel", before.clone())],
            0.0,
        )
        .await?;
        if info.ok
            && info.body["channel"]["is_private"] == true
            && info.body["channel"]["is_archived"] != true
        {
            channel = Some(before);
        }
    }
    if channel.is_none() {
        for attempt in 1..=NAME_ATTEMPTS {
            let name = if attempt == 1 {
                "gn-digest".into()
            } else {
                format!("gn-digest-{attempt}")
            };
            let made = slack_api(
                slack,
                &token,
                "conversations.create",
                &[("name", name), ("is_private", "true".into())],
                0.0,
            )
            .await?;
            if let Some(id) = made.body["channel"]["id"]
                .as_str()
                .filter(|id| made.ok && !id.is_empty())
            {
                sqlx::query("INSERT INTO slack_digests (team_id, kind, slack_user_id, channel_id, via, tz, times, created_at, updated_at)
             VALUES (?, 'team', '', ?, 'off', 'UTC', '[]', ?, ?)
             ON CONFLICT (team_id, kind, slack_user_id) DO UPDATE SET channel_id = excluded.channel_id,
               updated_at = excluded.updated_at").bind(team).bind(id).bind(now).bind(now).execute(&slack.db).await?;
                channel = Some(id.to_owned());
                break;
            }
            if made.error.as_deref() != Some("name_taken") || attempt == NAME_ATTEMPTS {
                return Err(ChannelError::Problem(
                    made.error.unwrap_or("bad_response".into()),
                ));
            }
        }
    }
    let channel = channel.ok_or_else(|| ChannelError::Problem("name_taken".into()))?;
    let invited = slack_api(
        slack,
        &token,
        "conversations.invite",
        &[("channel", channel.clone()), ("users", user.into())],
        0.0,
    )
    .await?;
    if !invited.ok && invited.error.as_deref() != Some("already_in_channel") {
        return Err(ChannelError::Problem(
            invited.error.unwrap_or("bad_response".into()),
        ));
    }
    if slack_api(
        slack,
        &token,
        "conversations.setPurpose",
        &[
            ("channel", channel.clone()),
            (
                "purpose",
                "GitNotify: the team digest of what needs attention".into(),
            ),
        ],
        0.0,
    )
    .await
    .is_err()
    {
        tracing::warn!(msg = "slack-digest", team, outcome = "purpose-failed");
    }
    Ok(channel)
}

#[derive(sqlx::FromRow)]
struct DigestRow {
    team_id: String,
    kind: String,
    slack_user_id: String,
    channel_id: Option<String>,
    via: String,
    tz: String,
    last_sent_at: Option<i64>,
}

fn drop_send(reason: impl Into<String>) -> SendResult {
    SendResult::Drop {
        status: 0,
        reason: reason.into(),
    }
}

async fn post_digest(
    slack: &Slack,
    token: &str,
    row: &DigestRow,
    digest: &Digest,
    slot: i64,
) -> Result<SendResult, RetryLater> {
    let mut channel = row.channel_id.clone();
    if row.kind == "person" {
        let opened = slack_api(
            slack,
            token,
            "conversations.open",
            &[("users", row.slack_user_id.clone())],
            0.0,
        )
        .await?;
        let dm = opened.body["channel"]["id"]
            .as_str()
            .filter(|id| !id.is_empty());
        if !opened.ok || dm.is_none() {
            return Ok(drop_send(opened.error.unwrap_or("no-channel".into())));
        }
        channel = dm.map(str::to_owned);
    }
    let message = render_slack_digest(digest, &row.tz, slot);
    let posted = slack_api(
        slack,
        token,
        "chat.postMessage",
        &[
            ("channel", channel.unwrap_or("null".into())),
            (
                "attachments",
                serde_json::to_string(&message.attachments).expect("Slack attachments serialize"),
            ),
            ("link_names", "false".into()),
            ("unfurl_links", "false".into()),
            ("unfurl_media", "false".into()),
        ],
        0.0,
    )
    .await?;
    Ok(if posted.ok {
        SendResult::Sent { status: 0 }
    } else {
        drop_send(posted.error.unwrap_or("bad_response".into()))
    })
}
