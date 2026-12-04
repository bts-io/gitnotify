//! Card delivery to Telegram, as cloud/src/telegram/deliver.ts. A changed PR or run is drawn and posted with
//! `sendMessage` (first time, into the route's topic or the group itself) or edited with `editMessageText`, from the
//! latest stored state. The first retry stops the group's round. Results fold into one with `combine`.

use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::api::{TelegramResult, telegram_api};
use super::cards::TelegramMessage;
use super::client::{Telegram, TelegramError};
use super::names::{RouteKind, topic_gone};
use super::render::{TelegramRenderOptions, render_telegram_pr, render_telegram_run};
use super::store::Route;
use super::{people, store};
use crate::core::store::{EntityState, load_entity};
use crate::runtime::SendResult;
use crate::runtime::actor::{CardTarget, DeliverCard, DeliverError};
use crate::runtime::queue::combine;

/// deliver.ts:23 deliverToGroup: one entity's card in one group.
pub async fn deliver_to_group(
    telegram: &Telegram,
    chat_id: i64,
    entity: &str,
    repo_id: i64,
) -> Result<SendResult, TelegramError> {
    let Some(loaded) = load_entity(&telegram.db, entity).await? else {
        return Ok(SendResult::Sent { status: 0 });
    };
    let kind = match &loaded.state {
        EntityState::Pr(_) => RouteKind::Activity,
        EntityState::Run(_) => RouteKind::Deploys,
    };
    let routes: Vec<_> = store::routes_for_repo(&telegram.db, repo_id)
        .await?
        .into_iter()
        .filter(|r| r.chat_id == chat_id && r.kind == kind)
        .collect();
    if routes.is_empty() {
        return Ok(SendResult::Sent { status: 0 });
    }
    let Some(token) = telegram
        .config
        .bot_token
        .as_deref()
        .filter(|s| !s.is_empty())
    else {
        tracing::warn!(
            msg = "card",
            entity,
            chat = chat_id,
            action = "post",
            outcome = "drop",
            reason = "no-token"
        );
        return Ok(SendResult::Drop {
            status: 0,
            reason: "no-token".into(),
        });
    };
    let body = match &loaded.state {
        EntityState::Pr(state) => Some(render_telegram_pr(state)),
        EntityState::Run(state) => render_telegram_run(
            state,
            &TelegramRenderOptions {
                interactive: true,
                people: people::people_in(&telegram.db, chat_id)
                    .await?
                    .into_iter()
                    .map(|p| p.github_login)
                    .collect(),
            },
        ),
    };
    let mut results = Vec::new();
    for route in &routes {
        let card = CardDelivery {
            telegram,
            entity,
            route,
        };
        let result = card.deliver(token, body.as_ref()).await?;
        let retry = matches!(result, SendResult::Retry { .. });
        results.push(result);
        if retry {
            return Ok(combine(&results));
        }
    }
    Ok(combine(&results))
}

/// The actor seam: `deliver_to_group` for a Telegram `CardTarget` (the space is the chat id in decimal), any error
/// as `DeliverError`.
pub fn deliverer(telegram: Telegram) -> DeliverCard {
    Arc::new(move |target: CardTarget| {
        let telegram = telegram.clone();
        Box::pin(async move {
            let chat = target.space.parse::<i64>().map_err(|_| DeliverError)?;
            deliver_to_group(&telegram, chat, &target.entity, target.repo_id)
                .await
                .map_err(|_| DeliverError)
        })
    })
}

fn retry_result(response: &TelegramResult) -> Option<SendResult> {
    if response.ok {
        return None;
    }
    let status = response.error_code.unwrap_or(0);
    let after = if status == 429 {
        response.retry_after.unwrap_or(30.0)
    } else if status == 0 || status >= 500 {
        30.0
    } else {
        return None;
    };
    Some(SendResult::Retry {
        status: u16::try_from(status).unwrap_or(0),
        after: Some(after),
    })
}

fn has(description: Option<&str>, needle: &str) -> bool {
    description
        .unwrap_or("")
        .to_ascii_lowercase()
        .contains(needle)
}

pub(super) fn message_params(chat: i64, message: &TelegramMessage) -> Map<String, Value> {
    let mut params = Map::new();
    params.insert("chat_id".into(), json!(chat));
    params.insert("text".into(), json!(message.text));
    params.insert("parse_mode".into(), json!("HTML"));
    params.insert("link_preview_options".into(), json!({"is_disabled": true}));
    if let Some(markup) = &message.reply_markup {
        params.insert(
            "reply_markup".into(),
            serde_json::to_value(markup).expect("Telegram keyboard serializes"),
        );
    }
    params
}

struct CardDelivery<'a> {
    telegram: &'a Telegram,
    entity: &'a str,
    route: &'a Route,
}

