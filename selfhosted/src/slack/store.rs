//! The Slack rows the delivery reads and writes, as cloud/src/slack/store.ts: workspaces and their sealed bot
//! tokens, routes, and the message ledger (one `ts` per entity and channel).

use sqlx::{Row, SqlitePool};

use super::client::SlackError;
use super::names::RouteKind;
use crate::core::store::StoreError;
use crate::crypto::{self, Sealed};
use crate::shared::audit::audit;

/// store.ts:174 NewWorkspace. `token` is sealed before it is stored.
#[derive(Clone)]
pub struct NewWorkspace {
    pub team_id: String,
    pub team_name: Option<String>,
    pub app_id: String,
    pub bot_user_id: String,
    pub installed_by: String,
    pub scopes: String,
    pub token: String,
}

/// store.ts:407 SlackRoute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub team_id: String,
    pub repo_id: i64,
    pub kind: RouteKind,
    pub channel_id: String,
}

/// store.ts:44 saveWorkspace: installs or reinstalls, the token sealed, a removed workspace active again.
pub async fn save_workspace(
    db: &SqlitePool,
    master_key: Option<&str>,
    w: &NewWorkspace,
    now: i64,
) -> Result<(), SlackError> {
    let sealed = crypto::seal(master_key, &w.token)?;
    sqlx::query("INSERT INTO slack_workspaces (team_id, team_name, app_id, bot_user_id, installed_by, installed_at, scopes, token_ciphertext, token_iv, key_version, status, removed_at, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'active', NULL, ?) ON CONFLICT (team_id) DO UPDATE SET team_name = excluded.team_name, app_id = excluded.app_id, bot_user_id = excluded.bot_user_id, installed_by = excluded.installed_by, installed_at = excluded.installed_at, scopes = excluded.scopes, token_ciphertext = excluded.token_ciphertext, token_iv = excluded.token_iv, key_version = excluded.key_version, status = 'active', removed_at = NULL")
        .bind(&w.team_id).bind(&w.team_name).bind(&w.app_id).bind(&w.bot_user_id).bind(&w.installed_by).bind(now).bind(&w.scopes).bind(sealed.ciphertext).bind(sealed.iv).bind(sealed.version as i64).bind(now).execute(db).await?;
    Ok(())
}

/// store.ts:241 markWorkspaceRemoved: only an active row changes, the token is wiped, one audit row.
pub async fn mark_workspace_removed(
    db: &SqlitePool,
    team_id: &str,
    now: i64,
) -> Result<(), StoreError> {
    let changed = sqlx::query("UPDATE slack_workspaces SET status = 'removed', removed_at = ?, token_ciphertext = NULL, token_iv = NULL, key_version = NULL WHERE team_id = ? AND status = 'active'")
        .bind(now)
        .bind(team_id)
        .execute(db)
        .await?
        .rows_affected() > 0;
    if changed {
        audit(db, "slack", "workspace.removed", team_id, now).await?;
    }
    Ok(())
}

/// store.ts:286 workspaceToken: the bot token of an active workspace, None without one.
pub async fn workspace_token(
    db: &SqlitePool,
    team_id: &str,
    master_key: Option<&str>,
) -> Result<Option<String>, SlackError> {
    let row: Option<(Option<String>, Option<String>, Option<i64>)> = sqlx::query_as("SELECT token_ciphertext, token_iv, key_version FROM slack_workspaces WHERE team_id = ? AND status = 'active'").bind(team_id).fetch_optional(db).await?;
    let Some((Some(ciphertext), Some(iv), Some(version))) = row else {
        return Ok(None);
    };
    if ciphertext.is_empty() || iv.is_empty() || version == 0 {
        return Ok(None);
    }
    Ok(Some(crypto::open(
        master_key,
        &Sealed {
            ciphertext,
            iv,
            version: version as u64,
        },
    )?))
}

/// store.ts:333 saveSlackRoute.
pub async fn save_route(db: &SqlitePool, route: &Route, now: i64) -> Result<(), StoreError> {
    sqlx::query("INSERT INTO slack_routes (team_id, repo_id, kind, channel_id, created_at) VALUES (?, ?, ?, ?, ?) ON CONFLICT (team_id, repo_id, kind) DO UPDATE SET channel_id = excluded.channel_id")
        .bind(&route.team_id).bind(route.repo_id).bind(route.kind.as_str()).bind(&route.channel_id).bind(now).execute(db).await?;
    Ok(())
}

