//! Discord digest cards.
use super::{
    message::{colours::*, *},
    render::{label, plural, since},
};
use crate::core::{
    digest::{Digest, DigestIncident, DigestPr},
    schedule::local_label,
};
fn section<T>(title: &str, items: &[T], line: impl Fn(&T) -> String) -> Option<String> {
    if items.is_empty() {
        return None;
    }
    let mut lines = vec![format!("**{title}**")];
    lines.extend(items.iter().take(8).map(|i| format!("• {}", line(i))));
    if items.len() > 8 {
        lines.push(format!("-# … and {} more", items.len() - 8));
    }
    Some(lines.join("\n"))
}
fn incident_line(i: &DigestIncident, now: i64) -> String {
    format!(
        "{} in {}{} · broken {} · {}{}",
        label(&i.kind, &i.scope, i.label.as_deref()),
        md(&i.repo, 200),
        i.owner
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|s| format!(" · owner {}", md(s, 200)))
            .unwrap_or_default(),
        since(i.opened_at, now),
        plural(i.failures, "failed run"),
        i.pr.filter(|n| *n != 0)
            .map(|n| format!(" · from #{n}"))
            .unwrap_or_default()
    )
}
fn fixed_line(i: &DigestIncident) -> String {
    format!(
        "{} in {}{}",
        label(&i.kind, &i.scope, i.label.as_deref()),
        md(&i.repo, 200),
        i.resolved_number
            .filter(|n| *n != 0)
            .map(|n| format!(" · fixed by run #{n}"))
            .unwrap_or_default()
    )
}
fn pr_line(p: &DigestPr, now: i64, who: &str) -> String {
    format!(
        "{} #{} {} · by {} · {who} {} · {}",
        md(&p.repo, 200),
        p.number,
        md(&p.title, 90),
        md(&p.author, 200),
        p.people
            .iter()
            .map(|p| md(p, 200))
            .collect::<Vec<_>>()
            .join(", "),
        since(p.since, now)
    )
}
pub fn render_digest(d: &Digest, tz: &str, slot: i64) -> DiscordMessage {
    let personal = d.reader.as_ref().is_some_and(|s| !s.is_empty());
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
        section("✅ Fixed since the last digest", &d.resolved, fixed_line),
    ]
    .into_iter()
    .flatten()
    .collect();
    message(&Card {
        accent: if !d.open.is_empty() {
            FAILURE
        } else if !d.reviews.is_empty() || !d.changes.is_empty() {
            WAITING
        } else {
            SUCCESS
        },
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
            "{tz} · {} changes it",
            if personal {
                "`/digest me`"
            } else {
                "`/digest channel`"
            }
        )),
        ..Default::default()
    })
}

// ── Schedules, commands and sends (p5-digest part 2) ───────────────────────────────────────────────────────

/// digest.ts:292 digestCommand's input: the server, the member, whether they may manage the server, the
/// subcommand, and its options as (name, string value) in the order Discord sent them (non-string values left out).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DigestCall {
    pub guild_id: String,
    pub user_id: String,
    pub manage: bool,
    pub sub: Option<String>,
    pub options: Vec<(String, String)>,
}

impl From<super::client::DiscordError> for crate::shared::digest::DigestFailed {
    fn from(_: super::client::DiscordError) -> Self {
        Self
    }
}

use std::sync::Arc;

use reqwest::Method;
use serde_json::{Value, json};
use sqlx::{Row, SqlitePool};

use super::{app::DiscordApp, client::Discord, rest, send, setup, store};
use crate::core::{
    digest::is_empty,
    schedule::{next_occurrence, parse_times, valid_time_zone},
};
use crate::runtime::{
    SendResult,
    queue::{DigestJob, Job, WorkError},
};
use crate::shared::{
    audit::audit,
    digest::{DAY, DigestFailed, DigestTable, digest_for_repos, queue_due_digests},
    email::{
        Email, PayloadKind, Platform, RELAY_REPO, RelayPayload, RelaySpace, RelayTable,
        explain_relay, relay_url_problem,
    },
};

