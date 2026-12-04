//! Card delivery to Slack, as cloud/src/slack/deliver.ts. A changed PR or run is drawn and posted (first time) or
//! edited with `chat.update` in every channel of the workspace that follows its repository, from the latest stored
//! state. Results fold into one: any retry wins with the longest wait, then any send.
use std::sync::Arc;

use super::api::{RetryLater, SlackResult, slack_api};
use super::client::{Slack, SlackError};
use super::intents::SlackRenderOptions;
use super::names::RouteKind;
use super::render::{render_slack_pr, render_slack_run};
use super::{people, store};
use crate::core::store::{EntityState, StoreError, load_entity};
use crate::runtime::SendResult;
use crate::runtime::actor::{CardTarget, DeliverCard, DeliverError};
use crate::runtime::queue::combine;

/// deliver.ts:23: errors that mean the channel is gone for the bot, so its route waits for `/gitnotify repair`.
pub const BROKEN_CHANNEL: [&str; 3] = ["channel_not_found", "not_in_channel", "is_archived"];

/// deliver.ts:25 deliverToWorkspace: one entity's card in one workspace.
pub async fn deliver_to_workspace(
    slack: &Slack,
    team_id: &str,
    entity: &str,
    repo_id: i64,
) -> Result<SendResult, SlackError> {
    let Some(loaded) = load_entity(&slack.db, entity).await? else {
        return Ok(SendResult::Sent { status: 0 });
    };
    let kind = match &loaded.state {
        EntityState::Pr(_) => RouteKind::Activity,
        EntityState::Run(_) => RouteKind::Deploys,
    };
    let routes: Vec<_> = store::routes_for_repo(&slack.db, repo_id)
        .await?
        .into_iter()
        .filter(|r| r.team_id == team_id && r.kind == kind)
        .collect();
    if routes.is_empty() {
        return Ok(SendResult::Sent { status: 0 });
    }
    let Some(token) =
        store::workspace_token(&slack.db, team_id, slack.config.master_key.as_deref()).await?
    else {
        tracing::warn!(
            msg = "card",
            entity,
            team = team_id,
            outcome = "drop",
            error = "no-token"
        );
        return Ok(SendResult::Drop {
            status: 0,
            reason: "no-token".into(),
        });
    };
    let body = match loaded.state {
        EntityState::Pr(state) => Some(render_slack_pr(&state)),
        EntityState::Run(state) => render_slack_run(
            &state,
            &SlackRenderOptions {
                interactive: true,
                people: people::people_in(&slack.db, team_id)
                    .await?
                    .into_iter()
                    .map(|p| p.github_login)
                    .collect(),
            },
        ),
    };
    let attachments = body
        .as_ref()
        .map(|b| serde_json::to_string(&b.attachments).expect("Slack attachments serialize"));
    let mut results = Vec::new();
    for route in routes {
        let channel = route.channel_id;
        let mut action = if body.is_some() { "post" } else { "delete" };
        let mut hidden = None;
        let attempt: Result<SendResult, CardError> = async {
            let existing = store::message_for(&slack.db, team_id, entity, &channel).await?;
            let Some(attachments) = &attachments else {
                let Some(ts) = existing else {
                    hidden = Some("hidden");
                    return Ok(SendResult::Sent { status: 0 });
                };
                let deleted = slack_api(
                    slack,
                    &token,
                    "chat.delete",
                    &[("channel", channel.clone()), ("ts", ts)],
                    0.0,
                )
                .await?;
                if deleted.ok || deleted.error.as_deref() == Some("message_not_found") {
                    store::forget_message(&slack.db, team_id, entity, &channel).await?;
                    hidden = Some("hidden-removed");
                    return Ok(SendResult::Sent { status: 0 });
                }
                return Ok(dropped(deleted));
            };
            let mut args = vec![
                ("channel", channel.clone()),
                ("attachments", attachments.clone()),
                ("link_names", "false".into()),
            ];
            if let Some(ts) = existing {
                action = "edit";
                args.push(("ts", ts.clone()));
                let edited = slack_api(slack, &token, "chat.update", &args, 0.0).await?;
                args.pop();
                if edited.ok {
                    store::save_message(
                        &slack.db,
                        team_id,
                        entity,
                        &channel,
                        &ts,
                        slack.clock.now_ms(),
                    )
                    .await?;
                    return Ok(SendResult::Sent { status: 0 });
                }
                if edited.error.as_deref() != Some("message_not_found") {
                    return Ok(dropped(edited));
                }
                store::forget_message(&slack.db, team_id, entity, &channel).await?;
            }
            action = "post";
            args.extend([
                ("unfurl_links", "false".into()),
                ("unfurl_media", "false".into()),
            ]);
            let posted = slack_api(slack, &token, "chat.postMessage", &args, 0.0).await?;
            if posted.ok
                && let Some(ts) = posted.body["ts"].as_str().filter(|s| !s.is_empty())
            {
                store::save_message(
                    &slack.db,
                    team_id,
                    entity,
                    &channel,
                    ts,
                    slack.clock.now_ms(),
                )
                .await?;
                return Ok(SendResult::Sent { status: 0 });
            }
            Ok(dropped(posted))
        }
        .await;
        let result = match attempt {
            Ok(result) => result,
            Err(CardError::Retry(RetryLater { after })) => SendResult::Retry {
                status: 0,
                after: Some(after),
            },
            Err(CardError::Store(error)) => return Err(error.into()),
        };
        if matches!(&result, SendResult::Drop { reason, .. } if BROKEN_CHANNEL.contains(&reason.as_str()))
        {
            store::mark_route_for_repair(&slack.db, team_id, &channel).await?;
        }
        let (outcome, error, after) = match &result {
            SendResult::Sent { .. } => (hidden.unwrap_or("sent"), None, None),
            SendResult::Drop { reason, .. } => ("drop", Some(reason.as_str()), None),
            SendResult::Retry { after, .. } => ("retry", None, *after),
        };
        tracing::info!(
            msg = "card",
            entity,
            team = team_id,
            action,
            outcome,
            error,
            after
        );
        results.push(result);
    }
    Ok(combine(&results))
}

/// The actor seam: `deliver_to_workspace` for a Slack `CardTarget`, any error as `DeliverError`.
pub fn deliverer(slack: Slack) -> DeliverCard {
    Arc::new(move |target: CardTarget| {
        let slack = slack.clone();
        Box::pin(async move {
            deliver_to_workspace(&slack, &target.space, &target.entity, target.repo_id)
                .await
                .map_err(|_| DeliverError)
        })
    })
}

fn dropped(answer: SlackResult) -> SendResult {
    SendResult::Drop {
        status: 0,
        reason: answer.error.unwrap_or_else(|| "bad_response".into()),
    }
}

enum CardError {
    Store(StoreError),
    Retry(RetryLater),
}

impl From<StoreError> for CardError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl From<RetryLater> for CardError {
    fn from(error: RetryLater) -> Self {
        Self::Retry(error)
    }
}
