//! `/setup`, `/gitnotify access` and `/gitnotify repair` (cloud/src/discord/setup.ts). The wizard is a private
//! message whose state lives in `setup_sessions`. Creating runs as a queue job that builds a private category,
//! channels, overwrites and app-owned webhooks with the bot's own REST calls, then edits the wizard with the
//! result. Access reuses the wizard to change which roles can read what was built. Repair restores exactly what
//! was recorded in `discord_layouts` (place, privacy, webhooks), never broader.

use std::sync::Arc;

use super::message::{colours::*, md};
use super::rest::{
    EMBED_LINKS, MANAGE_WEBHOOKS, READ_MESSAGE_HISTORY, RestError, SEND_MESSAGES,
    SETUP_PERMISSIONS, VIEW_CHANNEL, bot,
};
use super::send::{WebhookInfo, describe_webhook};
use super::{rest, store};
use crate::core::{
    store::{StoreError, track_repo},
    types::RepoSettings,
};
use crate::runtime::queue::Tag;
use crate::shared::audit::audit;
use aes_gcm::aead::{OsRng, rand_core::RngCore};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::Method;
use serde_json::{Map, Value, json};
use sqlx::{Row, SqlitePool};

use super::app::DiscordApp;
use super::client::{Discord, DiscordError};
use crate::runtime::queue::{Job, RepairJob, RunWork, SetupJob, WorkError};

/// setup.ts:30: three channels each stays inside Discord's 500 channels per server.
pub const MAX_REPOS: i64 = 50;
/// setup.ts:31 V2: the Components V2 flag.
pub const V2: u64 = 1 << 15;
/// setup.ts:116: a wizard lasts 15 minutes.
pub const SESSION_TTL_MS: i64 = 15 * 60 * 1000;

/// Why building or repairing one repository stopped.
#[derive(Debug, Clone, PartialEq)]
pub enum SetupError {
    /// Discord asked to wait: the whole job is retried after `after` seconds (setup.ts:513 rethrows).
    RetryLater(f64),
    /// A refusal worded by `explain` or a fixed sentence, shown on the repository's line.
    Explained(String),
    /// A store, crypto or network failure: shown as a fixed sentence, never its text.
    Internal,
    /// setup.ts:879 LostAccess: repairing by itself, GitNotify can no longer see what it built.
    LostAccess,
}

/// setup.ts:32 INVITE.
pub fn invite(app_id: &str) -> String {
    format!(
        "https://discord.com/oauth2/authorize?client_id={app_id}&scope=bot%20applications.commands&permissions={SETUP_PERMISSIONS}&integration_type=0"
    )
}

/// setup.ts:163 sessionId: 12 random bytes, standard base64 with `+` as `-` and `/` as `_` (16 characters).
pub fn session_id() -> String {
    let mut bytes = [0u8; 12];
    OsRng.fill_bytes(&mut bytes);
    STANDARD.encode(bytes).replace('+', "-").replace('/', "_")
}

/// setup.ts:447 overwrites: @everyone denied, the bot allowed, each role read-only.
pub fn overwrites(guild_id: &str, bot_id: &str, roles: &[String]) -> Value {
    let mut list = vec![
        json!({"id":guild_id,"type":0,"allow":"0","deny":(VIEW_CHANNEL|SEND_MESSAGES).to_string()}),
        json!({"id":bot_id,"type":1,"allow":(VIEW_CHANNEL|SEND_MESSAGES|EMBED_LINKS|READ_MESSAGE_HISTORY|MANAGE_WEBHOOKS).to_string(),"deny":"0"}),
    ];
    list.extend(roles.iter().map(|r| json!({"id":r,"type":0,"allow":(VIEW_CHANNEL|READ_MESSAGE_HISTORY).to_string(),"deny":"0"})));
    json!(list)
}

/// setup.ts:461 slug.
pub fn slug(s: &str) -> String {
    let mut out = String::new();
    let mut invalid = false;
    for c in s.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' {
            if invalid {
                out.push('-');
            }
            invalid = false;
            out.push(c);
        } else {
            invalid = true;
        }
    }
    let out: String = out.trim_matches('-').chars().take(80).collect();
    if out.is_empty() { "repo".into() } else { out }
}

/// setup.ts:482 isPrivate: @everyone's overwrite denies View Channel.
pub fn is_private(channel: Option<&Map<String, Value>>, guild_id: &str) -> bool {
    let Some(ow) = channel
        .and_then(|c| c.get("permission_overwrites"))
        .and_then(Value::as_array)
        .and_then(|a| a.iter().find(|v| v["id"].as_str() == Some(guild_id)))
    else {
        return false;
    };
    permission_value(ow.get("deny")).is_some_and(|v| v & VIEW_CHANNEL == VIEW_CHANNEL)
}

/// setup.ts:910 text: one container with a `### heading` text display and an optional row of link buttons.
pub fn text(heading: &str, lines: &[String], accent: u32, links: &[(&str, &str)]) -> Value {
    let content = std::iter::once(format!("### {heading}"))
        .chain(lines.iter().cloned())
        .collect::<Vec<_>>()
        .join("\n");
    let mut components = vec![json!({"type":10,"content":content})];
    if !links.is_empty() {
        components.push(json!({"type":1,"components":links.iter().map(|(l,u)| json!({"type":2,"style":5,"label":l,"url":u})).collect::<Vec<_>>()}));
    }
    json!({"components":[{"type":17,"accent_color":accent,"components":components}],"allowed_mentions":{"parse":[]}})
}