/// store.ts:415 slackRoutesForRepo: unpaused routes of active workspaces.
pub async fn routes_for_repo(db: &SqlitePool, repo_id: i64) -> Result<Vec<Route>, StoreError> {
    let rows = sqlx::query("SELECT r.team_id, r.repo_id, r.kind, r.channel_id FROM slack_routes r JOIN slack_workspaces w ON w.team_id = r.team_id WHERE r.repo_id = ? AND r.paused = 0 AND w.status = 'active'").bind(repo_id).fetch_all(db).await?;
    let mut routes = Vec::new();
    for row in rows {
        if let Some(kind) = RouteKind::parse(row.try_get("kind")?) {
            routes.push(Route {
                team_id: row.try_get("team_id")?,
                repo_id: row.try_get("repo_id")?,
                kind,
                channel_id: row.try_get("channel_id")?,
            });
        }
    }
    Ok(routes)
}

/// store.ts:430 slackMessageFor: the card's `ts` in that channel.
pub async fn message_for(
    db: &SqlitePool,
    team_id: &str,
    entity: &str,
    channel_id: &str,
) -> Result<Option<String>, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT ts FROM slack_messages WHERE team_id = ? AND entity = ? AND channel_id = ?",
    )
    .bind(team_id)
    .bind(entity)
    .bind(channel_id)
    .fetch_optional(db)
    .await?)
}

/// store.ts:444 saveSlackMessage: a post and a successful edit both renew `updated_at`.
pub async fn save_message(
    db: &SqlitePool,
    team_id: &str,
    entity: &str,
    channel_id: &str,
    ts: &str,
    now: i64,
) -> Result<(), StoreError> {
    sqlx::query("INSERT INTO slack_messages (team_id, entity, channel_id, ts, updated_at) VALUES (?, ?, ?, ?, ?) ON CONFLICT (team_id, entity, channel_id) DO UPDATE SET ts = excluded.ts, updated_at = excluded.updated_at")
        .bind(team_id).bind(entity).bind(channel_id).bind(ts).bind(now).execute(db).await?;
    Ok(())
}

/// store.ts:456 forgetSlackMessage.
pub async fn forget_message(
    db: &SqlitePool,
    team_id: &str,
    entity: &str,
    channel_id: &str,
) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM slack_messages WHERE team_id = ? AND entity = ? AND channel_id = ?")
        .bind(team_id)
        .bind(entity)
        .bind(channel_id)
        .execute(db)
        .await?;
    Ok(())
}

/// store.ts:468 markSlackRouteForRepair.
pub async fn mark_route_for_repair(
    db: &SqlitePool,
    team_id: &str,
    channel_id: &str,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE slack_routes SET paused = 1, needs_repair = 1 WHERE team_id = ? AND channel_id = ?",
    )
    .bind(team_id)
    .bind(channel_id)
    .execute(db)
    .await?;
    Ok(())
}

// p4-link: connected repositories and GitHub access changes.

