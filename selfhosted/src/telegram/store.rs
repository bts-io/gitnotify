//! The Telegram rows the delivery reads and writes, as cloud/src/telegram/store.ts: routes (a topic, or the group
//! itself) and the message ledger (one message id per entity, group and topic).

use sqlx::{Row, SqlitePool};

use super::names::RouteKind;
use crate::core::store::StoreError;

/// store.ts:250 TelegramRoute, the columns `telegramRoutesForRepo` reads. `thread_id` None is the group itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub chat_id: i64,
    pub repo_id: i64,
    pub kind: RouteKind,
    pub thread_id: Option<i64>,
}

/// store.ts:285 saveTelegramRoute's argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRoute {
    pub chat_id: i64,
    pub repo_id: i64,
    pub kind: RouteKind,
    pub thread_id: Option<i64>,
    pub created_by: i64,
}

/// store.ts:285 saveTelegramRoute.
pub async fn save_route(db: &SqlitePool, route: &NewRoute, now: i64) -> Result<(), StoreError> {
    sqlx::query("INSERT INTO telegram_routes (chat_id, repo_id, kind, thread_id, created_by, created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT (chat_id, repo_id, kind) DO UPDATE SET thread_id = excluded.thread_id, updated_at = excluded.updated_at")
        .bind(route.chat_id).bind(route.repo_id).bind(route.kind.as_str()).bind(route.thread_id).bind(route.created_by).bind(now).bind(now)
        .execute(db).await?;
    Ok(())
}

/// store.ts:351 telegramRoutesForRepo: unpaused routes of active groups.
pub async fn routes_for_repo(db: &SqlitePool, repo_id: i64) -> Result<Vec<Route>, StoreError> {
    let rows: Vec<(i64, i64, String, Option<i64>)> = sqlx::query_as("SELECT r.chat_id, r.repo_id, r.kind, r.thread_id FROM telegram_routes r JOIN telegram_groups g ON g.chat_id = r.chat_id WHERE r.repo_id = ? AND r.paused = 0 AND g.status = 'active'")
        .bind(repo_id).fetch_all(db).await?;
    Ok(rows
        .into_iter()
        .filter_map(|(chat_id, repo_id, kind, thread_id)| {
            Some(Route {
                chat_id,
                repo_id,
                kind: RouteKind::parse(&kind)?,
                thread_id,
            })
        })
        .collect())
}

/// store.ts:369 telegramMessageFor: the card's message id in that group and topic (None is topic 0).
pub async fn message_for(
    db: &SqlitePool,
    chat_id: i64,
    entity: &str,
    thread_id: Option<i64>,
) -> Result<Option<i64>, StoreError> {
    Ok(sqlx::query_scalar("SELECT message_id FROM telegram_messages WHERE chat_id = ? AND entity = ? AND thread_id = ?")
        .bind(chat_id).bind(entity).bind(thread_id.unwrap_or(0)).fetch_optional(db).await?)
}

/// store.ts:383 saveTelegramMessage: a post and a successful edit both renew `updated_at`.
pub async fn save_message(
    db: &SqlitePool,
    chat_id: i64,
    entity: &str,
    thread_id: Option<i64>,
    message_id: i64,
    now: i64,
) -> Result<(), StoreError> {
    sqlx::query("INSERT INTO telegram_messages (chat_id, entity, thread_id, message_id, updated_at) VALUES (?, ?, ?, ?, ?) ON CONFLICT (chat_id, entity, thread_id) DO UPDATE SET message_id = excluded.message_id, updated_at = excluded.updated_at")
        .bind(chat_id).bind(entity).bind(thread_id.unwrap_or(0)).bind(message_id).bind(now).execute(db).await?;
    Ok(())
}

/// store.ts:396 forgetTelegramMessage.
pub async fn forget_message(
    db: &SqlitePool,
    chat_id: i64,
    entity: &str,
    thread_id: Option<i64>,
) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM telegram_messages WHERE chat_id = ? AND entity = ? AND thread_id = ?")
        .bind(chat_id)
        .bind(entity)
        .bind(thread_id.unwrap_or(0))
        .execute(db)
        .await?;
    Ok(())
}

