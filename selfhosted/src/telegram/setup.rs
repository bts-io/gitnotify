//! `/setup` and `/repair` as queue jobs (cloud/src/telegram/setup.ts): a forum topic pair per connected repository
//! when GitNotify can manage topics, else the group itself. Each topic is saved before the next call, so a retry
//! resumes. Repair recreates a deleted topic, moves group routes into topics once it can, and back when topics
//! are turned off. Nothing reads messages, deletes anything or changes anyone's rights.

use std::sync::Arc;

use super::client::Telegram;
use crate::runtime::queue::{Job, RunWork, TelegramWorkJob, WorkError};

/// setup.ts:29 runTelegramSetup.
pub async fn run_setup(telegram: &Telegram, job: &TelegramWorkJob) -> Result<(), WorkError> {
    setup(telegram, job, telegram.clock.now_ms())
        .await
        .map_err(Into::into)
}

/// setup.ts:92 runTelegramRepair.
pub async fn run_repair(telegram: &Telegram, job: &TelegramWorkJob) -> Result<(), WorkError> {
    repair(telegram, job, telegram.clock.now_ms())
        .await
        .map_err(Into::into)
}

/// The Telegram setup and repair jobs for the queue handler (queue.ts:210), every other job to `before`.
pub fn work(telegram: Telegram, before: RunWork) -> RunWork {
    Arc::new(move |job: Job| {
        let (telegram, before) = (telegram.clone(), before.clone());
        Box::pin(async move {
            match &job {
                Job::TelegramSetup(setup) => run_setup(&telegram, setup).await,
                Job::TelegramRepair(repair) => run_repair(&telegram, repair).await,
                _ => before(job).await,
            }
        })
    })
}

use super::{
    api::{TelegramResult, bot_api, bot_user_id},
    cards::{MAX_TEXT, clip_lines},
    names::{RouteKind, TOPIC_COLORS, topic_gone, topic_name},
    store::{self, Group, NewRoute},
    text::html,
};
use crate::{
    core::{
        store::{StoreError, track_repo},
        types::RepoSettings,
    },
    shared::audit::audit,
};
use serde_json::{Value, json};