impl From<rest::RestError> for DigestFailed {
    fn from(_: rest::RestError) -> Self {
        Self
    }
}
impl From<super::client::HttpError> for DigestFailed {
    fn from(_: super::client::HttpError) -> Self {
        Self
    }
}
impl From<setup::SetupError> for DigestFailed {
    fn from(_: setup::SetupError) -> Self {
        Self
    }
}

fn say(heading: &str, lines: Vec<String>, accent: u32) -> DiscordMessage {
    message(&Card {
        accent,
        heading: heading.into(),
        lines,
        ..Default::default()
    })
}
fn option<'a>(call: &'a DigestCall, name: &str) -> Option<&'a str> {
    call.options
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}
fn when(tz: &str, times: &[String], next: i64) -> String {
    format!(
        "at {} ({tz}). Next: {}, <t:{}:R>. Skipped when there's nothing to say.",
        times.join(" and "),
        local_label(next, tz).unwrap_or_default(),
        next.div_euclid(1000)
    )
}
fn space(guild: &str) -> RelaySpace {
    RelaySpace {
        table: RelayTable::Discord,
        id: guild.into(),
    }
}

struct Schedule<'a> {
    kind: &'a str,
    user: &'a str,
    channel: Option<&'a str>,
    via: &'a str,
    tz: &'a str,
    times: &'a [String],
}
async fn save(
    db: &SqlitePool,
    guild: &str,
    s: Schedule<'_>,
    now: i64,
) -> Result<i64, DigestFailed> {
    let next = next_occurrence(now, s.tz, s.times).ok_or(DigestFailed)?;
    sqlx::query("INSERT INTO discord_digests (guild_id, kind, discord_user_id, channel_id, via, tz, times, next_at, created_at, updated_at)
     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
     ON CONFLICT (guild_id, kind, discord_user_id) DO UPDATE SET channel_id = excluded.channel_id, via = excluded.via,
       tz = excluded.tz, times = excluded.times, next_at = excluded.next_at, updated_at = excluded.updated_at")
        .bind(guild).bind(s.kind).bind(if s.kind == "team" { "" } else { s.user })
        .bind(s.channel).bind(s.via).bind(s.tz).bind(serde_json::to_string(s.times)?)
        .bind(next).bind(now).bind(now).execute(db).await?;
    Ok(next)
}
fn bad_time(tz: &str, times: Option<&[String]>) -> Option<DiscordMessage> {
    if !valid_time_zone(tz) {
        Some(say(
            "Digest",
            vec![format!(
                "{} isn't a time zone. Pick one from the list, e.g. {}.",
                code(if tz.is_empty() { "?" } else { tz }, 100),
                code("Etc/GMT-5", 100)
            )],
            NEUTRAL,
        ))
    } else if times.is_none() {
        Some(say(
            "Digest",
            vec!["Times look like `09:00` or `09:00, 21:00` (up to 4, 24-hour clock).".into()],
            NEUTRAL,
        ))
    } else {
        None
    }
}

/// Every digest subcommand, returning a card made private by the interaction handler.
pub async fn digest_command(
    app: &DiscordApp,
    call: &DigestCall,
    now: i64,
) -> Result<DiscordMessage, DigestFailed> {
    let discord = &app.discord;
    let db = &discord.db;
    let guild = &call.guild_id;
    let user = &call.user_id;
    let actor = format!("discord:{user}");
    let tz = option(call, "timezone").unwrap_or("").trim();
    let times = parse_times(option(call, "times").unwrap_or("09:00"));
    match call.sub.as_deref() {
        Some("channel") => {
            if !call.manage {
                return Ok(say(
                    "Digest",
                    vec!["The team digest needs the **Manage Server** permission.".into()],
                    NEUTRAL,
                ));
            }
            if let Some(bad) = bad_time(tz, times.as_deref()) {
                return Ok(bad);
            }
            let times = times.as_deref().ok_or(DigestFailed)?;
            let picked = option(call, "channel").unwrap_or("");
            let channel = if picked.is_empty() {
                match digest_channel(discord, guild).await? {
                    Ok(id) => id,
                    Err(problem) => return Ok(say("Digest", vec![problem], NEUTRAL)),
                }
            } else {
                let ch = if (5..=20).contains(&picked.len())
                    && picked.bytes().all(|b| b.is_ascii_digit())
                {
                    Some(
                        rest::bot(discord, Method::GET, &format!("/channels/{picked}"), None)
                            .await?,
                    )
                } else {
                    None
                };
                if ch.as_ref().is_some_and(|ch| ch.status == 403) {
                    return Ok(say(
                        "Digest",
                        vec![format!(
                            "GitNotify can't see <#{picked}>: it's private and GitNotify isn't in it. Either add GitNotify to that channel (View Channel, Send Messages, Manage Webhooks), or run `/digest channel` **without** a channel and GitNotify makes its own private one."
                        )],
                        NEUTRAL,
                    ));
                }
                if !ch.as_ref().is_some_and(|ch| {
                    ch.ok
                        && ch.data.as_ref().is_some_and(|d| {
                            d.get("guild_id").and_then(Value::as_str) == Some(guild.as_str())
                                && d.get("type").and_then(Value::as_i64) == Some(0)
                        })
                }) {
                    return Ok(say(
                        "Digest",
                        vec!["That isn't a text channel in this server.".into()],
                        NEUTRAL,
                    ));
                }
                if !setup::is_private(ch.as_ref().and_then(|ch| ch.data.as_ref()), guild) {
                    return Ok(say("Digest", vec!["That channel is visible to everyone, and the digest includes private repositories' activity. Pick a private channel, or leave `channel` empty and GitNotify makes a private one.".into()], NEUTRAL));
                }
                picked.to_owned()
            };
            if let Err(e) = setup::ensure_webhook(discord, guild, &channel, now).await {
                let text = match &e {
                    setup::SetupError::Explained(s) => s.as_str(),
                    _ => "GitNotify hit an internal error.",
                };
                return Ok(say(
                    "Digest",
                    vec![format!(
                        "GitNotify couldn't set up posting there: {}",
                        md(text, 200)
                    )],
                    NEUTRAL,
                ));
            }
            let next = save(
                db,
                guild,
                Schedule {
                    kind: "team",
                    user,
                    channel: Some(&channel),
                    via: "channel",
                    tz,
                    times,
                },
                now,
            )
            .await?;
            audit(
                db,
                &actor,
                "digest.team",
                &format!("{guild}:{channel}"),
                now,
            )
            .await?;
            Ok(say(
                "Team digest on",
                vec![format!("In <#{channel}>, {}", when(tz, times, next))],
                SUCCESS,
            ))
        }
        Some("me") => {
            let Some(person) = store::person_by_discord(db, guild, user).await? else {
                return Ok(say("Digest", vec!["Link your GitHub account first with `/link`: your digest is about your work.".into()], NEUTRAL));
            };
            if let Some(bad) = bad_time(tz, times.as_deref()) {
                return Ok(bad);
            }
            let times = times.as_deref().ok_or(DigestFailed)?;
            let via = if option(call, "via") == Some("email") {
                "email"
            } else {
                "dm"
            };
            if via == "email" && app.email.built_in() {
                if app.email.built_in_address(&person.github_login).is_none() {
                    return Ok(say(
                        "Digest",
                        vec![format!(
                            "GitNotify has no email address for {}. Ask whoever runs this GitNotify to add you; until then, choose DM.",
                            md(&person.github_login, 200)
                        )],
                        NEUTRAL,
                    ));
                }
                let result = app
                    .email
                    .send_built_in(
                        &RelayPayload {
                            version: 1,
                            platform: Some(Platform::Discord),
                            kind: PayloadKind::Test,
                            reader: person.github_login,
                            tz: tz.into(),
                            slot: now,
                            digest: None,
                        },
                        Some(app.email.config.relay_test_timeout),
                    )
                    .await;
                if !matches!(result, SendResult::Sent { .. }) {
                    return Ok(say(
                        "Digest",
                        vec![
                            "The test email didn't go out. Try again in a minute, or choose DM."
                                .into(),
                        ],
                        FAILURE,
                    ));
                }
            } else if via == "email"
                && !app
                    .email
                    .load_relay(&space(guild))
                    .await?
                    .is_some_and(|r| r.status == "active")
            {
                return Ok(say("Digest", vec!["This server has no working email relay yet. An admin sets one up with `/digest email`; until then, choose DM.".into()], NEUTRAL));
            }
            let next = save(
                db,
                guild,
                Schedule {
                    kind: "person",
                    user,
                    channel: None,
                    via,
                    tz,
                    times,
                },
                now,
            )
            .await?;
            audit(db, &actor, "digest.person", &format!("{guild}:{via}"), now).await?;
            let delivery = if via == "email" {
                "By email, through this server's relay (to the address it has for your GitHub login)"
            } else {
                "By DM"
            };
            Ok(say("Your digest is on", vec![format!("{delivery}, {}", when(tz, times, next)), "-# It holds only what involves you: incidents you own, reviews asked of you, your PRs with changes requested.".into()], SUCCESS))
        }
        Some("email") => {
            if !call.manage {
                return Ok(say(
                    "Digest",
                    vec!["Email digests are set up by someone with **Manage Server**.".into()],
                    NEUTRAL,
                ));
            }
            if app.email.built_in() {
                return Ok(say("Digest", vec!["This server uses GitNotify's own email: no relay needed. People turn it on with `/digest me via: email`.".into()], NEUTRAL));
            }
            let url = option(call, "url").unwrap_or("").trim();
            if url.is_empty() {
                let secret = app.email.new_relay_secret(&space(guild), now, None).await?;
                audit(db, &actor, "digest.email.secret", guild, now).await?;
                return Ok(message(&Card {
                    accent: WAITING,
                    heading: "Email digests: your own relay".into(),
                    lines: vec![
                        "GitNotify doesn't send email itself: a small relay Worker in **your** Cloudflare account sends from **your** domain, only to the addresses **you** list.".into(),
                        "".into(),
                        "**1.** Deploy the relay (steps in its README). **2.** Set its `GITNOTIFY_SECRET` to this, shown only once:".into(),
                        format!("```\n{secret}\n```"),
                        "**3.** Run `/digest email url:` with the relay's address. GitNotify sends you a signed test email.".into(),
                        "-# A new secret replaces the old one: an existing relay stops until it has the new secret and passes the test.".into(),
                    ],
                    buttons: vec![Link { label: "The relay and its README".into(), url: RELAY_REPO.into() }],
                    ..Default::default()
                }));
            }
            if let Some(problem) = relay_url_problem(url) {
                return Ok(say("Digest", vec![problem.into()], NEUTRAL));
            }
            let Some(relay) = app.email.load_relay(&space(guild)).await? else {
                return Ok(say(
                    "Digest",
                    vec![
                        "Run `/digest email` without a URL first: it gives you the relay's secret."
                            .into(),
                    ],
                    NEUTRAL,
                ));
            };
            let Some(person) = store::person_by_discord(db, guild, user).await? else {
                return Ok(say("Digest", vec!["Link your GitHub account with `/link` first: the test email goes to your address on the relay.".into()], NEUTRAL));
            };
            let result = app
                .email
                .post_relay(
                    url,
                    &relay.secret,
                    &format!("test:{guild}:{now}"),
                    &RelayPayload {
                        version: 1,
                        platform: Some(Platform::Discord),
                        kind: PayloadKind::Test,
                        reader: person.github_login,
                        tz: "UTC".into(),
                        slot: now,
                        digest: None,
                    },
                    app.email.config.relay_test_timeout,
                )
                .await;
            let ok = result.status == 202;
            app.email
                .save_relay_test(&space(guild), url, ok, now)
                .await?;
            audit(
                db,
                &actor,
                if ok {
                    "digest.email.on"
                } else {
                    "digest.email.failed"
                },
                guild,
                now,
            )
            .await?;
            Ok(if ok {
                say("Email digests on", vec!["The relay answered and sent you a test email. People can now choose email with `/digest me via: email`.".into()], SUCCESS)
            } else {
                say(
                    "Email relay didn't work",
                    vec![
                        format!("The test failed: {}.", md(&explain_relay(&result), 300)),
                        "Fix that and run this again.".into(),
                    ],
                    FAILURE,
                )
            })
        }
        Some("off") => {
            let which = option(call, "which");
            if matches!(which, Some("team" | "email")) && !call.manage {
                return Ok(say(
                    "Digest",
                    vec!["That needs the **Manage Server** permission.".into()],
                    NEUTRAL,
                ));
            }
            if which == Some("email") {
                sqlx::query("DELETE FROM discord_email_relays WHERE guild_id = ?")
                    .bind(guild)
                    .execute(db)
                    .await?;
                let moved = sqlx::query("UPDATE discord_digests SET via = 'dm', updated_at = ? WHERE guild_id = ? AND via = 'email'").bind(now).bind(guild).execute(db).await?.rows_affected();
                audit(db, &actor, "digest.email.off", guild, now).await?;
                let suffix = if moved > 0 {
                    format!(" {} moved to DM.", plural(moved as i64, "person's digest"))
                } else {
                    String::new()
                };
                return Ok(say(
                    "Digest",
                    vec![format!(
                        "Email is off for this server and its secret is forgotten.{suffix}"
                    )],
                    NEUTRAL,
                ));
            }
            let team = which == Some("team");
            let moved = sqlx::query("UPDATE discord_digests SET via = 'off', updated_at = ? WHERE guild_id = ? AND kind = ? AND discord_user_id = ?")
                .bind(now).bind(guild).bind(if team { "team" } else { "person" }).bind(if team { "" } else { user }).execute(db).await?.rows_affected();
            Ok(say(
                "Digest",
                vec![
                    if moved > 0 {
                        "Off. Turn it on again any time."
                    } else {
                        "There was no digest to turn off."
                    }
                    .into(),
                ],
                NEUTRAL,
            ))
        }
        Some("preview") => {
            let person = store::person_by_discord(db, guild, user).await?;
            if person.is_none() && !call.manage {
                return Ok(say("Digest", vec!["Link your GitHub account first with `/link`: your digest is about your work.".into()], NEUTRAL));
            }
            let digest = digest_for(
                db,
                guild,
                person.as_ref().map(|p| p.github_login.as_str()),
                now - DAY,
                now,
            )
            .await?;
            if is_empty(&digest) {
                return Ok(say(
                    "Digest",
                    vec![
                        if person.is_some() {
                            "Nothing involves you right now, so your digest would be skipped."
                        } else {
                            "Nothing to report right now."
                        }
                        .into(),
                    ],
                    NEUTRAL,
                ));
            }
            let saved: Option<String> = sqlx::query_scalar("SELECT tz FROM discord_digests WHERE guild_id = ? AND kind = ? AND discord_user_id = ?")
                .bind(guild).bind(if person.is_some() { "person" } else { "team" }).bind(if person.is_some() { user } else { "" }).fetch_optional(db).await?;
            Ok(render_digest(
                &digest,
                saved.as_deref().unwrap_or("UTC"),
                now,
            ))
        }
        _ => Ok(say(
            "Digest",
            vec!["That isn't a digest command.".into()],
            NEUTRAL,
        )),
    }
}

async fn digest_channel(
    discord: &Discord,
    guild: &str,
) -> Result<Result<String, String>, DigestFailed> {
    let before: Option<String> = sqlx::query_scalar("SELECT channel_id FROM discord_digests WHERE guild_id = ? AND kind = 'team' AND channel_id IS NOT NULL").bind(guild).fetch_optional(&discord.db).await?;
    if let Some(id) = before {
        let ch = rest::bot(discord, Method::GET, &format!("/channels/{id}"), None).await?;
        if ch.ok
            && ch
                .data
                .as_ref()
                .and_then(|d| d.get("name"))
                .and_then(Value::as_str)
                == Some("gitnotify-digest")
        {
            return Ok(Ok(id));
        }
    }
    let rows: Vec<String> =
        sqlx::query_scalar("SELECT roles FROM discord_layouts WHERE guild_id = ?")
            .bind(guild)
            .fetch_all(&discord.db)
            .await?;
    let mut roles = Vec::new();
    for row in rows {
        for role in serde_json::from_str::<Vec<String>>(&row)? {
            if !roles.contains(&role) {
                roles.push(role);
            }
        }
    }
    let body = json!({"name": "gitnotify-digest", "type": 0, "topic": "GitNotify: the team digest of what needs attention", "permission_overwrites": setup::overwrites(guild, discord.config.application_id.as_deref().unwrap_or(""), &roles)});
    let r = rest::bot(
        discord,
        Method::POST,
        &format!("/guilds/{guild}/channels"),
        Some(&body),
    )
    .await?;
    if r.ok
        && let Some(id) = r
            .data
            .as_ref()
            .and_then(|d| d.get("id"))
            .and_then(Value::as_str)
    {
        return Ok(Ok(id.into()));
    }
    Ok(Err(if r.status == 403 {
        "GitNotify needs **Manage Channels** to make its digest channel. Re-invite it with the setup permissions, or pick a private channel it's in.".into()
    } else {
        format!(
            "Discord answered {} while creating the digest channel.",
            r.status
        )
    }))
}

/// The server's routed, unpaused repositories.
pub async fn digest_for(
    db: &SqlitePool,
    guild_id: &str,
    reader: Option<&str>,
    since: i64,
    now: i64,
) -> Result<Digest, crate::core::store::StoreError> {
    let repos = sqlx::query_scalar(
        "SELECT DISTINCT repo_id FROM discord_routes WHERE guild_id = ? AND paused = 0",
    )
    .bind(guild_id)
    .fetch_all(db)
    .await?;
    digest_for_repos(db, &repos, reader, since, now).await
}

/// One scheduled send, claimed after any permanent outcome.
pub async fn deliver_digest(
    discord: &Discord,
    email: &Email,
    job: &DigestJob,
) -> Result<SendResult, DigestFailed> {
    let now = discord.clock.now_ms();
    let db = &discord.db;
    let Some(row) = sqlx::query("SELECT * FROM discord_digests WHERE id = ?")
        .bind(job.id)
        .fetch_optional(db)
        .await?
    else {
        return Ok(drop_digest("no-digest"));
    };
    let via: String = row.try_get("via")?;
    if via == "off" {
        return Ok(drop_digest("no-digest"));
    }
    let guild: String = row.try_get("guild_id")?;
    let kind: String = row.try_get("kind")?;
    let channel: Option<String> = row.try_get("channel_id")?;
    let user: String = row.try_get("discord_user_id")?;
    let tz: String = row.try_get("tz")?;
    let target = if kind == "team" {
        format!("channel:{}", channel.as_deref().unwrap_or("null"))
    } else {
        format!("{via}:{user}")
    };
    if sqlx::query("SELECT 1 FROM sends WHERE delivery_id = ? AND target = ?")
        .bind(&job.tag.delivery_id)
        .bind(&target)
        .fetch_optional(db)
        .await?
        .is_some()
    {
        tracing::info!(
            msg = "digest",
            digest = job.id,
            slot = job.slot,
            outcome = "already-sent"
        );
        return Ok(SendResult::Sent { status: 0 });
    }
    let status: Option<String> =
        sqlx::query_scalar("SELECT status FROM discord_guilds WHERE guild_id = ?")
            .bind(&guild)
            .fetch_optional(db)
            .await?;
    if status.as_deref() == Some("removed") {
        return Ok(drop_digest("guild-removed"));
    }
    let reader = if kind == "person" {
        let Some(person) = store::person_by_discord(db, &guild, &user).await? else {
            sqlx::query("DELETE FROM discord_digests WHERE id = ?")
                .bind(job.id)
                .execute(db)
                .await?;
            return Ok(drop_digest("not-linked"));
        };
        Some(person.github_login)
    } else {
        None
    };
    let last: Option<i64> = row.try_get("last_sent_at")?;
    let digest = digest_for(
        db,
        &guild,
        reader.as_deref(),
        last.unwrap_or(job.slot - DAY),
        job.slot,
    )
    .await?;
    let result = if is_empty(&digest) {
        tracing::info!(msg = "digest", digest = job.id, slot = job.slot, guild = %guild, kind = %kind, outcome = "empty");
        SendResult::Sent { status: 0 }
    } else {
        let body = render_digest(&digest, &tz, job.slot);
        let result = if kind == "team" {
            let channel = channel.as_deref().ok_or(DigestFailed)?;
            let mut url =
                store::webhook_url(db, discord.config.master_key.as_deref(), &guild, channel)
                    .await?;
            if url.is_none() {
                setup::ensure_webhook(discord, &guild, channel, now).await?;
                url = store::webhook_url(db, discord.config.master_key.as_deref(), &guild, channel)
                    .await?;
            }
            if let Some(url) = url {
                send::post_webhook(&discord.http, &url, &body).await?.result
            } else {
                drop_digest("no-webhook")
            }
        } else if via == "email" {
            email
                .send_email_digest(
                    &space(&guild),
                    &job.tag.delivery_id,
                    &RelayPayload {
                        version: 1,
                        platform: Some(Platform::Discord),
                        kind: PayloadKind::Digest,
                        reader: reader.ok_or(DigestFailed)?,
                        tz,
                        slot: job.slot,
                        digest: Some(digest),
                    },
                )
                .await?
        } else {
            send::send_dm(
                &discord.http,
                &discord.config.api_base,
                discord.config.bot_token.as_deref(),
                &user,
                &body,
            )
            .await?
        };
        let (outcome, status) = match &result {
            SendResult::Sent { status } => ("sent", *status),
            SendResult::Drop { status, .. } => ("drop", *status),
            SendResult::Retry { status, .. } => ("retry", *status),
        };
        tracing::info!(msg = "digest", digest = job.id, slot = job.slot, guild = %guild, kind = %kind, outcome, status);
        result
    };
    if matches!(result, SendResult::Retry { .. }) {
        return Ok(result);
    }
    let mut tx = db.begin_with("BEGIN IMMEDIATE").await?;
    sqlx::query(
        "INSERT INTO sends (delivery_id, target, sent_at) VALUES (?, ?, ?) ON CONFLICT DO NOTHING",
    )
    .bind(&job.tag.delivery_id)
    .bind(target)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE discord_digests SET last_sent_at = ? WHERE id = ?")
        .bind(job.slot)
        .bind(job.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(result)
}
fn drop_digest(reason: &str) -> SendResult {
    SendResult::Drop {
        status: 0,
        reason: reason.into(),
    }
}

/// Register Discord's quarter-hour scheduling and digest delivery jobs.
pub fn with_digests(
    mut integrations: crate::server::Integrations,
    discord: Discord,
    email: Email,
) -> crate::server::Integrations {
    let scheduled = discord.clone();
    integrations.quarter.push(Arc::new(move |queue, _| {
        let discord = scheduled.clone();
        Box::pin(async move {
            match queue_due_digests(
                &discord.db,
                &queue,
                DigestTable::Discord,
                discord.clock.now_ms(),
            )
            .await
            {
                Ok(queued) => tracing::info!(msg = "digests", outcome = "queued", queued),
                Err(_) => tracing::error!(msg = "digests", outcome = "error"),
            }
        })
    }));
    let previous = integrations.work;
    integrations.work = Arc::new(move |job| {
        let discord = discord.clone();
        let email = email.clone();
        let previous = previous.clone();
        Box::pin(async move {
            if let Job::Digest(job) = job {
                match deliver_digest(&discord, &email, &job)
                    .await
                    .map_err(|_| WorkError::Failed)?
                {
                    SendResult::Retry {
                        after: Some(after), ..
                    } => Err(WorkError::RetryLater(after)),
                    SendResult::Retry { after: None, .. } => Err(WorkError::Failed),
                    _ => Ok(()),
                }
            } else {
                previous(job).await
            }
        })
    });
    integrations
}
