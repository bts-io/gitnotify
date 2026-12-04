//! What Discord's HTTP side shares (interactions, Event Webhooks, the admin API): the delivery client, the queue
//! for setup, repair and ownership jobs, the interaction public key, the admin token, the public address for
//! sign-in buttons, and the per-person command limit (`RL_COMMANDS`, commands.ts:219).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use super::client::Discord;
use crate::config::Config;
use crate::runtime::queue::Queue;

/// `RL_COMMANDS` (cloud/wrangler.jsonc, "ratelimits"): 5 per key and window.
pub const COMMAND_LIMIT: u32 = 5;
/// `RL_COMMANDS` period: 60 seconds.
pub const COMMAND_WINDOW_MS: i64 = 60_000;

/// No `Debug`: it holds the admin token and, through `discord`, the bot token and the master key.
#[derive(Clone)]
pub struct DiscordApp {
    pub discord: Discord,
    pub queue: Queue,
    /// `DISCORD_PUBLIC_KEY` (hex). None answers interactions and events with 503.
    pub public_key: Option<String>,
    /// `ADMIN_TOKEN`. None refuses every admin route with 401.
    pub admin_token: Option<String>,
    /// `PUBLIC_URL`, the base of the sign-in buttons of `/github connect` and `/link`.
    pub public_url: Option<String>,
    /// Fixed windows per `{command}:{guild}:{user}`: (window number, count).
    pub limits: Arc<Mutex<HashMap<String, (i64, u32)>>>,
    /// Email digests: SMTP, recipients and relays. Unconfigured until `with_email`.
    pub email: crate::shared::email::Email,
}

impl DiscordApp {
    pub fn new(
        discord: Discord,
        queue: Queue,
        public_key: Option<String>,
        admin_token: Option<String>,
        public_url: Option<String>,
    ) -> Self {
        let email = crate::shared::email::Email::new(
            discord.db.clone(),
            discord.clock.clone(),
            crate::shared::email::EmailConfig::default(),
        );
        Self {
            discord,
            queue,
            public_key,
            admin_token,
            public_url,
            limits: Arc::default(),
            email,
        }
    }

    /// `DISCORD_PUBLIC_KEY`, `ADMIN_TOKEN` and `PUBLIC_URL` from the process configuration.
    pub fn from_config(config: &Config, discord: Discord, queue: Queue) -> Self {
        Self::new(
            discord,
            queue,
            config.discord_public_key.clone(),
            config.admin_token.clone(),
            config.public_url.clone(),
        )
    }

    /// commands.ts:219 tooFast: true once `{what}:{guild}:{user}` was asked more than `COMMAND_LIMIT` times in
    /// this window.
    pub fn too_fast(&self, what: &str, guild_id: &str, user_id: &str, now: i64) -> bool {
        let key = format!("{what}:{guild_id}:{user_id}");
        let window = now.div_euclid(COMMAND_WINDOW_MS);
        let mut limits = self.limits.lock().expect("command limits lock");
        limits.retain(|_, (w, _)| *w == window);
        let (_, count) = limits.entry(key).or_insert((window, 0));
        *count += 1;
        *count > COMMAND_LIMIT
    }

    /// The process's email settings (main.rs), shared with the digest jobs.
    pub fn with_email(self, email: crate::shared::email::Email) -> Self {
        Self { email, ..self }
    }
}
