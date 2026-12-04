//! Signed slash commands with workspace authorization and queued setup and repair.
use axum::{
    Json,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use sqlx::Row;

use super::{
    app::SlackApp,
    gate::{Gate, may_manage},
    people::{self, Notify},
    store,
    text::{SUBCOMMANDS, mrkdwn, parse_command},
};
use crate::{
    core::store::StoreError,
    runtime::queue::{Job, SlackWorkJob, Tag},
    shared::{
        audit::audit,
        connect::Links,
        link::{Platform, Purpose, create_link_session},
    },
    verify::slack::verify_slack_request,
};

pub const MAX_BODY: usize = 64 * 1024;

pub fn help() -> String {
    let what = [
        "sign in to GitHub and connect repositories you administer",
        "create the private channels for connected repositories",
        "what GitNotify follows in this workspace",
        "recreate anything GitNotify set up that was deleted or moved",
        "link your GitHub account here",
        "choose how you are notified: mention, DM or off",
        "a team digest in a private channel, or yours by DM",
        "remove your link and notification records here",
        "this list",
    ];
    let mut lines = vec!["*GitNotify*".to_owned(), "Live cards for pull requests, CI and deploys, edited in place instead of a stream of messages.".to_owned(), String::new()];
    lines.extend(
        SUBCOMMANDS
            .iter()
            .zip(what)
            .map(|(s, w)| format!("`/gitnotify {s}`: {w}")),
    );
    lines.join("\n")
}

pub async fn handle_command(
    app: &SlackApp,
    links: &Links,
    headers: &HeaderMap,
    body: &[u8],
) -> Response {
    let now = app.slack.clock.now_ms();
    let Some(secret) = &app.signing_secret else {
        return json_error(StatusCode::SERVICE_UNAVAILABLE, "not configured");
    };
    if verify_slack_request(
        secret,
        header(headers, "x-slack-signature"),
        header(headers, "x-slack-request-timestamp"),
        body,
        now,
    )
    .is_err()
    {
        tracing::warn!(msg = "slack-command", outcome = "bad-signature");
        return json_error(StatusCode::UNAUTHORIZED, "invalid request signature");
    }
    let form: Vec<(String, String)> = url::form_urlencoded::parse(body).into_owned().collect();
    if first(&form, "ssl_check") == Some("1") {
        return StatusCode::OK.into_response();
    }
    let team = first(&form, "team_id").unwrap_or("");
    let user = first(&form, "user_id").unwrap_or("");
    let (sub, args) = parse_command(first(&form, "text"));
    let result: Result<_, CommandError> = async {
        let mut blocks = None;
        let mut attachments = None;
        let text = match sub {
            "help" => help(),
            "status" | "connect" | "setup" | "repair" => {
                if matches!(sub,"connect"|"setup") && app.too_fast(sub,team,user,now) { slow().into() }
                else { match may_manage(&app.slack,team,user).await? {
                    Gate::NotInstalled => install_hint(app),
                    Gate::NotAllowed => format!("`/gitnotify {sub}` needs a Slack workspace admin or owner, or the person who installed GitNotify."),
                    Gate::Unknown => "GitNotify couldn't check your Slack role just now. Try again in a minute.".into(),
                    Gate::Ok => match sub {
                        "status" => status(app,team,user).await?,
                        "connect" => connect(app,links,team,user,now).await?,
                        _ => start_work(app,sub,team,user,first(&form,"response_url").unwrap_or("")).await?,
                    }
                }}
            },
            "link" | "notify" | "forget-me" => {
                if sub == "link" && app.too_fast(sub,team,user,now) { slow().into() }
                else if !store::workspace_by_team(&app.slack.db,team).await?.is_some_and(|w| w.active) { install_hint(app) }
                else { match sub {
                    "link" => link(app,links,team,user,now).await?,
                    "notify" => notify(app,team,user,args.first().map(String::as_str),now).await?,
                    _ => { blocks = Some(forget_buttons(user)); "Forget you in this workspace?".into() }
                }}
            },
            "digest" => {
                let reply = super::digest::digest_command(app, team, user, &args, now).await?;
                attachments = reply.attachments;
                reply.text
            },
            _ => format!("That isn't a GitNotify command.\n\n{}",help()),
        };
        Ok((text, blocks, attachments))
    }.await;
    let (text, blocks, attachments) = match result {
        Ok(r) => r,
        Err(_) => {
            tracing::error!(msg = "slack-command", outcome = "error");
            return (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response();
        }
    };
    tracing::info!(msg = "slack-command", team, user, sub, outcome = "answered");
    let mut b = json!({"response_type":"ephemeral", "text":text});
    if let Some(blocks) = blocks {
        b["blocks"] = blocks
    }
    if let Some(attachments) = attachments {
        b["attachments"] = attachments;
    }
    Json(b).into_response()
}

pub(super) fn install_hint(app: &SlackApp) -> String {
    match &app.public_url { Some(p) => format!("GitNotify isn't installed in this workspace. Add it again: {p}/slack/install"), None => "GitNotify isn't installed in this workspace. Add it again from the GitNotify install link.".into() }
}
fn slow() -> &'static str {
    "Slow down a little. Try again in a minute."
}
fn header<'a>(headers: &'a HeaderMap, key: &str) -> Option<&'a str> {
    headers.get(key).and_then(|h| h.to_str().ok())
}
fn first<'a>(form: &'a [(String, String)], key: &str) -> Option<&'a str> {
    form.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}
