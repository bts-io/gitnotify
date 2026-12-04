//! GitNotify's slash commands (cloud/src/discord/commands.ts): the definitions the admin API registers, and the
//! handlers. Every reply is private (ephemeral) and scoped to the server it was run in.

use super::message::{Action, Card, Link, colours::*, md, message};
use super::{rest, setup, store};
use crate::runtime::queue::{Job, RepairJob, Tag};
use crate::shared::audit::audit;
use crate::shared::link::{Platform, Purpose, create_link_session};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::Row;
use sqlx::SqlitePool;

use super::app::DiscordApp;
use super::client::{Discord, DiscordError, HttpError};
use super::message::DiscordMessage;
use crate::core::store::StoreError;
use crate::shared::connect::Links;

/// commands.ts:14.
pub const MANAGE_GUILD: u128 = 1 << 5;

/// commands.ts:20 COMMANDS, as the JSON array `PUT /applications/{app}/commands` takes.
pub fn commands() -> Value {
    json!([
      {
        "name": "gitnotify",
        "description": "GitNotify in this server",
        "type": 1,
        "contexts": [0], "integration_types": [0],
        "options": [
          {
            "type": 1,
            "name": "status",
            "description": "What this server follows, who is linked, and the bot's permissions (Manage Server)",
          },
          { "type": 1, "name": "help", "description": "What GitNotify does and how to use it" },
          {
            "type": 1,
            "name": "repair",
            "description": "Recreate or put back channels and webhooks GitNotify set up (Manage Server)",
          },
          {
            "type": 1,
            "name": "access",
            "description": "Change which roles can see the channels GitNotify set up (Manage Server)",
          },
          {
            "type": 1,
            "name": "people",
            "description": "Who is linked in this server and how each is notified (Manage Server)",
          },
        ],
      },
      {
        "name": "setup",
        "description": "Create private channels for connected repositories (Manage Server)",
        "type": 1,
        "contexts": [0], "integration_types": [0],
        "default_member_permissions": "32",
      },
      {
        "name": "github",
        "description": "Connect GitHub to this server",
        "type": 1,
        "contexts": [0], "integration_types": [0],
        "default_member_permissions": "32",
        "options": [
          {
            "type": 1,
            "name": "connect",
            "description": "Sign in to GitHub and choose repositories you administer (Manage Server)",
          },
        ],
      },
      {
        "name": "link",
        "description": "Link your GitHub account in this server (sign in with GitHub)",
        "type": 1,
        "contexts": [0], "integration_types": [0],
      },
      {
        "name": "notify",
        "description": "How GitNotify reaches you in this server",
        "type": 1,
        "contexts": [0], "integration_types": [0],
        "options": [
          {
            "type": 3,
            "name": "how",
            "description": "A mention in the repository's channel, a DM, or nothing",
            "required": true,
            "choices": [
              { "name": "mention me in the channel", "value": "mention" },
              { "name": "DM me", "value": "dm" },
              { "name": "don't notify me", "value": "off" },
            ],
          },
        ],
      },
      {
        "name": "digest",
        "description": "A scheduled summary of what needs attention",
        "type": 1,
        "contexts": [0], "integration_types": [0],
        "options": [
          {
            "type": 1,
            "name": "channel",
            "description": "The team digest, in a private channel (Manage Server)",
            "options": [
              { "type": 3, "name": "timezone", "description": "e.g. Etc/GMT-5", "required": true, "autocomplete": true },
              { "type": 3, "name": "times", "description": "Local times, e.g. 09:00, 21:00 (default 09:00)" },
              {
                "type": 7,
                "name": "channel",
                "description": "A private channel GitNotify is in (leave empty: GitNotify makes its own)",
                "channel_types": [0],
              },
            ],
          },
          {
            "type": 1,
            "name": "me",
            "description": "Your own digest, by DM or email: only what involves you",
            "options": [
              { "type": 3, "name": "timezone", "description": "e.g. Etc/GMT-5", "required": true, "autocomplete": true },
              { "type": 3, "name": "times", "description": "Local times, e.g. 09:00, 21:00 (default 09:00)" },
              {
                "type": 3,
                "name": "via",
                "description": "DM (default), or email through this server's relay",
                "choices": [
                  { "name": "DM", "value": "dm" },
                  { "name": "email", "value": "email" },
                ],
              },
            ],
          },
          {
            "type": 1,
            "name": "off",
            "description": "Stop a digest",
            "options": [
              {
                "type": 3,
                "name": "which",
                "description": "Which digest",
                "required": true,
                "choices": [
                  { "name": "my digest", "value": "me" },
                  { "name": "the team digest (Manage Server)", "value": "team" },
                  { "name": "email for this server (Manage Server)", "value": "email" },
                ],
              },
            ],
          },
          {
            "type": 1,
            "name": "email",
            "description": "Email digests through your own relay (Manage Server)",
            "options": [{ "type": 3, "name": "url", "description": "The relay's address, once it's deployed" }],
          },
          { "type": 1, "name": "preview", "description": "Your digest right now, privately" },
        ],
      },
      {
        "name": "forget-me",
        "description": "Remove your GitNotify link and notification records in this server",
        "type": 1,
        "contexts": [0], "integration_types": [0],
      },
    ])
}

