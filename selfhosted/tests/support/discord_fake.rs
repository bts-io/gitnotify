//! A stateful fake of Discord for the setup, repair, admin and interaction tests, as the `fakeDiscord` of
//! cloud/tests/integration/setup.test.ts:15: channels and webhooks the bot creates, deletable by the test, the
//! spinner emoji, permission overwrites, deferred reply edits and command registration. Built like the request
//! recording fake of tests/discord_deliver.rs: an axum server on 127.0.0.1 that records every request.
#![allow(dead_code)]

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};

/// The fake's application (and bot user) id.
pub const APP: &str = "1552402417423745025";
/// The server every webhook belongs to unless the test gives it another one.
pub const GUILD: &str = "800000000000000008";
/// The bytes the fake CDN serves as the bot's picture: base64 `iVBORw==`.
pub const PICTURE: [u8; 4] = [137, 80, 78, 71];

#[derive(Debug, Clone)]
pub struct Call {
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    pub body: Value,
    pub authorization: Option<String>,
    pub user_agent: Option<String>,
    pub content_type: Option<String>,
}

/// A webhook the fake knows: its channel, server and picture.
#[derive(Debug, Clone)]
pub struct Hook {
    pub channel: String,
    pub guild: String,
    pub avatar: Option<String>,
}

#[derive(Default)]
pub struct World {
    pub next: u64,
    /// Channel id to channel object, in creation order.
    pub channels: Map<String, Value>,
    /// Webhook id to webhook, in creation order.
    pub webhooks: Vec<(String, Hook)>,
    pub emojis: Vec<Value>,
    /// Channels the bot gets 403 for (it was removed from the server).
    pub hidden: HashSet<String>,
    /// Bodies of `PATCH /webhooks/{app}/{token}/messages/@original`.
    pub edits: Vec<Value>,
    /// The bot user has a picture.
    pub avatar: bool,
    /// Servers `GET /guilds/{id}` answers 404 for.
    pub gone_guilds: HashSet<String>,
    /// `POST /guilds/{id}/channels` answers 403 (missing permission).
    pub refuse_channels: bool,
    /// Discord users whose DMs answer 403 code 50007.
    pub blocked_dms: HashSet<String>,
    pub calls: Vec<Call>,
}

#[derive(Clone)]
pub struct Fake {
    pub base: String,
    pub world: Arc<Mutex<World>>,
}

fn json_reply(status: u16, body: Value) -> Response {
    (StatusCode::from_u16(status).unwrap(), axum::Json(body)).into_response()
}

fn empty(status: u16) -> Response {
    StatusCode::from_u16(status).unwrap().into_response()
}