/// store.ts:160 connectSlackRepos.
pub async fn connect_repos(
    db: &SqlitePool,
    team_id: &str,
    slack_user_id: &str,
    github_user_id: Option<i64>,
    repos: &[crate::github::ProvenRepo],
    now: i64,
) -> Result<(), StoreError> {
    if repos.is_empty() {
        return Ok(());
    }
    let mut tx = db.begin().await?;
    for repo in repos {
        sqlx::query("INSERT INTO slack_workspace_repos (team_id, repo_id, installation_id, full_name, connected_by_slack, connected_by_github, created_at) VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT (team_id, repo_id) DO UPDATE SET installation_id = excluded.installation_id, full_name = excluded.full_name, connected_by_slack = excluded.connected_by_slack, connected_by_github = excluded.connected_by_github")
            .bind(team_id).bind(repo.repo_id as i64).bind(repo.installation_id as i64).bind(&repo.full_name).bind(slack_user_id).bind(github_user_id.unwrap_or(0)).bind(now).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    for repo in repos {
        crate::shared::audit::audit(
            db,
            &format!("slack:{slack_user_id}"),
            "repo.connect",
            &format!("{team_id}:{}", repo.repo_id),
            now,
        )
        .await?;
    }
    Ok(())
}

/// store.ts:179 slackConnectedRepos.
pub async fn connected_repos(
    db: &SqlitePool,
    team_id: &str,
) -> Result<Vec<crate::shared::connect::ConnectedRepo>, StoreError> {
    let rows = sqlx::query("SELECT g.repo_id, g.full_name, (SELECT count(*) FROM slack_routes r WHERE r.team_id = g.team_id AND r.repo_id = g.repo_id AND r.kind IN ('activity', 'deploys')) = 2 AS routed FROM slack_workspace_repos g WHERE g.team_id = ? ORDER BY g.full_name").bind(team_id).fetch_all(db).await?;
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

/// store.ts:235 applySlackAccessChange.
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
            "SELECT repo_id FROM slack_workspace_repos WHERE installation_id = ?",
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
        for table in ["slack_routes", "slack_workspace_repos"] {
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
        let sql = format!("UPDATE slack_routes SET paused = ? WHERE repo_id IN ({marks}){suffix}");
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

// p4-slack: workspaces as the commands read them, install states and layouts.

/// store.ts:7 Workspace (no token).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    pub team_id: String,
    pub team_name: Option<String>,
    pub app_id: String,
    pub bot_user_id: String,
    pub installed_by: String,
    pub installed_at: i64,
    pub scopes: String,
    /// `true` for `active`, anything else reads as removed (store.ts:90).
    pub active: bool,
    pub removed_at: Option<i64>,
    pub created_at: i64,
}

/// store.ts:204 SlackLayout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub repo_id: i64,
    pub full_name: String,
    pub activity_channel_id: Option<String>,
    pub deploys_channel_id: Option<String>,
    pub created_by: String,
}

/// store.ts:73 workspaceByTeam.
pub async fn workspace_by_team(
    db: &SqlitePool,
    team_id: &str,
) -> Result<Option<Workspace>, StoreError> {
    let row = sqlx::query("SELECT team_id, team_name, app_id, bot_user_id, installed_by, installed_at, scopes, status, removed_at, created_at FROM slack_workspaces WHERE team_id = ?").bind(team_id).fetch_optional(db).await?;
    row.map(|r| {
        Ok(Workspace {
            team_id: r.try_get("team_id")?,
            team_name: r.try_get("team_name")?,
            app_id: r.try_get("app_id")?,
            bot_user_id: r.try_get("bot_user_id")?,
            installed_by: r.try_get("installed_by")?,
            installed_at: r.try_get("installed_at")?,
            scopes: r.try_get("scopes")?,
            active: r.try_get::<String, _>("status")? == "active",
            removed_at: r.try_get("removed_at")?,
            created_at: r.try_get("created_at")?,
        })
    })
    .transpose()
}

/// store.ts:111 newInstallSession: 32 random bytes, base64url without padding, 10 minutes.
pub async fn new_install_session(db: &SqlitePool, now: i64) -> Result<String, StoreError> {
    use aes_gcm::aead::{OsRng, rand_core::RngCore};
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let mut bytes = [0; 32];
    OsRng.fill_bytes(&mut bytes);
    let state = URL_SAFE_NO_PAD.encode(bytes);
    sqlx::query(
        "INSERT INTO slack_install_sessions (state, created_at, expires_at) VALUES (?, ?, ?)",
    )
    .bind(&state)
    .bind(now)
    .bind(now + super::install::INSTALL_TTL_MS)
    .execute(db)
    .await?;
    Ok(state)
}

/// store.ts:125 liveInstallSession: the state's shape first, then unexpired and unused.
pub async fn live_install_session(
    db: &SqlitePool,
    state: &str,
    now: i64,
) -> Result<bool, StoreError> {
    if !crate::shared::link::is_nonce(state) {
        return Ok(false);
    }
    let row: Option<String> = sqlx::query_scalar("SELECT state FROM slack_install_sessions WHERE state = ? AND expires_at > ? AND used_at IS NULL").bind(state).bind(now).fetch_optional(db).await?;
    Ok(row.is_some())
}

/// store.ts:136 useInstallSession: true only for the one call that used it.
pub async fn use_install_session(
    db: &SqlitePool,
    state: &str,
    now: i64,
) -> Result<bool, StoreError> {
    Ok(sqlx::query(
        "UPDATE slack_install_sessions SET used_at = ? WHERE state = ? AND used_at IS NULL",
    )
    .bind(now)
    .bind(state)
    .execute(db)
    .await?
    .rows_affected()
        == 1)
}

/// store.ts:212 slackLayouts: the layouts of connected repositories, by name.
pub async fn layouts(db: &SqlitePool, team_id: &str) -> Result<Vec<Layout>, StoreError> {
    let rows = sqlx::query("SELECT l.repo_id, r.full_name, l.activity_channel_id, l.deploys_channel_id, l.created_by FROM slack_layouts l JOIN slack_workspace_repos r ON r.team_id = l.team_id AND r.repo_id = l.repo_id WHERE l.team_id = ? ORDER BY r.full_name").bind(team_id).fetch_all(db).await?;
    rows.iter()
        .map(|r| {
            Ok(Layout {
                repo_id: r.try_get("repo_id")?,
                full_name: r.try_get("full_name")?,
                activity_channel_id: r.try_get("activity_channel_id")?,
                deploys_channel_id: r.try_get("deploys_channel_id")?,
                created_by: r.try_get("created_by")?,
            })
        })
        .collect()
}
