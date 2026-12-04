//! The Discord integration's state, as the delivery half of cloud/src/discord/store.ts. Everything is scoped by
//! server (`guild_id`). The only cross-server read is which servers follow a repository.

use crate::crypto::{self, Sealed};
use sqlx::{Row, SqlitePool, sqlite::SqliteRow};

use super::client::DiscordError;
use crate::core::store::StoreError;
use crate::core::types::Person as GithubUser;

/// store.ts:17.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteKind {
    Activity,
    Deploys,
}

impl RouteKind {
    /// `activity` or `deploys`, as stored.
    pub fn as_str(self) -> &'static str {
        match self {
            RouteKind::Activity => "activity",
            RouteKind::Deploys => "deploys",
        }
    }
}

/// store.ts:18.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub guild_id: String,
    pub repo_id: i64,
    pub kind: RouteKind,
    pub channel_id: String,
}

/// store.ts:20. How GitNotify reaches a linked person in a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notify {
    Dm,
    Mention,
    Off,
}

impl Notify {
    /// `dm`, `mention` or `off`, as stored.
    pub fn as_str(self) -> &'static str {
        match self {
            Notify::Dm => "dm",
            Notify::Mention => "mention",
            Notify::Off => "off",
        }
    }
}

/// store.ts:21. A GitHub user linked in one server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Person {
    pub guild_id: String,
    pub discord_user_id: String,
    pub github_login: String,
    pub github_user_id: Option<i64>,
    pub notify: Notify,
}

/// store.ts:67 saveWebhook's input. `url` is sealed before it is stored.
#[derive(Clone)]
pub struct NewWebhook {
    pub guild_id: String,
    pub channel_id: String,
    pub webhook_id: String,
    pub url: String,
}

/// store.ts:113 saveMessage's input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedMessage {
    pub entity: String,
    pub channel_id: String,
    pub guild_id: String,
    pub message_id: String,
}

/// store.ts:29 ensureGuild.
pub async fn ensure_guild(db: &SqlitePool, guild_id: &str, now: i64) -> Result<(), StoreError> {
    sqlx::query("INSERT INTO discord_guilds (guild_id, status, created_at) VALUES (?, 'active', ?) ON CONFLICT DO NOTHING").bind(guild_id).bind(now).execute(db).await?;
    Ok(())
}

/// store.ts:39 routesForRepo: every route not paused, across servers.
pub async fn routes_for_repo(db: &SqlitePool, repo_id: i64) -> Result<Vec<Route>, StoreError> {
    let rows = sqlx::query("SELECT guild_id, repo_id, kind, channel_id FROM discord_routes WHERE repo_id = ? AND paused = 0").bind(repo_id).fetch_all(db).await?;
    let mut routes = Vec::new();
    for row in rows {
        if let Some(kind) = route_kind(row.try_get("kind")?) {
            routes.push(Route {
                guild_id: row.try_get("guild_id")?,
                repo_id: row.try_get("repo_id")?,
                kind,
                channel_id: row.try_get("channel_id")?,
            });
        }
    }
    Ok(routes)
}

/// store.ts:54 saveRoute.
pub async fn save_route(db: &SqlitePool, route: &Route, now: i64) -> Result<(), StoreError> {
    sqlx::query("INSERT INTO discord_routes (guild_id, repo_id, kind, channel_id, created_at) VALUES (?, ?, ?, ?, ?) ON CONFLICT (guild_id, repo_id, kind) DO UPDATE SET channel_id = excluded.channel_id").bind(&route.guild_id).bind(route.repo_id).bind(route.kind.as_str()).bind(&route.channel_id).bind(now).execute(db).await?;
    Ok(())
}

/// store.ts:64 saveWebhook: the URL sealed with the master key.
pub async fn save_webhook(
    db: &SqlitePool,
    master_key: Option<&str>,
    webhook: &NewWebhook,
    now: i64,
) -> Result<(), DiscordError> {
    let sealed = crypto::seal(master_key, &webhook.url)?;
    sqlx::query("INSERT INTO discord_webhooks (channel_id, guild_id, webhook_id, url_ciphertext, url_iv, key_version, created_at) VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT (channel_id) DO UPDATE SET guild_id = excluded.guild_id, webhook_id = excluded.webhook_id, url_ciphertext = excluded.url_ciphertext, url_iv = excluded.url_iv, key_version = excluded.key_version")
        .bind(&webhook.channel_id).bind(&webhook.guild_id).bind(&webhook.webhook_id).bind(sealed.ciphertext).bind(sealed.iv).bind(sealed.version as i64).bind(now).execute(db).await?;
    Ok(())
}