impl CardDelivery<'_> {
    fn finish(
        &self,
        result: SendResult,
        action: &str,
        response: Option<&TelegramResult>,
        outcome: Option<&str>,
        reason: Option<&str>,
    ) -> SendResult {
        let (default_outcome, drop_reason, after) = match &result {
            SendResult::Sent { .. } => ("sent", None, None),
            SendResult::Retry { after, .. } => ("retry", None, *after),
            SendResult::Drop { reason, .. } => ("drop", Some(reason.as_str()), None),
        };
        tracing::info!(
            msg = "card",
            entity = self.entity,
            chat = self.route.chat_id,
            action,
            outcome = outcome.unwrap_or(default_outcome),
            error = response.and_then(|r| r.error_code),
            reason = reason.or(drop_reason),
            after
        );
        result
    }

    async fn refusal(
        &self,
        response: &TelegramResult,
        action: &str,
    ) -> Result<SendResult, TelegramError> {
        let description = response.description.as_deref();
        let reason = if action != "delete" && topic_gone(description.unwrap_or("")) {
            "topic-gone"
        } else if has(description, "can't parse entities") {
            "bad-html"
        } else {
            "refused"
        };
        if reason == "topic-gone" {
            store::mark_route_for_repair(
                &self.telegram.db,
                self.route.chat_id,
                self.route.thread_id,
                self.route.repo_id,
                self.route.kind,
                self.telegram.clock.now_ms(),
            )
            .await?;
        }
        Ok(self.finish(
            SendResult::Drop {
                status: u16::try_from(response.error_code.unwrap_or(0)).unwrap_or(0),
                reason: reason.into(),
            },
            action,
            Some(response),
            None,
            None,
        ))
    }

    async fn deliver(
        &self,
        token: &str,
        body: Option<&TelegramMessage>,
    ) -> Result<SendResult, TelegramError> {
        let t = self.telegram;
        let chat = self.route.chat_id;
        let thread = self.route.thread_id;
        let existing = store::message_for(&t.db, chat, self.entity, thread).await?;
        let Some(body) = body else {
            let Some(id) = existing else {
                return Ok(self.finish(
                    SendResult::Sent { status: 0 },
                    "delete",
                    None,
                    Some("hidden"),
                    None,
                ));
            };
            let deleted = telegram_api(
                t,
                token,
                "deleteMessage",
                &json!({"chat_id": chat, "message_id": id}),
            )
            .await;
            if let Some(retry) = retry_result(&deleted) {
                return Ok(self.finish(retry, "delete", Some(&deleted), None, None));
            }
            if deleted.ok
                || has(
                    deleted.description.as_deref(),
                    "message to delete not found",
                )
            {
                store::forget_message(&t.db, chat, self.entity, thread).await?;
                return Ok(self.finish(
                    SendResult::Sent { status: 0 },
                    "delete",
                    Some(&deleted),
                    Some("hidden-removed"),
                    None,
                ));
            }
            return self.refusal(&deleted, "delete").await;
        };
        let mut args = message_params(chat, body);
        let mut reason = None;
        if let Some(id) = existing {
            let mut edit_args = args.clone();
            edit_args.insert("message_id".into(), json!(id));
            let edited = telegram_api(t, token, "editMessageText", &Value::Object(edit_args)).await;
            if let Some(retry) = retry_result(&edited) {
                return Ok(self.finish(retry, "edit", Some(&edited), None, None));
            }
            if edited.ok || has(edited.description.as_deref(), "message is not modified") {
                store::save_message(&t.db, chat, self.entity, thread, id, t.clock.now_ms()).await?;
                return Ok(self.finish(
                    SendResult::Sent { status: 0 },
                    "edit",
                    Some(&edited),
                    None,
                    (!edited.ok).then_some("not-modified"),
                ));
            }
            if !has(edited.description.as_deref(), "message to edit not found") {
                return self.refusal(&edited, "edit").await;
            }
            store::forget_message(&t.db, chat, self.entity, thread).await?;
            reason = Some("message-gone");
        }
        if let Some(thread) = thread {
            args.insert("message_thread_id".into(), json!(thread));
        }
        let posted = telegram_api(t, token, "sendMessage", &Value::Object(args)).await;
        if let Some(retry) = retry_result(&posted) {
            return Ok(self.finish(retry, "post", Some(&posted), None, None));
        }
        if !posted.ok {
            return self.refusal(&posted, "post").await;
        }
        let Some(id) = posted
            .result
            .as_ref()
            .and_then(|r| r.get("message_id"))
            .and_then(Value::as_i64)
        else {
            return Ok(self.finish(
                SendResult::Drop {
                    status: 0,
                    reason: "refused".into(),
                },
                "post",
                Some(&posted),
                None,
                None,
            ));
        };
        store::save_message(&t.db, chat, self.entity, thread, id, t.clock.now_ms()).await?;
        Ok(self.finish(
            SendResult::Sent { status: 0 },
            "post",
            Some(&posted),
            None,
            reason,
        ))
    }
}
