//! Email digests (#3), as cloud/src/shared/email.ts: a space's own relay (`cloud/relay/`), signed with the space's
//! sealed secret, and GitNotify's own email. On a self-hosted install built-in email goes over SMTP for every space
//! once `SMTP_HOST` and `EMAIL_FROM` are set (the Worker sends through Cloudflare Email Sending for `EMAIL_GUILDS`
//! only). Addresses come from `EMAIL_RECIPIENTS` or the relay, never from a platform, and are never logged.
use std::sync::Arc;
use std::time::Duration;

use aes_gcm::aead::{OsRng, rand_core::RngCore};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use lettre::message::{
    Body, Mailbox, MultiPart, SinglePart,
    header::{ContentTransferEncoding, ContentType},
};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use sqlx::{Row, SqlitePool};
use url::Url;

use super::email_render::{RenderedEmail, render_email};
use crate::config::Config;
use crate::core::digest::Digest;
use crate::core::store::StoreError;
use crate::core::text::{is_js_space, utf16_prefix};
use crate::crypto::{self, CryptoError, Sealed};
use crate::runtime::SendResult;
use crate::runtime::clock::Clock;

/// email.ts RELAY_REPO: the relay folder in the public repository, as the Worker links it.
pub const RELAY_REPO: &str = "https://github.com/bts-io/gitnotify/tree/main/cloud/relay";
/// email.ts:22 PAUSE_AFTER: failed sends in a row before a relay is paused.
pub const PAUSE_AFTER: i64 = 3;
/// email.ts:118 postRelay's default timeout, for scheduled sends.
pub const RELAY_TIMEOUT: Duration = Duration::from_millis(8000);
/// The timeout of a relay test from a command (`postRelay(.., 2500)`).
pub const RELAY_TEST_TIMEOUT: Duration = Duration::from_millis(2500);
/// HookForms' SMTP timeout (`providers.rs` SmtpProvider::send).
pub const SMTP_TIMEOUT: Duration = Duration::from_secs(30);
/// email.ts:141 the relay request's User-Agent.
pub const USER_AGENT: &str = "GitNotify (+https://api.gitnotify.app)";

/// Which space's relay row (email.ts:3 RelaySpace).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayTable {
    Discord,
    Slack,
    Telegram,
}

impl RelayTable {
    /// `discord_email_relays`, `slack_email_relays`, `telegram_email_relays`.
    pub fn table(self) -> &'static str {
        match self {
            Self::Discord => "discord_email_relays",
            Self::Slack => "slack_email_relays",
            Self::Telegram => "telegram_email_relays",
        }
    }
    /// `guild_id`, `team_id`, `chat_id`.
    pub fn column(self) -> &'static str {
        match self {
            Self::Discord => "guild_id",
            Self::Slack => "team_id",
            Self::Telegram => "chat_id",
        }
    }
}

/// A relay row's space: the table and the space id as text (a Telegram chat id in decimal, as `String(chatId)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelaySpace {
    pub table: RelayTable,
    pub id: String,
}

/// email.ts:24 Relay: the opened secret. No `Debug`: it holds the secret.
#[derive(Clone, PartialEq)]
pub struct Relay {
    pub url: Option<String>,
    pub secret: String,
    /// `pending`, `active` or `paused`, as stored.
    pub status: String,
    pub failures: i64,
}

/// email.ts:103 RelayPayload, serialised in this field order (the relay signs and reads the exact body).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RelayPayload {
    /// Always 1.
    pub version: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<Platform>,
    pub kind: PayloadKind,
    pub reader: String,
    pub tz: String,
    pub slot: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<Digest>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Discord,
    Slack,
    Telegram,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PayloadKind {
    Digest,
    Test,
}

/// postRelay's answer (email.ts:119): the HTTP status (0 when nothing answered) and the relay's own words.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RelayAnswer {
    pub status: u16,
    /// The relay's `error`, at most 100 UTF-16 units, or `timeout` / `unreachable` with status 0.
    pub error: Option<String>,
    /// The relay's `reason`, at most 200 UTF-16 units.
    pub reason: Option<String>,
}