/// store.ts:83 webhookUrl: the channel's webhook URL, opened, scoped to its server.
pub async fn webhook_url(
    db: &SqlitePool,
    master_key: Option<&str>,
    guild_id: &str,
    channel_id: &str,
) -> Result<Option<String>, DiscordError> {
    let row = sqlx::query("SELECT url_ciphertext, url_iv, key_version FROM discord_webhooks WHERE channel_id = ? AND guild_id = ?").bind(channel_id).bind(guild_id).fetch_optional(db).await?;
    match row {
        None => Ok(None),
        Some(row) => Ok(Some(crypto::open(
            master_key,
            &Sealed {
                ciphertext: row.try_get("url_ciphertext")?,
                iv: row.try_get("url_iv")?,
                version: row.try_get::<i64, _>("key_version")? as u64,
            },
        )?)),
    }
}

/// store.ts:99 messageFor.
pub async fn message_for(
    db: &SqlitePool,
    entity: &str,
    channel_id: &str,
) -> Result<Option<String>, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT message_id FROM discord_messages WHERE entity = ? AND channel_id = ?",
    )
    .bind(entity)
    .bind(channel_id)
    .fetch_optional(db)
    .await?)
}

/// store.ts:111 saveMessage.
pub async fn save_message(
    db: &SqlitePool,
    message: &SavedMessage,
    now: i64,
) -> Result<(), StoreError> {
    sqlx::query("INSERT INTO discord_messages (entity, channel_id, guild_id, message_id, updated_at) VALUES (?, ?, ?, ?, ?) ON CONFLICT (entity, channel_id) DO UPDATE SET message_id = excluded.message_id, updated_at = excluded.updated_at")
        .bind(&message.entity).bind(&message.channel_id).bind(&message.guild_id).bind(&message.message_id).bind(now).execute(db).await?;
    Ok(())
}

/// store.ts:125 forgetMessage.
pub async fn forget_message(
    db: &SqlitePool,
    entity: &str,
    channel_id: &str,
) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM discord_messages WHERE entity = ? AND channel_id = ?")
        .bind(entity)
        .bind(channel_id)
        .execute(db)
        .await?;
    Ok(())
}

/// store.ts:147 peopleIn.
pub async fn people_in(db: &SqlitePool, guild_id: &str) -> Result<Vec<Person>, StoreError> {
    let rows = sqlx::query("SELECT * FROM discord_people WHERE guild_id = ?")
        .bind(guild_id)
        .fetch_all(db)
        .await?;
    Ok(rows.iter().map(person).collect::<Result<_, _>>()?)
}

/// store.ts:156 personInGuild: by GitHub id when known, else by login (case-insensitive).
pub async fn person_in_guild(
    db: &SqlitePool,
    guild_id: &str,
    gh: &GithubUser,
) -> Result<Option<Person>, StoreError> {
    let row = sqlx::query("SELECT guild_id, discord_user_id, github_login, github_user_id, notify FROM discord_people WHERE guild_id = ? AND ((? IS NOT NULL AND github_user_id = ?) OR lower(github_login) = lower(?)) ORDER BY github_user_id IS NULL LIMIT 1")
        .bind(guild_id).bind(gh.id).bind(gh.id).bind(&gh.login).fetch_optional(db).await?;
    Ok(row.as_ref().map(person).transpose()?)
}

