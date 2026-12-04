//! What Telegram's HTTP side shares (the update webhook and the admin API): the Bot API client, the queue for
//! setup, repair and ownership jobs, the webhook secret, the bot's username, the admin token, the public address,
//! and the command limits (`RL_COMMANDS`, telegram/webhook.ts:194, 230 and 297).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use super::client::Telegram;
use crate::config::Config;
use crate::runtime::queue::Queue;

/// `RL_COMMANDS` (cloud/wrangler.jsonc, "ratelimits"): 5 per key and window.
pub const COMMAND_LIMIT: u32 = 5;
/// `RL_COMMANDS` period: 60 seconds.
pub const COMMAND_WINDOW_MS: i64 = 60_000;

/// No `Debug`: it holds the webhook secret, the admin token and, through `telegram`, the bot token.
#[derive(Clone)]
pub struct TelegramApp {
    pub telegram: Telegram,
    pub queue: Queue,
    /// `TELEGRAM_WEBHOOK_SECRET`. None answers the update webhook with 503.
    pub webhook_secret: Option<String>,
    /// `TELEGRAM_BOT_USERNAME`: required when constructing from process configuration.
    pub bot_username: String,
    /// `ADMIN_TOKEN`. None refuses every `/admin/telegram/` route with 401.
    pub admin_token: Option<String>,
    /// `PUBLIC_URL`: the sign-in links and the webhook address given to setWebhook.
    pub public_url: Option<String>,
    /// Fixed windows per limit key (`telegram:cmd:{chat}` and the per-person keys): (window number, count).
    pub limits: Arc<Mutex<HashMap<String, (i64, u32)>>>,
    /// Email digests: SMTP, recipients and relays. Unconfigured until `with_email`.
    pub email: crate::shared::email::Email,
}

impl TelegramApp {
    pub fn new(
        telegram: Telegram,
        queue: Queue,
        webhook_secret: Option<String>,
        bot_username: String,
        admin_token: Option<String>,
        public_url: Option<String>,
    ) -> Self {
        let email = crate::shared::email::Email::new(
            telegram.db.clone(),
            telegram.clock.clone(),
            crate::shared::email::EmailConfig::default(),
        );
        Self {
            telegram,
            queue,
            webhook_secret,
            bot_username,
            admin_token,
            public_url,
            limits: Arc::default(),
            email,
        }
    }

    /// `TELEGRAM_WEBHOOK_SECRET`, `TELEGRAM_BOT_USERNAME`, `ADMIN_TOKEN` and `PUBLIC_URL` from the process
    /// configuration.
    pub fn from_config(config: &Config, telegram: Telegram, queue: Queue) -> Option<Self> {
        config.telegram_bot_token.as_ref()?;
        let secret = config.telegram_webhook_secret.clone()?;
        let username = config.telegram_bot_username.clone()?;
        Some(Self::new(
            telegram,
            queue,
            Some(secret),
            username,
            config.admin_token.clone(),
            config.public_url.clone(),
        ))
    }

    /// `RL_COMMANDS.limit({ key })`: true once `key` was asked more than `COMMAND_LIMIT` times in this window.
    pub fn too_fast(&self, key: &str, now: i64) -> bool {
        let window = now.div_euclid(COMMAND_WINDOW_MS);
        let mut limits = self.limits.lock().expect("command limits lock");
        limits.retain(|_, (w, _)| *w == window);
        let entry = limits.entry(key.to_owned()).or_insert((window, 0));
        entry.1 = entry.1.saturating_add(1);
        entry.1 > COMMAND_LIMIT
    }

    /// The process's email settings (main.rs), shared with the digest jobs.
    pub fn with_email(self, email: crate::shared::email::Email) -> Self {
        Self { email, ..self }
    }
}
