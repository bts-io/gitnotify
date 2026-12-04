//! Which spaces follow a repository, and marking a changed entity in each of them: `fanOut`
//! (cloud/src/discord/deliver.ts:119), `slackFanOut` (cloud/src/slack/deliver.ts:123) and `telegramFanOut`
//! (cloud/src/telegram/deliver.ts:146), over the route reads of each integration's store.
use std::collections::HashSet;

use sqlx::SqlitePool;

use crate::core::store::StoreError;
use crate::runtime::actor::{Actors, Platform};

/// How many spaces of each platform were marked, for the `saved` log line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FanOut {
    pub servers: usize,
    pub workspaces: usize,
    pub groups: usize,
}

/// Discord servers with an active route for the repository, without repeats, in first-seen order.
pub async fn discord_guilds_for_repo(
    db: &SqlitePool,
    repo_id: i64,
) -> Result<Vec<String>, StoreError> {
    let spaces =
        sqlx::query_scalar("SELECT guild_id FROM discord_routes WHERE repo_id = ? AND paused = 0")
            .bind(repo_id)
            .fetch_all(db)
            .await?;
    Ok(distinct(spaces))
}

/// Slack workspaces with an active route for the repository, without repeats, in first-seen order.
pub async fn slack_teams_for_repo(
    db: &SqlitePool,
    repo_id: i64,
) -> Result<Vec<String>, StoreError> {
    let spaces = sqlx::query_scalar("SELECT r.team_id FROM slack_routes r JOIN slack_workspaces w ON w.team_id = r.team_id WHERE r.repo_id = ? AND r.paused = 0 AND w.status = 'active'")
        .bind(repo_id).fetch_all(db).await?;
    Ok(distinct(spaces))
}

/// Telegram groups with an active route for the repository, as decimal chat ids, without repeats.
pub async fn telegram_chats_for_repo(
    db: &SqlitePool,
    repo_id: i64,
) -> Result<Vec<String>, StoreError> {
    let spaces: Vec<i64> = sqlx::query_scalar("SELECT r.chat_id FROM telegram_routes r JOIN telegram_groups g ON g.chat_id = r.chat_id WHERE r.repo_id = ? AND r.paused = 0 AND g.status = 'active'")
        .bind(repo_id).fetch_all(db).await?;
    Ok(distinct(
        spaces.into_iter().map(|id| id.to_string()).collect(),
    ))
}

fn distinct(mut spaces: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    spaces.retain(|space| seen.insert(space.clone()));
    spaces
}

/// Marks `entity` pending in every following space of the three platforms.
pub async fn fan_out(
    db: &SqlitePool,
    actors: &Actors,
    entity: &str,
    repo_id: i64,
) -> Result<FanOut, StoreError> {
    let guilds = discord_guilds_for_repo(db, repo_id).await?;
    for guild in &guilds {
        actors
            .sync(Platform::Discord, guild, entity, repo_id)
            .await?;
    }
    let teams = slack_teams_for_repo(db, repo_id).await?;
    for team in &teams {
        actors.sync(Platform::Slack, team, entity, repo_id).await?;
    }
    let chats = telegram_chats_for_repo(db, repo_id).await?;
    for chat in &chats {
        actors
            .sync(Platform::Telegram, chat, entity, repo_id)
            .await?;
    }
    Ok(FanOut {
        servers: guilds.len(),
        workspaces: teams.len(),
        groups: chats.len(),
    })
}