enum SetupError {
    RetryLater(f64),
    Refused(String),
    Internal,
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
impl From<SetupError> for WorkError {
    fn from(e: SetupError) -> Self {
        match e {
            SetupError::RetryLater(after) => Self::RetryLater(after),
            _ => Self::Failed,
        }
    }
}
fn refusal(r: &TelegramResult) -> SetupError {
    SetupError::Refused(
        r.description
            .clone()
            .unwrap_or_else(|| "bad response".into()),
    )
}
fn reason(e: &SetupError) -> String {
    html(
        match e {
            SetupError::Refused(s) => s,
            _ => "GitNotify hit an internal error.",
        },
        200,
    )
}
async fn call(t: &Telegram, method: &str, params: &Value) -> Result<TelegramResult, SetupError> {
    let r = bot_api(t, method, params).await;
    if r.error_code == Some(429) {
        Err(SetupError::RetryLater(r.retry_after.unwrap_or(30.0)))
    } else {
        Ok(r)
    }
}
async fn ready_group(t: &Telegram, chat: i64, now: i64) -> Result<Option<Group>, SetupError> {
    let Some(mut group) = store::group_by_chat(&t.db, chat)
        .await?
        .filter(|g| g.status == "active")
    else {
        return Ok(None);
    };
    let Some(token) = t.config.bot_token.as_deref() else {
        return Ok(None);
    };
    if let Some(id) = bot_user_id(token) {
        let r = call(t, "getChatMember", &json!({"chat_id":chat,"user_id":id})).await?;
        if r.ok
            && let Some(result) = r.result
        {
            group.bot_status = match result["status"].as_str().unwrap_or("") {
                "creator" => "administrator",
                "restricted" if result["is_member"] == false => "left",
                s => s,
            }
            .into();
            group.can_manage_topics =
                group.bot_status == "administrator" && result["can_manage_topics"] == true;
            store::refresh_bot_rights(&t.db, chat, &group.bot_status, group.can_manage_topics, now)
                .await?;
        }
    }
    Ok(Some(group))
}
async fn create_topic(
    t: &Telegram,
    chat: i64,
    name: &str,
    kind: RouteKind,
) -> Result<i64, SetupError> {
    let color = TOPIC_COLORS
        .iter()
        .find(|(k, _)| *k == kind)
        .expect("route kind color")
        .1;
    let r = call(
        t,
        "createForumTopic",
        &json!({"chat_id":chat,"name":topic_name(name,kind),"icon_color":color}),
    )
    .await?;
    if !r.ok {
        return Err(refusal(&r));
    }
    r.result
        .as_ref()
        .and_then(|v| v["message_thread_id"].as_i64())
        .ok_or_else(|| SetupError::Refused("bad response".into()))
}
async fn reply(
    t: &Telegram,
    job: &TelegramWorkJob,
    msg: &str,
    text: &str,
    repos: usize,
) -> Result<(), SetupError> {
    let mut params = json!({"chat_id":job.chat_id,"text":text,"parse_mode":"HTML","link_preview_options":{"is_disabled":true},"reply_parameters":{"message_id":job.message_id,"allow_sending_without_reply":true}});
    if let Some(thread) = job.thread_id {
        params["message_thread_id"] = json!(thread);
    }
    let r = call(t, "sendMessage", &params).await?;
    if !r.ok {
        tracing::warn!(msg, chat = job.chat_id, outcome = "reply-failed", repos);
    }
    Ok(())
}

async fn setup(t: &Telegram, job: &TelegramWorkJob, now: i64) -> Result<(), SetupError> {
    let Some(group) = ready_group(t, job.chat_id, now).await? else {
        return Ok(());
    };
    let topics = group.is_forum && group.can_manage_topics;
    let repos: Vec<_> = store::connected_repos(&t.db, job.chat_id)
        .await?
        .into_iter()
        .filter(|r| !r.routed)
        .collect();
    let routes = store::routes_in(&t.db, job.chat_id).await?;
    let mut lines = Vec::new();
    let mut failed = false;
    for repo in &repos {
        let result: Result<(), SetupError> = async {
            for kind in [RouteKind::Activity, RouteKind::Deploys] {
                if routes
                    .iter()
                    .any(|r| r.repo_id == repo.repo_id && r.kind == kind)
                {
                    continue;
                }
                let thread_id = if topics {
                    Some(create_topic(t, job.chat_id, &repo.full_name, kind).await?)
                } else {
                    None
                };
                store::save_route(
                    &t.db,
                    &NewRoute {
                        chat_id: job.chat_id,
                        repo_id: repo.repo_id,
                        kind,
                        thread_id,
                        created_by: job.user_id,
                    },
                    now,
                )
                .await?;
            }
            track_repo(
                &t.db,
                &RepoSettings {
                    repo_id: repo.repo_id,
                    full_name: repo.full_name.clone(),
                    ci_path: None,
                    deploy_path: None,
                    sites: None,
                    branches: None,
                },
                now,
            )
            .await?;
            Ok(())
        }
        .await;
        match result {
            Ok(()) => lines.push(format!(
                "✅ {}: {}",
                html(&repo.full_name, 200),
                if topics {
                    "its own activity and deploys topics"
                } else {
                    "cards go to this group"
                }
            )),
            Err(e @ SetupError::RetryLater(_)) => return Err(e),
            Err(e) => {
                failed = true;
                lines.push(format!("❌ {}: {}", html(&repo.full_name, 200), reason(&e)));
            }
        }
    }
    audit(
        &t.db,
        &format!("telegram:{}", job.user_id),
        if failed {
            "setup.partial"
        } else {
            "setup.done"
        },
        &format!(
            "{}:{}",
            job.chat_id,
            repos
                .iter()
                .map(|r| r.repo_id.to_string())
                .collect::<Vec<_>>()
                .join(",")
        ),
        now,
    )
    .await?;
    let mut text = vec![
        if failed {
            "<b>Setup finished with problems</b>"
        } else {
            "<b>GitNotify is set up</b>"
        }
        .to_owned(),
    ];
    text.extend(lines);
    text.push(String::new());
    if group.is_forum && !topics {
        text.push("Topics are on, but GitNotify can't manage them, so cards go to the group itself. Give GitNotify Manage Topics, then run /repair to move them into topics.".into());
    }
    text.push(if failed {"Run /setup again after fixing the problem. What was created is kept."} else {"New pull requests and runs will appear there. /status shows everything. /repair fixes anything deleted later."}.into());
    reply(t, job, "telegram-setup", &text.join("\n"), repos.len()).await?;
    tracing::info!(
        msg = "telegram-setup",
        chat = job.chat_id,
        outcome = if failed { "partial" } else { "done" },
        repos = repos.len()
    );
    Ok(())
}
async fn repair(t: &Telegram, job: &TelegramWorkJob, now: i64) -> Result<(), SetupError> {
    let Some(group) = ready_group(t, job.chat_id, now).await? else {
        return Ok(());
    };
    let topics = group.is_forum && group.can_manage_topics;
    let routes = store::routes_in(&t.db, job.chat_id).await?;
    let mut repos: Vec<(i64, Vec<store::ChatRoute>)> = Vec::new();
    for route in routes {
        if let Some((_, routes)) = repos.iter_mut().find(|(id, _)| *id == route.repo_id) {
            routes.push(route);
        } else {
            repos.push((route.repo_id, vec![route]));
        }
    }
    let mut lines = Vec::new();
    for (repo_id, routes) in &repos {
        let name = &routes[0].full_name;
        let display = html(name, 200);
        let mut changed = false;
        let result: Result<(), SetupError> = async {
            for route in routes {
                let kind = route.kind;
                let k = kind.as_str();
                let mut thread = route.thread_id;
                let mut line = None;
                if thread.is_some() && !group.is_forum {
                    thread = None;
                    let message = format!("🔧 {display}: topics are off, so {k} cards go to this group");
                    line = Some(message);
                } else if let Some(id) = thread {
                    let r = call(
                        t,
                        "editForumTopic",
                        &json!({"chat_id": job.chat_id, "message_thread_id": id}),
                    )
                    .await?;
                    if !r.ok
                        && !r.description.as_deref().unwrap_or("").contains("TOPIC_NOT_MODIFIED")
                    {
                        if !topic_gone(r.description.as_deref().unwrap_or("")) {
                            return Err(refusal(&r));
                        }
                        thread = if topics {
                            Some(create_topic(t, job.chat_id, name, kind).await?)
                        } else {
                            None
                        };
                        if topics {
                            let message = format!("🔧 {display}: restored the {k} topic");
                            line = Some(message);
                        } else {
                            let message = format!("🔧 {display}: the {k} topic is gone and GitNotify can't manage topics, so {k} cards go to this group. Give it Manage Topics, then run /repair again.");
                            line = Some(message);
                        }
                    }
                } else if topics {
                    thread = Some(create_topic(t, job.chat_id, name, kind).await?);
                    let message = format!("🔧 {display}: moved {k} cards into a new topic");
                    line = Some(message);
                }
                if let Some(line) = line {
                    store::save_route(
                        &t.db,
                        &NewRoute {
                            chat_id: job.chat_id,
                            repo_id: *repo_id,
                            kind,
                            thread_id: thread,
                            created_by: job.user_id,
                        },
                        now,
                    )
                    .await?;
                    lines.push(line);
                    changed = true;
                }
                sqlx::query("UPDATE telegram_routes SET paused = 0, needs_repair = 0, updated_at = ? WHERE chat_id = ? AND repo_id = ? AND kind = ? AND needs_repair = 1").bind(now).bind(job.chat_id).bind(repo_id).bind(k).execute(&t.db).await?;
            }
            Ok(())
        }
        .await;
        match result {
            Ok(()) => {
                if !changed {
                    lines.push(format!("✅ {display}: fine"));
                }
            }
            Err(e @ SetupError::RetryLater(_)) => return Err(e),
            Err(e) => lines.push(format!("❌ {display}: {}", reason(&e))),
        }
    }
    audit(
        &t.db,
        &format!("telegram:{}", job.user_id),
        "repair",
        &job.chat_id.to_string(),
        now,
    )
    .await?;
    if repos.is_empty() {
        lines.push("Nothing set up by /setup in this group yet.".into());
    }
    lines.insert(0, "<b>GitNotify repair</b>".into());
    let text = clip_lines(
        &lines.join("\n"),
        MAX_TEXT,
        Some(&|n| format!("<i>and {n} more</i>")),
    );
    reply(t, job, "telegram-repair", &text, repos.len()).await?;
    tracing::info!(
        msg = "telegram-repair",
        chat = job.chat_id,
        outcome = "done",
        repos = repos.len()
    );
    Ok(())
}
