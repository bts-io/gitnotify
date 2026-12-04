//! Workspaces that removed GitNotify (`app_uninstalled` or `tokens_revoked`), as cloud/src/slack/health.ts. They
//! stay paused for 30 days, then the daily cron deletes everything about them.
use std::sync::Arc;

use sqlx::SqlitePool;

use super::client::Slack;
use crate::core::store::StoreError;
use crate::runtime::scheduler;
use crate::shared::audit::audit;

/// health.ts:3.
pub const DAY: i64 = 24 * 60 * 60 * 1000;

/// health.ts:9 purgeRemovedWorkspaces: everything about workspaces removed more than 30 days before `now`.
pub async fn purge_removed_workspaces(db: &SqlitePool, now: i64) -> Result<usize, StoreError> {
    let teams: Vec<String> = sqlx::query_scalar(
        "SELECT team_id FROM slack_workspaces WHERE status = 'removed' AND removed_at < ?",
    )
    .bind(now - 30 * DAY)
    .fetch_all(db)
    .await?;
    for team in &teams {
        let mut tx = db.begin().await?;
        for table in [
            "slack_digests",
            "slack_email_relays",
            "slack_people",
            "slack_messages",
            "slack_routes",
            "slack_layouts",
            "slack_workspace_repos",
            "slack_workspaces",
        ] {
            sqlx::query(&format!("DELETE FROM {table} WHERE team_id = ?"))
                .bind(team)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("DELETE FROM link_sessions WHERE platform = 'slack' AND space_id = ?")
            .bind(team)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        audit(db, "purge", "workspace.deleted", team, now).await?;
    }
    Ok(teams.len())
}

/// The Slack share of the daily cron (index.ts:228): `purge_removed_workspaces`.
pub fn daily_job(slack: Slack) -> scheduler::Job {
    Arc::new(move |at| {
        let slack = slack.clone();
        Box::pin(async move {
            if purge_removed_workspaces(&slack.db, at).await.is_err() {
                tracing::error!(msg = "purge-removed-workspaces", outcome = "error");
            }
        })
    })
}
