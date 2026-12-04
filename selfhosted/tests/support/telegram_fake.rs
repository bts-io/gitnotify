//! A stateful fake of the Telegram Bot API for the webhook, command, setup, repair, button and admin tests, as the
//! `fakeTelegram` of cloud/tests/integration/telegram-fake.ts and the admin stub of telegram-admin.test.ts:
//! `getChatMember`, `sendMessage`, `editMessageText`, `createForumTopic`, `editForumTopic`, `setWebhook`,
//! `setMyCommands` and `getWebhookInfo` as JSON posts to `/bot<token>/<method>`. Built like the recording fake of
//! tests/telegram_deliver.rs: an axum server on 127.0.0.1 that records every call.
#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

/// The bot's own user id: the part of the test token before the colon.
pub const BOT_ID: i64 = 123_456_789;

#[derive(Debug, Clone)]
pub struct Call {
    /// The request path, `/bot<token>/<method>`.
    pub path: String,
    pub token: String,
    pub method: String,
    /// The JSON body as sent, with its key order.
    pub body: Value,
    pub raw: String,
}

/// A forum topic the fake knows: its group, name, colour, and whether someone deleted it.
#[derive(Debug, Clone, PartialEq)]
pub struct Topic {
    pub chat: i64,
    pub name: String,
    pub color: i64,
    pub gone: bool,
}

/// What `getChatMember` says about the bot itself.
#[derive(Debug, Clone)]
pub enum Bot {
    Member {
        status: &'static str,
        can_manage_topics: bool,
    },
    Error(String),
}

pub struct World {
    /// `getChatMember` answers for people. Anyone not listed is a plain `member`.
    pub roles: HashMap<i64, &'static str>,
    /// `getChatMember` fails with this description (400) for everyone but the bot.
    pub member_error: Option<String>,
    pub bot: Bot,
    /// `sendMessage` to a private chat (a positive id) answers 403, as for a user who never pressed Start.
    pub dm_blocked: bool,
    /// `sendMessage` to a private chat fails with a 400 and this description.
    pub dm_error: Option<String>,
    /// `sendMessage` into a group answers 429 with this `retry_after`, once.
    pub limit_group_send: Option<i64>,
    /// `editMessageText` fails with a 400 and this description.
    pub edit_error: Option<String>,
    /// `createForumTopic` refuses with this description (400).
    pub create_error: Option<String>,
    /// The Nth `createForumTopic` (1-based) answers 429 with this `retry_after`, once.
    pub limit_create: Option<(usize, i64)>,
    pub creates: usize,
    pub limited: bool,
    /// `createForumTopic` answers `ok` without a `message_thread_id`.
    pub create_garbage: bool,
    /// `editForumTopic` refuses every probe with this description (400), whatever the topic.
    pub probe_error: Option<String>,
    /// The method that answers 400 `Bad Request: bad webhook` (`setWebhook` or `setMyCommands`).
    pub refuse: Option<&'static str>,
    /// `getWebhookInfo`'s `result`.
    pub webhook_info: Value,
    /// Topics by thread id.
    pub topics: BTreeMap<i64, Topic>,
    pub next_thread: i64,
    pub next_message: i64,
    pub calls: Vec<Call>,
}

impl Default for World {
    fn default() -> Self {
        World {
            roles: HashMap::new(),
            member_error: None,
            bot: Bot::Member {
                status: "administrator",
                can_manage_topics: true,
            },
            dm_blocked: false,
            dm_error: None,
            limit_group_send: None,
            edit_error: None,
            create_error: None,
            limit_create: None,
            creates: 0,
            limited: false,
            create_garbage: false,
            probe_error: None,
            refuse: None,
            webhook_info: Value::Null,
            topics: BTreeMap::new(),
            next_thread: 1001,
            next_message: 9001,
            calls: Vec::new(),
        }
    }
}

#[derive(Clone)]
pub struct Fake {
    pub base: String,
    pub world: Arc<Mutex<World>>,
}

fn json_reply(status: u16, body: Value) -> Response {
    (StatusCode::from_u16(status).unwrap(), axum::Json(body)).into_response()
}

fn refuse(code: u16, description: &str) -> Response {
    json_reply(
        code,
        json!({"ok": false, "error_code": code, "description": description}),
    )
}

fn limited(after: i64) -> Response {
    json_reply(
        429,
        json!({
            "ok": false,
            "error_code": 429,
            "description": format!("Too Many Requests: retry after {after}"),
            "parameters": {"retry_after": after},
        }),
    )
}

impl Fake {
    pub async fn start() -> Fake {
        let world: Arc<Mutex<World>> = Arc::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let w = world.clone();
        let app = Router::new().fallback(move |uri: Uri, body: Bytes| {
            let world = w.clone();
            async move { answer(&world, uri, body) }
        });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Fake { base, world }
    }

