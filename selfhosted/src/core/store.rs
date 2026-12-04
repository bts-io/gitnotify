//! Core state in SQLite, as in cloud/src/core/store.ts: platform neutral, keyed by GitHub ids.
use std::fmt;

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use super::jsmap::JsMap;
use super::pr::PrState;
use super::run::RunState;
use super::types::{RepoRef, RepoSettings};

/// A stored entity: a PR or a run attempt. Untagged, told apart by its `kind` tag.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
// Short-lived values that mirror the Worker's unions: no boxing.
#[allow(clippy::large_enum_variant)]
pub enum EntityState {
    Pr(PrState),
    Run(RunState),
}

/// A failed store call: the database, or a stored JSON value that no longer parses.
#[derive(Debug)]
pub enum StoreError {
    Db(sqlx::Error),
    Json(serde_json::Error),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Db(e) => write!(f, "database: {e}"),
            Self::Json(e) => write!(f, "stored json: {e}"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<sqlx::Error> for StoreError {
    fn from(e: sqlx::Error) -> Self {
        Self::Db(e)
    }
}

impl From<serde_json::Error> for StoreError {
    fn from(e: serde_json::Error) -> Self {
        Self::Json(e)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Versioned {
    pub state: EntityState,
    pub version: i64,
}

pub async fn load_entity(db: &SqlitePool, key: &str) -> Result<Option<Versioned>, StoreError> {
    let row: Option<(String, i64)> =
        sqlx::query_as("SELECT state, version FROM entities WHERE key = ?")
            .bind(key)
            .fetch_optional(db)
            .await?;
    row.map(|(state, version)| {
        Ok(Versioned {
            state: serde_json::from_str(&state)?,
            version,
        })
    })
    .transpose()
}

pub async fn save_entity(
    db: &SqlitePool,
    key: &str,
    repo_id: i64,
    state: &EntityState,
    version: Option<i64>,
    now: i64,
) -> Result<bool, StoreError> {
    let state = serde_json::to_string(state)?;
    let result = match version {
        None => sqlx::query(
            "INSERT INTO entities (key, repo_id, state, updated_at, version) VALUES (?, ?, ?, ?, 1) ON CONFLICT (key) DO NOTHING",
        )
        .bind(key).bind(repo_id).bind(state).bind(now).execute(db).await?,
        Some(version) => sqlx::query(
            "UPDATE entities SET state = ?, updated_at = ?, version = version + 1 WHERE key = ? AND version = ?",
        )
        .bind(state).bind(now).bind(key).bind(version).execute(db).await?,
    };
    Ok(result.rows_affected() == 1)
}

#[derive(sqlx::FromRow)]
struct SettingsRow {
    repo_id: i64,
    full_name: String,
    ci_path: Option<String>,
    deploy_path: Option<String>,
    sites: Option<String>,
    branches: Option<String>,
}

pub async fn load_repo_settings(
    db: &SqlitePool,
    repo_id: i64,
) -> Result<Option<RepoSettings>, StoreError> {
    let row = sqlx::query_as::<_, SettingsRow>(
        "SELECT repo_id, full_name, ci_path, deploy_path, sites, branches FROM repo_settings WHERE repo_id = ?",
    )
    .bind(repo_id).fetch_optional(db).await?;
    let parse = |value: Option<String>| -> Result<Option<JsMap<String>>, StoreError> {
        value
            .filter(|s| !s.is_empty())
            .map(|s| serde_json::from_str(&s).map_err(StoreError::from))
            .transpose()
    };
    row.map(|row| {
        Ok(RepoSettings {
            repo_id: row.repo_id,
            full_name: row.full_name,
            ci_path: row.ci_path.filter(|s| !s.is_empty()),
            deploy_path: row.deploy_path.filter(|s| !s.is_empty()),
            sites: parse(row.sites)?,
            branches: parse(row.branches)?,
        })
    })
    .transpose()
}

pub async fn track_repo(
    db: &SqlitePool,
    settings: &RepoSettings,
    now: i64,
) -> Result<(), StoreError> {
    let sites = settings
        .sites
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let branches = settings
        .branches
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    sqlx::query(
        "INSERT INTO repo_settings (repo_id, full_name, ci_path, deploy_path, sites, branches, created_at)
       VALUES (?, ?, ?, ?, ?, ?, ?)
       ON CONFLICT (repo_id) DO UPDATE SET full_name = excluded.full_name,
         ci_path = COALESCE(excluded.ci_path, repo_settings.ci_path),
         deploy_path = COALESCE(excluded.deploy_path, repo_settings.deploy_path),
         sites = COALESCE(excluded.sites, repo_settings.sites),
         branches = COALESCE(excluded.branches, repo_settings.branches)",
    )
    .bind(settings.repo_id).bind(&settings.full_name).bind(&settings.ci_path)
    .bind(&settings.deploy_path).bind(sites).bind(branches).bind(now)
    .execute(db).await?;
    Ok(())
}

pub async fn note_repo(db: &SqlitePool, repo: &RepoRef, now: i64) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO repos (repo_id, full_name, installation_id, updated_at) VALUES (?, ?, ?, ?)
       ON CONFLICT (repo_id) DO UPDATE SET full_name = excluded.full_name,
         installation_id = COALESCE(excluded.installation_id, repos.installation_id), updated_at = excluded.updated_at",
    )
    .bind(repo.id).bind(&repo.full_name).bind(repo.installation_id).bind(now)
    .execute(db).await?;
    Ok(())
}
