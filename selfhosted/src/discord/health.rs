//! Servers that removed GitNotify, as cloud/src/discord/health.ts. Discord does not say so, so a daily check asks:
//! `GET /guilds/{id}` answering 404 or 403 means the bot is gone. The server is marked removed and its routes
//! paused at once, re-adding it within 30 days reactivates it, and after 30 days its data is deleted.

use super::rest::bot;
use crate::shared::audit::audit;
use reqwest::Method;
use sqlx::SqlitePool;
use std::sync::Arc;

use super::client::{Discord, DiscordError};
use crate::core::store::StoreError;
use crate::runtime::scheduler;

/// health.ts:11.
pub const DAY: i64 = 24 * 60 * 60 * 1000;
/// health.ts:18 `opts.limit ?? 40`.
pub const CHECK_LIMIT: i64 = 40;

/// health.ts:13 checkGuilds' options.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckOptions {
    pub limit: Option<i64>,
    pub guild_id: Option<String>,
}

/// health.ts:40 checkGuilds' answer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Checked {
    pub checked: i64,
    pub removed: Vec<String>,
}

/// health.ts:13 checkGuilds.
pub async fn check_guilds(discord: &Discord, opts: &CheckOptions) -> Result<Checked, DiscordError> {
    let limit = opts.limit.unwrap_or(CHECK_LIMIT);
    let guilds: Vec<String> = match &opts.guild_id {
        Some(guild) => sqlx::query_scalar("SELECT guild_id FROM discord_guilds WHERE status = 'active' AND guild_id = ? ORDER BY COALESCE(checked_at, 0) LIMIT ?").bind(guild).bind(limit).fetch_all(&discord.db).await?,
        None => sqlx::query_scalar("SELECT guild_id FROM discord_guilds WHERE status = 'active' ORDER BY COALESCE(checked_at, 0) LIMIT ?").bind(limit).fetch_all(&discord.db).await?,
    };
    let mut checked = Checked::default();
    for guild in guilds {
        let Ok(result) = bot(discord, Method::GET, &format!("/guilds/{guild}"), None).await else {
            break;
        };
        checked.checked += 1;
        if result.status == 404 || result.status == 403 {
            mark_removed(&discord.db, &guild, discord.clock.now_ms()).await?;
            checked.removed.push(guild);
        } else if result.ok {
            sqlx::query("UPDATE discord_guilds SET checked_at = ? WHERE guild_id = ?")
                .bind(discord.clock.now_ms())
                .bind(guild)
                .execute(&discord.db)
                .await?;
        }
    }
    tracing::info!(
        msg = "health",
        checked = checked.checked,
        removed = checked.removed.len()
    );
    Ok(checked)
}

/// health.ts:43 markRemoved.
pub async fn mark_removed(db: &SqlitePool, guild_id: &str, now: i64) -> Result<(), StoreError> {
    let mut tx = db.begin().await?;
    sqlx::query("UPDATE discord_guilds SET status = 'removed', removed_at = ?, checked_at = ? WHERE guild_id = ?").bind(now).bind(now).bind(guild_id).execute(&mut *tx).await?;
    sqlx::query("UPDATE discord_routes SET paused = 1 WHERE guild_id = ?")
        .bind(guild_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    audit(db, "health", "guild.removed", guild_id, now).await
}

/// health.ts:56 reactivate. `now` stamps the audit row.
pub async fn reactivate(db: &SqlitePool, guild_id: &str, now: i64) -> Result<bool, StoreError> {
    let changed = sqlx::query("UPDATE discord_guilds SET status = 'active', removed_at = NULL WHERE guild_id = ? AND status = 'removed'").bind(guild_id).execute(db).await?.rows_affected() > 0;
    if changed {
        sqlx::query("UPDATE discord_routes SET paused = 0 WHERE guild_id = ? AND needs_repair = 0")
            .bind(guild_id)
            .execute(db)
            .await?;
        audit(db, "discord", "guild.reactivated", guild_id, now).await?;
    }
    Ok(changed)
}

/// health.ts:74 purgeRemoved: everything about servers removed more than 30 days before `now`.
pub async fn purge_removed(db: &SqlitePool, now: i64) -> Result<usize, StoreError> {
    let guilds: Vec<String> = sqlx::query_scalar(
        "SELECT guild_id FROM discord_guilds WHERE status = 'removed' AND removed_at < ?",
    )
    .bind(now - 30 * DAY)
    .fetch_all(db)
    .await?;
    for guild in &guilds {
        let mut tx = db.begin().await?;
        for table in [
            "discord_routes",
            "discord_webhooks",
            "discord_messages",
            "discord_people",
            "discord_layouts",
            "discord_guild_repos",
            "setup_sessions",
            "discord_digests",
            "discord_email_relays",
            "discord_guilds",
        ] {
            sqlx::query(&format!("DELETE FROM {table} WHERE guild_id = ?"))
                .bind(guild)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("DELETE FROM link_sessions WHERE platform = 'discord' AND space_id = ?")
            .bind(guild)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        audit(db, "purge", "guild.deleted", guild, now).await?;
    }
    Ok(guilds.len())
}

/// The Discord half of the daily cron (index.ts:227): `check_guilds`, then `purge_removed`.
pub fn daily_job(discord: Discord) -> scheduler::Job {
    Arc::new(move |at| {
        let discord = discord.clone();
        Box::pin(async move {
            match check_guilds(&discord, &CheckOptions::default()).await {
                Ok(_) => {
                    if purge_removed(&discord.db, at).await.is_err() {
                        tracing::error!(msg = "purge-removed", outcome = "error");
                    }
                }
                Err(_) => tracing::error!(msg = "health", outcome = "error"),
            }
        })
    })
}
