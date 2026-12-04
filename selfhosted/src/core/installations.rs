//! GitHub App access changes, as in cloud/src/core/installations.ts.
use serde::{Deserialize, Deserializer};
use sqlx::SqlitePool;

use super::store::StoreError;
use super::types::safe_int;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccessChange {
    Removed {
        installation_id: i64,
        repo_ids: Vec<i64>,
    },
    Suspended {
        installation_id: i64,
        repo_ids: Vec<i64>,
    },
    Unsuspended {
        installation_id: i64,
        repo_ids: Vec<i64>,
    },
    None {
        installation_id: Option<i64>,
    },
}

#[derive(Deserialize)]
struct InstallationEvent {
    action: String,
    #[serde(deserialize_with = "object")]
    installation: Installation,
    #[serde(default, deserialize_with = "optional_objects")]
    repositories_removed: Option<Vec<Repository>>,
}

#[derive(Deserialize)]
struct Installation {
    id: f64,
    #[serde(default, deserialize_with = "optional_object")]
    account: Option<Account>,
}

#[derive(Deserialize)]
struct Account {
    login: String,
}

#[derive(Deserialize)]
struct Repository {
    id: f64,
    #[serde(rename = "full_name")]
    _full_name: String,
}

// Serde structs also accept arrays by default. Zod's object schemas do not.
fn object<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    if !value.is_object() {
        return Err(serde::de::Error::custom("expected object"));
    }
    T::deserialize(value).map_err(serde::de::Error::custom)
}

fn optional_object<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    Option::<serde_json::Value>::deserialize(d)?
        .map(object)
        .transpose()
        .map_err(serde::de::Error::custom)
}

fn optional_objects<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<Vec<T>>, D::Error> {
    Option::<Vec<serde_json::Value>>::deserialize(d)?
        .map(|values| {
            values
                .into_iter()
                .map(object)
                .collect::<Result<Vec<T>, _>>()
        })
        .transpose()
        .map_err(serde::de::Error::custom)
}

pub async fn on_installation_event(
    db: &SqlitePool,
    event: &str,
    payload: &[u8],
    now: i64,
) -> Result<AccessChange, StoreError> {
    let parsed = (|| {
        let value: serde_json::Value = serde_json::from_slice(payload).ok()?;
        let parsed: InstallationEvent = object(value).ok()?;
        let id = safe_int(parsed.installation.id)?;
        let removed = parsed
            .repositories_removed
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|repo| safe_int(repo.id))
            .collect::<Option<Vec<_>>>()?;
        Some((parsed, id, removed))
    })();
    let Some((parsed, id, removed)) = parsed else {
        return Ok(AccessChange::None {
            installation_id: None,
        });
    };
    let status = match (event, parsed.action.as_str()) {
        ("installation", "deleted") => Some("deleted"),
        ("installation", "suspend") => Some("suspended"),
        ("installation", "unsuspend" | "created" | "new_permissions_accepted") => Some("active"),
        _ => None,
    };
    if let Some(status) = status {
        sqlx::query(
            "INSERT INTO installations (installation_id, account_login, status, updated_at) VALUES (?, ?, ?, ?)
         ON CONFLICT (installation_id) DO UPDATE SET account_login = excluded.account_login, status = excluded.status,
           updated_at = excluded.updated_at",
        )
        .bind(id).bind(parsed.installation.account.as_ref().map(|a| &a.login))
        .bind(status).bind(now).execute(db).await?;
        if matches!(parsed.action.as_str(), "deleted" | "suspend" | "unsuspend") {
            let repo_ids =
                sqlx::query_scalar("SELECT repo_id FROM repos WHERE installation_id = ?")
                    .bind(id)
                    .fetch_all(db)
                    .await?;
            return Ok(match parsed.action.as_str() {
                "deleted" => AccessChange::Removed {
                    installation_id: id,
                    repo_ids,
                },
                "suspend" => AccessChange::Suspended {
                    installation_id: id,
                    repo_ids,
                },
                _ => AccessChange::Unsuspended {
                    installation_id: id,
                    repo_ids,
                },
            });
        }
    }
    if event == "installation_repositories" && parsed.action == "removed" {
        return Ok(AccessChange::Removed {
            installation_id: id,
            repo_ids: removed,
        });
    }
    Ok(AccessChange::None {
        installation_id: Some(id),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revoked {
    pub github_user_id: i64,
    pub login: String,
}

#[derive(Deserialize)]
struct AuthorizationEvent {
    action: String,
    #[serde(deserialize_with = "object")]
    sender: Sender,
}

#[derive(Deserialize)]
struct Sender {
    id: f64,
    login: String,
}

pub fn on_authorization_event(payload: &[u8]) -> Option<Revoked> {
    let value: serde_json::Value = serde_json::from_slice(payload).ok()?;
    let parsed: AuthorizationEvent = object(value).ok()?;
    if parsed.action != "revoked" {
        return None;
    }
    Some(Revoked {
        github_user_id: safe_int(parsed.sender.id)?,
        login: parsed.sender.login,
    })
}
