use sqlx::SqlitePool;

use crate::core::store::StoreError;

pub const SELF_REVOKE_WINDOW_MS: i64 = 120_000;

pub async fn is_self_revoke(
    db: &SqlitePool,
    github_user_id: i64,
    now: i64,
) -> Result<bool, StoreError> {
    let at: Option<i64> =
        sqlx::query_scalar("SELECT at FROM self_revokes WHERE github_user_id = ?")
            .bind(github_user_id)
            .fetch_optional(db)
            .await?;
    Ok(at.is_some_and(|at| now - at <= SELF_REVOKE_WINDOW_MS))
}

/// self-revokes.ts:4 noteSelfRevoke. Best effort: a failed marker never stops the token's revocation.
pub async fn note_self_revoke(db: &SqlitePool, github_user_id: i64, now: i64) {
    let outcome: Result<(), StoreError> = async {
        let mut tx = db.begin().await?;
        sqlx::query("DELETE FROM self_revokes WHERE at < ?").bind(now - SELF_REVOKE_WINDOW_MS).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO self_revokes (github_user_id, at) VALUES (?, ?) ON CONFLICT (github_user_id) DO UPDATE SET at = excluded.at").bind(github_user_id).bind(now).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }.await;
    if outcome.is_err() {
        tracing::warn!(msg = "self-revoke", outcome = "note-failed");
    }
}
