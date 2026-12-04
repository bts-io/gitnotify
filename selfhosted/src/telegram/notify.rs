//! Intents in Telegram, as cloud/src/telegram/notify.ts and TelegramGroupDO.notify (group-do.ts:17): a mention in
//! the repository's topic through the group's hold, or a private message straight out, for the person linked in each
//! following group, a private message once across groups, through the `sends` ledger.

use std::collections::HashSet;

use serde_json::{Value, json};

use super::api::{TelegramResult, telegram_api};
use super::cards::TelegramMessage;
use super::client::{Telegram, TelegramError};
use super::deliver::message_params;
use super::intents::render_telegram_intent;
use super::names::{RouteKind, topic_gone};
use super::people::{Notify, is_telegram_user_id};
use super::render::TelegramRenderOptions;
use super::text::html;
use super::{people, store};
use crate::core::types::{Intent, Person, RepoRef};
use crate::runtime::SendResult;
use crate::runtime::queue::combine;

/// notify.ts:13 telegramMention: a `tg://user?id=` link for the stored id of the linked person on top, the login
/// escaped. Any other id leaves the message as it is.
pub fn telegram_mention(message: &TelegramMessage, user_id: i64, login: &str) -> TelegramMessage {
    let mut message = message.clone();
    if is_telegram_user_id(user_id) {
        message.text = format!(
            "<a href=\"tg://user?id={user_id}\">{}</a>\n{}",
            html(login, 64),
            message.text
        );
    }
    message
}

/// notify.ts:20 deliverTelegramIntent.
pub async fn deliver_intent(
    telegram: &Telegram,
    intent: &Intent,
) -> Result<SendResult, TelegramError> {
    let repo = intent_repo(intent);
    let routes = store::routes_for_repo(&telegram.db, repo.id).await?;
    let mut seen = HashSet::new();
    let chats: Vec<_> = routes
        .iter()
        .map(|r| r.chat_id)
        .filter(|chat| seen.insert(*chat))
        .collect();
    let mut dmd = HashSet::new();
    let mut results = Vec::new();
    let kind = intent_kind(intent);
    for chat in chats {
        let Some(person) = people::person_for(&telegram.db, chat, intent_to(intent)).await? else {
            continue;
        };
        if person.notify == Notify::Off {
            continue;
        }
        let user = person.telegram_user_id;
        if person.notify == Notify::Dm && !dmd.insert(user) {
            continue;
        }
        let how = person.notify.as_str();
        let target = if person.notify == Notify::Dm {
            format!("telegram-dm:{user}")
        } else {
            format!("telegram-mention:{chat}:{user}")
        };
        let already_sent: Option<i64> =
            sqlx::query_scalar("SELECT 1 FROM sends WHERE delivery_id = ? AND target = ?")
                .bind(intent_key(intent))
                .bind(&target)
                .fetch_optional(&telegram.db)
                .await?;
        if already_sent.is_some() {
            tracing::info!(
                msg = "intent",
                intent = kind,
                chat,
                how,
                outcome = "already-sent"
            );
            continue;
        }
        let result = if let Some(token) = telegram
            .config
            .bot_token
            .as_deref()
            .filter(|s| !s.is_empty())
        {
            let body = render_telegram_intent(
                intent,
                &TelegramRenderOptions {
                    interactive: true,
                    people: people::people_in(&telegram.db, chat)
                        .await?
                        .into_iter()
                        .map(|p| p.github_login)
                        .collect(),
                },
            );
            if person.notify == Notify::Dm {
                let params = Value::Object(message_params(user, &body));
                classify_dm(&telegram_api(telegram, token, "sendMessage", &params).await)
            } else {
                let route_kind = if kind.starts_with("review") {
                    RouteKind::Activity
                } else {
                    RouteKind::Deploys
                };
                let route = routes
                    .iter()
                    .find(|r| r.chat_id == chat && r.kind == route_kind)
                    .or_else(|| routes.iter().find(|r| r.chat_id == chat));
                if let Some(route) = route {
                    let mut params =
                        message_params(chat, &telegram_mention(&body, user, &person.github_login));
                    if let Some(thread) = route.thread_id {
                        params.insert("message_thread_id".into(), json!(thread));
                    }
                    let params = Value::Object(params);
                    let result = telegram
                        .groups
                        .telegram_notify(&chat.to_string(), || async {
                            classify_group(
                                &telegram_api(telegram, token, "sendMessage", &params).await,
                            )
                        })
                        .await?;
                    if matches!(&result, SendResult::Drop { reason, .. } if reason == "topic-gone")
                    {
                        store::mark_route_for_repair(
                            &telegram.db,
                            chat,
                            route.thread_id,
                            repo.id,
                            route.kind,
                            telegram.clock.now_ms(),
                        )
                        .await?;
                    }
                    result
                } else {
                    SendResult::Drop {
                        status: 0,
                        reason: "no-route".into(),
                    }
                }
            }
        } else {
            SendResult::Drop {
                status: 0,
                reason: "no-token".into(),
            }
        };
        if matches!(result, SendResult::Sent { .. }) {
            sqlx::query("INSERT INTO sends (delivery_id, target, sent_at) VALUES (?, ?, ?) ON CONFLICT DO NOTHING")
                .bind(intent_key(intent)).bind(&target).bind(telegram.clock.now_ms()).execute(&telegram.db).await?;
        }
        let (outcome, reason, after) = match &result {
            SendResult::Sent { .. } => ("sent", None, None),
            SendResult::Retry { after, .. } => ("retry", None, *after),
            SendResult::Drop { reason, .. } => ("drop", Some(reason.as_str()), None),
        };
        tracing::info!(
            msg = "intent",
            intent = kind,
            chat,
            how,
            outcome,
            reason,
            after
        );
        results.push(result);
    }
    Ok(combine(&results))
}

fn classify_dm(response: &TelegramResult) -> SendResult {
    if response.ok {
        return SendResult::Sent { status: 200 };
    }
    let status = response.error_code.unwrap_or(0);
    let wire_status = u16::try_from(status).unwrap_or(0);
    if status == 403 {
        return SendResult::Drop {
            status: wire_status,
            reason: "dm-blocked".into(),
        };
    }
    if status == 429 {
        return SendResult::Retry {
            status: wire_status,
            after: Some(response.retry_after.unwrap_or(30.0)),
        };
    }
    if status == 0 || status >= 500 {
        return SendResult::Retry {
            status: wire_status,
            after: Some(30.0),
        };
    }
    SendResult::Drop {
        status: wire_status,
        reason: "refused".into(),
    }
}

fn classify_group(response: &TelegramResult) -> SendResult {
    if response.ok {
        return SendResult::Sent { status: 200 };
    }
    let status = response.error_code.unwrap_or(0);
    let wire_status = u16::try_from(status).unwrap_or(0);
    if status == 429 {
        return SendResult::Retry {
            status: wire_status,
            after: Some(response.retry_after.unwrap_or(30.0)),
        };
    }
    if status == 0 || status >= 500 {
        return SendResult::Retry {
            status: wire_status,
            after: Some(30.0),
        };
    }
    let description = response.description.as_deref().unwrap_or("");
    let reason = if topic_gone(description) {
        "topic-gone"
    } else if description
        .to_ascii_lowercase()
        .contains("can't parse entities")
    {
        "bad-html"
    } else {
        "refused"
    };
    SendResult::Drop {
        status: wire_status,
        reason: reason.into(),
    }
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