fn json_error(status: StatusCode, text: &str) -> Response {
    (status, Json(json!({"error":text}))).into_response()
}

struct CommandError;
impl From<crate::shared::digest::DigestFailed> for CommandError {
    fn from(_: crate::shared::digest::DigestFailed) -> Self {
        Self
    }
}
impl From<StoreError> for CommandError {
    fn from(_: StoreError) -> Self {
        Self
    }
}
impl From<sqlx::Error> for CommandError {
    fn from(_: sqlx::Error) -> Self {
        Self
    }
}
impl From<serde_json::Error> for CommandError {
    fn from(_: serde_json::Error) -> Self {
        Self
    }
}
impl From<super::client::SlackError> for CommandError {
    fn from(_: super::client::SlackError) -> Self {
        Self
    }
}

async fn status(app: &SlackApp, team: &str, user: &str) -> Result<String, CommandError> {
    let db = &app.slack.db;
    let Some(w) = store::workspace_by_team(db, team)
        .await?
        .filter(|w| w.active)
    else {
        return Ok(install_hint(app));
    };
    let day = jiff::Timestamp::from_millisecond(w.installed_at)
        .map_err(|_| CommandError)?
        .strftime("%Y-%m-%d")
        .to_string();
    let repos = store::connected_repos(db, team).await?;
    let routes = sqlx::query("SELECT repo_id, kind, channel_id, paused, needs_repair FROM slack_routes WHERE team_id = ?").bind(team).fetch_all(db).await?;
    let mut lines = vec![
        format!(
            "*GitNotify status* for {}",
            mrkdwn(w.team_name.as_deref().unwrap_or(""), 200)
        ),
        format!("Installed by <@{}> on {day}", w.installed_by),
    ];
    if !repos.iter().any(|r| r.routed) {
        lines.push(
            "*Follows nothing yet.* Run `/gitnotify connect`, then `/gitnotify setup`.".into(),
        )
    }
    for repo in repos.iter().filter(|r| r.routed) {
        let rr = routes
            .iter()
            .filter(|r| r.get::<i64, _>("repo_id") == repo.repo_id)
            .collect::<Vec<_>>();
        let channel = |kind| {
            rr.iter()
                .find(|r| r.get::<&str, _>("kind") == kind)
                .map(|r| r.get::<String, _>("channel_id"))
                .unwrap_or("undefined".into())
        };
        let suffix = if rr.iter().any(|r| r.get::<i64, _>("needs_repair") != 0) {
            " ⚠️ needs `/gitnotify repair`"
        } else if rr.iter().any(|r| r.get::<i64, _>("paused") != 0) {
            " ⏸️ paused (GitHub access suspended)"
        } else {
            ""
        };
        lines.push(format!(
            "• {}: activity <#{}> · deploys <#{}>{suffix}",
            mrkdwn(&repo.full_name, 200),
            channel("activity"),
            channel("deploys")
        ));
    }
    if repos.iter().any(|r| !r.routed) {
        lines.extend([
            String::new(),
            "*Connected, not set up yet* (run `/gitnotify setup`)".into(),
        ]);
        lines.extend(
            repos
                .iter()
                .filter(|r| !r.routed)
                .map(|r| format!("• {}", mrkdwn(&r.full_name, 200))),
        );
    }
    let people = people::people_in(db, team).await?;
    let me = people.iter().find(|p| p.slack_user_id == user);
    lines.push(String::new());
    lines.push(format!(
        "*People linked:* {} {}",
        people.len(),
        me.map(|p| format!(
            "(including you, as {}, notified by {})",
            mrkdwn(&p.github_login, 200),
            if p.notify == Notify::Dm {
                "DM"
            } else {
                p.notify.as_str()
            }
        ))
        .unwrap_or("(you aren't linked: `/gitnotify link`)".into())
    ));
    let digest = sqlx::query("SELECT channel_id, tz, times FROM slack_digests WHERE team_id = ? AND kind = 'team' AND via != 'off'").bind(team).fetch_optional(db).await?;
    let team_text = if let Some(d) = digest {
        let times: Vec<String> = serde_json::from_str(d.try_get("times")?)?;
        format!(
            "team digest in <#{}> at {} ({})",
            d.try_get::<Option<String>, _>("channel_id")?
                .unwrap_or("null".into()),
            times.join(", "),
            mrkdwn(d.try_get("tz")?, 200)
        )
    } else {
        "no team digest (`/gitnotify digest team`)".into()
    };
    let personal: i64 = sqlx::query_scalar("SELECT count(*) n FROM slack_digests WHERE team_id = ? AND kind = 'person' AND via != 'off'").bind(team).fetch_one(db).await?;
    let relay: Option<String> =
        sqlx::query_scalar("SELECT status FROM slack_email_relays WHERE team_id = ?")
            .bind(team)
            .fetch_optional(db)
            .await?;
    let email = match relay.as_deref() {
        _ if app.email.built_in() => "built in",
        Some("active") => "on",
        Some("pending") => "set up, not tested yet (`/gitnotify digest email <address>`)",
        Some("paused") => {
            "⏸️ paused after failures (test it again with `/gitnotify digest email <address>`)"
        }
        Some(other) => other,
        None => "off (`/gitnotify digest email`)",
    };
    lines.push(format!(
        "*Digests:* {team_text} · {personal} personal · email {email}"
    ));
    Ok(lines.join("\n"))
}

