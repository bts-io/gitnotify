//! Resumable private channel setup and repair for proven repositories.
use serde_json::json;
use std::sync::Arc;

use super::{
    api::{DEFAULT_MAX_WAIT, RetryLater, SlackResult, slack_api},
    client::{Slack, SlackError},
    names::{NAME_ATTEMPTS, RouteKind, channel_name},
    store::{self, Layout, Route},
    text::mrkdwn,
};
use crate::{
    core::{
        store::{StoreError, track_repo},
        text::utf16_prefix,
        types::RepoSettings,
    },
    crypto::CryptoError,
    runtime::queue::{Job, RunWork, SlackWorkJob, WorkError},
    shared::audit::audit,
};

const KINDS: [RouteKind; 2] = [RouteKind::Activity, RouteKind::Deploys];
fn column(kind: RouteKind) -> &'static str {
    match kind {
        RouteKind::Activity => "activity_channel_id",
        RouteKind::Deploys => "deploys_channel_id",
    }
}

enum SetupError {
    RetryLater(f64),
    Refused(String),
    Internal,
}
impl From<RetryLater> for SetupError {
    fn from(e: RetryLater) -> Self {
        Self::RetryLater(e.after)
    }
}
impl From<StoreError> for SetupError {
    fn from(_: StoreError) -> Self {
        Self::Internal
    }
}
impl From<sqlx::Error> for SetupError {
    fn from(_: sqlx::Error) -> Self {
        Self::Internal
    }
}
impl From<SlackError> for SetupError {
    fn from(_: SlackError) -> Self {
        Self::Internal
    }
}
impl From<CryptoError> for SetupError {
    fn from(_: CryptoError) -> Self {
        Self::Internal
    }
}
impl From<serde_json::Error> for SetupError {
    fn from(_: serde_json::Error) -> Self {
        Self::Internal
    }
}
fn refusal(r: &SlackResult) -> SetupError {
    SetupError::Refused(r.error.clone().unwrap_or("bad_response".into()))
}
fn reason(e: SetupError) -> String {
    match e {
        SetupError::Refused(t) => mrkdwn(&utf16_prefix(&t, 200), 200),
        _ => mrkdwn("GitNotify hit an internal error.", 200),
    }
}

pub async fn run_setup(slack: &Slack, job: &SlackWorkJob) -> Result<(), WorkError> {
    let now = slack.clock.now_ms();
    let Some(token) =
        store::workspace_token(&slack.db, &job.team_id, slack.config.master_key.as_deref())
            .await
            .map_err(|_| WorkError::Failed)?
    else {
        return Ok(());
    };
    let repos = store::connected_repos(&slack.db, &job.team_id)
        .await
        .map_err(|_| WorkError::Failed)?
        .into_iter()
        .filter(|r| !r.routed)
        .collect::<Vec<_>>();
    let mut lines = Vec::new();
    let mut failed = false;
    for repo in &repos {
        match build(
            slack,
            job,
            "slack-setup",
            &token,
            repo.repo_id,
            &repo.full_name,
            now,
        )
        .await
        {
            Ok([a, d]) => lines.push(format!(
                "✅ {}: <#{a}> · <#{d}>",
                mrkdwn(&repo.full_name, 200)
            )),
            Err(SetupError::RetryLater(after)) => return Err(WorkError::RetryLater(after)),
            Err(e) => {
                failed = true;
                lines.push(format!(
                    "❌ {}: {}",
                    mrkdwn(&repo.full_name, 200),
                    reason(e)
                ))
            }
        }
    }
    audit(
        &slack.db,
        &format!("slack:{}", job.user_id),
        if failed {
            "setup.partial"
        } else {
            "setup.done"
        },
        &format!(
            "{}:{}",
            job.team_id,
            repos
                .iter()
                .map(|r| r.repo_id.to_string())
                .collect::<Vec<_>>()
                .join(",")
        ),
        now,
    )
    .await
    .map_err(|_| WorkError::Failed)?;
    let mut text = vec![
        if failed {
            "*Setup finished with problems*"
        } else {
            "*GitNotify is set up*"
        }
        .to_owned(),
    ];
    text.extend(lines);
    text.push(String::new());
    text.push(if failed { "Run `/gitnotify setup` again after fixing the problem. What was created is kept." } else { "New pull requests and runs will appear there. `/gitnotify status` shows everything. `/gitnotify repair` fixes anything deleted later." }.into());
    reply(slack, job, "slack-setup", &text.join("\n")).await;
    tracing::info!(
        msg = "slack-setup",
        team = job.team_id,
        outcome = if failed { "partial" } else { "done" },
        repos = repos.len()
    );
    Ok(())
}

