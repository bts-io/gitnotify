//! What Slack's HTTP side shares (slash commands, interactivity, the Events API, the install flow and the admin
//! API): the Web API client, the queue for setup, repair and ownership jobs, the signing secret, the OAuth app
//! credentials, the admin token, the public address, and the per-person command limit (`RL_COMMANDS`,
//! slack/commands.ts:131).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use super::client::Slack;
use crate::config::Config;
use crate::runtime::queue::Queue;

/// `RL_COMMANDS` (cloud/wrangler.jsonc, "ratelimits"): 5 per key and window.
pub const COMMAND_LIMIT: u32 = 5;
/// `RL_COMMANDS` period: 60 seconds.
pub const COMMAND_WINDOW_MS: i64 = 60_000;

/// No `Debug`: it holds the signing secret, the client secret, the admin token and, through `slack`, the master key.
#[derive(Clone)]
pub struct SlackApp {
    pub slack: Slack,
    pub queue: Queue,
    /// `SLACK_SIGNING_SECRET`. None answers commands, interactions and events with 503.
    pub signing_secret: Option<String>,
    /// `SLACK_CLIENT_ID`. None answers the install pages with 503.
    pub client_id: Option<String>,
    /// `SLACK_CLIENT_SECRET`. None answers `/slack/oauth` with 503.
    pub client_secret: Option<String>,
    /// `ADMIN_TOKEN`. None refuses every `/admin/slack/` route with 401.
    pub admin_token: Option<String>,
    /// `PUBLIC_URL`: the install link, the OAuth redirect and the sign-in links.
    pub public_url: Option<String>,
    /// Fixed windows per `slack:{sub}:{team}:{user}`: (window number, count).
    pub limits: Arc<Mutex<HashMap<String, (i64, u32)>>>,
    /// Email digests: SMTP, recipients and relays. Unconfigured until `with_email`.
    pub email: crate::shared::email::Email,
}

impl SlackApp {
    pub fn new(
        slack: Slack,
        queue: Queue,
        signing_secret: Option<String>,
        client_id: Option<String>,
        client_secret: Option<String>,
        admin_token: Option<String>,
        public_url: Option<String>,
    ) -> Self {
        let email = crate::shared::email::Email::new(
            slack.db.clone(),
            slack.clock.clone(),
            crate::shared::email::EmailConfig::default(),
        );
        Self {
            slack,
            queue,
            signing_secret,
            client_id,
            client_secret,
            admin_token,
            public_url,
            limits: Arc::default(),
            email,
        }
    }

    /// `SLACK_SIGNING_SECRET`, `SLACK_CLIENT_ID`, `SLACK_CLIENT_SECRET`, `ADMIN_TOKEN` and `PUBLIC_URL` from the
    /// process configuration.
    pub fn from_config(config: &Config, slack: Slack, queue: Queue) -> Self {
        Self::new(
            slack,
            queue,
            config.slack_signing_secret.clone(),
            config.slack_client_id.clone(),
            config.slack_client_secret.clone(),
            config.admin_token.clone(),
            config.public_url.clone(),
        )
    }

    /// commands.ts:131 `RL_COMMANDS.limit({ key: "slack:{sub}:{team}:{user}" })`: true once that key was asked more
    /// than `COMMAND_LIMIT` times in this window.
    pub fn too_fast(&self, sub: &str, team_id: &str, user_id: &str, now: i64) -> bool {
        let window = now.div_euclid(COMMAND_WINDOW_MS);
        let key = format!("slack:{sub}:{team_id}:{user_id}");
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
