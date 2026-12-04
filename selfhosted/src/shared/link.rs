//! One-time links for GitHub sign-in, shared by every chat platform (cloud/src/shared/link.ts): bound to a
//! platform, a space (Discord server, Slack workspace or Telegram group) and the person who asked, 10 minutes,
//! single use. After sign-in they hold the proven repositories. The GitHub token itself is never stored.

use aes_gcm::aead::rand_core::RngCore;
use base64::Engine;
use sqlx::{Row, SqlitePool};

use crate::core::store::StoreError;
use crate::github::{GitHubUser, ProvenRepo};

/// The cookie that binds a browser to its link. One name for every platform: `/oauth/github` is shared.
pub const LINK_COOKIE: &str = "gn_link";

/// link.ts:42: a link lasts 10 minutes.
pub const LINK_TTL_MS: i64 = 10 * 60 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Discord,
    Slack,
    Telegram,
}

impl Platform {
    /// `discord`, `slack` or `telegram`, as stored in `link_sessions.platform`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Discord => "discord",
            Self::Slack => "slack",
            Self::Telegram => "telegram",
        }
    }

    /// Exactly the three stored names, else None.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "discord" => Some(Self::Discord),
            "slack" => Some(Self::Slack),
            "telegram" => Some(Self::Telegram),
            _ => None,
        }
    }

    /// The web flow's path prefix: empty for Discord, `/slack`, `/telegram` (links.ts:15).
    pub fn prefix(self) -> &'static str {
        match self {
            Self::Discord => "",
            Self::Slack => "/slack",
            Self::Telegram => "/telegram",
        }
    }

    /// `{prefix}/connect/{nonce}`: the path a command's sign-in button opens under `PUBLIC_URL`.
    pub fn connect_path(self, nonce: &str) -> String {
        format!("{}/connect/{nonce}", self.prefix())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    Connect,
    Link,
}

impl Purpose {
    /// `connect` or `link`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Connect => "connect",
            Self::Link => "link",
        }
    }
}

/// link.ts:13 LinkSession.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkSession {
    pub nonce: String,
    pub platform: Platform,
    pub space_id: String,
    pub user_id: String,
    pub expires_at: i64,
    pub purpose: Purpose,
    pub github_user_id: Option<i64>,
    pub github_login: Option<String>,
    pub proven: Option<Vec<ProvenRepo>>,
}

/// `^[A-Za-z0-9_-]{43}$` (link.ts:53).
pub fn is_nonce(s: &str) -> bool {
    s.len() == 43
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// 32 random bytes from the operating system, base64url without padding: 43 characters (link.ts:33).
pub fn new_nonce() -> String {
    let mut bytes = [0u8; 32];
    aes_gcm::aead::OsRng.fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// link.ts:27 createLinkSession.
pub async fn create_link_session(
    db: &SqlitePool,
    platform: Platform,
    space_id: &str,
    user_id: &str,
    purpose: Purpose,
    now: i64,
) -> Result<String, StoreError> {
    let nonce = new_nonce();
    sqlx::query("INSERT INTO link_sessions (nonce, platform, space_id, user_id, created_at, expires_at, purpose) VALUES (?, ?, ?, ?, ?, ?, ?)")
        .bind(&nonce).bind(platform.as_str()).bind(space_id).bind(user_id).bind(now).bind(now + LINK_TTL_MS).bind(purpose.as_str()).execute(db).await?;
    Ok(nonce)
}

/// link.ts:48 liveLinkSession: unexpired and unused.
pub async fn live_link_session(
    db: &SqlitePool,
    nonce: &str,
    now: i64,
) -> Result<Option<LinkSession>, StoreError> {
    if !is_nonce(nonce) {
        return Ok(None);
    }
    let row = sqlx::query(
        "SELECT * FROM link_sessions WHERE nonce = ? AND expires_at > ? AND used_at IS NULL",
    )
    .bind(nonce)
    .bind(now)
    .fetch_optional(db)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let Some(platform) = Platform::parse(row.try_get("platform")?) else {
        return Ok(None);
    };
    let proven = row
        .try_get::<Option<String>, _>("proven")?
        .filter(|s| !s.is_empty())
        .map(|s| serde_json::from_str(&s))
        .transpose()?;
    Ok(Some(LinkSession {
        nonce: row.try_get("nonce")?,
        platform,
        space_id: row.try_get("space_id")?,
        user_id: row.try_get("user_id")?,
        expires_at: row.try_get("expires_at")?,
        purpose: if row.try_get::<&str, _>("purpose")? == "link" {
            Purpose::Link
        } else {
            Purpose::Connect
        },
        github_user_id: row
            .try_get::<Option<i64>, _>("github_user_id")?
            .filter(|id| *id != 0),
        github_login: row
            .try_get::<Option<String>, _>("github_login")?
            .filter(|s| !s.is_empty()),
        proven,
    }))
}

/// link.ts:82 proveLinkSession.
pub async fn prove_link_session(
    db: &SqlitePool,
    nonce: &str,
    gh: &GitHubUser,
    proven: &[ProvenRepo],
) -> Result<(), StoreError> {
    sqlx::query("UPDATE link_sessions SET github_user_id = ?, github_login = ?, proven = ? WHERE nonce = ? AND used_at IS NULL").bind(gh.id as i64).bind(&gh.login).bind(serde_json::to_string(proven)?).bind(nonce).execute(db).await?;
    Ok(())
}

/// link.ts:96 useLinkSession: true only for the one caller that marks it used.
pub async fn use_link_session(db: &SqlitePool, nonce: &str, now: i64) -> Result<bool, StoreError> {
    Ok(
        sqlx::query("UPDATE link_sessions SET used_at = ? WHERE nonce = ? AND used_at IS NULL")
            .bind(now)
            .bind(nonce)
            .execute(db)
            .await?
            .rows_affected()
            == 1,
    )
}

/// link.ts:104 linkPlatform: any session with this nonce, live or not. Wording only, never access.
pub async fn link_platform(db: &SqlitePool, nonce: &str) -> Result<Option<Platform>, StoreError> {
    if !is_nonce(nonce) {
        return Ok(None);
    }
    let name: Option<String> =
        sqlx::query_scalar("SELECT platform FROM link_sessions WHERE nonce = ?")
            .bind(nonce)
            .fetch_optional(db)
            .await?;
    Ok(name.as_deref().and_then(Platform::parse))
}

/// The stored purpose of this nonce on one platform, live or not (slack/connect.ts:163, telegram/connect.ts:174).
/// Wording only.
pub async fn link_purpose(
    db: &SqlitePool,
    nonce: &str,
    platform: Platform,
) -> Result<Option<Purpose>, StoreError> {
    if !is_nonce(nonce) {
        return Ok(None);
    }
    let name: Option<String> =
        sqlx::query_scalar("SELECT purpose FROM link_sessions WHERE nonce = ? AND platform = ?")
            .bind(nonce)
            .bind(platform.as_str())
            .fetch_optional(db)
            .await?;
    Ok(name.map(|s| {
        if s == "link" {
            Purpose::Link
        } else {
            Purpose::Connect
        }
    }))
}
