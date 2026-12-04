//! What every Discord call needs: the database, the clock, one HTTP client with a timeout, and the Worker's
//! `DISCORD_*` and `GITNOTIFY_MASTER_KEY` settings. The API base is a field so tests point it at a local fake.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use sqlx::SqlitePool;

use crate::config::Config;
use crate::core::store::StoreError;
use crate::crypto::CryptoError;
use crate::runtime::clock::Clock;

/// rest.ts:6 and send.ts:3.
pub const API_BASE: &str = "https://discord.com/api/v10";
/// rest.ts:77: the bot's picture and the app icon.
pub const CDN_BASE: &str = "https://cdn.discordapp.com";
/// Every Discord call gives up after this long, so no delivery outlives its queue lease or holds its space.
pub const HTTP_TIMEOUT: Duration = Duration::from_secs(10);

/// The settings the Discord code reads. No `Debug`: it holds the bot token and the master key.
#[derive(Clone)]
pub struct DiscordConfig {
    /// `https://discord.com/api/v10` in production.
    pub api_base: String,
    /// `DISCORD_BOT_TOKEN`.
    pub bot_token: Option<String>,
    /// `DISCORD_APPLICATION_ID`.
    pub application_id: Option<String>,
    /// `GITNOTIFY_MASTER_KEY`, which seals webhook URLs.
    pub master_key: Option<String>,
    /// `DISCORD_INTERACTIVE == "1"`: ownership buttons on cards and DMs.
    pub interactive: bool,
    /// The per-request timeout, `HTTP_TIMEOUT` in production.
    pub timeout: Duration,
}

impl DiscordConfig {
    /// From the process configuration, with `API_BASE` and `HTTP_TIMEOUT`.
    pub fn from_config(config: &Config) -> Self {
        Self {
            api_base: API_BASE.into(),
            bot_token: config.discord_bot_token.clone(),
            application_id: config.discord_application_id.clone(),
            master_key: config.gitnotify_master_key.clone(),
            interactive: config.discord_interactive,
            timeout: HTTP_TIMEOUT,
        }
    }
}

/// Shared by the deliverer, the intent delivery and the daily health check. Cheap to clone.
#[derive(Clone)]
pub struct Discord {
    pub db: SqlitePool,
    pub clock: Clock,
    pub http: reqwest::Client,
    pub config: Arc<DiscordConfig>,
    /// rest.ts:95 `spinner`: the emoji found or uploaded once per process.
    pub spinner: Arc<Mutex<Option<String>>>,
    /// rest.ts:66 `avatar`: None until looked up, then the lookup's result (a data URI, or None when the bot has no
    /// picture), kept for the process.
    pub avatar: Arc<Mutex<Option<Option<String>>>>,
    /// `CDN_BASE` in production. Tests point it at a local fake.
    pub cdn_base: String,
}

impl Discord {
    /// Builds the HTTP client with `config.timeout` as both the connect and the total timeout.
    pub fn new(db: SqlitePool, clock: Clock, config: DiscordConfig) -> Self {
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
            spinner: Arc::default(),
            avatar: Arc::default(),
            cdn_base: CDN_BASE.into(),
        }
    }

    /// setup.ts:719: the URL of a webhook the bot created, `{api_base without its /v10}/webhooks/{id}/{token}`.
    pub fn webhook_url(&self, webhook_id: &str, token: &str) -> String {
        format!(
            "{}/webhooks/{webhook_id}/{token}",
            self.config
                .api_base
                .strip_suffix("/v10")
                .unwrap_or(&self.config.api_base)
        )
    }
}

/// A call that threw in the Worker: a network failure, a timeout, a body that is not JSON where the Worker parses
/// without a catch. Deliberately empty, so no remote text reaches a log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpError;

impl From<reqwest::Error> for HttpError {
    fn from(_: reqwest::Error) -> Self {
        HttpError
    }
}

impl From<url::ParseError> for HttpError {
    fn from(_: url::ParseError) -> Self {
        HttpError
    }
}

/// Anything that made a Discord delivery throw.
#[derive(Debug)]
pub enum DiscordError {
    Store(StoreError),
    Crypto(CryptoError),
    Http(HttpError),
}

impl From<StoreError> for DiscordError {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}

impl From<sqlx::Error> for DiscordError {
    fn from(e: sqlx::Error) -> Self {
        Self::Store(StoreError::Db(e))
    }
}

impl From<CryptoError> for DiscordError {
    fn from(e: CryptoError) -> Self {
        Self::Crypto(e)
    }
}

impl From<HttpError> for DiscordError {
    fn from(e: HttpError) -> Self {
        Self::Http(e)
    }
}
