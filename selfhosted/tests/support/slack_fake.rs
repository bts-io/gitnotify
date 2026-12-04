//! A stateful fake of Slack for the install, command, setup, repair, interaction and event tests, as the
//! `fakeSlack` of cloud/tests/integration/slack-fake.ts and the `slackApi` stub of slack-install.test.ts: Web API
//! methods under `/api/` (form posts with the bot token), the OAuth exchange and token revocation, and response
//! hook posts under `/hooks/`. Built like the request recording fake of tests/slack_deliver.rs: an axum server on
//! 127.0.0.1 that records every request.
#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

#[derive(Debug, Clone)]
pub struct Call {
    /// The Web API method: the path after `/api/`.
    pub method: String,
    pub http_method: String,
    pub raw: String,
    pub args: BTreeMap<String, String>,
    pub authorization: Option<String>,
    pub content_type: Option<String>,
}

/// A post to a response hook: its path after the fake's base, and its JSON body.
#[derive(Debug, Clone)]
pub struct Hooked {
    pub path: String,
    pub body: Value,
}

/// A channel the fake knows: its name, privacy, members, and whether it still exists.
#[derive(Debug, Clone)]
pub struct Channel {
    pub name: String,
    pub private: bool,
    pub members: HashSet<String>,
    pub gone: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Admin,
    Owner,
    PrimaryOwner,
    Member,
}