/// store.ts:408 markTelegramRouteForRepair: pauses the route until `/repair`.
pub async fn mark_route_for_repair(
    db: &SqlitePool,
    chat_id: i64,
    thread_id: Option<i64>,
    repo_id: i64,
    kind: RouteKind,
    now: i64,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE telegram_routes SET paused = 1, needs_repair = 1, updated_at = ? WHERE chat_id = ? AND thread_id IS ? AND repo_id = ? AND kind = ?")
        .bind(now).bind(chat_id).bind(thread_id).bind(repo_id).bind(kind.as_str()).execute(db).await?;
    Ok(())
}

// p4-link: connected repositories and GitHub access changes.

/// store.ts:210 connectTelegramRepos.
pub async fn connect_repos(
    db: &SqlitePool,
    chat_id: i64,
    telegram_user_id: i64,
    github_user_id: Option<i64>,
    repos: &[crate::github::ProvenRepo],
    now: i64,
) -> Result<(), StoreError> {
    if repos.is_empty() {
        return Ok(());
    }
    let mut tx = db.begin().await?;
    for repo in repos {
        sqlx::query("INSERT INTO telegram_group_repos (chat_id, repo_id, installation_id, full_name, connected_by_telegram, connected_by_github, created_at) VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT (chat_id, repo_id) DO UPDATE SET installation_id = excluded.installation_id, full_name = excluded.full_name, connected_by_telegram = excluded.connected_by_telegram, connected_by_github = excluded.connected_by_github")
            .bind(chat_id).bind(repo.repo_id as i64).bind(repo.installation_id as i64).bind(&repo.full_name).bind(telegram_user_id).bind(github_user_id.unwrap_or(0)).bind(now).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    for repo in repos {
        crate::shared::audit::audit(
            db,
            &format!("telegram:{telegram_user_id}"),
            "repo.connect",
            &format!("{chat_id}:{}", repo.repo_id),
            now,
        )
        .await?;
    }
    Ok(())
}

/// store.ts:237 telegramConnectedRepos.
pub async fn connected_repos(
    db: &SqlitePool,
    chat_id: i64,
) -> Result<Vec<crate::shared::connect::ConnectedRepo>, StoreError> {
    let rows = sqlx::query("SELECT g.repo_id, g.full_name, (SELECT count(*) FROM telegram_routes r WHERE r.chat_id = g.chat_id AND r.repo_id = g.repo_id AND r.kind IN ('activity', 'deploys')) = 2 AS routed FROM telegram_group_repos g WHERE g.chat_id = ? ORDER BY g.full_name").bind(chat_id).fetch_all(db).await?;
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

/// store.ts:319 applyTelegramAccessChange.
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
        let connected: Vec<i64> = sqlx::query_scalar(
            "SELECT repo_id FROM telegram_group_repos WHERE installation_id = ?",
        )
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
        for table in ["telegram_routes", "telegram_group_repos"] {
            let sql = format!("DELETE FROM {table} WHERE repo_id IN ({marks})");
            let mut query = sqlx::query(&sql);
            for id in &ids {
                query = query.bind(id);
            }
            query.execute(&mut *tx).await?;
        }
        tx.commit().await?;
    } else {
        let suffix = if kind == "unsuspended" {
            " AND needs_repair = 0"
        } else {
            ""
        };
        let sql =
            format!("UPDATE telegram_routes SET paused = ? WHERE repo_id IN ({marks}){suffix}");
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

// p4-telegram: groups, membership, upgrades and the routes of one group.

/// store.ts:6 TelegramGroup. `kind` is the chat type (`group` or `supergroup`), `status` `active`, `public` or
/// `removed`, `bot_status` `member`, `administrator`, `restricted`, `left`, `kicked` or `unknown`. `member_date`
/// is Telegram's update date in seconds, the other times milliseconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub chat_id: i64,
    pub kind: String,
    pub title: Option<String>,
    pub is_forum: bool,
    pub status: String,
    pub bot_status: String,
    pub can_manage_topics: bool,
    pub member_date: i64,
    pub migrated_from: Option<i64>,
    pub added_at: Option<i64>,
    pub removed_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// store.ts:45 MemberChange: the bot's new status in a group, as `my_chat_member` says it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberChange {
    pub chat_id: i64,
    pub kind: String,
    pub title: Option<String>,
    pub is_forum: bool,
    pub public: bool,
    pub bot_status: String,
    pub can_manage_topics: bool,
    pub date: i64,
    pub by: i64,
}

/// store.ts:84 what applyMemberChange did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberOutcome {
    Added,
    Updated,
    Removed,
    Public,
    Stale,
    Ignored,
}

