//! One row in the audit trail, shared by every platform (cloud/src/shared/audit.ts:2).

use sqlx::SqlitePool;

use crate::core::store::StoreError;

/// `INSERT INTO audit (at, actor, action, subject) VALUES (?, ?, ?, ?)`.
pub async fn audit(
    db: &SqlitePool,
    actor: &str,
    action: &str,
    subject: &str,
    now: i64,
) -> Result<(), StoreError> {
    sqlx::query("INSERT INTO audit (at, actor, action, subject) VALUES (?, ?, ?, ?)")
        .bind(now)
        .bind(actor)
        .bind(action)
        .bind(subject)
        .execute(db)
        .await?;
    Ok(())
}
