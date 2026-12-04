//! Groups that removed GitNotify or turned public, as cloud/src/telegram/health.ts. They stay paused for 30 days,
//! then the daily cron deletes everything about them.

use std::sync::Arc;

use sqlx::SqlitePool;

use crate::shared::audit::audit;

use super::client::Telegram;
use crate::core::store::StoreError;
use crate::runtime::scheduler;

/// health.ts:3.
pub const DAY: i64 = 24 * 60 * 60 * 1000;

/// health.ts:9 purgeRemovedGroups: everything about groups removed or public more than 30 days before `now`.
pub async fn purge_removed_groups(db: &SqlitePool, now: i64) -> Result<usize, StoreError> {
    let chats: Vec<i64> = sqlx::query_scalar("SELECT chat_id FROM telegram_groups WHERE status IN ('removed', 'public') AND removed_at < ?")
        .bind(now - 30 * DAY).fetch_all(db).await?;
    for chat in &chats {
        let mut tx = db.begin().await?;
        sqlx::query("DELETE FROM telegram_routes WHERE chat_id = ?")
            .bind(chat)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM telegram_group_repos WHERE chat_id = ?")
            .bind(chat)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM link_sessions WHERE platform = 'telegram' AND space_id = ?")
            .bind(chat.to_string())
            .execute(&mut *tx)
            .await?;
        for table in [
            "telegram_messages",
            "telegram_people",
            "telegram_digests",
            "telegram_email_relays",
            "telegram_groups",
        ] {
            sqlx::query(&format!("DELETE FROM {table} WHERE chat_id = ?"))
                .bind(chat)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        audit(db, "purge", "group.deleted", &chat.to_string(), now).await?;
    }
    Ok(chats.len())
}

/// The Telegram share of the daily cron (index.ts:229): `purge_removed_groups`.
pub fn daily_job(telegram: Telegram) -> scheduler::Job {
    Arc::new(move |at| {
        let telegram = telegram.clone();
        Box::pin(async move {
            if purge_removed_groups(&telegram.db, at).await.is_err() {
                tracing::error!(msg = "purge-removed-groups", outcome = "error");
            }
        })
    })
}