/// GitNotify's own email over SMTP (HookForms' SmtpProvider settings). No `Debug`: it holds the password.
#[derive(Clone, PartialEq)]
pub struct SmtpSettings {
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    /// STARTTLS when true (the default), plain otherwise.
    pub use_tls: bool,
    /// `EMAIL_FROM`.
    pub from: String,
}

/// What email needs: the master key (relay secrets are sealed), SMTP and `EMAIL_RECIPIENTS`. No `Debug`.
/// `Default` is no master key, no SMTP, no recipients and zero timeouts: what a platform client starts with
/// before `with_email`.
#[derive(Clone, Default)]
pub struct EmailConfig {
    pub master_key: Option<String>,
    /// None: no built-in email, every space uses its relay.
    pub smtp: Option<SmtpSettings>,
    /// `EMAIL_RECIPIENTS`: a JSON object of GitHub login to address.
    pub recipients: Option<String>,
    /// `RELAY_TIMEOUT` in production.
    pub relay_timeout: Duration,
    /// `RELAY_TEST_TIMEOUT` in production.
    pub relay_test_timeout: Duration,
    /// None in production. Tests point relay requests at a local fake: the request goes to
    /// `{relay_base}{path}`, the path built from the relay's address as in production.
    pub relay_base: Option<String>,
}

impl EmailConfig {
    /// From the process configuration: `smtp` is Some when `SMTP_HOST` and `EMAIL_FROM` are both set.
    pub fn from_config(config: &Config) -> Self {
        Self {
            master_key: config.gitnotify_master_key.clone(),
            smtp: config
                .smtp_host
                .as_ref()
                .zip(config.email_from.as_ref())
                .map(|(host, from)| SmtpSettings {
                    host: host.clone(),
                    port: config.smtp_port,
                    username: config.smtp_username.clone(),
                    password: config.smtp_password.clone(),
                    use_tls: config.smtp_use_tls,
                    from: from.clone(),
                }),
            recipients: config.email_recipients.clone(),
            relay_timeout: RELAY_TIMEOUT,
            relay_test_timeout: RELAY_TEST_TIMEOUT,
            relay_base: None,
        }
    }
}

/// Shared by the three integrations. Cheap to clone. No `Debug`.
#[derive(Clone)]
pub struct Email {
    pub db: SqlitePool,
    pub clock: Clock,
    /// For relay requests: no redirects followed, each request bounded by the timeout it is given.
    pub http: reqwest::Client,
    pub config: Arc<EmailConfig>,
}

/// A relay row that could not be read or opened.
#[derive(Debug)]
pub enum EmailError {
    Store(StoreError),
    Crypto(CryptoError),
}

impl From<StoreError> for EmailError {
    fn from(e: StoreError) -> Self {
        Self::Store(e)
    }
}

impl From<sqlx::Error> for EmailError {
    fn from(e: sqlx::Error) -> Self {
        Self::Store(e.into())
    }
}

impl From<CryptoError> for EmailError {
    fn from(e: CryptoError) -> Self {
        Self::Crypto(e)
    }
}

impl Email {
    /// The relay client never follows a redirect (`redirect: "manual"`). Each request sets its own timeout.
    pub fn new(db: SqlitePool, clock: Clock, config: EmailConfig) -> Self {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("the HTTP client builds");
        Self {
            db,
            clock,
            http,
            config: Arc::new(config),
        }
    }

    /// email.ts:179 builtInEmail: SMTP is configured. Every space on this install, no allowlist.
    pub fn built_in(&self) -> bool {
        self.config.smtp.is_some()
    }

    /// email.ts:185 builtInAddress: the reader's address from `EMAIL_RECIPIENTS`.
    pub fn built_in_address(&self, login: &str) -> Option<String> {
        let map: serde_json::Value =
            serde_json::from_str(self.config.recipients.as_deref()?).ok()?;
        let login = login.to_lowercase();
        let address = map
            .as_object()?
            .iter()
            .find(|(key, _)| key.to_lowercase() == login)?
            .1
            .as_str()?;
        if address
            .chars()
            .any(|c| is_js_space(c) || matches!(c, '<' | '>'))
        {
            return None;
        }
        let (local, domain) = address.split_once('@')?;
        let domain_len = domain.chars().count();
        if local.is_empty()
            || domain.contains('@')
            || !domain
                .chars()
                .enumerate()
                .any(|(i, c)| c == '.' && i > 0 && i + 1 < domain_len)
        {
            return None;
        }
        Some(address.into())
    }