/// store.ts:184 savePerson.
pub async fn save_person(db: &SqlitePool, person: &Person, now: i64) -> Result<(), StoreError> {
    let mut tx = db.begin().await?;
    sqlx::query("DELETE FROM discord_people WHERE guild_id = ? AND discord_user_id != ? AND (lower(github_login) = lower(?) OR (? IS NOT NULL AND github_user_id = ?))")
        .bind(&person.guild_id).bind(&person.discord_user_id).bind(&person.github_login).bind(person.github_user_id).bind(person.github_user_id).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO discord_people (guild_id, discord_user_id, github_login, github_user_id, dm_opt_in, notify, created_at) VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT (guild_id, discord_user_id) DO UPDATE SET github_login = excluded.github_login, github_user_id = excluded.github_user_id, dm_opt_in = excluded.dm_opt_in, notify = excluded.notify")
        .bind(&person.guild_id).bind(&person.discord_user_id).bind(&person.github_login).bind(person.github_user_id).bind(i64::from(person.notify == Notify::Dm)).bind(person.notify.as_str()).bind(now).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

/// deliver.ts:106: a route whose webhook is gone stops being called and waits for repair.
pub async fn pause_for_repair(
    db: &SqlitePool,
    guild_id: &str,
    channel_id: &str,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE discord_routes SET paused = 1, needs_repair = 1 WHERE guild_id = ? AND channel_id = ?").bind(guild_id).bind(channel_id).execute(db).await?;
    Ok(())
}

/// deliver.ts:145: this intent already reached this target.
pub async fn already_sent(
    db: &SqlitePool,
    delivery_id: &str,
    target: &str,
) -> Result<bool, StoreError> {
    Ok(
        sqlx::query("SELECT 1 FROM sends WHERE delivery_id = ? AND target = ?")
            .bind(delivery_id)
            .bind(target)
            .fetch_optional(db)
            .await?
            .is_some(),
    )
}

/// deliver.ts:176: remember a sent intent for this target.
pub async fn record_send(
    db: &SqlitePool,
    delivery_id: &str,
    target: &str,
    now: i64,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO sends (delivery_id, target, sent_at) VALUES (?, ?, ?) ON CONFLICT DO NOTHING",
    )
    .bind(delivery_id)
    .bind(target)
    .bind(now)
    .execute(db)
    .await?;
    Ok(())
}

fn route_kind(value: &str) -> Option<RouteKind> {
    match value {
        "activity" => Some(RouteKind::Activity),
        "deploys" => Some(RouteKind::Deploys),
        _ => None,
    }
}

fn notify(value: &str) -> Notify {
    match value {
        "dm" => Notify::Dm,
        "off" => Notify::Off,
        _ => Notify::Mention,
    }
}

fn person(row: &SqliteRow) -> Result<Person, sqlx::Error> {
    Ok(Person {
        guild_id: row.try_get("guild_id")?,
        discord_user_id: row.try_get("discord_user_id")?,
        github_login: row.try_get("github_login")?,
        github_user_id: row
            .try_get::<Option<i64>, _>("github_user_id")?
            .filter(|id| *id != 0),
        notify: notify(row.try_get("notify")?),
    })
}

// p4-link: linking, connected repositories and GitHub access changes.

/// store.ts:172 personByDiscord.
pub async fn person_by_discord(
    db: &SqlitePool,
    guild_id: &str,
    discord_user_id: &str,
) -> Result<Option<Person>, StoreError> {
    let row =
        sqlx::query("SELECT * FROM discord_people WHERE guild_id = ? AND discord_user_id = ?")
            .bind(guild_id)
            .bind(discord_user_id)
            .fetch_optional(db)
            .await?;
    Ok(row.as_ref().map(person).transpose()?)
}

