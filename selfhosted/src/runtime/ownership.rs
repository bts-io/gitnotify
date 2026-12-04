//! Incident ownership store helpers, as in cloud/src/shared/ownership.ts:7 to 32. They live here because
//! `shared::ownership` is written by the core row. Callers prove the actor and target first.
use sqlx::SqlitePool;

use crate::core::incidents::IncidentRow;
use crate::core::store::StoreError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ownership {
    Take { id: i64 },
    Give { to: String, id: i64 },
}

/// `own:take:<incident id>` or `own:give:<github login>:<incident id>`, anything else is refused.
/// The id is 1 to 12 ASCII digits, the login 1 to 39 of `[A-Za-z0-9-]`, as the TS patterns.
pub fn parse_ownership_id(custom_id: &str) -> Option<Ownership> {
    if let Some(id) = custom_id.strip_prefix("own:take:") {
        return incident_id(id).map(|id| Ownership::Take { id });
    }
    let rest = custom_id.strip_prefix("own:give:")?;
    let (to, id) = rest.split_once(':')?;
    let login_ok =
        (1..=39).contains(&to.len()) && to.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if !login_ok {
        return None;
    }
    incident_id(id).map(|id| Ownership::Give {
        to: to.to_string(),
        id,
    })
}

fn incident_id(s: &str) -> Option<i64> {
    if (1..=12).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit()) {
        s.parse().ok()
    } else {
        None
    }
}

pub async fn incident_by_id(db: &SqlitePool, id: i64) -> Result<Option<IncidentRow>, StoreError> {
    Ok(
        sqlx::query_as::<_, IncidentRow>("SELECT * FROM incidents WHERE id = ?")
            .bind(id)
            .fetch_optional(db)
            .await?,
    )
}

/// Sets the owner of a still open incident. None when it was resolved in the meantime.
pub async fn change_incident_owner(
    db: &SqlitePool,
    row: &IncidentRow,
    new_owner: &str,
    now: i64,
) -> Result<Option<IncidentRow>, StoreError> {
    let updated = sqlx::query(
        "UPDATE incidents SET owner = ?, updated_at = ? WHERE id = ? AND status = 'open'",
    )
    .bind(new_owner)
    .bind(now)
    .bind(row.id)
    .execute(db)
    .await?;
    if updated.rows_affected() == 0 {
        return Ok(None);
    }
    Ok(Some(IncidentRow {
        owner: Some(new_owner.to_string()),
        ..row.clone()
    }))
}
