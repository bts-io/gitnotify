//! Intents in Slack, as cloud/src/slack/notify.ts: a mention in the repository's channel or a DM, for the person
//! linked in each following workspace, once per workspace through the `sends` ledger.
use std::collections::HashSet;

use super::api::{RetryLater, slack_api};
use super::client::{Slack, SlackError};
use super::intents::{SlackRenderOptions, render_slack_intent};
use super::names::RouteKind;
use super::people::{Notify, is_slack_user_id};
use super::{people, store};
use crate::core::types::{Intent, Person, RepoRef};
use crate::runtime::SendResult;

/// notify.ts:11 deliverSlackIntent.
pub async fn deliver_intent(slack: &Slack, intent: &Intent) -> Result<SendResult, SlackError> {
    let routes = store::routes_for_repo(&slack.db, intent_repo(intent).id).await?;
    let mut seen = HashSet::new();
    let teams: Vec<_> = routes
        .iter()
        .map(|r| &r.team_id)
        .filter(|team| seen.insert(*team))
        .collect();
    let mut results = Vec::new();
    let kind = intent_kind(intent);
    for team in teams {
        let Some(person) = people::person_for(&slack.db, team, intent_to(intent)).await? else {
            continue;
        };
        if person.notify == Notify::Off {
            continue;
        }
        let user = &person.slack_user_id;
        let how = person.notify.as_str();
        let target = format!("slack-{how}:{team}:{user}");
        let already_sent: Option<i64> =
            sqlx::query_scalar("SELECT 1 FROM sends WHERE delivery_id = ? AND target = ?")
                .bind(intent_key(intent))
                .bind(&target)
                .fetch_optional(&slack.db)
                .await?;
        if already_sent.is_some() {
            tracing::info!(
                msg = "intent",
                intent = kind,
                team,
                how,
                outcome = "already-sent"
            );
            continue;
        }
        let token =
            store::workspace_token(&slack.db, team, slack.config.master_key.as_deref()).await?;
        let result = if let Some(token) = token {
            let people = people::people_in(&slack.db, team)
                .await?
                .into_iter()
                .map(|p| p.github_login)
                .collect();
            let body = render_slack_intent(
                intent,
                &SlackRenderOptions {
                    interactive: true,
                    people,
                },
            );
            let attempt: Result<SendResult, RetryLater> = async {
                let channel = if person.notify == Notify::Dm {
                    let opened = slack_api(
                        slack,
                        &token,
                        "conversations.open",
                        &[("users", user.clone())],
                        0.0,
                    )
                    .await?;
                    if !opened.ok {
                        return Ok(dropped(opened.error.as_deref().unwrap_or("bad_response")));
                    }
                    match opened.body["channel"]["id"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                    {
                        Some(channel) => Some(channel.to_owned()),
                        None => {
                            return Ok(dropped(opened.error.as_deref().unwrap_or("bad_response")));
                        }
                    }
                } else {
                    let route_kind = if kind.starts_with("review") {
                        RouteKind::Activity
                    } else {
                        RouteKind::Deploys
                    };
                    routes
                        .iter()
                        .find(|r| &r.team_id == team && r.kind == route_kind)
                        .or_else(|| routes.iter().find(|r| &r.team_id == team))
                        .map(|r| r.channel_id.clone())
                };
                let Some(channel) = channel.filter(|s| !s.is_empty()) else {
                    return Ok(dropped("no-route"));
                };
                let mut args = vec![("channel", channel)];
                if person.notify == Notify::Mention
                    && let Some(text) = mention_text(user)
                {
                    args.push(("text", text));
                }
                args.extend([
                    (
                        "attachments",
                        serde_json::to_string(&body.attachments)
                            .expect("Slack attachments serialize"),
                    ),
                    ("unfurl_links", "false".into()),
                    ("unfurl_media", "false".into()),
                    ("link_names", "false".into()),
                ]);
                let posted = slack_api(slack, &token, "chat.postMessage", &args, 0.0).await?;
                Ok(if posted.ok {
                    SendResult::Sent { status: 200 }
                } else {
                    dropped(posted.error.as_deref().unwrap_or("bad_response"))
                })
            }
            .await;
            match attempt {
                Ok(result) => result,
                Err(RetryLater { after }) => SendResult::Retry {
                    status: if after == 30.0 { 503 } else { 429 },
                    after: Some(after),
                },
            }
        } else {
            dropped("no-token")
        };
        if matches!(result, SendResult::Sent { .. }) {
            sqlx::query("INSERT INTO sends (delivery_id, target, sent_at) VALUES (?, ?, ?) ON CONFLICT DO NOTHING")
                .bind(intent_key(intent))
                .bind(&target)
                .bind(slack.clock.now_ms())
                .execute(&slack.db)
                .await?;
        }
        let (outcome, error) = match &result {
            SendResult::Sent { .. } => ("sent", None),
            SendResult::Retry { .. } => ("retry", None),
            SendResult::Drop { reason, .. } => ("drop", Some(reason.as_str())),
        };
        tracing::info!(msg = "intent", intent = kind, team, how, outcome, error);
        results.push(result);
    }
    Ok(fold(&results))
}

/// notify.ts:105 slackMention: the top-level text `<@user>` for a valid Slack user id, else none.
pub fn mention_text(slack_user_id: &str) -> Option<String> {
    is_slack_user_id(slack_user_id).then(|| format!("<@{slack_user_id}>"))
}

fn dropped(reason: &str) -> SendResult {
    SendResult::Drop {
        status: 0,
        reason: reason.into(),
    }
}

fn fold(results: &[SendResult]) -> SendResult {
    let mut retries = results.iter().filter_map(|result| match result {
        SendResult::Retry { status, after } => Some((*status, after.unwrap_or(0.0))),
        _ => None,
    });
    if let Some((status, first_after)) = retries.next() {
        return SendResult::Retry {
            status,
            after: Some(retries.fold(first_after, |after, (_, next)| after.max(next))),
        };
    }
    results
        .iter()
        .find(|r| matches!(r, SendResult::Sent { .. }))
        .or_else(|| results.first())
        .cloned()
        .unwrap_or(SendResult::Sent { status: 0 })
}

fn intent_key(intent: &Intent) -> &str {
    match intent {
        Intent::ReviewRequested { key, .. }
        | Intent::ReviewResult { key, .. }
        | Intent::IncidentOpened { key, .. }
        | Intent::IncidentHanded { key, .. }
        | Intent::IncidentResolved { key, .. } => key,
    }
}

fn intent_to(intent: &Intent) -> &Person {
    match intent {
        Intent::ReviewRequested { to, .. }
        | Intent::ReviewResult { to, .. }
        | Intent::IncidentOpened { to, .. }
        | Intent::IncidentHanded { to, .. }
        | Intent::IncidentResolved { to, .. } => to,
    }
}

fn intent_repo(intent: &Intent) -> &RepoRef {
    match intent {
        Intent::ReviewRequested { repo, .. }
        | Intent::ReviewResult { repo, .. }
        | Intent::IncidentOpened { repo, .. }
        | Intent::IncidentHanded { repo, .. }
        | Intent::IncidentResolved { repo, .. } => repo,
    }
}

fn intent_kind(intent: &Intent) -> &'static str {
    match intent {
        Intent::ReviewRequested { .. } => "review_requested",
        Intent::ReviewResult { .. } => "review_result",
        Intent::IncidentOpened { .. } => "incident_opened",
        Intent::IncidentHanded { .. } => "incident_handed",
        Intent::IncidentResolved { .. } => "incident_resolved",
    }
}
