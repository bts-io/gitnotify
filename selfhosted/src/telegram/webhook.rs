//! Telegram updates authenticated before parsing. Only commands, membership changes, upgrades and buttons
//! are handled. Sign-in links are sent privately and ordinary message content is never stored or logged.

use axum::{
    Json,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use sqlx::Row;

use super::{
    api::bot_api,
    app::TelegramApp,
    commands::*,
    digest::{DigestCall, digest_command},
    gate::{Gate, may_manage_group},
    people::{self, Notify},
    store,
    text::parse_command,
};
use crate::{
    core::store::StoreError,
    runtime::queue::{Job, Tag, TelegramWorkJob},
    shared::{
        audit::audit,
        connect::Links,
        link::{Platform, Purpose, create_link_session},
    },
};

pub const MAX_BODY: usize = 64 * 1024;

fn s<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    path.iter().try_fold(v, |v, k| v.get(*k))?.as_str()
}
fn int(v: &Value, path: &[&str]) -> Option<i64> {
    path.iter().try_fold(v, |v, k| v.get(*k))?.as_i64()
}
fn json_error(status: StatusCode, text: &str) -> Response {
    (status, Json(json!({"error": text}))).into_response()
}
fn send_message(chat_id: i64, text: &str, message: Option<&Value>, markup: Option<Value>) -> Value {
    let mut reply = json!({"method":"sendMessage", "chat_id":chat_id, "text":text, "parse_mode":"HTML", "link_preview_options":{"is_disabled":true}});
    if let Some(markup) = markup {
        reply["reply_markup"] = markup;
    }
    if let Some(m) = message {
        reply["reply_parameters"] =
            json!({"message_id":m["message_id"],"allow_sending_without_reply":true});
        if m["is_topic_message"] == true
            && let Some(thread) = int(m, &["message_thread_id"])
        {
            reply["message_thread_id"] = json!(thread);
        }
    }
    reply
}
struct Update<'a> {
    kind: &'a str,
    chat: i64,
    command: &'a str,
}
impl Update<'_> {
    fn finish(&self, outcome: &str, reply: Option<Value>) -> Response {
        tracing::info!(
            msg = "telegram",
            update = self.kind,
            chat = self.chat,
            command = self.command,
            outcome
        );
        match reply {
            Some(reply) => Json(reply).into_response(),
            None => StatusCode::OK.into_response(),
        }
    }
    fn answer(&self, m: &Value, text: &str, outcome: &str, markup: Option<Value>) -> Response {
        self.finish(
            outcome,
            Some(send_message(self.chat, text, Some(m), markup)),
        )
    }
}
fn start_button(bot: &str, purpose: &str) -> Value {
    json!({"inline_keyboard":[[{"text":"Open GitNotify","url":format!("https://t.me/{bot}?start={purpose}")}]]})
}
async fn dm(
    app: &TelegramApp,
    user: i64,
    text: &str,
    markup: Option<Value>,
) -> super::api::TelegramResult {
    let mut body = json!({"chat_id":user,"text":text,"parse_mode":"HTML","link_preview_options":{"is_disabled":true}});
    if let Some(markup) = markup {
        body["reply_markup"] = markup;
    }
    bot_api(&app.telegram, "sendMessage", &body).await
}

