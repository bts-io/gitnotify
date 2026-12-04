use std::collections::HashMap;
use std::net::SocketAddr;

#[derive(Clone)]
pub struct Config {
    pub database_url: String,
    pub bind: SocketAddr,
    /// `GITHUB_WEBHOOK_SECRET`, None when unset or empty.
    pub github_webhook_secret: Option<String>,
    /// `DISCORD_BOT_TOKEN`, None when unset or empty.
    pub discord_bot_token: Option<String>,
    /// `DISCORD_APPLICATION_ID`, None when unset or empty.
    pub discord_application_id: Option<String>,
    /// `GITNOTIFY_MASTER_KEY`, None when unset or empty.
    pub gitnotify_master_key: Option<String>,
    /// `DISCORD_INTERACTIVE` is exactly `1`.
    pub discord_interactive: bool,
    /// `TELEGRAM_BOT_TOKEN`, None when unset or empty.
    pub telegram_bot_token: Option<String>,
    /// `GITHUB_APP_CLIENT_ID`, None when unset or empty.
    pub github_app_client_id: Option<String>,
    /// `GITHUB_APP_CLIENT_SECRET`, None when unset or empty.
    pub github_app_client_secret: Option<String>,
    /// `GITHUB_APP_SLUG`, None when unset or empty.
    pub github_app_slug: Option<String>,
    /// `PUBLIC_URL`, None when unset or empty.
    pub public_url: Option<String>,
    /// `DISCORD_PUBLIC_KEY` (hex), None when unset or empty.
    pub discord_public_key: Option<String>,
    /// `ADMIN_TOKEN`, None when unset or empty.
    pub admin_token: Option<String>,
    /// `SLACK_CLIENT_ID`, None when unset or empty.
    pub slack_client_id: Option<String>,
    /// `SLACK_CLIENT_SECRET`, None when unset or empty.
    pub slack_client_secret: Option<String>,
    /// `SLACK_SIGNING_SECRET`, None when unset or empty.
    pub slack_signing_secret: Option<String>,
    /// `TELEGRAM_WEBHOOK_SECRET` (given to setWebhook as `secret_token`), None when unset or empty.
    pub telegram_webhook_secret: Option<String>,
    /// `TELEGRAM_BOT_USERNAME` (not secret), None when unset or empty.
    pub telegram_bot_username: Option<String>,
    /// `SMTP_HOST`, None when unset or empty. With `EMAIL_FROM` it turns on built-in email for every space.
    pub smtp_host: Option<String>,
    /// `SMTP_PORT`, 587 when unset or not a port.
    pub smtp_port: u16,
    /// `SMTP_USERNAME`, None when unset or empty (no login).
    pub smtp_username: Option<String>,
    /// `SMTP_PASSWORD`, None when unset or empty.
    pub smtp_password: Option<String>,
    /// `SMTP_USE_TLS`: STARTTLS unless it is `false` or `0`.
    pub smtp_use_tls: bool,
    /// `EMAIL_FROM`, the built-in email's sender, None when unset or empty.
    pub email_from: Option<String>,
    /// `EMAIL_RECIPIENTS`, a JSON object of GitHub login to address, None when unset or empty.
    pub email_recipients: Option<String>,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("database_url", &self.database_url)
            .field("bind", &self.bind)
            .field(
                "github_webhook_secret",
                &self.github_webhook_secret.is_some(),
            )
            .field("discord_bot_token", &self.discord_bot_token.is_some())
            .field(
                "discord_application_id",
                &self.discord_application_id.is_some(),
            )
            .field("gitnotify_master_key", &self.gitnotify_master_key.is_some())
            .field("discord_interactive", &self.discord_interactive)
            .field("telegram_bot_token", &self.telegram_bot_token.is_some())
            .field("github_app_client_id", &self.github_app_client_id.is_some())
            .field(
                "github_app_client_secret",
                &self.github_app_client_secret.is_some(),
            )
            .field("github_app_slug", &self.github_app_slug.is_some())
            .field("public_url", &self.public_url.is_some())
            .field("discord_public_key", &self.discord_public_key.is_some())
            .field("admin_token", &self.admin_token.is_some())
            .field("slack_client_id", &self.slack_client_id.is_some())
            .field("slack_client_secret", &self.slack_client_secret.is_some())
            .field("slack_signing_secret", &self.slack_signing_secret.is_some())
            .field(
                "telegram_webhook_secret",
                &self.telegram_webhook_secret.is_some(),
            )
            .field(
                "telegram_bot_username",
                &self.telegram_bot_username.is_some(),
            )
            .field("smtp_host", &self.smtp_host.is_some())
            .field("smtp_port", &self.smtp_port)
            .field("smtp_username", &self.smtp_username.is_some())
            .field("smtp_password", &self.smtp_password.is_some())
            .field("smtp_use_tls", &self.smtp_use_tls)
            .field("email_from", &self.email_from.is_some())
            .field("email_recipients", &self.email_recipients.is_some())
            .finish()
    }
}

