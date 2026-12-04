//! What every Slack call needs: the database, the clock, one HTTP client with a timeout, and the master key that
//! opens each workspace's sealed bot token. The API base is a field so tests point it at a local fake.

use std::sync::Arc;
use std::time::Duration;

use sqlx::SqlitePool;

use crate::config::Config;
use crate::core::store::StoreError;
use crate::crypto::CryptoError;
use crate::runtime::clock::Clock;

/// api.ts:25 `https://slack.com/api/${method}`.
pub const API_BASE: &str = "https://slack.com/api";
/// api.ts:49: Slack's response hooks, the only place private follow-ups and interaction replies go.
pub const HOOKS_BASE: &str = "https://hooks.slack.com/";
/// slack/install.ts:32: Slack's OAuth v2 authorize page.
pub const AUTHORIZE_URL: &str = "https://slack.com/oauth/v2/authorize";
/// Every Slack call gives up after this long, so no delivery outlives its queue lease or holds its workspace.
pub const HTTP_TIMEOUT: Duration = Duration::from_secs(10);

/// The settings the Slack delivery reads. No `Debug`: it holds the master key.
#[derive(Clone)]
pub struct SlackConfig {
    /// `https://slack.com/api` in production.
    pub api_base: String,
    /// `GITNOTIFY_MASTER_KEY`, which seals the bot tokens.
    pub master_key: Option<String>,
    /// The per-request timeout, `HTTP_TIMEOUT` in production.
    pub timeout: Duration,
}

impl SlackConfig {
    /// From the process configuration, with `API_BASE` and `HTTP_TIMEOUT`.
    pub fn from_config(config: &Config) -> Self {
        Self {
            api_base: API_BASE.into(),
            master_key: config.gitnotify_master_key.clone(),
            timeout: HTTP_TIMEOUT,
        }
    }
}

/// Shared by the deliverer, the intent delivery and the daily purge. Cheap to clone.
#[derive(Clone)]
pub struct Slack {
    pub db: SqlitePool,
    pub clock: Clock,
    pub http: reqwest::Client,
    pub config: Arc<SlackConfig>,
    /// `HOOKS_BASE` in production. A field, as `api_base`, so tests point the response hooks at a local fake.
    pub hooks_base: String,
}

impl Slack {
    /// Builds the HTTP client with `config.timeout` as both the connect and the total timeout.
    pub fn new(db: SqlitePool, clock: Clock, config: SlackConfig) -> Self {
        let http = reqwest::Client::builder()
            .timeout(config.timeout)
            .connect_timeout(config.timeout)
            .build()
            .expect("the HTTP client builds");
        Self {
            db,
            clock,
            http,
            config: Arc::new(config),
            hooks_base: HOOKS_BASE.into(),
        }
    }

    /// api.ts:49 isSlackResponseUrl against `hooks_base`: true only for a URL that starts with it.
    pub fn is_response_url(&self, url: &str) -> bool {
        url.starts_with(&self.hooks_base)
    }
}

/// Anything that made a Slack delivery throw. A failed or stalled HTTP call is not one: the Worker turns it into
/// `RetryLater(30)` (api.ts:30).
#[derive(Debug)]
pub enum SlackError {
    Store(StoreError),
    Crypto(CryptoError),
}

impl From<StoreError> for SlackError {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}

impl From<sqlx::Error> for SlackError {
    fn from(e: sqlx::Error) -> Self {
        Self::Store(StoreError::Db(e))
    }
}

impl From<CryptoError> for SlackError {
    fn from(e: CryptoError) -> Self {
        Self::Crypto(e)
    }
}