/// store.ts:296 connectRepos.
pub async fn connect_repos(
    db: &SqlitePool,
    guild_id: &str,
    discord_user_id: &str,
    github_user_id: Option<i64>,
    repos: &[crate::github::ProvenRepo],
    now: i64,
) -> Result<(), StoreError> {
    if repos.is_empty() {
        return Ok(());
    }
    let mut tx = db.begin().await?;
    for repo in repos {
        sqlx::query("INSERT INTO discord_guild_repos (guild_id, repo_id, installation_id, full_name, connected_by_discord, connected_by_github, created_at) VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT (guild_id, repo_id) DO UPDATE SET installation_id = excluded.installation_id, full_name = excluded.full_name, connected_by_discord = excluded.connected_by_discord, connected_by_github = excluded.connected_by_github")
            .bind(guild_id).bind(repo.repo_id as i64).bind(repo.installation_id as i64).bind(&repo.full_name).bind(discord_user_id).bind(github_user_id.unwrap_or(0)).bind(now).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    for repo in repos {
        crate::shared::audit::audit(
            db,
            &format!("discord:{discord_user_id}"),
            "repo.connect",
            &format!("{guild_id}:{}", repo.repo_id),
            now,
        )
        .await?;
    }
    Ok(())
}

/// store.ts:317 connectedRepos.
pub async fn connected_repos(
    db: &SqlitePool,
    guild_id: &str,
) -> Result<Vec<crate::shared::connect::ConnectedRepo>, StoreError> {
    let rows = sqlx::query("SELECT g.repo_id, g.full_name, EXISTS (SELECT 1 FROM discord_routes r WHERE r.guild_id = g.guild_id AND r.repo_id = g.repo_id) AS routed FROM discord_guild_repos g WHERE g.guild_id = ? ORDER BY g.full_name").bind(guild_id).fetch_all(db).await?;
    rows.iter()
        .map(|row| {
            Ok(crate::shared::connect::ConnectedRepo {
                repo_id: row.try_get("repo_id")?,
                full_name: row.try_get("full_name")?,
                routed: row.try_get::<i64, _>("routed")? == 1,
            })
        })
        .collect()
}

/// store.ts:213 applyAccessChange.
pub async fn apply_access_change(
    db: &SqlitePool,
    change: &crate::core::installations::AccessChange,
    now: i64,
) -> Result<i64, StoreError> {
    use crate::core::installations::AccessChange;
    let (kind, installation_id, repo_ids) = match change {
        AccessChange::None { .. } => return Ok(0),
        AccessChange::Removed {
            installation_id,
            repo_ids,
        } => ("removed", *installation_id, repo_ids),
        AccessChange::Suspended {
            installation_id,
            repo_ids,
        } => ("suspended", *installation_id, repo_ids),
        AccessChange::Unsuspended {
            installation_id,
            repo_ids,
        } => ("unsuspended", *installation_id, repo_ids),
    };
    let mut ids = Vec::new();
    for id in repo_ids {
        if !ids.contains(id) {
            ids.push(*id);
        }
    }
    if kind == "removed" && installation_id != 0 && repo_ids.is_empty() {
        let connected: Vec<i64> =
            sqlx::query_scalar("SELECT repo_id FROM discord_guild_repos WHERE installation_id = ?")
                .bind(installation_id)
                .fetch_all(db)
                .await?;
        ids.extend(connected);
    }
    if ids.is_empty() {
        return Ok(0);
    }
    let marks = vec!["?"; ids.len()].join(",");
    if kind == "removed" {
        let mut tx = db.begin().await?;
        for table in ["discord_routes", "discord_guild_repos"] {
            let sql = format!("DELETE FROM {table} WHERE repo_id IN ({marks})");
            let mut query = sqlx::query(&sql);
            for id in &ids {
                query = query.bind(id);
            }
            query.execute(&mut *tx).await?;
        }
        tx.commit().await?;
    } else {
        let suffix = "";
        let sql =
            format!("UPDATE discord_routes SET paused = ? WHERE repo_id IN ({marks}){suffix}");
        let mut query = sqlx::query(&sql).bind(i64::from(kind == "suspended"));
        for id in &ids {
            query = query.bind(id);
        }
        query.execute(db).await?;
    }
    let subject = format!(
        "{installation_id}:{}",
        ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",")
    );
    crate::shared::audit::audit(db, "github", &format!("access.{kind}"), &subject, now).await?;
    Ok(ids.len() as i64)
}

/// store.ts:345 removeGithubUser.
pub async fn remove_github_user(
    db: &SqlitePool,
    github_user_id: i64,
    login: &str,
    now: i64,
) -> Result<i64, StoreError> {
    let count = sqlx::query("DELETE FROM discord_people WHERE github_user_id = ? OR (github_user_id IS NULL AND lower(github_login) = lower(?))").bind(github_user_id).bind(login).execute(db).await?.rows_affected();
    crate::shared::audit::audit(
        db,
        "github",
        "person.revoked",
        &github_user_id.to_string(),
        now,
    )
    .await?;
    Ok(count as i64)
}

// p4-discord: commands.

/// store.ts:331 setNotify: true when exactly one row changed.
pub async fn set_notify(
    db: &SqlitePool,
    guild_id: &str,
    discord_user_id: &str,
    notify: Notify,
) -> Result<bool, StoreError> {
    Ok(sqlx::query("UPDATE discord_people SET notify = ?, dm_opt_in = ? WHERE guild_id = ? AND discord_user_id = ?").bind(notify.as_str()).bind(i64::from(notify == Notify::Dm)).bind(guild_id).bind(discord_user_id).execute(db).await?.rows_affected() == 1)
}