impl Config {
    pub fn from_env() -> Result<Self, std::net::AddrParseError> {
        let _ = dotenvy::dotenv();
        Self::from_map(std::env::vars())
    }

    pub fn from_map<I, K, V>(vars: I) -> Result<Self, std::net::AddrParseError>
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        let vars: HashMap<String, String> = vars
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
        Ok(Self {
            database_url: vars
                .get("DATABASE_URL")
                .cloned()
                .unwrap_or_else(|| "sqlite:///data/gitnotify.db".into()),
            bind: vars
                .get("BIND")
                .map(String::as_str)
                .unwrap_or("0.0.0.0:8000")
                .parse()?,
            github_webhook_secret: vars
                .get("GITHUB_WEBHOOK_SECRET")
                .filter(|s| !s.is_empty())
                .cloned(),
            discord_bot_token: vars
                .get("DISCORD_BOT_TOKEN")
                .filter(|s| !s.is_empty())
                .cloned(),
            discord_application_id: vars
                .get("DISCORD_APPLICATION_ID")
                .filter(|s| !s.is_empty())
                .cloned(),
            gitnotify_master_key: vars
                .get("GITNOTIFY_MASTER_KEY")
                .filter(|s| !s.is_empty())
                .cloned(),
            discord_interactive: vars.get("DISCORD_INTERACTIVE").is_some_and(|v| v == "1"),
            telegram_bot_token: vars
                .get("TELEGRAM_BOT_TOKEN")
                .filter(|s| !s.is_empty())
                .cloned(),
            github_app_client_id: vars
                .get("GITHUB_APP_CLIENT_ID")
                .filter(|s| !s.is_empty())
                .cloned(),
            github_app_client_secret: vars
                .get("GITHUB_APP_CLIENT_SECRET")
                .filter(|s| !s.is_empty())
                .cloned(),
            github_app_slug: vars
                .get("GITHUB_APP_SLUG")
                .filter(|s| !s.is_empty())
                .cloned(),
            public_url: vars.get("PUBLIC_URL").filter(|s| !s.is_empty()).cloned(),
            discord_public_key: vars
                .get("DISCORD_PUBLIC_KEY")
                .filter(|s| !s.is_empty())
                .cloned(),
            admin_token: vars.get("ADMIN_TOKEN").filter(|s| !s.is_empty()).cloned(),
            slack_client_id: vars
                .get("SLACK_CLIENT_ID")
                .filter(|s| !s.is_empty())
                .cloned(),
            slack_client_secret: vars
                .get("SLACK_CLIENT_SECRET")
                .filter(|s| !s.is_empty())
                .cloned(),
            slack_signing_secret: vars
                .get("SLACK_SIGNING_SECRET")
                .filter(|s| !s.is_empty())
                .cloned(),
            telegram_webhook_secret: vars
                .get("TELEGRAM_WEBHOOK_SECRET")
                .filter(|s| !s.is_empty())
                .cloned(),
            telegram_bot_username: vars
                .get("TELEGRAM_BOT_USERNAME")
                .filter(|s| !s.is_empty())
                .cloned(),
            smtp_host: vars.get("SMTP_HOST").filter(|s| !s.is_empty()).cloned(),
            smtp_port: vars
                .get("SMTP_PORT")
                .and_then(|s| s.trim().parse::<u16>().ok())
                .unwrap_or(587),
            smtp_username: vars.get("SMTP_USERNAME").filter(|s| !s.is_empty()).cloned(),
            smtp_password: vars.get("SMTP_PASSWORD").filter(|s| !s.is_empty()).cloned(),
            smtp_use_tls: !matches!(
                vars.get("SMTP_USE_TLS").map(String::as_str),
                Some("false" | "0")
            ),
            email_from: vars.get("EMAIL_FROM").filter(|s| !s.is_empty()).cloned(),
            email_recipients: vars
                .get("EMAIL_RECIPIENTS")
                .filter(|s| !s.is_empty())
                .cloned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults() {
        let config = Config::from_map(Vec::<(String, String)>::new()).unwrap();
        assert_eq!(config.database_url, "sqlite:///data/gitnotify.db");
        assert_eq!(config.bind, "0.0.0.0:8000".parse::<SocketAddr>().unwrap());
    }

    #[test]
    fn overrides() {
        let config = Config::from_map([
            ("DATABASE_URL", "sqlite::memory:"),
            ("BIND", "127.0.0.1:9000"),
        ])
        .unwrap();
        assert_eq!(config.database_url, "sqlite::memory:");
        assert_eq!(config.bind, "127.0.0.1:9000".parse::<SocketAddr>().unwrap());
    }

    #[test]
    fn invalid_bind_is_rejected() {
        assert!(Config::from_map([("BIND", "invalid")]).is_err());
    }
}