/// setup.ts:67 startSetup.
pub async fn start_setup(
    discord: &Discord,
    guild_id: &str,
    user_id: &str,
    app_permissions: Option<&str>,
    now: i64,
) -> Result<Value, DiscordError> {
    let lacking = rest::missing(app_permissions, SETUP_PERMISSIONS);
    if !lacking.is_empty() {
        return Ok(reply_v2(text("GitNotify needs more permissions here",&[format!("To build channels it needs: **{}**. It never needs Administrator, and it never reads messages.",lacking.join(", ")),"Re-invite it with the setup permissions (you stay in control; you can review them on the next screen):".into()],WAITING,&[("Re-invite with setup permissions",&invite(discord.config.application_id.as_deref().unwrap_or("")))])));
    }
    let all = store::connected_repos(&discord.db, guild_id).await?;
    let repos: Vec<_> = all
        .iter()
        .filter(|r| !r.routed)
        .take(25)
        .map(|r| r.repo_id)
        .collect();
    if repos.is_empty() {
        return Ok(reply_v2(text(
            "Nothing to set up",
            &if all.is_empty() {
                vec!["Connect repositories first with `/github connect`.".into()]
            } else {
                vec![
                    "Every connected repository already has its channels.".into(),
                    "".into(),
                    "To change who can see them: `/gitnotify access`.".into(),
                    "If channels or categories were deleted or moved: `/gitnotify repair`.".into(),
                    "To add repositories: `/github connect`.".into(),
                ]
            },
            NEUTRAL,
            &[],
        )));
    }
    let id = session_id();
    sqlx::query("INSERT INTO setup_sessions (id, guild_id, discord_user_id, repos, created_at, expires_at) VALUES (?, ?, ?, ?, ?, ?)").bind(&id).bind(guild_id).bind(user_id).bind(json!(repos).to_string()).bind(now).bind(now+SESSION_TTL_MS).execute(&discord.db).await?;
    Ok(reply_v2(
        wizard(
            discord,
            &load_session(&discord.db, &id, now)
                .await?
                .expect("new session"),
            None,
        )
        .await?,
    ))
}

/// setup.ts:124 startAccess.
pub async fn start_access(
    discord: &Discord,
    guild_id: &str,
    user_id: &str,
    app_permissions: Option<&str>,
    now: i64,
) -> Result<Value, DiscordError> {
    let lacking = rest::missing(app_permissions, SETUP_PERMISSIONS);
    if !lacking.is_empty() {
        return Ok(reply_v2(text(
            "GitNotify needs more permissions here",
            &[format!(
                "To change channel access it needs: **{}**.",
                lacking.join(", ")
            )],
            WAITING,
            &[(
                "Re-invite with setup permissions",
                &invite(discord.config.application_id.as_deref().unwrap_or("")),
            )],
        )));
    }
    let layouts = layouts_in(&discord.db, guild_id).await?;
    if layouts.is_empty() {
        return Ok(reply_v2(text(
            "Nothing to change",
            &["Nothing here was set up by `/setup` yet.".into()],
            NEUTRAL,
            &[],
        )));
    }
    let mut roles = Vec::new();
    for l in &layouts {
        if !roles.contains(&l.roles) {
            roles.push(l.roles.clone());
        }
    }
    let id = session_id();
    sqlx::query("INSERT INTO setup_sessions (id, guild_id, discord_user_id, repos, roles, mode, created_at, expires_at) VALUES (?, ?, ?, ?, ?, 'access', ?, ?)").bind(&id).bind(guild_id).bind(user_id).bind(json!(layouts.iter().take(25).map(|l|l.repo_id).collect::<Vec<_>>()).to_string()).bind(if roles.len()==1 {roles[0].as_str()} else {"[]"}).bind(now).bind(now+SESSION_TTL_MS).execute(&discord.db).await?;
    Ok(reply_v2(
        wizard(
            discord,
            &load_session(&discord.db, &id, now)
                .await?
                .expect("new session"),
            None,
        )
        .await?,
    ))
}