async fn build(
    slack: &Slack,
    job: &SlackWorkJob,
    msg: &str,
    token: &str,
    repo_id: i64,
    full_name: &str,
    now: i64,
) -> Result<[String; 2], SetupError> {
    let db = &slack.db;
    let team = &job.team_id;
    sqlx::query("INSERT INTO slack_layouts (team_id, repo_id, created_by, created_at) VALUES (?, ?, ?, ?) ON CONFLICT (team_id, repo_id) DO NOTHING").bind(team).bind(repo_id).bind(&job.user_id).bind(now).execute(db).await?;
    let row: Option<(Option<String>,Option<String>)> = sqlx::query_as("SELECT activity_channel_id, deploys_channel_id FROM slack_layouts WHERE team_id = ? AND repo_id = ?").bind(team).bind(repo_id).fetch_optional(db).await?;
    let (activity, deploys) = row.unwrap_or_default();
    let mut out = [String::new(), String::new()];
    for (i, (kind, channel)) in KINDS.into_iter().zip([activity, deploys]).enumerate() {
        let channel = match channel.filter(|c| !c.is_empty()) {
            Some(c) => c,
            None => {
                let c = create_channel(slack, token, full_name, kind).await?;
                sqlx::query(&format!(
                    "UPDATE slack_layouts SET {} = ? WHERE team_id = ? AND repo_id = ?",
                    column(kind)
                ))
                .bind(&c)
                .bind(team)
                .bind(repo_id)
                .execute(db)
                .await?;
                c
            }
        };
        let invited = slack_api(
            slack,
            token,
            "conversations.invite",
            &[("channel", channel.clone()), ("users", job.user_id.clone())],
            DEFAULT_MAX_WAIT,
        )
        .await?;
        if !invited.ok && invited.error.as_deref() != Some("already_in_channel") {
            return Err(refusal(&invited));
        }
        let purpose = slack_api(
            slack,
            token,
            "conversations.setPurpose",
            &[
                ("channel", channel.clone()),
                (
                    "purpose",
                    format!(
                        "GitNotify: {} for {full_name}",
                        if kind == RouteKind::Activity {
                            "live pull request cards"
                        } else {
                            "live CI and deploy cards"
                        }
                    ),
                ),
            ],
            DEFAULT_MAX_WAIT,
        )
        .await?;
        if !purpose.ok {
            tracing::warn!(
                msg,
                team,
                repo = repo_id,
                channel,
                outcome = "purpose-failed"
            );
        }
        store::save_route(
            db,
            &Route {
                team_id: team.clone(),
                repo_id,
                kind,
                channel_id: channel.clone(),
            },
            now,
        )
        .await?;
        out[i] = channel;
    }
    track_repo(
        db,
        &RepoSettings {
            repo_id,
            full_name: full_name.into(),
            ci_path: None,
            deploy_path: None,
            sites: None,
            branches: None,
        },
        now,
    )
    .await?;
    sqlx::query(
        "UPDATE slack_routes SET paused = 0, needs_repair = 0 WHERE team_id = ? AND repo_id = ?",
    )
    .bind(team)
    .bind(repo_id)
    .execute(db)
    .await?;
    Ok(out)
}