    pub fn world(&self) -> std::sync::MutexGuard<'_, World> {
        self.world.lock().unwrap()
    }

    pub fn calls(&self) -> Vec<Call> {
        self.world().calls.clone()
    }

    pub fn take(&self) -> Vec<Call> {
        std::mem::take(&mut self.world().calls)
    }

    pub fn methods(&self) -> Vec<String> {
        self.calls().into_iter().map(|c| c.method).collect()
    }

    /// The bodies of every `sendMessage`.
    pub fn sent(&self) -> Vec<Value> {
        self.calls()
            .into_iter()
            .filter(|c| c.method == "sendMessage")
            .map(|c| c.body)
            .collect()
    }

    /// The bodies of every call of `method`.
    pub fn bodies(&self, method: &str) -> Vec<Value> {
        self.calls()
            .into_iter()
            .filter(|c| c.method == method)
            .map(|c| c.body)
            .collect()
    }

    /// A topic made by an earlier setup.
    pub fn existing(&self, thread: i64, chat: i64, name: &str) {
        self.world().topics.insert(
            thread,
            Topic {
                chat,
                name: name.into(),
                color: 0x6fb9f0,
                gone: false,
            },
        );
    }

    /// Someone deleted the topic.
    pub fn remove(&self, thread: i64) {
        if let Some(t) = self.world().topics.get_mut(&thread) {
            t.gone = true;
        }
    }

    pub fn set_role(&self, user: i64, role: &'static str) {
        self.world().roles.insert(user, role);
    }
}

fn answer(world: &Arc<Mutex<World>>, uri: Uri, body: Bytes) -> Response {
    let path = uri.path().to_string();
    let (token, method) = path
        .strip_prefix("/bot")
        .and_then(|rest| rest.rsplit_once('/'))
        .map(|(t, m)| (t.to_string(), m.to_string()))
        .unwrap_or_default();
    let raw = String::from_utf8_lossy(&body).to_string();
    let parsed: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    let mut w = world.lock().unwrap();
    w.calls.push(Call {
        path,
        token,
        method: method.clone(),
        body: parsed.clone(),
        raw,
    });
    let chat = parsed["chat_id"].as_i64().unwrap_or(0);
    match method.as_str() {
        "getChatMember" => {
            let user = parsed["user_id"].as_i64().unwrap_or(0);
            if user == BOT_ID {
                return match w.bot.clone() {
                    Bot::Error(e) => refuse(400, &e),
                    Bot::Member {
                        status,
                        can_manage_topics,
                    } => {
                        let mut result = json!({
                            "status": status,
                            "user": {"id": BOT_ID, "is_bot": true, "first_name": "GitNotify"},
                        });
                        if status == "administrator" {
                            result["can_manage_topics"] = json!(can_manage_topics);
                        }
                        json_reply(200, json!({"ok": true, "result": result}))
                    }
                };
            }
            if let Some(e) = w.member_error.clone() {
                return refuse(400, &e);
            }
            let status = w.roles.get(&user).copied().unwrap_or("member");
            json_reply(
                200,
                json!({"ok": true, "result": {"status": status, "user": {"id": user, "is_bot": false, "first_name": format!("User {user}")}}}),
            )
        }
        "sendMessage" => {
            if chat > 0 {
                if w.dm_blocked {
                    return refuse(
                        403,
                        "Forbidden: bot can't initiate conversation with a user",
                    );
                }
                if let Some(e) = w.dm_error.clone() {
                    return refuse(400, &e);
                }
            } else if let Some(after) = w.limit_group_send.take() {
                return limited(after);
            }
            let id = w.next_message;
            w.next_message += 1;
            json_reply(
                200,
                json!({"ok": true, "result": {"message_id": id, "chat": {"id": parsed["chat_id"]}}}),
            )
        }
        "editMessageText" => match w.edit_error.clone() {
            Some(e) => refuse(400, &e),
            None => json_reply(
                200,
                json!({"ok": true, "result": {"message_id": parsed["message_id"], "chat": {"id": parsed["chat_id"]}}}),
            ),
        },
        "createForumTopic" => {
            w.creates += 1;
            if let Some((nth, after)) = w.limit_create
                && w.creates == nth
                && !w.limited
            {
                w.limited = true;
                return limited(after);
            }
            if let Some(e) = w.create_error.clone() {
                return refuse(400, &e);
            }
            if w.create_garbage {
                return json_reply(200, json!({"ok": true, "result": {"name": parsed["name"]}}));
            }
            let thread = w.next_thread;
            w.next_thread += 1;
            w.topics.insert(
                thread,
                Topic {
                    chat,
                    name: parsed["name"].as_str().unwrap_or_default().into(),
                    color: parsed["icon_color"].as_i64().unwrap_or(0),
                    gone: false,
                },
            );
            json_reply(
                200,
                json!({"ok": true, "result": {"message_thread_id": thread, "name": parsed["name"], "icon_color": parsed["icon_color"]}}),
            )
        }
        "editForumTopic" => {
            if let Some(e) = w.probe_error.clone() {
                return refuse(400, &e);
            }
            let thread = parsed["message_thread_id"].as_i64().unwrap_or(0);
            match w.topics.get(&thread) {
                Some(t) if !t.gone && t.chat == chat => {
                    if parsed.get("name").is_none() && parsed.get("icon_custom_emoji_id").is_none()
                    {
                        refuse(400, "Bad Request: TOPIC_NOT_MODIFIED")
                    } else {
                        json_reply(200, json!({"ok": true, "result": true}))
                    }
                }
                _ => refuse(400, "Bad Request: TOPIC_ID_INVALID"),
            }
        }
        "setWebhook" | "setMyCommands" => {
            if w.refuse
                == Some(if method == "setWebhook" {
                    "setWebhook"
                } else {
                    "setMyCommands"
                })
            {
                return refuse(400, "Bad Request: bad webhook");
            }
            json_reply(200, json!({"ok": true, "result": true}))
        }
        "getWebhookInfo" => {
            if w.refuse == Some("getWebhookInfo") {
                return refuse(400, "Bad Request: bad webhook");
            }
            json_reply(200, json!({"ok": true, "result": w.webhook_info.clone()}))
        }
        _ => refuse(404, "Not Found: method not found"),
    }
}