impl Fake {
    pub async fn start() -> Fake {
        let world: Arc<Mutex<World>> = Arc::new(Mutex::new(World {
            next: 5000,
            ..World::default()
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let w = world.clone();
        let app = Router::new().fallback(
            move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
                let world = w.clone();
                async move {
                    let header = |n: &str| {
                        headers
                            .get(n)
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_string)
                    };
                    let call = Call {
                        method: method.to_string(),
                        path: uri.path().to_string(),
                        query: uri.query().map(str::to_string),
                        body: if body.is_empty() {
                            Value::Null
                        } else {
                            serde_json::from_slice(&body).unwrap_or_else(|_| {
                                Value::String(String::from_utf8_lossy(&body).into())
                            })
                        },
                        authorization: header("authorization"),
                        user_agent: header("user-agent"),
                        content_type: header("content-type"),
                    };
                    let mut world = world.lock().unwrap();
                    world.calls.push(call.clone());
                    answer(&mut world, &call)
                }
            },
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Fake { base, world }
    }

    /// The API base the Discord client is given.
    pub fn api(&self) -> String {
        format!("{}/api/v10", self.base)
    }

    /// The URL of a webhook the fake knows, as the bot's own creation builds it.
    pub fn hook_url(&self, id: &str, token: &str) -> String {
        format!("{}/api/webhooks/{id}/{token}", self.base)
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

    /// The channels in creation order.
    pub fn channels(&self) -> Vec<Value> {
        self.world().channels.values().cloned().collect()
    }

    pub fn last_edit(&self) -> Value {
        self.world().edits.last().cloned().unwrap_or(Value::Null)
    }

    /// Adds a webhook the fake knows, as one made outside GitNotify.
    pub fn add_hook(&self, id: &str, channel: &str, guild: &str) {
        self.world().webhooks.push((
            id.into(),
            Hook {
                channel: channel.into(),
                guild: guild.into(),
                avatar: None,
            },
        ));
    }
}

fn segments(path: &str) -> Vec<&str> {
    path.trim_start_matches('/').split('/').collect()
}

fn answer(w: &mut World, call: &Call) -> Response {
    let method = call.method.as_str();
    let s = segments(&call.path);
    // The CDN: the bot's picture.
    if s.first() == Some(&"avatars") || s.first() == Some(&"app-icons") {
        return (StatusCode::OK, PICTURE.to_vec()).into_response();
    }
    // Webhook URLs (the webhook token authorises them): /api/webhooks/{id}/{token}[/messages/{m}].
    if s.len() >= 4 && s[0] == "api" && s[1] == "webhooks" {
        let id = s[2];
        if s.len() == 4 && method == "GET" {
            return match w.webhooks.iter().find(|(i, _)| i == id) {
                Some((_, h)) => json_reply(
                    200,
                    json!({
                        "id": id,
                        "guild_id": h.guild,
                        "channel_id": h.channel,
                        "application_id": APP,
                        "avatar": if h.avatar.is_some() { json!("hash") } else { Value::Null },
                    }),
                ),
                None => json_reply(404, json!({"code": 10015})),
            };
        }
        if s.len() == 6 && s[4] == "messages" && method == "DELETE" {
            return empty(204);
        }
        // Executing a webhook (`?wait=true`): the posted message.
        if s.len() == 4 && method == "POST" {
            if w.webhooks.iter().any(|(i, _)| i == id) {
                let message = w.next.to_string();
                w.next += 1;
                return json_reply(200, json!({"id": message}));
            }
            return json_reply(404, json!({"code": 10015}));
        }
        return json_reply(404, json!({}));
    }
    if s.len() < 2 || s[0] != "api" || s[1] != "v10" {
        return json_reply(404, json!({}));
    }
    let s = &s[2..];
    match (method, s) {
        ("GET", ["users", "@me"]) => json_reply(
            200,
            json!({"id": APP, "avatar": if w.avatar { json!("abc123") } else { Value::Null }}),
        ),
        ("GET", ["applications", "@me"]) => json_reply(200, json!({"id": APP, "icon": null})),
        ("GET", ["applications", app, "emojis"]) if *app == APP => {
            json_reply(200, json!({"items": w.emojis}))
        }
        ("POST", ["applications", app, "emojis"]) if *app == APP => {
            let id = w.next.to_string();
            w.next += 1;
            let name = call.body["name"].clone();
            w.emojis.push(json!({"id": id, "name": name}));
            json_reply(201, json!({"id": id, "name": name, "animated": true}))
        }
        ("PUT", ["applications", app, "commands"]) if *app == APP => {
            let names: Vec<Value> = call
                .body
                .as_array()
                .map(|list| list.iter().map(|c| json!({"name": c["name"]})).collect())
                .unwrap_or_default();
            json_reply(200, Value::Array(names))
        }
        // A DM channel with the recipient, then a message in it. `blocked_dms` answers 50007.
        ("POST", ["users", "@me", "channels"]) => {
            let to = call.body["recipient_id"].as_str().unwrap_or("").to_string();
            json_reply(200, json!({"id": format!("dm-{to}")}))
        }
        ("POST", ["channels", id, "messages"]) if id.starts_with("dm-") => {
            if w.blocked_dms.contains(&id[3..]) {
                return json_reply(403, json!({"code": 50007}));
            }
            let message = w.next.to_string();
            w.next += 1;
            json_reply(200, json!({"id": message}))
        }
        ("GET", ["guilds", id]) => {
            if w.gone_guilds.contains(*id) {
                json_reply(404, json!({"code": 10004}))
            } else {
                json_reply(200, json!({"id": id}))
            }
        }
        ("POST", ["guilds", _, "channels"]) if w.refuse_channels => {
            json_reply(403, json!({"code": 50013}))
        }
        ("POST", ["guilds", _, "channels"]) => {
            let id = w.next.to_string();
            w.next += 1;
            let mut channel = Map::new();
            channel.insert("id".into(), json!(id));
            if let Some(body) = call.body.as_object() {
                for (k, v) in body {
                    channel.insert(k.clone(), v.clone());
                }
            }
            w.channels.insert(id.clone(), Value::Object(channel));
            json_reply(201, json!({"id": id}))
        }
        ("GET", ["channels", id]) => {
            if w.hidden.contains(*id) {
                json_reply(403, json!({"code": 50001}))
            } else {
                match w.channels.get(*id) {
                    Some(c) => json_reply(200, c.clone()),
                    None => json_reply(404, json!({"code": 10003})),
                }
            }
        }
        ("PATCH", ["channels", id]) => match w.channels.get_mut(*id) {
            Some(Value::Object(c)) => {
                if let Some(body) = call.body.as_object() {
                    for (k, v) in body {
                        c.insert(k.clone(), v.clone());
                    }
                }
                json_reply(200, Value::Object(c.clone()))
            }
            _ => json_reply(404, json!({"code": 10003})),
        },
        (_, ["channels", channel, "permissions", role]) => match w.channels.get_mut(*channel) {
            Some(Value::Object(c)) => {
                let mut list: Vec<Value> = c
                    .get("permission_overwrites")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|o| o["id"] != json!(role))
                    .collect();
                if method == "PUT" {
                    let mut o = Map::new();
                    o.insert("id".into(), json!(role));
                    if let Some(body) = call.body.as_object() {
                        for (k, v) in body {
                            o.insert(k.clone(), v.clone());
                        }
                    }
                    list.push(Value::Object(o));
                }
                c.insert("permission_overwrites".into(), Value::Array(list));
                empty(204)
            }
            _ => json_reply(404, json!({"code": 10003})),
        },
        ("POST", ["channels", channel, "webhooks"]) => {
            let id = w.next.to_string();
            w.next += 1;
            w.webhooks.push((
                id.clone(),
                Hook {
                    channel: (*channel).into(),
                    guild: GUILD.into(),
                    avatar: call.body["avatar"].as_str().map(str::to_string),
                },
            ));
            json_reply(
                200,
                json!({"id": id, "token": format!("tok{id}"), "channel_id": channel}),
            )
        }
        ("PATCH", ["webhooks", id]) => {
            if let Some((_, h)) = w.webhooks.iter_mut().find(|(i, _)| i == id) {
                h.avatar = Some("set".into());
            }
            json_reply(200, json!({}))
        }
        ("PATCH", ["webhooks", _, _, "messages", "@original"]) => {
            w.edits.push(call.body.clone());
            empty(200)
        }
        _ => json_reply(404, json!({})),
    }
}