/// setup.ts:169 onSetupComponent: a click or selection in the wizard.
pub async fn on_setup_component(
    app: &DiscordApp,
    interaction: &Value,
    now: i64,
) -> Result<Value, DiscordError> {
    let i = interaction;
    let custom = s(i, &["data", "custom_id"]).unwrap_or("");
    let parts: Vec<_> = custom.split(':').collect();
    let valid = parts.len() >= 3
        && parts.len() <= 4
        && parts[0] == "setup"
        && parts[1].len() == 16
        && parts[1]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && matches!(parts[2], "repos" | "roles" | "layout" | "create" | "cancel")
        && (parts.len() == 3 || matches!(parts[3], "repo" | "shared"));
    if !valid {
        return Ok(update(text(
            "This button isn't recognised.",
            &[],
            NEUTRAL,
            &[],
        )));
    }
    let Some(mut session) = load_session(&app.discord.db, parts[1], now)
        .await?
        .filter(|s| s.status == "open")
    else {
        return Ok(update(text(
            "This setup has finished or expired",
            &["Run `/setup` again.".into()],
            NEUTRAL,
            &[],
        )));
    };
    let t = &mut session;
    if s(i, &["member", "user", "id"]) != Some(t.user_id.as_str())
        || s(i, &["guild_id"]) != Some(t.guild_id.as_str())
    {
        return Ok(
            json!({"type":4,"data":{"content":"Only the person who ran `/setup` can use this.","flags":64,"allowed_mentions":{"parse":[]}}}),
        );
    }
    let db = &app.discord.db;
    let values: Vec<&str> = i["data"]["values"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    match parts[2] {
        "repos" => {
            let allowed: Vec<i64> = if t.mode == "access" {
                layouts_in(db, &t.guild_id)
                    .await?
                    .iter()
                    .map(|l| l.repo_id)
                    .collect()
            } else {
                store::connected_repos(db, &t.guild_id)
                    .await?
                    .iter()
                    .filter(|r| !r.routed)
                    .map(|r| r.repo_id)
                    .collect()
            };
            t.repos = values
                .iter()
                .filter_map(|v| {
                    let n = if v.trim().is_empty() {
                        0.0
                    } else {
                        v.trim().parse::<f64>().unwrap_or(f64::NAN)
                    };
                    (n.is_finite() && n.fract() == 0.0 && allowed.iter().any(|id| *id as f64 == n))
                        .then_some(n as i64)
                })
                .collect();
        }
        "roles" => {
            t.roles = values
                .iter()
                .filter(|v| {
                    (5..=20).contains(&v.len())
                        && v.bytes().all(|b| b.is_ascii_digit())
                        && **v != t.guild_id
                })
                .take(10)
                .map(|v| v.to_string())
                .collect()
        }
        "layout" => {
            t.layout = if parts.get(3) == Some(&"shared") {
                "shared"
            } else {
                "repo"
            }
            .into()
        }
        "cancel" => {
            sqlx::query("UPDATE setup_sessions SET status = 'cancelled' WHERE id = ?")
                .bind(&t.id)
                .execute(db)
                .await?;
            return Ok(update(text(
                if t.mode == "access" {
                    "Nothing changed"
                } else {
                    "Setup cancelled"
                },
                &[if t.mode == "access" {
                    "Access is as it was."
                } else {
                    "Nothing was created."
                }
                .into()],
                NEUTRAL,
                &[],
            )));
        }
        "create" => {
            if t.repos.is_empty() {
                return Ok(update(
                    wizard(&app.discord, t, Some("Pick at least one repository.")).await?,
                ));
            }
            let access = t.mode == "access";
            if !access {
                let (n,): (i64,) = sqlx::query_as(
                    "SELECT count(DISTINCT repo_id) n FROM discord_routes WHERE guild_id = ?",
                )
                .bind(&t.guild_id)
                .fetch_one(db)
                .await?;
                if n + t.repos.len() as i64 > MAX_REPOS {
                    return Ok(update(wizard(&app.discord,t,Some("A server can follow up to 50 repositories (Discord's 500-channel limit). Pick fewer.")).await?));
                }
            }
            let Some(token) = s(i, &["token"]) else {
                return Ok(update(text(
                    if access {
                        "Discord didn't send a reply token; run the command again."
                    } else {
                        "Discord didn't send a reply token; run `/setup` again."
                    },
                    &[],
                    NEUTRAL,
                    &[],
                )));
            };
            sqlx::query("UPDATE setup_sessions SET status = 'running' WHERE id = ?")
                .bind(&t.id)
                .execute(db)
                .await?;
            let event = if access { "access" } else { "setup" };
            app.queue
                .send(&Job::Setup(SetupJob {
                    session_id: t.id.clone(),
                    token: token.into(),
                    tag: Tag {
                        delivery_id: format!("{event}:{}", t.id),
                        event: event.into(),
                        repo: "-".into(),
                    },
                }))
                .await?;
            audit(
                db,
                &format!("discord:{}", t.user_id),
                if access {
                    "access.start"
                } else {
                    "setup.start"
                },
                &format!("{}:{}", t.guild_id, joined_ids(&t.repos)),
                now,
            )
            .await?;
            return Ok(update(text(
                &format!(
                    "{} {}",
                    rest::loading(&app.discord).await,
                    if access {
                        "Updating access…"
                    } else {
                        "Creating channels…"
                    }
                ),
                &[if access {
                    "This message will update when it's done."
                } else {
                    "This takes a few seconds; this message will update when it's done."
                }
                .into()],
                WAITING,
                &[],
            )));
        }
        _ => unreachable!(),
    }
    sqlx::query("UPDATE setup_sessions SET repos = ?, roles = ?, layout = ? WHERE id = ?")
        .bind(json!(t.repos).to_string())
        .bind(json!(t.roles).to_string())
        .bind(&t.layout)
        .bind(&t.id)
        .execute(db)
        .await?;
    Ok(update(wizard(&app.discord, t, None).await?))
}

/// setup.ts:501 runSetup (and setup.ts:617 runAccess for an access session).
pub async fn run_setup(discord: &Discord, job: &SetupJob) -> Result<(), WorkError> {
    let now = discord.clock.now_ms();
    run_setup_at(discord, job, now).await.map_err(work_error)
}

/// setup.ts:701 ensureWebhook: keeps a webhook Discord still knows, else creates one with the bot's picture.
pub async fn ensure_webhook(
    discord: &Discord,
    guild_id: &str,
    channel_id: &str,
    now: i64,
) -> Result<(), SetupError> {
    let existing = store::webhook_url(
        &discord.db,
        discord.config.master_key.as_deref(),
        guild_id,
        channel_id,
    )
    .await?;
    if let Some(url) = existing
        && let Some(alive) = describe_webhook(&discord.http, &url).await?
    {
        let _ = ensure_avatar(discord, &alive).await;
        return Ok(());
    }
    let mut body = json!({"name":"GitNotify"});
    if let Some(picture) = rest::bot_avatar(discord).await {
        body["avatar"] = json!(picture);
    }
    let r = bot(
        discord,
        Method::POST,
        &format!("/channels/{channel_id}/webhooks"),
        Some(&body),
    )
    .await?;
    let id = r
        .data
        .as_ref()
        .and_then(|d| d.get("id"))
        .and_then(Value::as_str);
    let token = r
        .data
        .as_ref()
        .and_then(|d| d.get("token"))
        .and_then(Value::as_str);
    let (Some(id), Some(token)) = (id, token) else {
        return Err(SetupError::Explained(explain(
            r.status,
            r.data.as_ref(),
            "creating the webhook",
        )));
    };
    if !r.ok {
        return Err(SetupError::Explained(explain(
            r.status,
            r.data.as_ref(),
            "creating the webhook",
        )));
    }
    store::save_webhook(
        &discord.db,
        discord.config.master_key.as_deref(),
        &store::NewWebhook {
            guild_id: guild_id.into(),
            channel_id: channel_id.into(),
            webhook_id: id.into(),
            url: discord.webhook_url(id, token),
        },
        now,
    )
    .await?;
    Ok(())
}

/// setup.ts:749 runRepair.
pub async fn run_repair(discord: &Discord, job: &RepairJob) -> Result<(), WorkError> {
    let now = discord.clock.now_ms();
    run_repair_at(discord, job, now).await.map_err(work_error)
}

/// The setup and repair jobs for the queue handler (queue.ts:204).
pub fn work(discord: Discord) -> RunWork {
    Arc::new(move |job: Job| {
        let discord = discord.clone();
        Box::pin(async move {
            match &job {
                Job::Setup(setup) => run_setup(&discord, setup).await,
                Job::Repair(repair) => run_repair(&discord, repair).await,
                _ => Ok(()),
            }
        })
    })
}

impl From<RestError> for SetupError {
    fn from(e: RestError) -> Self {
        match e {
            RestError::RetryLater(r) => Self::RetryLater(r.after),
            RestError::Http(_) => Self::Internal,
        }
    }
}
macro_rules! internal_error {
    ($($t:ty),*) => {$(impl From<$t> for SetupError {fn from(_: $t)->Self {Self::Internal}})*};
}
internal_error!(
    StoreError,
    sqlx::Error,
    DiscordError,
    crate::crypto::CryptoError,
    super::client::HttpError,
    serde_json::Error
);
fn work_error(e: SetupError) -> WorkError {
    if let SetupError::RetryLater(x) = e {
        WorkError::RetryLater(x)
    } else {
        WorkError::Failed
    }
}
fn error_text(e: &SetupError) -> &str {
    if let SetupError::Explained(s) = e {
        s
    } else {
        "GitNotify hit an internal error."
    }
}
fn s<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut v = v;
    for k in path {
        v = v.get(*k)?;
    }
    v.as_str().filter(|s| !s.is_empty())
}
fn joined_ids(ids: &[i64]) -> String {
    ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",")
}
fn first100(s: &str) -> String {
    let mut units = 0;
    s.chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= 100
        })
        .collect()
}
fn reply_v2(mut data: Value) -> Value {
    data["flags"] = json!(64 | V2);
    json!({"type":4,"data":data})
}
fn update(data: Value) -> Value {
    json!({"type":7,"data":data})
}
struct Session {
    id: String,
    guild_id: String,
    user_id: String,
    repos: Vec<i64>,
    roles: Vec<String>,
    layout: String,
    status: String,
    mode: String,
}
async fn load_session(db: &SqlitePool, id: &str, now: i64) -> Result<Option<Session>, StoreError> {
    let Some(r) = sqlx::query("SELECT * FROM setup_sessions WHERE id = ? AND expires_at > ?")
        .bind(id)
        .bind(now)
        .fetch_optional(db)
        .await?
    else {
        return Ok(None);
    };
    Ok(Some(Session {
        id: r.try_get("id")?,
        guild_id: r.try_get("guild_id")?,
        user_id: r.try_get("discord_user_id")?,
        repos: serde_json::from_str(&r.try_get::<String, _>("repos")?).map_err(StoreError::Json)?,
        roles: serde_json::from_str(&r.try_get::<String, _>("roles")?).map_err(StoreError::Json)?,
        layout: if r.try_get::<String, _>("layout")? == "shared" {
            "shared"
        } else {
            "repo"
        }
        .into(),
        status: r.try_get("status")?,
        mode: if r.try_get::<String, _>("mode")? == "access" {
            "access"
        } else {
            "setup"
        }
        .into(),
    }))
}
#[derive(sqlx::FromRow)]
struct LayoutRow {
    repo_id: i64,
    layout: String,
    category_id: String,
    activity_channel_id: Option<String>,
    deploys_channel_id: Option<String>,
    roles: String,
    full_name: Option<String>,
}
impl LayoutRow {
    fn name(&self) -> String {
        self.full_name
            .clone()
            .unwrap_or_else(|| self.repo_id.to_string())
    }
    fn roles(&self) -> Result<Vec<String>, serde_json::Error> {
        serde_json::from_str(&self.roles)
    }
    fn normalize(mut self) -> Self {
        self.activity_channel_id = self.activity_channel_id.filter(|s| !s.is_empty());
        self.deploys_channel_id = self.deploys_channel_id.filter(|s| !s.is_empty());
        self
    }
}
async fn layouts_in(db: &SqlitePool, guild: &str) -> Result<Vec<LayoutRow>, StoreError> {
    Ok(sqlx::query_as::<_,LayoutRow>("SELECT l.repo_id, l.layout, l.category_id, l.activity_channel_id, l.deploys_channel_id, l.roles, s.full_name FROM discord_layouts l LEFT JOIN repo_settings s ON s.repo_id = l.repo_id WHERE l.guild_id = ? ORDER BY s.full_name").bind(guild).fetch_all(db).await?.into_iter().map(LayoutRow::normalize).collect())
}
fn readers(roles: &[String]) -> String {
    if roles.is_empty() {
        "private (admins only)".into()
    } else {
        format!(
            "{} can read",
            roles
                .iter()
                .map(|r| format!("<@&{r}>"))
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}
fn role_picker(s: &Session, placeholder: &str) -> Value {
    json!({"type":1,"components":[{"type":6,"custom_id":format!("setup:{}:roles",s.id),"placeholder":placeholder,"min_values":0,"max_values":10,"default_values":s.roles.iter().map(|r|json!({"id":r,"type":"role"})).collect::<Vec<_>>()}]})
}
fn repo_picker(s: &Session, options: Vec<Value>) -> Value {
    json!({"type":1,"components":[{"type":3,"custom_id":format!("setup:{}:repos",s.id),"placeholder":"Repositories","min_values":1,"max_values":options.len().max(1),"options":options}]})
}
fn wizard_buttons(s: &Session, label: &str, disabled: bool) -> Value {
    json!({"type":1,"components":[{"type":2,"style":3,"label":label,"custom_id":format!("setup:{}:create",s.id),"disabled":disabled},{"type":2,"style":2,"label":"Cancel","custom_id":format!("setup:{}:cancel",s.id)}]})
}
async fn wizard(
    discord: &Discord,
    s: &Session,
    problem: Option<&str>,
) -> Result<Value, DiscordError> {
    if s.mode == "access" {
        return access_wizard(discord, s, problem).await;
    }
    let repos: Vec<_> = store::connected_repos(&discord.db, &s.guild_id)
        .await?
        .into_iter()
        .filter(|r| !r.routed)
        .take(25)
        .collect();
    let names: Vec<_> = repos
        .iter()
        .filter(|r| s.repos.contains(&r.repo_id))
        .map(|r| md(&r.full_name, 200))
        .collect();
    let mut intro="### Set up GitNotify\nPick repositories, a layout, and who can see the channels. They are **private by default**: only server admins (and anyone in the roles you pick, read-only) can see them.".to_string();
    if let Some(p) = problem {
        intro.push_str(&format!("\n**{p}**"));
    }
    let options=repos.iter().map(|r|json!({"label":first100(&r.full_name),"value":r.repo_id.to_string(),"default":s.repos.contains(&r.repo_id)})).collect();
    Ok(
        json!({"components":[{"type":17,"accent_color":NEUTRAL,"components":[
        {"type":10,"content":intro}, {"type":14,"divider":true,"spacing":1},repo_picker(s,options),
        {"type":1,"components":[{"type":2,"style":if s.layout=="repo" {1} else {2},"label":"📁 A category per repository","custom_id":format!("setup:{}:layout:repo",s.id)},{"type":2,"style":if s.layout=="shared" {1} else {2},"label":"🗂️ One shared category","custom_id":format!("setup:{}:layout:shared",s.id)}]},
        role_picker(s,"Who else can see them (optional, read-only)"),
        {"type":10,"content":format!("-# {} · {} · {}",if names.is_empty() {"No repositories picked".into()} else {format!("Will create for {}",names.join(", "))},if s.layout=="repo" {"📁 one category each, with #activity and #deploys"} else {"🗂️ one GitNotify category"},if s.roles.is_empty() {"private".into()} else {format!("{} role(s) can read",s.roles.len())})},
        wizard_buttons(s,"Create",names.is_empty())
    ]}],"allowed_mentions":{"parse":[]}}),
    )
}
async fn access_wizard(
    discord: &Discord,
    s: &Session,
    problem: Option<&str>,
) -> Result<Value, DiscordError> {
    let layouts: Vec<_> = layouts_in(&discord.db, &s.guild_id)
        .await?
        .into_iter()
        .take(25)
        .collect();
    let mut lines=vec!["### Who can see GitNotify's channels".into(),"Pick repositories and the roles that may read their channels. Roles you leave out lose access; server admins always see them.".into(),"".into(),"**Today**".into()];
    for l in &layouts {
        lines.push(format!(
            "• {}: {}",
            md(&l.name(), 200),
            readers(&l.roles().map_err(StoreError::Json)?)
        ));
    }
    if let Some(p) = problem {
        lines.extend(["".into(), format!("**{p}**")]);
    }
    let n = s
        .repos
        .iter()
        .collect::<std::collections::HashSet<_>>()
        .len();
    let options=layouts.iter().map(|l|json!({"label":first100(&l.name()),"value":l.repo_id.to_string(),"default":s.repos.contains(&l.repo_id)})).collect();
    Ok(
        json!({"components":[{"type":17,"accent_color":NEUTRAL,"components":[{"type":10,"content":lines.join("\n")},{"type":14,"divider":true,"spacing":1},repo_picker(s,options),role_picker(s,"Roles that can read (none = admins only)"),{"type":10,"content":format!("-# {} → {}",if n==0 {"No repositories picked".into()} else {format!("{n} {}",if n==1 {"repository"} else {"repositories"})},readers(&s.roles))},wizard_buttons(s,"Apply",n==0)]}],"allowed_mentions":{"parse":[]}}),
    )
}
async fn run_setup_at(discord: &Discord, job: &SetupJob, now: i64) -> Result<(), SetupError> {
    let Some(s) = load_session(&discord.db, &job.session_id, now)
        .await?
        .filter(|s| s.status == "running")
    else {
        return Ok(());
    };
    if s.mode == "access" {
        return run_access(discord, job, &s, now).await;
    }
    let repos = store::connected_repos(&discord.db, &s.guild_id).await?;
    let mut lines = vec![];
    let mut failed = false;
    for r in repos.iter().filter(|r| s.repos.contains(&r.repo_id)) {
        match build(
            discord,
            &s.guild_id,
            r.repo_id,
            &r.full_name,
            &s.layout,
            &s.roles,
            now,
        )
        .await
        {
            Ok((a, d)) => lines.push(format!("✅ {}: <#{a}> · <#{d}>", md(&r.full_name, 200))),
            Err(e @ SetupError::RetryLater(_)) => return Err(e),
            Err(e) => {
                failed = true;
                lines.push(format!(
                    "❌ {}: {}",
                    md(&r.full_name, 200),
                    md(error_text(&e), 200)
                ));
            }
        }
    }
    sqlx::query("UPDATE setup_sessions SET status = ? WHERE id = ?")
        .bind(if failed { "failed" } else { "done" })
        .bind(&s.id)
        .execute(&discord.db)
        .await?;
    audit(
        &discord.db,
        &format!("discord:{}", s.user_id),
        if failed {
            "setup.partial"
        } else {
            "setup.done"
        },
        &format!("{}:{}", s.guild_id, joined_ids(&s.repos)),
        now,
    )
    .await?;
    lines.push("".into());
    lines.push(if failed {"Run `/setup` again after fixing the problem; what was created is kept."} else {"New pull requests and runs will appear there. `/gitnotify status` shows everything; `/gitnotify repair` fixes anything deleted later."}.into());
    rest::edit_original(
        discord,
        &job.token,
        &text(
            if failed {
                "Setup finished with problems"
            } else {
                "GitNotify is set up"
            },
            &lines,
            if failed { FAILURE } else { SUCCESS },
            &[],
        ),
    )
    .await?;
    Ok(())
}
async fn build(
    discord: &Discord,
    guild: &str,
    repo_id: i64,
    full_name: &str,
    layout: &str,
    roles: &[String],
    now: i64,
) -> Result<(String, String), SetupError> {
    let bot_id = discord.config.application_id.as_deref().unwrap_or("");
    let saved = sqlx::query("SELECT * FROM discord_layouts WHERE guild_id = ? AND repo_id = ?")
        .bind(guild)
        .bind(repo_id)
        .fetch_optional(&discord.db)
        .await?;
    let mut row = if let Some(r) = saved {
        LayoutRow {
            repo_id,
            layout: r.try_get("layout")?,
            category_id: r.try_get("category_id")?,
            activity_channel_id: r.try_get("activity_channel_id")?,
            deploys_channel_id: r.try_get("deploys_channel_id")?,
            roles: r.try_get("roles")?,
            full_name: Some(full_name.into()),
        }
        .normalize()
    } else {
        let mut category = None;
        if layout == "shared" {
            let found:Option<(String,)>=sqlx::query_as("SELECT category_id FROM discord_layouts WHERE guild_id = ? AND layout = 'shared' LIMIT 1").bind(guild).fetch_optional(&discord.db).await?;
            if let Some((id,)) = found
                && bot(discord, Method::GET, &format!("/channels/{id}"), None)
                    .await?
                    .ok
            {
                category = Some(id);
            }
        }
        let category = if let Some(id) = category {
            id
        } else {
            create_channel(discord,guild,&json!({"name":if layout=="shared" {"GitNotify".into()} else {first100(full_name.split('/').nth(1).unwrap_or(full_name))},"type":4,"permission_overwrites":overwrites(guild,bot_id,roles)})).await?
        };
        let roles = json!(roles).to_string();
        sqlx::query("INSERT INTO discord_layouts (guild_id, repo_id, layout, category_id, roles, created_at) VALUES (?, ?, ?, ?, ?, ?)").bind(guild).bind(repo_id).bind(layout).bind(&category).bind(&roles).bind(now).execute(&discord.db).await?;
        LayoutRow {
            repo_id,
            layout: layout.into(),
            category_id: category,
            activity_channel_id: None,
            deploys_channel_id: None,
            roles,
            full_name: Some(full_name.into()),
        }
    };
    let stored_roles = row.roles()?;
    for (kind, column) in [
        (store::RouteKind::Activity, "activity_channel_id"),
        (store::RouteKind::Deploys, "deploys_channel_id"),
    ] {
        let slot = if kind == store::RouteKind::Activity {
            &mut row.activity_channel_id
        } else {
            &mut row.deploys_channel_id
        };
        let k = kind.as_str();
        if slot.is_none() {
            let name = if row.layout == "shared" {
                format!(
                    "{}-{k}",
                    slug(full_name.split('/').nth(1).unwrap_or(full_name))
                )
            } else {
                k.into()
            };
            let id=create_channel(discord,guild,&json!({"name":name,"type":0,"parent_id":row.category_id,"topic":format!("GitNotify: {} for {full_name}",if kind==store::RouteKind::Activity {"live pull request cards"} else {"live CI and deploy cards"}),"permission_overwrites":overwrites(guild,bot_id,&stored_roles)})).await?;
            sqlx::query(&format!(
                "UPDATE discord_layouts SET {column} = ? WHERE guild_id = ? AND repo_id = ?"
            ))
            .bind(&id)
            .bind(guild)
            .bind(repo_id)
            .execute(&discord.db)
            .await?;
            *slot = Some(id);
        }
        let id = slot.as_ref().expect("created channel");
        ensure_webhook(discord, guild, id, now).await?;
        store::save_route(
            &discord.db,
            &store::Route {
                guild_id: guild.into(),
                repo_id,
                kind,
                channel_id: id.clone(),
            },
            now,
        )
        .await?;
    }
    track_repo(
        &discord.db,
        &RepoSettings {
            repo_id,
            full_name: full_name.into(),
            ci_path: None,
            deploy_path: None,
            sites: None,
            branches: None,
        },
        now,
    )
    .await?;
    sqlx::query(
        "UPDATE discord_routes SET paused = 0, needs_repair = 0 WHERE guild_id = ? AND repo_id = ?",
    )
    .bind(guild)
    .bind(repo_id)
    .execute(&discord.db)
    .await?;
    Ok((
        row.activity_channel_id.expect("activity"),
        row.deploys_channel_id.expect("deploys"),
    ))
}
async fn create_channel(
    discord: &Discord,
    guild: &str,
    body: &Value,
) -> Result<String, SetupError> {
    let r = bot(
        discord,
        Method::POST,
        &format!("/guilds/{guild}/channels"),
        Some(body),
    )
    .await?;
    if r.ok
        && let Some(id) = r
            .data
            .as_ref()
            .and_then(|d| d.get("id"))
            .and_then(Value::as_str)
    {
        return Ok(id.into());
    }
    Err(SetupError::Explained(explain(
        r.status,
        r.data.as_ref(),
        &format!("creating {}", body["name"].as_str().unwrap_or("")),
    )))
}
fn explain(status: u16, data: Option<&Map<String, Value>>, what: &str) -> String {
    let code = data.and_then(|d| d.get("code")).and_then(Value::as_i64);
    if status == 403 {
        return format!(
            "Discord refused {what} (missing permission{}).",
            if code == Some(60003) {
                ": the server requires 2FA for the app owner"
            } else {
                ""
            }
        );
    }
    match code {
        Some(30013) => "This server has reached Discord's 500-channel limit.".into(),
        Some(30007) => "This channel has reached Discord's 15-webhook limit.".into(),
        _ => format!("Discord answered {status} while {what}."),
    }
}
async fn ensure_avatar(discord: &Discord, hook: &WebhookInfo) -> Result<bool, SetupError> {
    if hook.avatar.is_some() {
        return Ok(false);
    }
    let Some(picture) = rest::bot_avatar(discord).await else {
        return Ok(false);
    };
    Ok(bot(
        discord,
        Method::PATCH,
        &format!("/webhooks/{}", hook.id),
        Some(&json!({"avatar":picture})),
    )
    .await?
    .ok)
}
fn shared_roles(layouts: &[LayoutRow]) -> Result<Vec<String>, SetupError> {
    let mut roles = vec![];
    for l in layouts.iter().filter(|l| l.layout == "shared") {
        for r in l.roles()? {
            if !roles.contains(&r) {
                roles.push(r);
            }
        }
    }
    Ok(roles)
}
async fn set_roles(
    discord: &Discord,
    channels: &[String],
    before: &[String],
    after: &[String],
) -> Result<(), SetupError> {
    for c in channels {
        for role in before.iter().filter(|r| !after.contains(r)) {
            let r = bot(
                discord,
                Method::DELETE,
                &format!("/channels/{c}/permissions/{role}"),
                None,
            )
            .await?;
            if !r.ok && r.status != 404 {
                return Err(SetupError::Explained(explain(
                    r.status,
                    r.data.as_ref(),
                    "removing a role",
                )));
            }
        }
        for role in after {
            let r=bot(discord,Method::PUT,&format!("/channels/{c}/permissions/{role}"),Some(&json!({"type":0,"allow":(VIEW_CHANNEL|READ_MESSAGE_HISTORY).to_string(),"deny":"0"}))).await?;
            if !r.ok {
                return Err(SetupError::Explained(if r.status == 404 {
                    "a channel is missing".into()
                } else {
                    explain(r.status, r.data.as_ref(), "giving a role access")
                }));
            }
        }
    }
    Ok(())
}
async fn run_access(
    discord: &Discord,
    job: &SetupJob,
    s: &Session,
    now: i64,
) -> Result<(), SetupError> {
    let mut layouts = layouts_in(&discord.db, &s.guild_id).await?;
    let before = shared_roles(&layouts)?;
    let mut failed = false;
    let mut lines = vec![];
    for l in layouts.iter_mut().filter(|l| s.repos.contains(&l.repo_id)) {
        let result: Result<(), SetupError> = async {
            let mut targets: Vec<_> = [l.activity_channel_id.clone(), l.deploys_channel_id.clone()]
                .into_iter()
                .flatten()
                .collect();
            if l.layout != "shared" {
                targets.push(l.category_id.clone());
            }
            set_roles(discord, &targets, &l.roles()?, &s.roles).await?;
            let roles = json!(s.roles).to_string();
            sqlx::query("UPDATE discord_layouts SET roles = ? WHERE guild_id = ? AND repo_id = ?")
                .bind(&roles)
                .bind(&s.guild_id)
                .bind(l.repo_id)
                .execute(&discord.db)
                .await?;
            l.roles = roles;
            Ok(())
        }
        .await;
        let name = md(&l.name(), 200);
        match result {
            Ok(()) => lines.push(format!("✅ {name}: {}", readers(&s.roles))),
            Err(e @ SetupError::RetryLater(_)) => return Err(e),
            Err(e) => {
                failed = true;
                lines.push(format!("❌ {name}: {}", md(error_text(&e), 200)));
            }
        }
    }
    let mut categories = vec![];
    for l in layouts.iter().filter(|l| l.layout == "shared") {
        if !categories.contains(&l.category_id) {
            categories.push(l.category_id.clone());
        }
    }
    if !categories.is_empty() {
        match set_roles(discord, &categories, &before, &shared_roles(&layouts)?).await {
            Ok(()) => (),
            Err(e @ SetupError::RetryLater(_)) => return Err(e),
            Err(e) => {
                failed = true;
                lines.push(format!(
                    "❌ the GitNotify category: {}",
                    md(error_text(&e), 200)
                ));
            }
        }
    }
    sqlx::query("UPDATE setup_sessions SET status = ? WHERE id = ?")
        .bind(if failed { "failed" } else { "done" })
        .bind(&s.id)
        .execute(&discord.db)
        .await?;
    audit(
        &discord.db,
        &format!("discord:{}", s.user_id),
        if failed {
            "access.partial"
        } else {
            "access.done"
        },
        &format!("{}:{}", s.guild_id, s.roles.join(",")),
        now,
    )
    .await?;
    if failed {
        lines.extend([
            "".into(),
            "A missing channel? Run `/gitnotify repair`, then try again.".into(),
        ]);
    }
    rest::edit_original(
        discord,
        &job.token,
        &text(
            if failed {
                "Access updated with problems"
            } else {
                "Access updated"
            },
            &lines,
            if failed { FAILURE } else { SUCCESS },
            &[],
        ),
    )
    .await?;
    Ok(())
}

fn permission_value(v: Option<&Value>) -> Option<u128> {
    match v {
        None => Some(0),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() {
                Some(0)
            } else {
                t.parse().ok()
            }
        }
        Some(v) => v.as_u64().map(u128::from),
    }
}
async fn put_overwrites(discord: &Discord, channel: &str, list: Value) -> Result<(), SetupError> {
    let r = bot(
        discord,
        Method::PATCH,
        &format!("/channels/{channel}"),
        Some(&json!({"permission_overwrites":list})),
    )
    .await?;
    if !r.ok {
        return Err(SetupError::Explained(explain(
            r.status,
            r.data.as_ref(),
            "restoring privacy",
        )));
    }
    Ok(())
}
async fn repair_layout(
    discord: &Discord,
    job: &RepairJob,
    l: &mut LayoutRow,
    category_roles: &[String],
    now: i64,
) -> Result<Vec<String>, SetupError> {
    let guild = &job.guild_id;
    let app = discord.config.application_id.as_deref().unwrap_or("");
    let name = md(&l.name(), 200);
    let roles = l.roles()?;
    let mut fixed = vec![];
    let mut hidden = vec![];
    let mut lost = |what: String| -> Result<(), SetupError> {
        if job.token.is_none() {
            Err(SetupError::LostAccess)
        } else {
            hidden.push(what);
            Ok(())
        }
    };
    let category = bot(
        discord,
        Method::GET,
        &format!("/channels/{}", l.category_id),
        None,
    )
    .await?;
    if category.ok && !is_private(category.data.as_ref(), guild) {
        put_overwrites(
            discord,
            &l.category_id,
            overwrites(guild, app, category_roles),
        )
        .await?;
        fixed.push("the category's privacy".into());
    }
    if !category.ok {
        if category.status == 403 {
            lost("category".into())?;
        }
        let new_id=create_channel(discord,guild,&json!({"name":if l.layout=="shared" {"GitNotify".into()} else {first100(l.full_name.as_deref().and_then(|n|n.split('/').nth(1)).unwrap_or("gitnotify"))},"type":4,"permission_overwrites":overwrites(guild,app,category_roles)})).await?;
        sqlx::query(
            "UPDATE discord_layouts SET category_id = ? WHERE guild_id = ? AND category_id = ?",
        )
        .bind(&new_id)
        .bind(guild)
        .bind(&l.category_id)
        .execute(&discord.db)
        .await?;
        l.category_id = new_id;
        fixed.push("category".into());
    }
    for (kind, column, id) in [
        (
            "activity",
            "activity_channel_id",
            l.activity_channel_id.as_deref(),
        ),
        (
            "deploys",
            "deploys_channel_id",
            l.deploys_channel_id.as_deref(),
        ),
    ] {
        let channel = if let Some(id) = id {
            Some(bot(discord, Method::GET, &format!("/channels/{id}"), None).await?)
        } else {
            None
        };
        if let (Some(id), Some(channel)) = (id, channel.as_ref().filter(|c| c.ok)) {
            if channel
                .data
                .as_ref()
                .and_then(|d| d.get("parent_id"))
                .and_then(Value::as_str)
                != Some(l.category_id.as_str())
            {
                let r = bot(
                    discord,
                    Method::PATCH,
                    &format!("/channels/{id}"),
                    Some(&json!({"parent_id":l.category_id,"lock_permissions":false})),
                )
                .await?;
                if !r.ok {
                    return Err(SetupError::Explained(explain(
                        r.status,
                        r.data.as_ref(),
                        &format!("moving #{kind} back"),
                    )));
                }
                fixed.push(format!("#{kind}'s place in its category"));
            }
            if !is_private(channel.data.as_ref(), guild) {
                put_overwrites(discord, id, overwrites(guild, app, &roles)).await?;
                fixed.push(format!("#{kind}'s privacy"));
            }
            let url =
                store::webhook_url(&discord.db, discord.config.master_key.as_deref(), guild, id)
                    .await?;
            let alive = if let Some(url) = url {
                describe_webhook(&discord.http, &url).await?
            } else {
                None
            };
            if let Some(alive) = alive {
                if ensure_avatar(discord, &alive).await? {
                    fixed.push(format!("GitNotify's picture on #{kind}"));
                }
            } else {
                ensure_webhook(discord, guild, id, now).await?;
                fixed.push(format!("webhook for #{kind}"));
            }
            continue;
        }
        if channel.is_some_and(|c| c.status == 403) {
            lost(format!("#{kind}"))?;
        }
        sqlx::query(&format!(
            "UPDATE discord_layouts SET {column} = NULL WHERE guild_id = ? AND repo_id = ?"
        ))
        .bind(guild)
        .bind(l.repo_id)
        .execute(&discord.db)
        .await?;
        fixed.push(format!("#{kind}"));
    }
    if !fixed.is_empty() {
        build(discord, guild, l.repo_id, &l.name(), &l.layout, &roles, now).await?;
    }
    let mut lines = vec![if fixed.is_empty() {
        format!("✅ {name}: fine")
    } else {
        format!("🔧 {name}: restored {}", fixed.join(", "))
    }];
    if !hidden.is_empty() {
        lines.push(format!("-# GitNotify could no longer see the old {} (removing it from a server removes its access to private channels), so it made new ones. Delete the old ones.",hidden.join(", ")));
    }
    Ok(lines)
}
async fn run_repair_at(discord: &Discord, job: &RepairJob, now: i64) -> Result<(), SetupError> {
    let mut layouts = layouts_in(&discord.db, &job.guild_id).await?;
    let mut lines = vec![];
    for index in 0..layouts.len() {
        let category_roles = if layouts[index].layout == "shared" {
            shared_roles(&layouts)?
        } else {
            layouts[index].roles()?
        };
        let l = &mut layouts[index];
        match repair_layout(discord, job, l, &category_roles, now).await {
            Ok(new) => lines.extend(new),
            Err(e @ SetupError::RetryLater(_)) => return Err(e),
            Err(SetupError::LostAccess) => {
                sqlx::query("UPDATE discord_routes SET paused = 1, needs_repair = 1 WHERE guild_id = ? AND repo_id = ?").bind(&job.guild_id).bind(l.repo_id).execute(&discord.db).await?;
                lines.push(format!(
                    "⚠️ {}: GitNotify lost access to its channels",
                    md(&l.name(), 200)
                ));
            }
            Err(e) => lines.push(format!(
                "❌ {}: {}",
                md(&l.name(), 200),
                md(error_text(&e), 200)
            )),
        }
    }
    let hand_made:Vec<(Option<String>,)>=sqlx::query_as("SELECT DISTINCT s.full_name FROM discord_routes r LEFT JOIN repo_settings s ON s.repo_id = r.repo_id WHERE r.guild_id = ? AND r.needs_repair = 1 AND NOT EXISTS (SELECT 1 FROM discord_layouts l WHERE l.guild_id = r.guild_id AND l.repo_id = r.repo_id)").bind(&job.guild_id).fetch_all(&discord.db).await?;
    for (name,) in hand_made {
        lines.push(format!(
            "⚠️ {}: channels made by hand; re-add its webhook (not created by /setup)",
            md(name.as_deref().unwrap_or("?"), 200)
        ));
    }
    audit(
        &discord.db,
        &if job.token.is_some() {
            format!("discord:{}", job.user_id)
        } else {
            "gitnotify".into()
        },
        "repair",
        &job.guild_id,
        now,
    )
    .await?;
    tracing::info!(
        msg = "repair",
        guild = job.guild_id,
        outcome = if lines.iter().any(|l| l.starts_with("❌")) {
            "partial"
        } else {
            "done"
        }
    );
    if let Some(token) = &job.token {
        if lines.is_empty() {
            lines.push("Nothing set up by `/setup` in this server yet.".into());
        }
        rest::edit_original(
            discord,
            token,
            &text("GitNotify repair", &lines, NEUTRAL, &[]),
        )
        .await?;
    }
    Ok(())
}
