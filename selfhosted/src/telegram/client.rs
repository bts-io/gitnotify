//! What every Telegram call needs: the database, the clock, one HTTP client with a timeout, and the bot token. The
//! API base is a field so tests point it at a local fake. `groups` is a handle on the per-group hold that cards and
//! mentions share (TelegramGroupDO's `hold`, kept in `runtime_spaces`).

use std::sync::Arc;
use std::time::Duration;

use sqlx::SqlitePool;

use crate::config::Config;
use crate::core::store::StoreError;
use crate::runtime::SendResult;
use crate::runtime::actor::{Actors, CardTarget, DeliverCard, DeliverError, Deliverers};
use crate::runtime::clock::Clock;

/// api.ts:31 `https://api.telegram.org/bot${token}/${method}`.
pub const API_BASE: &str = "https://api.telegram.org";
/// Every Telegram call gives up after this long, so no delivery outlives its queue lease or holds its group.
pub const HTTP_TIMEOUT: Duration = Duration::from_secs(10);

/// The settings the Telegram delivery reads. No `Debug`: it holds the bot token.
#[derive(Clone)]
pub struct TelegramConfig {
    /// `https://api.telegram.org` in production.
    pub api_base: String,
    /// `TELEGRAM_BOT_TOKEN`. It is part of every request URL, so it is never logged, returned or put in an error.
    pub bot_token: Option<String>,
    /// The per-request timeout, `HTTP_TIMEOUT` in production.
    pub timeout: Duration,
}

impl TelegramConfig {
    /// From the process configuration, with `API_BASE` and `HTTP_TIMEOUT`.
    pub fn from_config(config: &Config) -> Self {
        Self {
            api_base: API_BASE.into(),
            bot_token: config.telegram_bot_token.clone(),
            timeout: HTTP_TIMEOUT,
        }
    }
}

/// Shared by the deliverer, the intent delivery and the daily purge. Cheap to clone. No `Debug` (the token).
#[derive(Clone)]
pub struct Telegram {
    pub db: SqlitePool,
    pub clock: Clock,
    pub http: reqwest::Client,
    pub config: Arc<TelegramConfig>,
    /// Only `Actors::telegram_notify` is used on it: the hold lives in `runtime_spaces`, so this handle and the
    /// server's actors read and write the same hold. It never runs a space's task.
    pub groups: Actors,
}

impl Telegram {
    /// Builds the HTTP client with `config.timeout` as both the connect and the total timeout, and the hold handle.
    pub fn new(db: SqlitePool, clock: Clock, config: TelegramConfig) -> Self {
        let http = reqwest::Client::builder()
            .timeout(config.timeout)
            .connect_timeout(config.timeout)
            .build()
            .expect("the HTTP client builds");
        let none: DeliverCard = Arc::new(|_: CardTarget| {
            Box::pin(async { Err::<SendResult, DeliverError>(DeliverError) })
        });
        let groups = Actors::new(
            db.clone(),
            clock.clone(),
            Deliverers {
                discord: none.clone(),
                slack: none.clone(),
                telegram: none,
            },
        );
        Self {
            db,
            clock,
            http,
            config: Arc::new(config),
            groups,
        }
    }
}

/// Anything that made a Telegram delivery throw. A failed or stalled HTTP call is not one: the Worker turns it into
/// `{ok: false, description: "network error"}` (api.ts:37), which the callers retry.
#[derive(Debug)]
pub enum TelegramError {
    Store(StoreError),
}

impl From<StoreError> for TelegramError {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}

impl From<sqlx::Error> for TelegramError {
    fn from(e: sqlx::Error) -> Self {
        Self::Store(StoreError::Db(e))
    }
}