async fn connect(
    app: &SlackApp,
    links: &Links,
    team: &str,
    user: &str,
    now: i64,
) -> Result<String, CommandError> {
    let Some(public) = app.public_url.as_ref().filter(|_| links.configured) else {
        return Ok("GitHub sign-in isn't configured on this GitNotify yet.".into());
    };
    let nonce = create_link_session(
        &app.slack.db,
        Platform::Slack,
        team,
        user,
        Purpose::Connect,
        now,
    )
    .await?;
    audit(
        &app.slack.db,
        &format!("slack:{user}"),
        "connect.start",
        team,
        now,
    )
    .await?;
    Ok(["*Connect GitHub*".into(), "Sign in to GitHub and choose repositories. Only repositories you administer and GitNotify is installed on are offered.".into(), format!("<{public}{}|Sign in with GitHub>",Platform::Slack.connect_path(&nonce)), "The link works once, for 10 minutes, only for you, only for this workspace.".into()].join("\n"))
}
async fn link(
    app: &SlackApp,
    links: &Links,
    team: &str,
    user: &str,
    now: i64,
) -> Result<String, CommandError> {
    if !people::is_slack_user_id(user) {
        return Ok("Slack didn't send a user id GitNotify can use.".into());
    }
    let Some(public) = app.public_url.as_ref().filter(|_| links.configured) else {
        return Ok("GitHub sign-in isn't configured on this GitNotify yet.".into());
    };
    let nonce = create_link_session(
        &app.slack.db,
        Platform::Slack,
        team,
        user,
        Purpose::Link,
        now,
    )
    .await?;
    Ok(["*Link your GitHub account*".into(), "Sign in with GitHub so GitNotify knows which pull requests, reviews and incidents are yours in this workspace.".into(), format!("<{public}{}|Sign in with GitHub>",Platform::Slack.connect_path(&nonce)), "The link works once, for 10 minutes, only for you. GitNotify reads your GitHub id and login, nothing else, and revokes the token straight away.".into()].join("\n"))
}
async fn start_work(
    app: &SlackApp,
    sub: &str,
    team: &str,
    user: &str,
    response_url: &str,
) -> Result<String, CommandError> {
    if sub == "setup" {
        let repos = store::connected_repos(&app.slack.db, team).await?;
        if repos.is_empty() {
            return Ok(
                "*Nothing to set up*\nConnect repositories first with `/gitnotify connect`.".into(),
            );
        }
        if repos.iter().all(|r| r.routed) {
            return Ok("Every connected repository already has its channels. `/gitnotify repair` fixes anything missing. `/gitnotify connect` adds more repositories.".into());
        }
        if repos.len() > 50 {
            return Ok(
                "A workspace can follow up to 50 repositories. Disconnecting comes later.".into(),
            );
        }
    }
    let job = SlackWorkJob {
        team_id: team.into(),
        user_id: user.into(),
        response_url: response_url.into(),
        tag: Tag {
            delivery_id: format!("slack-{sub}:{team}"),
            event: format!("slack-{sub}"),
            repo: "-".into(),
        },
    };
    app.queue
        .send(&if sub == "setup" {
            Job::SlackSetup(job)
        } else {
            Job::SlackRepair(job)
        })
        .await?;
    Ok(if sub == "setup" {
        "Creating channels… This message's follow-up arrives when it's done."
    } else {
        "Checking GitNotify's channels…"
    }
    .into())
}
async fn notify(
    app: &SlackApp,
    team: &str,
    user: &str,
    how: Option<&str>,
    now: i64,
) -> Result<String, CommandError> {
    let how = how.unwrap_or("").to_lowercase();
    let notify = match how.as_str() { "dm" => Notify::Dm, "mention" => Notify::Mention, "off" => Notify::Off, _ => return Ok("Pick how GitNotify reaches you in this workspace: `/gitnotify notify mention`, `/gitnotify notify dm` or `/gitnotify notify off`.".into()) };
    if !people::set_notify(&app.slack.db, team, user, notify).await? {
        return Ok("You aren't linked in this workspace yet. Run `/gitnotify link` first.".into());
    }
    audit(
        &app.slack.db,
        &format!("slack:{user}"),
        "person.notify",
        &format!("{team}:{how}"),
        now,
    )
    .await?;
    Ok(match notify { Notify::Dm => "Done: GitNotify will *DM you* about your reviews and incidents in this workspace.", Notify::Mention => "Done: GitNotify will *mention you* in the repository's channel about your reviews and incidents.", Notify::Off => "Done: GitNotify *won't notify you* in this workspace. The cards still update in the channels." }.into())
}
fn forget_buttons(user: &str) -> Value {
    json!([
        {"type":"section","text":{"type":"mrkdwn","verbatim":true,"text":"*Forget you in this workspace?*\nThis removes your GitNotify link here and your notification records. GitNotify won't notify you here until you `/gitnotify link` again."}},
        {"type":"actions","elements":[
            {"type":"button","text":{"type":"plain_text","text":"Yes, forget me","emoji":true},"style":"primary","action_id":format!("forget:yes:{user}"),"value":format!("forget:yes:{user}")},
            {"type":"button","text":{"type":"plain_text","text":"Cancel","emoji":true},"action_id":format!("forget:no:{user}"),"value":format!("forget:no:{user}")}
        ]}
    ])
}