#[derive(Default)]
pub struct World {
    pub next: u64,
    /// `users.info` answers for these users. Others get `user_not_found`.
    pub roles: HashMap<String, Role>,
    /// `users.info` fails with this error for everyone.
    pub users_info_error: Option<String>,
    /// `users.info` answers 429 with this `retry-after`.
    pub users_info_limited: Option<&'static str>,
    /// Channel names that already exist (`conversations.create` answers `name_taken`).
    pub taken: HashSet<String>,
    /// `conversations.create` refuses with this error.
    pub create_error: Option<String>,
    /// The Nth `conversations.create` (1-based) answers 429 with this `retry-after`, once.
    pub limit_create: Option<(usize, &'static str)>,
    pub creates: usize,
    pub limited: bool,
    /// `conversations.info` answers `ok: false` with this error for every channel.
    pub info_error: Option<String>,
    /// Channels by id, in creation order of their ids (`C100`, `C101` and so on).
    pub channels: BTreeMap<String, Channel>,
    /// The answer of `oauth.v2.access`.
    pub grant: Value,
    /// `oauth.v2.access` answers a body that is not JSON.
    pub grant_garbage: bool,
    pub calls: Vec<Call>,
    pub hooked: Vec<Hooked>,
    /// `conversations.open` refuses with this error.
    pub dm_error: Option<String>,
}

#[derive(Clone)]
pub struct Fake {
    pub base: String,
    pub world: Arc<Mutex<World>>,
}

fn json_reply(status: u16, body: Value) -> Response {
    (StatusCode::from_u16(status).unwrap(), axum::Json(body)).into_response()
}

fn ok(body: Value) -> Response {
    json_reply(200, body)
}

fn refused(error: &str) -> Response {
    ok(json!({"ok": false, "error": error}))
}

fn limited(after: &str) -> Response {
    let mut res = json_reply(429, json!({"ok": false, "error": "ratelimited"}));
    res.headers_mut()
        .insert("retry-after", after.parse().unwrap());
    res
}

impl Fake {
    pub async fn start() -> Fake {
        let world: Arc<Mutex<World>> = Arc::new(Mutex::new(World {
            next: 100,
            ..World::default()
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let w = world.clone();
        let app = Router::new().fallback(
            move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
                let world = w.clone();
                async move { answer(&world, method, uri, headers, body) }
            },
        );
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Fake { base, world }
    }

    /// The Web API base for `SlackConfig::api_base`.
    pub fn api(&self) -> String {
        format!("{}/api", self.base)
    }

    /// The response hooks base for `Slack::hooks_base`.
    pub fn hooks(&self) -> String {
        format!("{}/hooks/", self.base)
    }

    /// A command's `response_url` on the fake's hooks.
    pub fn response_url(&self) -> String {
        format!("{}/hooks/commands/T0000000001/1/abc", self.base)
    }

    pub fn world(&self) -> std::sync::MutexGuard<'_, World> {
        self.world.lock().unwrap()
    }

    pub fn calls(&self) -> Vec<Call> {
        self.world().calls.clone()
    }

    /// The Web API methods called, in order.
    pub fn methods(&self) -> Vec<String> {
        self.world()
            .calls
            .iter()
            .map(|c| c.method.clone())
            .collect()
    }

    pub fn calls_to(&self, method: &str) -> Vec<Call> {
        self.world()
            .calls
            .iter()
            .filter(|c| c.method == method)
            .cloned()
            .collect()
    }

    pub fn hooked(&self) -> Vec<Hooked> {
        self.world().hooked.clone()
    }

    /// Seeds a channel as if setup had made it earlier.
    pub fn existing(&self, id: &str, name: &str, members: &[&str], private: bool) {
        let mut w = self.world();
        w.taken.insert(name.into());
        w.channels.insert(
            id.into(),
            Channel {
                name: name.into(),
                private,
                members: members.iter().map(|m| m.to_string()).collect(),
                gone: false,
            },
        );
    }

    /// Deletes a channel (or removes the bot from a private one: Slack answers the same).
    pub fn remove(&self, id: &str) {
        if let Some(c) = self.world().channels.get_mut(id) {
            c.gone = true;
        }
    }

    /// Someone turned a private channel public.
    pub fn publicize(&self, id: &str) {
        if let Some(c) = self.world().channels.get_mut(id) {
            c.private = false;
        }
    }

    pub fn role(&self, user: &str, role: Role) {
        self.world().roles.insert(user.into(), role);
    }
}

fn answer(
    world: &Arc<Mutex<World>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let header = |n: &str| {
        headers
            .get(n)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    let raw = String::from_utf8_lossy(&body).to_string();
    let path = uri.path().to_string();
    let mut w = world.lock().unwrap();
    if let Some(rest) = path.strip_prefix("/hooks/") {
        let body = serde_json::from_str(&raw).unwrap_or(Value::Null);
        w.hooked.push(Hooked {
            path: format!("/hooks/{rest}"),
            body,
        });
        return (StatusCode::OK, "ok").into_response();
    }
    let Some(name) = path.strip_prefix("/api/") else {
        return json_reply(404, json!({"ok": false, "error": "unexpected"}));
    };
    let args: BTreeMap<String, String> = url::form_urlencoded::parse(raw.as_bytes())
        .into_owned()
        .collect();
    w.calls.push(Call {
        method: name.to_string(),
        http_method: method.to_string(),
        raw: raw.clone(),
        args: args.clone(),
        authorization: header("authorization"),
        content_type: header("content-type"),
    });
    let arg = |k: &str| args.get(k).cloned().unwrap_or_default();
    match name {
        "oauth.v2.access" => {
            if w.grant_garbage {
                return (StatusCode::OK, "not json").into_response();
            }
            ok(w.grant.clone())
        }
        "auth.revoke" => ok(json!({"ok": true, "revoked": true})),
        // A DM with one user: `D{user}`. `dm_error` refuses it.
        "conversations.open" => match &w.dm_error {
            Some(error) => refused(error),
            None => ok(json!({"ok": true, "channel": {"id": format!("D{}", arg("users"))}})),
        },
        "chat.postMessage" => {
            let ts = format!("1790251200.{:06}", w.next);
            w.next += 1;
            ok(json!({"ok": true, "channel": arg("channel"), "ts": ts}))
        }
        "users.info" => {
            if let Some(after) = w.users_info_limited {
                return limited(after);
            }
            if let Some(error) = &w.users_info_error {
                return refused(error);
            }
            let user = arg("user");
            let Some(role) = w.roles.get(&user).copied() else {
                return refused("user_not_found");
            };
            ok(json!({"ok": true, "user": {
                "id": user,
                "is_admin": matches!(role, Role::Admin | Role::Owner | Role::PrimaryOwner),
                "is_owner": matches!(role, Role::Owner | Role::PrimaryOwner),
                "is_primary_owner": role == Role::PrimaryOwner,
            }}))
        }
        "conversations.create" => {
            w.creates += 1;
            if let Some((nth, after)) = w.limit_create
                && w.creates == nth
                && !w.limited
            {
                w.limited = true;
                return limited(after);
            }
            if let Some(error) = &w.create_error {
                return refused(error);
            }
            let name = arg("name");
            if w.taken.contains(&name) {
                return refused("name_taken");
            }
            let id = format!("C{}", w.next);
            w.next += 1;
            w.taken.insert(name.clone());
            let private = arg("is_private") == "true";
            w.channels.insert(
                id.clone(),
                Channel {
                    name: name.clone(),
                    private,
                    members: HashSet::new(),
                    gone: false,
                },
            );
            ok(
                json!({"ok": true, "channel": {"id": id, "name": name, "is_private": private, "is_archived": false}}),
            )
        }
        "conversations.info" => {
            if let Some(error) = &w.info_error {
                return refused(error);
            }
            let id = arg("channel");
            match w.channels.get(&id) {
                Some(c) if !c.gone => ok(
                    json!({"ok": true, "channel": {"id": id, "name": c.name, "is_private": c.private, "is_archived": false}}),
                ),
                _ => refused("channel_not_found"),
            }
        }
        "conversations.invite" => {
            let id = arg("channel");
            let user = arg("users");
            match w.channels.get_mut(&id) {
                Some(c) if !c.gone => {
                    if !c.members.insert(user) {
                        return refused("already_in_channel");
                    }
                    let (name, private) = (c.name.clone(), c.private);
                    ok(
                        json!({"ok": true, "channel": {"id": id, "name": name, "is_private": private, "is_archived": false}}),
                    )
                }
                _ => refused("channel_not_found"),
            }
        }
        "conversations.setPurpose" => match w.channels.get(&arg("channel")) {
            Some(c) if !c.gone => ok(json!({"ok": true, "purpose": arg("purpose")})),
            _ => refused("channel_not_found"),
        },
        _ => refused("unknown_method"),
    }
}