    /// email.ts:197 sendBuiltIn, over SMTP.
    pub async fn send_built_in(
        &self,
        payload: &RelayPayload,
        limit: Option<Duration>,
    ) -> SendResult {
        let Some(to) = self.built_in_address(&payload.reader) else {
            return SendResult::Drop {
                status: 0,
                reason: "no-recipient".into(),
            };
        };
        let Some(smtp) = self.config.smtp.as_ref() else {
            return SendResult::Drop {
                status: 0,
                reason: "no-smtp".into(),
            };
        };
        let mail = render_email(payload);
        let send = send_smtp(smtp, &to, &mail);
        let result = match limit {
            Some(limit) => tokio::time::timeout(limit, send).await.unwrap_or(Err(())),
            None => send.await,
        };
        match result {
            Ok(()) => SendResult::Sent { status: 202 },
            Err(()) => {
                tracing::warn!(msg = "email", outcome = "send-failed");
                SendResult::Retry {
                    status: 502,
                    after: None,
                }
            }
        }
    }

    /// email.ts:31 loadRelay.
    pub async fn load_relay(&self, space: &RelaySpace) -> Result<Option<Relay>, EmailError> {
        let row = sqlx::query(&format!(
            "SELECT * FROM {} WHERE {} = ?",
            space.table.table(),
            space.table.column()
        ))
        .bind(&space.id)
        .fetch_optional(&self.db)
        .await?;
        let Some(row) = row else { return Ok(None) };
        let secret = crypto::open(
            self.config.master_key.as_deref(),
            &Sealed {
                ciphertext: row.try_get("secret_ciphertext")?,
                iv: row.try_get("secret_iv")?,
                version: row.try_get::<i64, _>("key_version")? as u64,
            },
        )?;
        Ok(Some(Relay {
            url: row.try_get("url")?,
            secret,
            status: row.try_get("status")?,
            failures: row.try_get("failures")?,
        }))
    }

