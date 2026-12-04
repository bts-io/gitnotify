//! Private callback answers for forgetting a link and changing incident ownership.
use super::{
    api::bot_api,
    app::TelegramApp,
    people::{forget_person, person_by_user, person_for},
    store::routes_for_repo,
};
use crate::{
    core::{
        run::RunKind,
        store::StoreError,
        text::utf16_prefix,
        types::{IncidentStatus, Person as GithubPerson},
    },
    runtime::{
        ownership::{Ownership, change_incident_owner, incident_by_id, parse_ownership_id},
        queue::{FactJob, IntentJob, Job, Tag},
    },
    shared::{audit::audit, ownership::ownership_follow_ups},
};
use serde_json::{Value, json};

fn s<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    path.iter().try_fold(v, |v, k| v.get(*k))?.as_str()
}
fn int(v: &Value, path: &[&str]) -> Option<i64> {
    path.iter().try_fold(v, |v, k| v.get(*k))?.as_i64()
}
struct Callback<'a> {
    id: &'a str,
    chat: i64,
    action: &'static str,
    incident: i64,
}
impl Callback<'_> {
    fn answer(&self, text: &str, outcome: &str) -> Option<Value> {
        tracing::info!(
            msg = "telegram-callback",
            chat = self.chat,
            action = self.action,
            incident = self.incident,
            outcome
        );
        let mut reply = json!({"method":"answerCallbackQuery","callback_query_id":self.id});
        if !text.is_empty() {
            reply["text"] = json!(utf16_prefix(text, 200));
        }
        Some(reply)
    }
}
pub async fn handle_callback(
    app: &TelegramApp,
    query: &Value,
    now: i64,
) -> Result<Option<Value>, StoreError> {
    let chat = int(query, &["message", "chat", "id"]).unwrap_or(0);
    let user = int(query, &["from", "id"]).unwrap_or(0);
    let id = s(query, &["id"]).unwrap_or("");
    if !(1..=30).contains(&id.len()) || !id.bytes().all(|b| b.is_ascii_digit()) {
        tracing::warn!(
            msg = "telegram-callback",
            chat,
            action = "unknown",
            incident = 0,
            outcome = "bad-callback"
        );
        return Ok(None);
    }
    let mut log = Callback {
        id,
        chat,
        action: "unknown",
        incident: 0,
    };
    if !query["message"].is_object() {
        return Ok(log.answer("", "inaccessible"));
    }
    let Some(data) = s(query, &["data"]).filter(|s| !s.is_empty()) else {
        return Ok(log.answer("This button isn't recognised.", "unknown-button"));
    };
    let forget = data
        .strip_prefix("forget:yes:")
        .map(|s| (true, s))
        .or_else(|| data.strip_prefix("forget:no:").map(|s| (false, s)))
        .filter(|(_, s)| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
    let db = &app.telegram.db;
    if let Some((yes, owner)) = forget {
        log.action = "forget";
        if user.to_string() != owner {
            return Ok(log.answer(
                "Only the person who ran /forget_me can answer this.",
                "not-allowed",
            ));
        }
        let text = if yes {
            let (linked, records) = forget_person(db, chat, user, now).await?;
            if linked + records > 0 {
                format!(
                    "Done: your GitNotify link in this group{} and {records} notification record(s) are gone. GitNotify won't notify you here unless you link again.",
                    if linked == 0 { " (none existed)" } else { "" }
                )
            } else {
                "Nothing to forget: GitNotify holds no link or notification records for you in this group.".into()
            }
        } else {
            "Nothing removed.".into()
        };
        let edited=bot_api(&app.telegram,"editMessageText",&json!({"chat_id":chat,"message_id":query["message"]["message_id"],"text":text,"parse_mode":"HTML"})).await;
        if !edited.ok {
            tracing::warn!(
                msg = "telegram-callback",
                chat,
                action = log.action,
                incident = log.incident,
                outcome = "edit-failed"
            );
        }
        return Ok(log.answer("", if yes { "forgotten" } else { "cancelled" }));
    }
    let Some(parsed) = parse_ownership_id(data) else {
        return Ok(log.answer("This button isn't recognised.", "unknown-button"));
    };
    let incident = match &parsed {
        Ownership::Take { id } => {
            log.action = "take";
            *id
        }
        Ownership::Give { id, .. } => {
            log.action = "give";
            *id
        }
    };
    log.incident = incident;
    let resolved = "This incident is already resolved, so there's nothing to own.";
    let Some(row) = incident_by_id(db, incident)
        .await?
        .filter(|r| r.status == IncidentStatus::Open)
    else {
        return Ok(log.answer(resolved, "not-open"));
    };
    let routes = routes_for_repo(db, row.repo_id).await?;
    let private = s(query, &["message", "chat", "type"]) == Some("private");
    let mut chats = Vec::new();
    if private {
        for r in &routes {
            if !chats.contains(&r.chat_id) {
                chats.push(r.chat_id);
            }
        }
    } else {
        chats.push(chat);
    }
    let mut clicker = None;
    let mut target = None;
    let mut group = None;
    let mut presser_linked = false;
    for c in chats {
        let Some(person) = person_by_user(db, c, user).await? else {
            continue;
        };
        presser_linked = true;
        let recipient = match &parsed {
            Ownership::Give { to, .. } => {
                person_for(
                    db,
                    c,
                    &GithubPerson {
                        login: to.clone(),
                        id: None,
                    },
                )
                .await?
            }
            Ownership::Take { .. } => Some(person.clone()),
        };
        if private && recipient.is_none() {
            continue;
        }
        clicker = Some(person);
        target = recipient;
        group = Some(c);
        break;
    }
    if !presser_linked {
        return Ok(log.answer(
            "Only people linked to GitNotify in this group can change who owns an incident.",
            "not-allowed",
        ));
    }
    if group.is_some_and(|c| !routes.iter().any(|r| r.chat_id == c)) {
        return Ok(log.answer(
            "This group doesn't follow that repository.",
            "not-following",
        ));
    }
    let (Some(clicker), Some(target)) = (clicker, target) else {
        return Ok(log.answer(
            "That person isn't linked in this group.",
            "target-not-linked",
        ));
    };
    let new_owner = target.github_login;
    let Some(fresh) = change_incident_owner(db, &row, &new_owner, now).await? else {
        return Ok(log.answer(resolved, "not-open"));
    };
    audit(
        db,
        &format!("telegram:{user}"),
        "incident.owner",
        &format!("{}:{new_owner}", row.id),
        now,
    )
    .await?;
    let interaction = format!("telegram:{id}");
    let out = ownership_follow_ups(&fresh, &interaction, &clicker.github_login, &new_owner, now);
    let tag = Tag {
        delivery_id: format!("own:{interaction}"),
        event: "interaction".into(),
        repo: fresh.repo,
    };
    let jobs: Vec<_> = out
        .facts
        .into_iter()
        .map(|fact| {
            Job::Fact(FactJob {
                tag: tag.clone(),
                fact,
            })
        })
        .chain(out.intents.into_iter().map(|intent| {
            Job::Intent(IntentJob {
                tag: tag.clone(),
                intent,
            })
        }))
        .collect();
    if app.queue.send_batch(&jobs).await.is_err() {
        tracing::error!(
            msg = "telegram-callback",
            chat,
            action = log.action,
            incident,
            outcome = "enqueue-failed"
        );
    }
    let what = if row.kind == RunKind::Ci {
        format!("CI on {}", row.scope)
    } else {
        row.label
            .unwrap_or_else(|| format!("the {} deploy", row.scope))
    };
    let text = if new_owner == clicker.github_login {
        format!("🔧 You own {what} now. The cards will update in a moment.")
    } else {
        format!("👉 Handed {what} to {new_owner}. They'll hear about it if they're linked here.")
    };
    Ok(log.answer(&text, "owner-changed"))
}