/// commands.ts:183 permissionNames: the names of the bits GitNotify cares about that `bits` holds.
pub fn permission_names(bits: Option<&str>) -> Vec<&'static str> {
    let Some(v) = permission_bits(bits) else {
        return vec![];
    };
    [
        ("Administrator", 8),
        ("Manage Channels", 1 << 4),
        ("Manage Roles", 1 << 28),
        ("Manage Webhooks", 1 << 29),
        ("View Channel", 1 << 10),
        ("Send Messages", 1 << 11),
        ("Embed Links", 1 << 14),
        ("Read Message History", 1 << 16),
    ]
    .into_iter()
    .filter(|(_, bit)| v & bit != 0)
    .map(|(name, _)| name)
    .collect()
}

/// commands.ts:193 canManage: Manage Server or Administrator.
pub fn can_manage(bits: Option<&str>) -> bool {
    permission_bits(bits).is_some_and(|v| {
        v & MANAGE_GUILD == MANAGE_GUILD || v & rest::ADMINISTRATOR == rest::ADMINISTRATOR
    })
}

/// commands.ts:226 handleCommand: the interaction response for a slash command (type 4, or 5 for `/gitnotify
/// repair`). `now` is read once by the endpoint.
pub async fn handle_command(
    app: &DiscordApp,
    links: &Links,
    interaction: &Value,
    now: i64,
) -> Result<Value, DiscordError> {
    let i = interaction;
    let (Some(guild), Some(user)) = (s(i, &["guild_id"]), s(i, &["member", "user", "id"])) else {
        return Ok(reply(&notice("GitNotify commands work inside a server.")));
    };
    let name = s(i, &["data", "name"]).unwrap_or("");
    let sub = i["data"]["options"][0]["name"].as_str().unwrap_or("");
    let perms = s(i, &["member", "permissions"]);
    let app_perms = s(i, &["app_permissions"]);
    let db = &app.discord.db;
    if name == "gitnotify" && sub == "help" {
        return Ok(reply(&help()));
    }
    if name == "gitnotify" && sub == "status" {
        return Ok(reply(&if can_manage(perms) {
            status_with_email(db, guild, user, app_perms, app.email.built_in()).await?
        } else {
            notice("`/gitnotify status` needs the **Manage Server** permission.")
        }));
    }
    if (matches!(name, "setup" | "link")
        || name == "github" && sub == "connect"
        || name == "gitnotify" && sub == "access")
        && app.too_fast(name, guild, user, now)
    {
        return Ok(reply(&notice(
            "That's a lot of requests in a short time. Give it a minute and try again.",
        )));
    }
    let protected = match (name, sub) {
        ("setup", _) => Some("/setup"),
        ("gitnotify", "access") => Some("/gitnotify access"),
        ("gitnotify", "repair") => Some("/gitnotify repair"),
        ("github", "connect") => Some("/github connect"),
        _ => None,
    };
    if let Some(cmd) = protected.filter(|_| !can_manage(perms)) {
        return Ok(reply(&notice(&format!(
            "`{cmd}` needs the **Manage Server** permission."
        ))));
    }
    if name == "setup" {
        return setup::start_setup(&app.discord, guild, user, app_perms, now).await;
    }
    if name == "gitnotify" && sub == "access" {
        return setup::start_access(&app.discord, guild, user, app_perms, now).await;
    }
    if name == "gitnotify" && sub == "repair" {
        let Some(token) = s(i, &["token"]) else {
            return Ok(reply(&notice(
                "Discord didn't send a reply token; try again.",
            )));
        };
        app.queue
            .send(&Job::Repair(RepairJob {
                guild_id: guild.into(),
                user_id: user.into(),
                token: Some(token.into()),
                tag: Tag {
                    delivery_id: format!("repair:{guild}"),
                    event: "repair".into(),
                    repo: "-".into(),
                },
            }))
            .await?;
        return Ok(json!({"type":5,"data":{"flags":64}}));
    }
    if name == "github" && sub == "connect" || name == "link" {
        let Some(public) = app.public_url.as_ref().filter(|_| links.configured) else {
            return Ok(reply(&notice(
                "GitHub sign-in isn't configured on this GitNotify yet.",
            )));
        };
        let connect = name == "github";
        let nonce = create_link_session(
            db,
            Platform::Discord,
            guild,
            user,
            if connect {
                Purpose::Connect
            } else {
                Purpose::Link
            },
            now,
        )
        .await?;
        if connect {
            audit(db, &format!("discord:{user}"), "connect.start", guild, now).await?;
        }
        return Ok(reply(&message(&Card {
            accent: WAITING,
            heading: if connect {
                "Connect GitHub"
            } else {
                "Link your GitHub account"
            }
            .into(),
            lines: if connect {
                vec!["Sign in to GitHub and choose repositories. Only repositories **you administer** and GitNotify is installed on are offered.".into(), "-# The link works once, for 10 minutes, only for you, only for this server. Nothing is shared in the channel.".into()]
            } else {
                vec!["Sign in with GitHub so GitNotify knows which pull requests, reviews and incidents are yours in this server.".into(),"-# The link works once, for 10 minutes, only for you. GitNotify reads your GitHub id and login, nothing else, and revokes the token straight away.".into()]
            },
            buttons: vec![Link {
                label: "Sign in with GitHub".into(),
                url: format!("{public}{}", Platform::Discord.connect_path(&nonce)),
            }],
            ..Default::default()
        })));
    }
    if name == "notify" {
        let how = i["data"]["options"][0]["value"].as_str().unwrap_or("");
        let notify = match how {
            "dm" => store::Notify::Dm,
            "mention" => store::Notify::Mention,
            "off" => store::Notify::Off,
            _ => return Ok(reply(&notice("Pick how you'd like to be notified."))),
        };
        if !store::set_notify(db, guild, user, notify).await? {
            return Ok(reply(&notice(
                "You aren't linked in this server yet. Run `/link` first.",
            )));
        }
        audit(
            db,
            &format!("discord:{user}"),
            "person.notify",
            &format!("{guild}:{how}"),
            now,
        )
        .await?;
        return Ok(reply(&notice(match notify {
            store::Notify::Dm => {
                "Done: GitNotify will **DM you** about your reviews and incidents in this server."
            }
            store::Notify::Mention => {
                "Done: GitNotify will **mention you** in the repository's channel about your reviews and incidents."
            }
            store::Notify::Off => {
                "Done: GitNotify **won't notify you** in this server. The cards still update in the channels."
            }
        })));
    }
    if name == "gitnotify" && sub == "people" {
        if !can_manage(perms) {
            return Ok(reply(&notice(
                "`/gitnotify people` needs the **Manage Server** permission.",
            )));
        }
        let people = store::people_in(db, guild).await?;
        let lines = if people.is_empty() {
            vec!["Nobody yet. Anyone can run `/link`.".into()]
        } else {
            people
                .iter()
                .map(|p| {
                    format!(
                        "• <@{}> → {} · {}",
                        p.discord_user_id,
                        md(&p.github_login, 200),
                        notify_name(p.notify)
                    )
                })
                .collect()
        };
        return Ok(reply(&message(&Card {
            accent: NEUTRAL,
            heading: "People linked in this server".into(),
            lines,
            ..Default::default()
        })));
    }
    if name == "digest" {
        let options = i["data"]["options"][0]["options"]
            .as_array()
            .map(|options| {
                options
                    .iter()
                    .filter_map(|o| {
                        Some((
                            o["name"].as_str()?.to_owned(),
                            o["value"].as_str()?.to_owned(),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let body = super::digest::digest_command(
            app,
            &super::digest::DigestCall {
                guild_id: guild.into(),
                user_id: user.into(),
                manage: can_manage(perms),
                sub: i["data"]["options"][0]["name"].as_str().map(str::to_owned),
                options,
            },
            now,
        )
        .await
        .map_err(|_| DiscordError::Http(HttpError))?;
        return Ok(reply(&body));
    }
    if name == "forget-me" {
        return Ok(reply(&message(&Card{accent:WAITING,heading:"Forget you in this server?".into(),lines:vec!["This removes your GitNotify link here and your notification records. GitNotify won't notify you here until you `/link` again.".into()],actions:vec![Action{label:"Yes, forget me".into(),custom_id:format!("forget:yes:{user}"),primary:true},Action{label:"Cancel".into(),custom_id:format!("forget:no:{user}"),primary:false}],..Default::default()})));
    }
    Ok(reply(&notice("That command isn't recognised.")))
}

/// commands.ts:374 reply: `{type: 4, data: {...body, flags: body.flags | 64}}`.
pub fn reply(body: &DiscordMessage) -> Value {
    let mut data = serde_json::to_value(body).expect("message serializes");
    data["flags"] = json!(body.flags as u64 | super::interactions::EPHEMERAL);
    json!({"type":4,"data":data})
}

/// commands.ts:378 notice: a neutral card headed `GitNotify` with one line.
pub fn notice(text: &str) -> DiscordMessage {
    message(&Card {
        accent: NEUTRAL,
        heading: "GitNotify".into(),
        lines: vec![text.into()],
        ..Default::default()
    })
}

/// commands.ts:382 help.
pub fn help() -> DiscordMessage {
    message(&Card{accent:NEUTRAL,heading:"GitNotify".into(),lines:vec!["Live cards for pull requests, CI and deploys, edited in place instead of a stream of messages. CI or deploy breakages get an **owner** (whoever merged the change), with buttons to take or hand them over.",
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
      "",].into_iter().map(str::to_owned).collect(),..Default::default()})
}

/// commands.ts:405 status.
pub async fn status(
    db: &SqlitePool,
    guild_id: &str,
    user_id: &str,
    app_permissions: Option<&str>,
) -> Result<DiscordMessage, StoreError> {
    status_with_email(db, guild_id, user_id, app_permissions, false).await
}

async fn status_with_email(
    db: &SqlitePool,
    guild_id: &str,
    user_id: &str,
    app_permissions: Option<&str>,
    built_in_email: bool,
) -> Result<DiscordMessage, StoreError> {
    let rows = sqlx::query("SELECT s.full_name, r.kind, r.channel_id, r.paused, r.needs_repair FROM discord_routes r LEFT JOIN repo_settings s ON s.repo_id = r.repo_id WHERE r.guild_id = ? ORDER BY s.full_name, r.kind").bind(guild_id).fetch_all(db).await?;
    let mut groups: Vec<(String, Vec<String>)> = vec![];
    for r in rows {
        let name = r
            .try_get::<Option<String>, _>("full_name")?
            .unwrap_or_else(|| "?".into());
        let suffix = if r.try_get::<i64, _>("needs_repair")? != 0 {
            " ⚠️ needs `/gitnotify repair`"
        } else if r.try_get::<i64, _>("paused")? != 0 {
            " ⏸️ paused (GitHub access suspended)"
        } else {
            ""
        };
        let entry = format!(
            "{} <#{}>{suffix}",
            r.try_get::<String, _>("kind")?,
            r.try_get::<String, _>("channel_id")?
        );
        if let Some((_, entries)) = groups.iter_mut().find(|(n, _)| n == &name) {
            entries.push(entry);
        } else {
            groups.push((name, vec![entry]));
        }
    }
    let people = store::people_in(db, guild_id).await?;
    let me = people.iter().find(|p| p.discord_user_id == user_id);
    let pending: Vec<_> = store::connected_repos(db, guild_id)
        .await?
        .into_iter()
        .filter(|r| !r.routed)
        .collect();
    let team = sqlx::query("SELECT channel_id, tz, times FROM discord_digests WHERE guild_id = ? AND kind = 'team' AND via != 'off'").bind(guild_id).fetch_optional(db).await?;
    let (personal,): (i64,) = sqlx::query_as("SELECT count(*) n FROM discord_digests WHERE guild_id = ? AND kind = 'person' AND via != 'off'").bind(guild_id).fetch_one(db).await?;
    let relay: Option<(String,)> =
        sqlx::query_as("SELECT status FROM discord_email_relays WHERE guild_id = ?")
            .bind(guild_id)
            .fetch_optional(db)
            .await?;
    let mut lines = vec![if !groups.is_empty() {
        format!(
            "**Follows {} {}**",
            groups.len(),
            if groups.len() == 1 {
                "repository"
            } else {
                "repositories"
            }
        )
    } else if !pending.is_empty() {
        "**Follows nothing yet.** Run `/setup` to create channels for the connected repositories below.".into()
    } else {
        "**Follows nothing yet.** Run `/github connect`, then `/setup`.".into()
    }];
    for (repo, entries) in groups {
        lines.push(format!("• {}: {}", md(&repo, 200), entries.join(" · ")));
    }
    if !pending.is_empty() {
        lines.extend([
            "".into(),
            "**Connected, not set up yet** (run `/setup`)".into(),
        ]);
        lines.extend(
            pending
                .iter()
                .map(|p| format!("• {}", md(&p.full_name, 200))),
        );
    }
    lines.push("".into());
    lines.push(format!(
        "**People linked:** {}{}",
        people.len(),
        me.map(|p| format!(
            " (including you, as {}, notified by {})",
            md(&p.github_login, 200),
            notify_name(p.notify)
        ))
        .unwrap_or_else(|| " (you aren't linked: `/link`)".into())
    ));
    let team = if let Some(t) = team {
        let times: Vec<String> =
            serde_json::from_str(&t.try_get::<String, _>("times")?).map_err(StoreError::Json)?;
        format!(
            "team digest in <#{}> at {} ({})",
            t.try_get::<Option<String>, _>("channel_id")?
                .unwrap_or_else(|| "null".into()),
            times.join(", "),
            t.try_get::<String, _>("tz")?
        )
    } else {
        "no team digest (`/digest channel`)".into()
    };
    let relay = if built_in_email {
        "built in".into()
    } else {
        relay
            .map(|(s,)| match s.as_str() {
                "active" => "on".into(),
                "pending" => "set up, not tested yet (`/digest email url:`)".into(),
                "paused" => {
                    "⏸️ paused after failures (test it again with `/digest email url:`)".into()
                }
                _ => s,
            })
            .unwrap_or_else(|| "off (`/digest email`)".into())
    };
    lines.push(format!(
        "**Digests:** {team} · {personal} personal · email {relay}"
    ));
    let names = permission_names(app_permissions);
    lines.push(format!(
        "**Bot permissions here:** {}",
        if names.is_empty() {
            "none (it only posts through webhooks and DMs)".into()
        } else {
            names.join(", ")
        }
    ));
    Ok(message(&Card {
        accent: NEUTRAL,
        heading: "GitNotify status".into(),
        lines,
        ..Default::default()
    }))
}

/// commands.ts:475 forgetMe: removes the caller's link here, their DM ledger rows and their personal digest.
pub async fn forget_me(
    db: &SqlitePool,
    guild_id: &str,
    user_id: &str,
    now: i64,
) -> Result<DiscordMessage, StoreError> {
    let linked =
        sqlx::query("DELETE FROM discord_people WHERE guild_id = ? AND discord_user_id = ?")
            .bind(guild_id)
            .bind(user_id)
            .execute(db)
            .await?
            .rows_affected();
    let ledger = sqlx::query("DELETE FROM sends WHERE target = ?")
        .bind(format!("dm:{user_id}"))
        .execute(db)
        .await?
        .rows_affected();
    sqlx::query("DELETE FROM discord_digests WHERE guild_id = ? AND kind = 'person' AND discord_user_id = ?").bind(guild_id).bind(user_id).execute(db).await?;
    audit(
        db,
        &format!("discord:{user_id}"),
        "person.forget",
        guild_id,
        now,
    )
    .await?;
    Ok(if linked + ledger > 0 {
        notice(&format!(
            "Done: your GitNotify link in this server{} and {ledger} notification record(s) are gone. GitNotify won't notify you here unless you link again.",
            if linked == 0 { " (none existed)" } else { "" }
        ))
    } else {
        notice(
            "Nothing to forget: GitNotify holds no link or notification records for you in this server.",
        )
    })
}

/// commands.ts:495 registerCommands' result: `{status}` or `{status, names}`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Registered {
    pub status: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub names: Option<Vec<String>>,
}

/// commands.ts:495 registerCommands: overwrites the global command set with the bot token.
pub async fn register_commands(discord: &Discord) -> Result<Registered, HttpError> {
    let res = discord
        .http
        .put(format!(
            "{}/applications/{}/commands",
            discord.config.api_base,
            discord.config.application_id.as_deref().unwrap_or("")
        ))
        .header(
            "authorization",
            format!("Bot {}", discord.config.bot_token.as_deref().unwrap_or("")),
        )
        .header("content-type", "application/json")
        .body(serde_json::to_vec(&commands()).expect("commands serialize"))
        .send()
        .await?;
    let status = res.status().as_u16();
    if !res.status().is_success() {
        return Ok(Registered {
            status,
            names: None,
        });
    }
    let data = res.json::<Value>().await?;
    let names = data
        .as_array()
        .ok_or(HttpError)?
        .iter()
        .filter_map(|v| v["name"].as_str().map(str::to_owned))
        .collect();
    Ok(Registered {
        status,
        names: Some(names),
    })
}

fn s<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut v = v;
    for k in path {
        v = v.get(*k)?;
    }
    v.as_str().filter(|s| !s.is_empty())
}
fn permission_bits(bits: Option<&str>) -> Option<u128> {
    let t = bits.unwrap_or("0").trim();
    if t.is_empty() {
        Some(0)
    } else {
        t.parse().ok()
    }
}
fn notify_name(n: store::Notify) -> &'static str {
    if n == store::Notify::Dm {
        "DM"
    } else {
        n.as_str()
    }
}