impl MemberOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Updated => "updated",
            Self::Removed => "removed",
            Self::Public => "public",
            Self::Stale => "stale",
            Self::Ignored => "ignored",
        }
    }
}

/// store.ts:250 TelegramRoute as telegramRoutes reads it. `thread_id` None is the group itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatRoute {
    pub repo_id: i64,
    pub full_name: String,
    pub kind: RouteKind,
    pub thread_id: Option<i64>,
    pub paused: bool,
    pub needs_repair: bool,
}

/// store.ts:57 groupByChat.
pub async fn group_by_chat(db: &SqlitePool, chat_id: i64) -> Result<Option<Group>, StoreError> {
    let row = sqlx::query("SELECT * FROM telegram_groups WHERE chat_id = ?")
        .bind(chat_id)
        .fetch_optional(db)
        .await?;
    row.map(|r| {
        Ok(Group {
            chat_id: r.try_get("chat_id")?,
            kind: r.try_get("type")?,
            title: r.try_get("title")?,
            is_forum: r.try_get::<i64, _>("is_forum")? == 1,
            status: r.try_get("status")?,
            bot_status: r.try_get("bot_status")?,
            can_manage_topics: r.try_get::<i64, _>("can_manage_topics")? == 1,
            member_date: r.try_get("member_date")?,
            migrated_from: r.try_get("migrated_from")?,
            added_at: r.try_get("added_at")?,
            removed_at: r.try_get("removed_at")?,
            created_at: r.try_get("created_at")?,
            updated_at: r.try_get("updated_at")?,
        })
    })
    .transpose()
}