async fn create_channel(
    slack: &Slack,
    token: &str,
    full_name: &str,
    kind: RouteKind,
) -> Result<String, SetupError> {
    for attempt in 1..=NAME_ATTEMPTS {
        let r = slack_api(
            slack,
            token,
            "conversations.create",
            &[
                ("name", channel_name(full_name, kind, attempt)),
                ("is_private", "true".into()),
            ],
            DEFAULT_MAX_WAIT,
        )
        .await?;
        if r.error.as_deref() == Some("name_taken") {
            continue;
        }
        if !r.ok {
            return Err(refusal(&r));
        }
        return r.body["channel"]["id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or(SetupError::Refused("bad_response".into()));
    }
    let name = channel_name(full_name, kind, 1);
    let slug = &name[..name.len() - kind.as_str().len() - 1];
    Err(SetupError::Refused(format!(
        "Slack already has channels named {slug}-…: rename or delete them, then run /gitnotify setup again."
    )))
}

pub async fn run_repair(slack: &Slack, job: &SlackWorkJob) -> Result<(), WorkError> {
    let now = slack.clock.now_ms();
    let Some(token) =
        store::workspace_token(&slack.db, &job.team_id, slack.config.master_key.as_deref())
            .await
            .map_err(|_| WorkError::Failed)?
    else {
        return Ok(());
    };
    let layouts = store::layouts(&slack.db, &job.team_id)
        .await
        .map_err(|_| WorkError::Failed)?;
    let mut lines = vec!["*GitNotify repair*".to_owned()];
    for layout in &layouts {
        match repair_layout(slack, job, &token, layout, now).await {
            Ok(out) => lines.extend(out),
            Err(SetupError::RetryLater(after)) => return Err(WorkError::RetryLater(after)),
            Err(e) => lines.push(format!(
                "❌ {}: {}",
                mrkdwn(&layout.full_name, 200),
                reason(e)
            )),
        }
    }
    audit(
        &slack.db,
        &format!("slack:{}", job.user_id),
        "repair",
        &job.team_id,
        now,
    )
    .await
    .map_err(|_| WorkError::Failed)?;
    if layouts.is_empty() {
        lines.push("Nothing set up by `/gitnotify setup` in this workspace yet.".into())
    }
    reply(slack, job, "slack-repair", &lines.join("\n")).await;
    tracing::info!(
        msg = "slack-repair",
        team = job.team_id,
        outcome = "done",
        repos = layouts.len()
    );
    Ok(())
}
async fn repair_layout(
    slack: &Slack,
    job: &SlackWorkJob,
    token: &str,
    layout: &Layout,
    now: i64,
) -> Result<Vec<String>, SetupError> {
    let db = &slack.db;
    let team = &job.team_id;
    let mut changed = Vec::new();
    for (kind, channel) in KINDS
        .into_iter()
        .zip([&layout.activity_channel_id, &layout.deploys_channel_id])
    {
        let mut was_public = false;
        if let Some(channel) = channel.as_ref().filter(|s| !s.is_empty()) {
            let r = slack_api(
                slack,
                token,
                "conversations.info",
                &[("channel", channel.clone())],
                DEFAULT_MAX_WAIT,
            )
            .await?;
            let info = &r.body["channel"];
            if r.ok && info["is_private"] == true && info["is_archived"] != true {
                sqlx::query("UPDATE slack_routes SET paused = 0, needs_repair = 0 WHERE team_id = ? AND repo_id = ? AND kind = ? AND needs_repair = 1").bind(team).bind(layout.repo_id).bind(kind.as_str()).execute(db).await?;
                continue;
            }
            if !r.ok
                && !matches!(
                    r.error.as_deref(),
                    Some("channel_not_found" | "is_archived" | "not_in_channel")
                )
            {
                return Err(refusal(&r));
            }
            was_public = r.ok && info["is_private"] != true;
        }
        // Stop the old route before creating a replacement. Never change the old channel.
        let mut tx = db.begin().await?;
        sqlx::query(&format!(
            "UPDATE slack_layouts SET {} = NULL WHERE team_id = ? AND repo_id = ?",
            column(kind)
        ))
        .bind(team)
        .bind(layout.repo_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE slack_routes SET paused = 1, needs_repair = 1 WHERE team_id = ? AND repo_id = ? AND kind = ?").bind(team).bind(layout.repo_id).bind(kind.as_str()).execute(&mut *tx).await?;
        tx.commit().await?;
        changed.push((kind, was_public));
    }
    let name = mrkdwn(&layout.full_name, 200);
    if changed.is_empty() {
        return Ok(vec![format!("✅ {name}: fine")]);
    }
    let made = build(
        slack,
        job,
        "slack-repair",
        token,
        layout.repo_id,
        &layout.full_name,
        now,
    )
    .await?;
    Ok(changed.into_iter().map(|(kind,public)| {
        let channel = &made[usize::from(kind == RouteKind::Deploys)];
        let kind = kind.as_str();
        if public { format!("🔧 {name}: #{kind} was made public, so GitNotify made a new private channel <#{channel}>. The old one is left as it is.") } else { format!("🔧 {name}: restored #{kind} as <#{channel}>") }
    }).collect())
}
async fn reply(slack: &Slack, job: &SlackWorkJob, msg: &str, text: &str) {
    if !slack.is_response_url(&job.response_url) {
        tracing::warn!(msg, team = job.team_id, outcome = "bad-response-url");
        return;
    }
    let _ = slack
        .http
        .post(&job.response_url)
        .header("content-type", "application/json")
        .body(
            serde_json::to_vec(&json!({"response_type":"ephemeral","text":text}))
                .expect("reply JSON serializes"),
        )
        .send()
        .await;
}

/// The Slack setup and repair jobs for the queue handler, every other job to `before`.
pub fn work(slack: Slack, before: RunWork) -> RunWork {
    Arc::new(move |job: Job| {
        let (slack, before) = (slack.clone(), before.clone());
        Box::pin(async move {
            match &job {
                Job::SlackSetup(setup) => run_setup(&slack, setup).await,
                Job::SlackRepair(repair) => run_repair(&slack, repair).await,
                _ => before(job).await,
            }
        })
    })
}