    /// email.ts:59 newRelaySecret: seals `secret` (a new random one when None) and resets the relay to pending.
    pub async fn new_relay_secret(
        &self,
        space: &RelaySpace,
        now: i64,
        secret: Option<String>,
    ) -> Result<String, EmailError> {
        let secret = secret.unwrap_or_else(random_relay_secret);
        let sealed = crypto::seal(self.config.master_key.as_deref(), &secret)?;
        let table = space.table.table();
        let column = space.table.column();
        sqlx::query(&format!("INSERT INTO {table} ({column}, secret_ciphertext, secret_iv, key_version, status, failures, created_at, updated_at)
     VALUES (?, ?, ?, ?, 'pending', 0, ?, ?)
     ON CONFLICT ({column}) DO UPDATE SET secret_ciphertext = excluded.secret_ciphertext, secret_iv = excluded.secret_iv,
       key_version = excluded.key_version, status = 'pending', failures = 0, updated_at = excluded.updated_at"))
            .bind(&space.id).bind(sealed.ciphertext).bind(sealed.iv).bind(sealed.version as i64).bind(now).bind(now)
            .execute(&self.db).await?;
        Ok(secret)
    }

    /// email.ts:113 postRelay.
    pub async fn post_relay(
        &self,
        url: &str,
        secret: &str,
        id: &str,
        payload: &RelayPayload,
        timeout: Duration,
    ) -> RelayAnswer {
        let body = serde_json::to_string(payload).expect("relay payload serializes");
        let ts = self.clock.now_ms().div_euclid(1000).to_string();
        let Ok(mut target) = Url::parse(url) else {
            return RelayAnswer {
                status: 0,
                error: Some("unreachable".into()),
                reason: None,
            };
        };
        target.set_path(&format!(
            "{}/digest",
            target.path().strip_suffix('/').unwrap_or(target.path())
        ));
        let target = match self.config.relay_base.as_deref() {
            Some(base) => format!(
                "{base}{}{}",
                target.path(),
                target.query().map(|q| format!("?{q}")).unwrap_or_default()
            ),
            None => target.to_string(),
        };
        let response = self
            .http
            .post(target)
            .header("content-type", "application/json")
            .header("user-agent", USER_AGENT)
            .header("x-gitnotify-timestamp", &ts)
            .header("x-gitnotify-id", id)
            .header(
                "x-gitnotify-signature",
                relay_signature(secret, &ts, id, &body),
            )
            .body(body)
            .timeout(timeout)
            .send()
            .await;
        match response {
            Ok(response) => {
                let status = response.status().as_u16();
                let data: serde_json::Value = response.json().await.unwrap_or_default();
                RelayAnswer {
                    status,
                    error: data
                        .get("error")
                        .and_then(|v| v.as_str())
                        .map(|s| utf16_prefix(s, 100)),
                    reason: data
                        .get("reason")
                        .and_then(|v| v.as_str())
                        .map(|s| utf16_prefix(s, 200)),
                }
            }
            Err(error) => RelayAnswer {
                status: 0,
                error: Some(
                    if error.is_timeout() {
                        "timeout"
                    } else {
                        "unreachable"
                    }
                    .into(),
                ),
                reason: None,
            },
        }
    }

    /// email.ts:214 sendEmailDigest.
    pub async fn send_email_digest(
        &self,
        space: &RelaySpace,
        id: &str,
        payload: &RelayPayload,
    ) -> Result<SendResult, EmailError> {
        if self.built_in() {
            return Ok(self.send_built_in(payload, None).await);
        }
        let relay = self.load_relay(space).await?;
        let Some(relay) =
            relay.filter(|r| r.status == "active" && r.url.as_ref().is_some_and(|u| !u.is_empty()))
        else {
            return Ok(SendResult::Drop {
                status: 0,
                reason: "no-relay".into(),
            });
        };
        let answer = self
            .post_relay(
                relay.url.as_deref().unwrap(),
                &relay.secret,
                id,
                payload,
                self.config.relay_timeout,
            )
            .await;
        let status = answer.status;
        if matches!(status, 202 | 409 | 404 | 429) {
            sqlx::query(&format!(
                "UPDATE {} SET failures = 0 WHERE {} = ?",
                space.table.table(),
                space.table.column()
            ))
            .bind(&space.id)
            .execute(&self.db)
            .await?;
            return Ok(if matches!(status, 202 | 409) {
                SendResult::Sent { status }
            } else {
                SendResult::Drop {
                    status,
                    reason: answer.error.unwrap_or_else(|| "refused".into()),
                }
            });
        }
        let failures = relay.failures + 1;
        let pause = failures >= PAUSE_AFTER || status == 401;
        sqlx::query(&format!(
            "UPDATE {} SET failures = ?, status = ?, updated_at = ? WHERE {} = ?",
            space.table.table(),
            space.table.column()
        ))
        .bind(failures)
        .bind(if pause { "paused" } else { "active" })
        .bind(self.clock.now_ms())
        .bind(&space.id)
        .execute(&self.db)
        .await?;
        Ok(if pause {
            SendResult::Drop {
                status,
                reason: "relay-paused".into(),
            }
        } else {
            SendResult::Retry {
                status,
                after: None,
            }
        })
    }

    /// email.ts:245 saveRelayTest.
    pub async fn save_relay_test(
        &self,
        space: &RelaySpace,
        url: &str,
        ok: bool,
        now: i64,
    ) -> Result<(), EmailError> {
        sqlx::query(&format!("UPDATE {} SET url = ?, status = ?, failures = 0, verified_at = ?, updated_at = ? WHERE {} = ?", space.table.table(), space.table.column()))
            .bind(url).bind(if ok { "active" } else { "pending" }).bind(if ok { Some(now) } else { None }).bind(now).bind(&space.id)
            .execute(&self.db).await?;
        Ok(())
    }
}

/// email.ts:52 randomRelaySecret: 32 random bytes, base64url without padding (43 characters).
pub fn random_relay_secret() -> String {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// email.ts:81 relayUrlProblem.
pub fn relay_url_problem(raw: &str) -> Option<&'static str> {
    let Ok(url) = Url::parse(raw) else {
        return Some("That isn't a URL.");
    };
    if url.scheme() != "https" {
        return Some("The relay must use https://.");
    }
    if !url.username().is_empty() || url.password().is_some_and(|p| !p.is_empty()) {
        return Some("The URL can't carry a username or password.");
    }
    if url.port().is_some() {
        return Some("Use the relay's normal HTTPS address, without a port.");
    }
    let host = url.host_str().unwrap_or_default().to_lowercase();
    if host.bytes().all(|c| c.is_ascii_digit() || c == b'.')
        || host.contains(':')
        || host.starts_with('[')
    {
        return Some("Use the relay's host name, not an IP address.");
    }
    if !host.contains('.')
        || host == "localhost"
        || [
            ".localhost",
            ".local",
            ".internal",
            ".lan",
            ".home.arpa",
            ".corp",
            ".intranet",
        ]
        .iter()
        .any(|suffix| host.ends_with(suffix))
    {
        return Some("That host isn't reachable on the public internet.");
    }
    None
}

/// email.ts:160 explainRelay.
pub fn explain_relay(r: &RelayAnswer) -> String {
    match r.status {
        202 => "sent".into(),
        status if (300..400).contains(&status) => "the address redirects; use the relay's own address".into(),
        401 => "the relay refused the signature: set GITNOTIFY_SECRET on it to the secret from `/digest email`".into(),
        404 if r.error.as_deref() == Some("no recipient") => "your GitHub login isn't in the relay's RECIPIENTS, so it has nowhere to send the test".into(),
        404 => "nothing answered at /digest there: is it the relay's address?".into(),
        503 => "the relay isn't configured yet (GITNOTIFY_SECRET, RECIPIENTS and FROM)".into(),
        429 => "the relay's daily cap for you is reached; try tomorrow".into(),
        502 => format!("Cloudflare refused the email{}", r.reason.as_ref().filter(|s| !s.is_empty()).map(|s| format!(": {s}")).unwrap_or_default()),
        0 if r.error.as_deref() == Some("timeout") => "the relay didn't answer in time".into(),
        0 => "the relay couldn't be reached".into(),
        status => format!("the relay answered {status}"),
    }
}

/// email.ts:121 to 145: `v1=` and the lowercase hex HMAC-SHA256 of `{ts}.{id}.{body}` with the secret.
pub fn relay_signature(secret: &str, ts: &str, id: &str, body: &str) -> String {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(format!("{ts}.{id}.{body}").as_bytes());
    format!("v1={}", hex::encode(mac.finalize().into_bytes()))
}

async fn send_smtp(smtp: &SmtpSettings, to: &str, mail: &RenderedEmail) -> Result<(), ()> {
    let message = Message::builder()
        .from(Mailbox::new(None, smtp.from.parse().map_err(|_| ())?))
        .to(to.parse().map_err(|_| ())?)
        .subject(&mail.subject)
        .multipart(
            MultiPart::alternative()
                .singlepart(part(ContentType::TEXT_PLAIN, &mail.text))
                .singlepart(part(ContentType::TEXT_HTML, &mail.html)),
        )
        .map_err(|_| ())?;
    let mut builder = if smtp.use_tls {
        AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&smtp.host).map_err(|_| ())?
    } else {
        AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&smtp.host)
    }
    .port(smtp.port)
    .timeout(Some(SMTP_TIMEOUT));
    if let Some(username) = &smtp.username {
        builder = builder.credentials(Credentials::new(
            username.clone(),
            smtp.password.clone().unwrap_or_default(),
        ));
    }
    builder.build().send(message).await.map_err(|_| ())?;
    Ok(())
}

fn part(content_type: ContentType, content: &str) -> SinglePart {
    let body = if content.is_ascii() {
        Body::new(content.to_string())
    } else {
        Body::new_with_encoding(content.as_bytes().to_vec(), ContentTransferEncoding::Base64)
            .unwrap_or_else(Body::new)
    };
    SinglePart::builder().header(content_type).body(body)
}