/// store.ts:80 applyMemberChange: never moves a group back to an older update.
pub async fn apply_member_change(
    db: &SqlitePool,
    change: &MemberChange,
    now: i64,
) -> Result<MemberOutcome, StoreError> {
    use crate::shared::audit::audit;
    let row = group_by_chat(db, change.chat_id).await?;
    if row.as_ref().is_some_and(|r| change.date < r.member_date) {
        return Ok(MemberOutcome::Stale);
    }
    let actor = format!("telegram:{}", change.by);
    let subject = change.chat_id.to_string();
    if matches!(change.bot_status.as_str(), "left" | "kicked") {
        if row.is_none() {
            return Ok(MemberOutcome::Ignored);
        }
        let n = sqlx::query(
            r#"UPDATE telegram_groups SET status = 'removed', removed_at = ?, bot_status = ?,
           can_manage_topics = 0, member_date = ?, updated_at = ?
         WHERE chat_id = ? AND status != 'removed' AND member_date <= ?"#,
        )
        .bind(now)
        .bind(&change.bot_status)
        .bind(change.date)
        .bind(now)
        .bind(change.chat_id)
        .bind(change.date)
        .execute(db)
        .await?
        .rows_affected();
        if n > 0 {
            audit(db, &actor, "group.removed", &subject, now).await?;
        }
        return Ok(MemberOutcome::Removed);
    }
    let manage = i64::from(change.bot_status == "administrator" && change.can_manage_topics);
    if change.public {
        if let Some(row) = row {
            let n=sqlx::query(r#"UPDATE telegram_groups SET status = 'public', removed_at = ?, bot_status = ?,
             can_manage_topics = ?, member_date = ?, updated_at = ? WHERE chat_id = ? AND member_date <= ?"#).bind(now).bind(&change.bot_status).bind(manage).bind(change.date).bind(now).bind(change.chat_id).bind(change.date).execute(db).await?.rows_affected();
            if n > 0 && row.status != "public" {
                audit(db, &actor, "group.public", &subject, now).await?;
            }
        }
        return Ok(MemberOutcome::Public);
    }
    let added = row.is_none_or(|r| r.status != "active");
    let n=sqlx::query(r#"INSERT INTO telegram_groups (chat_id, type, title, is_forum, status, bot_status, can_manage_topics,
         member_date, added_at, removed_at, created_at, updated_at)
       VALUES (?, ?, ?, ?, 'active', ?, ?, ?, ?, NULL, ?, ?)
       ON CONFLICT (chat_id) DO UPDATE SET type = excluded.type, title = excluded.title,
         is_forum = excluded.is_forum, status = 'active', bot_status = excluded.bot_status,
         can_manage_topics = excluded.can_manage_topics, member_date = excluded.member_date, removed_at = NULL,
         added_at = CASE WHEN telegram_groups.status != 'active' THEN excluded.added_at ELSE telegram_groups.added_at END,
         updated_at = excluded.updated_at WHERE telegram_groups.member_date <= excluded.member_date"#).bind(change.chat_id).bind(&change.kind).bind(&change.title).bind(i64::from(change.is_forum)).bind(&change.bot_status).bind(manage).bind(change.date).bind(now).bind(now).bind(now).execute(db).await?.rows_affected();
    if n == 0 {
        return Ok(MemberOutcome::Stale);
    }
    if added {
        audit(db, &actor, "group.added", &subject, now).await?;
    }
    Ok(if added {
        MemberOutcome::Added
    } else {
        MemberOutcome::Updated
    })
}

/// store.ts:147 seenByCommand: records a group the bot was already in when a command arrives. True when active,
/// false when the command is older than what is stored (stale).
pub async fn seen_by_command(
    db: &SqlitePool,
    chat_id: i64,
    kind: &str,
    title: Option<&str>,
    is_forum: bool,
    date: i64,
    now: i64,
) -> Result<bool, StoreError> {
    let row = group_by_chat(db, chat_id).await?;
    if row.is_some_and(|r| {
        if r.status == "active" {
            date < r.member_date
        } else {
            date <= r.member_date
        }
    }) {
        return Ok(false);
    }
    Ok(sqlx::query(r#"INSERT INTO telegram_groups (chat_id, type, title, is_forum, status, bot_status, can_manage_topics,
         member_date, added_at, created_at, updated_at)
       VALUES (?, ?, ?, ?, 'active', 'unknown', 0, ?, NULL, ?, ?)
       ON CONFLICT (chat_id) DO UPDATE SET title = excluded.title, is_forum = excluded.is_forum,
         status = 'active', removed_at = NULL, member_date = excluded.member_date, updated_at = excluded.updated_at,
         bot_status = CASE WHEN telegram_groups.bot_status IN ('left', 'kicked') THEN 'unknown' ELSE telegram_groups.bot_status END
       WHERE (telegram_groups.status = 'active' AND telegram_groups.member_date <= excluded.member_date)
          OR (telegram_groups.status != 'active' AND telegram_groups.member_date < excluded.member_date)"#).bind(chat_id).bind(kind).bind(title).bind(i64::from(is_forum)).bind(date).bind(now).bind(now).execute(db).await?.rows_affected()>0)
}

/// store.ts:171 markGroupPublic: an active group that turned public is paused.
pub async fn mark_group_public(
    db: &SqlitePool,
    chat_id: i64,
    date: i64,
    now: i64,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE telegram_groups SET status = 'public', removed_at = ?, member_date = ?, updated_at = ? WHERE chat_id = ? AND status = 'active' AND member_date <= ?").bind(now).bind(date).bind(now).bind(chat_id).bind(date).execute(db).await?;
    Ok(())
}

/// store.ts:181 migrateGroup: every `telegram_*` table's rows move from `from` to `to` in one transaction, the old
/// group row last. A new `telegram_*` table must be added here, to `health::purge_removed_groups` and to the forget
/// and GitHub revocation paths in the same change.
pub async fn migrate_group(
    db: &SqlitePool,
    from: i64,
    to: i64,
    now: i64,
) -> Result<(), StoreError> {
    let mut tx = db.begin().await?;
    sqlx::query(r#"INSERT INTO telegram_groups (chat_id, type, title, is_forum, status, bot_status, can_manage_topics,
           member_date, migrated_from, added_at, removed_at, created_at, updated_at)
         SELECT ?, 'supergroup', title, is_forum, status, bot_status, can_manage_topics, member_date,
           ?, added_at, removed_at, created_at, updated_at FROM telegram_groups WHERE chat_id = ?
         ON CONFLICT (chat_id) DO UPDATE SET migrated_from = excluded.migrated_from"#).bind(to).bind(from).bind(from).execute(&mut *tx).await?;
    sqlx::query(r#"UPDATE OR IGNORE telegram_group_repos SET chat_id = ? WHERE chat_id = ?"#)
        .bind(to)
        .bind(from)
        .execute(&mut *tx)
        .await?;
    sqlx::query(r#"DELETE FROM telegram_group_repos WHERE chat_id = ?"#)
        .bind(from)
        .execute(&mut *tx)
        .await?;
    sqlx::query(r#"UPDATE OR IGNORE telegram_routes SET chat_id = ? WHERE chat_id = ?"#)
        .bind(to)
        .bind(from)
        .execute(&mut *tx)
        .await?;
    sqlx::query(r#"DELETE FROM telegram_routes WHERE chat_id = ?"#)
        .bind(from)
        .execute(&mut *tx)
        .await?;
    sqlx::query(r#"DELETE FROM telegram_messages WHERE chat_id = ?"#)
        .bind(from)
        .execute(&mut *tx)
        .await?;
    sqlx::query(r#"UPDATE OR IGNORE telegram_people SET chat_id = ? WHERE chat_id = ?"#)
        .bind(to)
        .bind(from)
        .execute(&mut *tx)
        .await?;
    sqlx::query(r#"DELETE FROM telegram_people WHERE chat_id = ?"#)
        .bind(from)
        .execute(&mut *tx)
        .await?;
    sqlx::query(r#"UPDATE OR IGNORE telegram_digests SET chat_id = ? WHERE chat_id = ?"#)
        .bind(to)
        .bind(from)
        .execute(&mut *tx)
        .await?;
    sqlx::query(r#"DELETE FROM telegram_digests WHERE chat_id = ?"#)
        .bind(from)
        .execute(&mut *tx)
        .await?;
    sqlx::query(r#"UPDATE OR IGNORE telegram_email_relays SET chat_id = ? WHERE chat_id = ?"#)
        .bind(to)
        .bind(from)
        .execute(&mut *tx)
        .await?;
    sqlx::query(r#"DELETE FROM telegram_email_relays WHERE chat_id = ?"#)
        .bind(from)
        .execute(&mut *tx)
        .await?;
    let deleted = sqlx::query(r#"DELETE FROM telegram_groups WHERE chat_id = ?"#)
        .bind(from)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    tx.commit().await?;
    if deleted > 0 {
        crate::shared::audit::audit(
            db,
            "telegram",
            "group.migrated",
            &format!("{from}->{to}"),
            now,
        )
        .await?;
    }
    Ok(())
}

/// store.ts:260 telegramRoutes: by repository name, then kind.
pub async fn routes_in(db: &SqlitePool, chat_id: i64) -> Result<Vec<ChatRoute>, StoreError> {
    let rows=sqlx::query("SELECT r.repo_id, g.full_name, r.kind, r.thread_id, r.paused, r.needs_repair FROM telegram_routes r JOIN telegram_group_repos g ON g.chat_id = r.chat_id AND g.repo_id = r.repo_id WHERE r.chat_id = ? ORDER BY g.full_name, r.kind").bind(chat_id).fetch_all(db).await?;
    let mut routes = Vec::new();
    for r in rows {
        let kind: String = r.try_get("kind")?;
        if let Some(kind) = RouteKind::parse(&kind) {
            routes.push(ChatRoute {
                repo_id: r.try_get("repo_id")?,
                full_name: r.try_get("full_name")?,
                kind,
                thread_id: r.try_get("thread_id")?,
                paused: r.try_get::<i64, _>("paused")? == 1,
                needs_repair: r.try_get::<i64, _>("needs_repair")? == 1,
            });
        }
    }
    Ok(routes)
}

/// store.ts:304 refreshBotRights: only an active group.
pub async fn refresh_bot_rights(
    db: &SqlitePool,
    chat_id: i64,
    bot_status: &str,
    can_manage_topics: bool,
    now: i64,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE telegram_groups SET bot_status = ?, can_manage_topics = ?, updated_at = ? WHERE chat_id = ? AND status = 'active'").bind(bot_status).bind(i64::from(bot_status=="administrator" && can_manage_topics)).bind(now).bind(chat_id).execute(db).await?;
    Ok(())
}