pub async fn handle_webhook(
    app: &TelegramApp,
    links: &Links,
    headers: &HeaderMap,
    body: &[u8],
) -> Response {
    let now = app.telegram.clock.now_ms();
    if app.webhook_secret.is_none() {
        return json_error(StatusCode::SERVICE_UNAVAILABLE, "not configured");
    }
    if crate::verify::telegram::verify_telegram_secret(
        app.webhook_secret.as_deref(),
        headers
            .get("x-telegram-bot-api-secret-token")
            .and_then(|v| v.to_str().ok()),
    )
    .is_err()
    {
        tracing::warn!(msg = "telegram", outcome = "bad-secret");
        return json_error(StatusCode::UNAUTHORIZED, "invalid secret");
    }
    let value = match serde_json::from_slice::<Value>(body) {
        Ok(v) => v,
        Err(_) => return json_error(StatusCode::BAD_REQUEST, "invalid JSON"),
    };
    match handle_update(app, links, &value, now).await {
        Ok(response) => response,
        Err(_) => {
            tracing::error!(msg = "telegram", outcome = "error");
            (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
        }
    }
}
async fn handle_update(
    app: &TelegramApp,
    links: &Links,
    value: &Value,
    now: i64,
) -> Result<Response, crate::shared::digest::DigestFailed> {
    let kind = [
        "my_chat_member",
        "message",
        "callback_query",
        "edited_message",
    ]
    .into_iter()
    .find(|k| value.get(*k).is_some_and(Value::is_object))
    .unwrap_or("unknown");
    let mut log = Update {
        kind,
        chat: 0,
        command: "",
    };
    let db = &app.telegram.db;
    if kind == "my_chat_member" {
        let u = &value[kind];
        let c = &u["chat"];
        log.chat = int(c, &["id"]).unwrap_or(0);
        let (Some(chat), Some(ty), Some(date), Some(by), Some(status)) = (
            int(c, &["id"]),
            s(c, &["type"]),
            int(u, &["date"]),
            int(u, &["from", "id"]),
            s(u, &["new_chat_member", "status"]),
        ) else {
            return Ok(log.finish("ignored", None));
        };
        if !matches!(ty, "group" | "supergroup") {
            return Ok(log.finish("ignored", None));
        }
        let new = &u["new_chat_member"];
        let status = match status {
            "creator" => "administrator",
            "restricted" if new["is_member"] == false => "left",
            s => s,
        };
        if !matches!(
            status,
            "member" | "administrator" | "restricted" | "left" | "kicked"
        ) {
            return Ok(log.finish("ignored", None));
        }
        let outcome = store::apply_member_change(
            db,
            &store::MemberChange {
                chat_id: chat,
                kind: ty.into(),
                title: s(c, &["title"]).map(str::to_owned),
                is_forum: c["is_forum"] == true,
                public: s(c, &["username"]).is_some_and(|s| !s.is_empty()),
                bot_status: status.into(),
                can_manage_topics: new["can_manage_topics"] == true,
                date,
                by,
            },
            now,
        )
        .await?;
        let was_out = matches!(
            s(u, &["old_chat_member", "status"]),
            Some("left" | "kicked")
        );
        let member = matches!(status, "member" | "administrator")
            || status == "restricted" && new["is_member"] == true;
        let reply = if was_out
            && member
            && matches!(
                outcome,
                store::MemberOutcome::Added | store::MemberOutcome::Public
            ) {
            Some(send_message(
                chat,
                if outcome == store::MemberOutcome::Public {
                    REFUSAL
                } else {
                    WELCOME
                },
                None,
                None,
            ))
        } else {
            None
        };
        return Ok(log.finish(outcome.as_str(), reply));
    }
    if kind == "message" {
        let m = &value[kind];
        let c = &m["chat"];
        log.chat = int(c, &["id"]).unwrap_or(0);
        let (Some(chat), Some(ty), Some(date), Some(message_id)) = (
            int(c, &["id"]),
            s(c, &["type"]),
            int(m, &["date"]),
            int(m, &["message_id"]),
        ) else {
            return Ok(log.finish("dropped", None));
        };
        if let Some(to) = int(m, &["migrate_to_chat_id"]) {
            store::migrate_group(db, chat, to, now).await?;
            return Ok(log.finish("migrated", None));
        }
        if let Some(from) = int(m, &["migrate_from_chat_id"]) {
            store::migrate_group(db, from, chat, now).await?;
            return Ok(log.finish("migrated", None));
        }
        let Some(parsed) = parse_command(m, &app.bot_username) else {
            return Ok(log.finish("dropped", None));
        };
        if parsed.name == "unknown" && !parsed.addressed {
            return Ok(log.finish("dropped", None));
        }
        log.command = parsed.name;
        if app.too_fast(&format!("telegram:cmd:{chat}"), now) {
            return Ok(log.finish("rate-limited", None));
        }
        let answer = |text: &str, outcome: &str, markup| log.answer(m, text, outcome, markup);
        if ty == "private" {
            let text = if parsed.name == "start" {
                match parsed.args.first().map(String::as_str) {
                    Some("connect") => Some(START_CONNECT),
                    Some("link") => Some(START_LINK),
                    Some("notify") => Some(START_NOTIFY),
                    Some("digest") => Some(START_DIGEST),
                    _ => None,
                }
            } else {
                None
            };
            return Ok(answer(
                &text.map(str::to_owned).unwrap_or_else(|| {
                    if matches!(parsed.name, "start" | "help") {
                        help()
                    } else {
                        PRIVATE_CHAT.into()
                    }
                }),
                "replied",
                None,
            ));
        }
        if !matches!(ty, "group" | "supergroup") {
            return Ok(log.finish("dropped", None));
        }
        if s(c, &["username"]).is_some_and(|s| !s.is_empty()) {
            store::mark_group_public(db, chat, date, now).await?;
            return Ok(answer(REFUSAL, "replied", None));
        }
        if !store::seen_by_command(
            db,
            chat,
            ty,
            s(c, &["title"]),
            c["is_forum"] == true,
            date,
            now,
        )
        .await?
        {
            return Ok(log.finish("stale", None));
        }
        let anon = int(m, &["sender_chat", "id"]) == Some(chat);
        let user = int(m, &["from", "id"]);
        let name = parsed.name;
        if matches!(
            name,
            "link" | "notify" | "forget_me" | "connect" | "setup" | "repair" | "status" | "digest"
        ) {
            if anon {
                return Ok(answer(ANONYMOUS, "anonymous", None));
            }
            let Some(user) = user else {
                return Ok(answer(UNKNOWN_ROLE, "unknown-role", None));
            };
            if name == "digest" {
                let reply = digest_command(
                    app,
                    &DigestCall {
                        chat_id: chat,
                        user_id: user,
                        thread_id: if m["is_topic_message"] == true {
                            int(m, &["message_thread_id"])
                        } else {
                            None
                        },
                        title: s(c, &["title"]).map(str::to_owned),
                        args: parsed.args,
                    },
                    now,
                )
                .await?;
                return Ok(answer(
                    &reply.text,
                    if reply.reply_markup.is_some() {
                        "digest-dm-blocked"
                    } else {
                        "digest-replied"
                    },
                    reply.reply_markup,
                ));
            }
            if name == "forget_me" {
                return Ok(answer(
                    FORGET_ASK,
                    "forget-asked",
                    Some(
                        json!({"inline_keyboard":[[{"text":"Yes, forget me","callback_data":format!("forget:yes:{user}")},{"text":"Cancel","callback_data":format!("forget:no:{user}")}]]}),
                    ),
                ));
            }
            if name == "notify" {
                let how = parsed
                    .args
                    .first()
                    .map(|s| s.to_lowercase())
                    .unwrap_or_default();
                let notify = match how.as_str() {
                    "dm" => Notify::Dm,
                    "mention" => Notify::Mention,
                    "off" => Notify::Off,
                    _ => return Ok(answer(NOTIFY_ASK, "replied", None)),
                };
                if people::person_by_user(db, chat, user).await?.is_none() {
                    return Ok(answer(NOT_LINKED, "replied", None));
                }
                if notify == Notify::Dm {
                    let r = dm(app, user, &notify_dm_confirm(s(c, &["title"])), None).await;
                    if !r.ok {
                        return Ok(if r.error_code == Some(403) {
                            answer(
                                NOTIFY_DM_BLOCKED,
                                "notify-blocked",
                                Some(start_button(&app.bot_username, "notify")),
                            )
                        } else {
                            answer(DM_FAILED, "dm-failed", None)
                        });
                    }
                }
                people::set_notify(db, chat, user, notify).await?;
                audit(
                    db,
                    &format!("telegram:{user}"),
                    "person.notify",
                    &format!("{chat}:{how}"),
                    now,
                )
                .await?;
                return Ok(answer(
                    match notify {
                        Notify::Dm => DONE_DM,
                        Notify::Mention => DONE_MENTION,
                        Notify::Off => DONE_OFF,
                    },
                    "notify-set",
                    None,
                ));
            }
            if name != "status" {
                let key = if matches!(name, "setup" | "repair") {
                    "setup"
                } else {
                    name
                };
                if app.too_fast(&format!("telegram:{key}:{chat}:{user}"), now) {
                    return Ok(answer(SLOW_DOWN, "rate-limited", None));
                }
            }
            if name != "link" {
                match may_manage_group(&app.telegram, chat, user).await {
                    Gate::NotAllowed => {
                        return Ok(answer(
                            &format!("/{name} needs a group admin."),
                            "not-allowed",
                            None,
                        ));
                    }
                    Gate::Unknown => return Ok(answer(UNKNOWN_ROLE, "unknown-role", None)),
                    Gate::Ok => {}
                }
            }
            if matches!(name, "link" | "connect") {
                if !links.configured || app.public_url.is_none() {
                    return Ok(answer(NOT_CONFIGURED, "not-configured", None));
                }
                let purpose = if name == "link" {
                    Purpose::Link
                } else {
                    Purpose::Connect
                };
                let nonce = create_link_session(
                    db,
                    Platform::Telegram,
                    &chat.to_string(),
                    &user.to_string(),
                    purpose,
                    now,
                )
                .await?;
                let text = if name == "link" {
                    link_dm(s(c, &["title"]))
                } else {
                    connect_dm(s(c, &["title"]))
                };
                let r=dm(app,user,&text,Some(json!({"inline_keyboard":[[{"text":"Sign in with GitHub","url":format!("{}{}",app.public_url.as_deref().unwrap_or(""),Platform::Telegram.connect_path(&nonce))}]]}))).await;
                return Ok(if r.ok {
                    audit(
                        db,
                        &format!("telegram:{user}"),
                        &format!("{name}.start"),
                        &chat.to_string(),
                        now,
                    )
                    .await?;
                    answer(
                        DM_SENT,
                        if name == "link" {
                            "link-sent"
                        } else {
                            "dm-sent"
                        },
                        None,
                    )
                } else if r.error_code == Some(403) {
                    answer(
                        if name == "link" {
                            LINK_BLOCKED
                        } else {
                            DM_BLOCKED
                        },
                        if name == "link" {
                            "link-blocked"
                        } else {
                            "dm-blocked"
                        },
                        Some(start_button(&app.bot_username, name)),
                    )
                } else {
                    answer(DM_FAILED, "dm-failed", None)
                });
            }
            if name == "status" {
                let Some(group) = store::group_by_chat(db, chat).await? else {
                    return Ok(log.finish("stale", None));
                };
                let repos = store::connected_repos(db, chat).await?;
                let routes = store::routes_in(db, chat).await?;
                let people = people::people_in(db, chat).await?;
                let team=sqlx::query("SELECT thread_id, tz, times FROM telegram_digests WHERE chat_id = ? AND kind = 'team' AND via != 'off'").bind(chat).fetch_optional(db).await?;
                let team = team
                    .map(|r| -> Result<TeamDigest, StoreError> {
                        Ok(TeamDigest {
                            thread_id: r.try_get("thread_id")?,
                            tz: r.try_get("tz")?,
                            times: serde_json::from_str(r.try_get("times")?)?,
                        })
                    })
                    .transpose()?;
                let personal:i64=sqlx::query_scalar("SELECT count(*) n FROM telegram_digests WHERE chat_id = ? AND kind = 'person' AND via != 'off'").bind(chat).fetch_one(db).await?;
                let email: Option<String> = sqlx::query_scalar(
                    "SELECT status FROM telegram_email_relays WHERE chat_id = ?",
                )
                .bind(chat)
                .fetch_optional(db)
                .await?;
                return Ok(answer(
                    &status(
                        &group,
                        &repos,
                        &routes,
                        &people,
                        user,
                        &Digests {
                            team,
                            personal,
                            email: if app.email.built_in() {
                                "built in".into()
                            } else {
                                email.unwrap_or_else(|| "off".into())
                            },
                        },
                    ),
                    "replied",
                    None,
                ));
            }
            if name == "setup" {
                let repos = store::connected_repos(db, chat).await?;
                if repos.is_empty() {
                    return Ok(answer(
                        "<b>Nothing to set up</b>\nConnect repositories first with /connect.",
                        "replied",
                        None,
                    ));
                }
                if repos.iter().all(|r| r.routed) {
                    return Ok(answer(
                        "Every connected repository already has its place. /repair fixes anything missing. /connect adds more repositories.",
                        "replied",
                        None,
                    ));
                }
                if repos.len() > 50 {
                    return Ok(answer(
                        "A group can follow up to 50 repositories. Disconnecting comes later.",
                        "replied",
                        None,
                    ));
                }
            }
            let job = TelegramWorkJob {
                chat_id: chat,
                user_id: user,
                message_id,
                thread_id: if m["is_topic_message"] == true {
                    int(m, &["message_thread_id"])
                } else {
                    None
                },
                tag: Tag {
                    delivery_id: format!("telegram-{name}:{chat}"),
                    event: format!("telegram-{name}"),
                    repo: "-".into(),
                },
            };
            app.queue
                .send(&if name == "setup" {
                    Job::TelegramSetup(job)
                } else {
                    Job::TelegramRepair(job)
                })
                .await?;
            return Ok(answer(
                if name == "setup" {
                    "Setting up… GitNotify posts the result here when it's done."
                } else {
                    "Checking GitNotify's topics…"
                },
                "queued",
                None,
            ));
        }
        return Ok(answer(
            &if name == "unknown" { unknown() } else { help() },
            "replied",
            None,
        ));
    }
    if kind == "callback_query" {
        let q = &value[kind];
        log.chat = int(q, &["message", "chat", "id"]).unwrap_or(0);
        return Ok(
            match super::interactions::handle_callback(app, q, now).await {
                Ok(reply) => log.finish("callback", reply),
                Err(_) => {
                    tracing::error!(msg = "telegram-callback", outcome = "error");
                    (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
                }
            },
        );
    }
    Ok(log.finish("dropped", None))
}
