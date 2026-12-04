//! Digest schedules and commands shared by the three integrations (cloud/src/shared/digest.ts), and the
//! quarter-hour run that queues the due ones (discord/digest.ts:134, slack/digest.ts:152, telegram/digest.ts:141,
//! which differ only in table and job names). Whether a digest is due is decided from its stored `next_at`, never
//! from the scheduler firing: a stall or a restart only delays the send to the next run.
use sqlx::{Row, SqlitePool};

use crate::core::digest::{Digest, DigestInput, build_digest, digest_rows};
use crate::core::schedule::{next_occurrence, parse_times, valid_time_zone};
use crate::core::store::StoreError;
use crate::runtime::queue::{DigestJob, Job, Queue, Tag};

/// A digest command or send that could not finish: a store, crypto or platform error. Never carries text, so
/// nothing remote can reach a log. Each integration adds `From` its own error type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DigestFailed;

impl From<StoreError> for DigestFailed {
    fn from(_: StoreError) -> Self {
        Self
    }
}

impl From<sqlx::Error> for DigestFailed {
    fn from(_: sqlx::Error) -> Self {
        Self
    }
}

impl From<serde_json::Error> for DigestFailed {
    fn from(_: serde_json::Error) -> Self {
        Self
    }
}

impl From<crate::shared::email::EmailError> for DigestFailed {
    fn from(_: crate::shared::email::EmailError) -> Self {
        Self
    }
}

/// 24 hours in ms: the window of a first digest and of a preview.
pub const DAY: i64 = 24 * 60 * 60 * 1000;
/// discord/digest.ts:136 `LIMIT 200`.
pub const DUE_LIMIT: i64 = 200;

/// Whose digest table a run reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DigestTable {
    Discord,
    Slack,
    Telegram,
}

impl DigestTable {
    /// `discord_digests`, `slack_digests`, `telegram_digests`.
    pub fn table(self) -> &'static str {
        match self {
            Self::Discord => "discord_digests",
            Self::Slack => "slack_digests",
            Self::Telegram => "telegram_digests",
        }
    }
    /// The job's `type` and delivery id prefix: `digest`, `slack-digest`, `telegram-digest`.
    pub fn prefix(self) -> &'static str {
        match self {
            Self::Discord => "digest",
            Self::Slack => "slack-digest",
            Self::Telegram => "telegram-digest",
        }
    }
    /// The run's log `msg`: `digests`, `slack-digests`, `telegram-digests` (index.ts:232 to 238).
    pub fn log_msg(self) -> &'static str {
        match self {
            Self::Discord => "digests",
            Self::Slack => "slack-digests",
            Self::Telegram => "telegram-digests",
        }
    }
    /// `Job::Digest`, `Job::SlackDigest` or `Job::TelegramDigest` around `job`.
    pub fn job(self, job: DigestJob) -> Job {
        match self {
            Self::Discord => Job::Digest(job),
            Self::Slack => Job::SlackDigest(job),
            Self::Telegram => Job::TelegramDigest(job),
        }
    }

    fn column(self) -> &'static str {
        match self {
            Self::Discord => "guild_id",
            Self::Slack => "team_id",
            Self::Telegram => "chat_id",
        }
    }
}

/// digest.ts:5 digestForRepos.
pub async fn digest_for_repos(
    db: &SqlitePool,
    repo_ids: &[i64],
    reader: Option<&str>,
    since: i64,
    now: i64,
) -> Result<Digest, StoreError> {
    let (prs, incidents) = digest_rows(db, repo_ids, since).await?;
    Ok(build_digest(&DigestInput {
        now,
        since,
        reader: reader.filter(|r| !r.is_empty()).map(String::from),
        prs,
        incidents,
    }))
}

/// The quarter-hour run for one table (queueDueDigests and its twins, with queueScheduledDigests at digest.ts:24):
/// every due schedule moves to its next slot, and only the caller that moved it queues the send. Returns how many
/// were queued.
pub async fn queue_due_digests(
    db: &SqlitePool,
    queue: &Queue,
    table: DigestTable,
    now: i64,
) -> Result<usize, StoreError> {
    let rows = sqlx::query(&format!(
        "SELECT * FROM {} WHERE via != 'off' AND next_at <= ? ORDER BY next_at LIMIT {DUE_LIMIT}",
        table.table()
    ))
    .bind(now)
    .fetch_all(db)
    .await?;
    let mut queued = 0;
    for row in rows {
        let id: i64 = row.try_get("id")?;
        let tz: String = row.try_get("tz")?;
        let times: Vec<String> = serde_json::from_str(row.try_get("times")?)?;
        let slot: i64 = row.try_get("next_at")?;
        let Some(next) = next_occurrence(now, &tz, &times) else {
            continue;
        };
        let moved = sqlx::query(&format!(
            "UPDATE {} SET next_at = ? WHERE id = ? AND next_at = ?",
            table.table()
        ))
        .bind(next)
        .bind(id)
        .bind(slot)
        .execute(db)
        .await?;
        if moved.rows_affected() == 0 {
            continue;
        }
        queue
            .send(&table.job(DigestJob {
                id,
                slot,
                tag: Tag {
                    delivery_id: format!("{}:{id}:{slot}", table.prefix()),
                    event: "digest".into(),
                    repo: "-".into(),
                },
            }))
            .await?;
        queued += 1;
    }
    Ok(queued)
}

/// The admin run (discord/admin.ts:61 and its twins): every active schedule of the space becomes due now, then
/// `queue_due_digests`. `column` is `guild_id`, `team_id` or `chat_id`, `space` bound as given.
pub async fn run_now(
    db: &SqlitePool,
    queue: &Queue,
    table: DigestTable,
    space: SpaceId<'_>,
    now: i64,
) -> Result<usize, StoreError> {
    let statement = format!(
        "UPDATE {} SET next_at = ? WHERE {} = ? AND via != 'off'",
        table.table(),
        table.column()
    );
    let query = sqlx::query(&statement).bind(now);
    match space {
        SpaceId::Text(id) => query.bind(id),
        SpaceId::Int(id) => query.bind(id),
    }
    .execute(db)
    .await?;
    queue_due_digests(db, queue, table, now).await
}

/// A space id bound with its own SQL type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpaceId<'a> {
    Text(&'a str),
    Int(i64),
}

/// digest.ts:41 DigestArgs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigestArgs {
    pub sub: DigestSub,
    /// The time zone as typed (team, me), else empty.
    pub tz: String,
    /// Parsed local times, `09:00` by default. None when any part isn't a time.
    pub times: Option<Vec<String>>,
    /// `Dm` unless `me … email`.
    pub email: bool,
    /// off: `me`, `team` or `email`, lowercased.
    pub which: Option<String>,
    /// email: the relay address as typed.
    pub url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DigestSub {
    Team,
    Me,
    Email,
    Off,
    Preview,
    Usage,
}

/// digest.ts:55 parseDigestArgs.
pub fn parse_digest_args(args: &[String]) -> DigestArgs {
    let sub = match args.first().map(|s| s.to_lowercase()).as_deref() {
        Some("team") => DigestSub::Team,
        Some("me") => DigestSub::Me,
        Some("email") => DigestSub::Email,
        Some("off") => DigestSub::Off,
        Some("preview") => DigestSub::Preview,
        _ => DigestSub::Usage,
    };
    let mut rest = args.get(2..).unwrap_or_default();
    let last = rest.last().map(|s| s.to_lowercase());
    let email = sub == DigestSub::Me && last.as_deref() == Some("email");
    if sub == DigestSub::Me && matches!(last.as_deref(), Some("email" | "dm")) {
        rest = &rest[..rest.len() - 1];
    }
    let second = args.get(1);
    DigestArgs {
        sub,
        tz: if matches!(sub, DigestSub::Team | DigestSub::Me) {
            second.cloned().unwrap_or_default()
        } else {
            String::new()
        },
        times: parse_times(&if rest.is_empty() {
            "09:00".into()
        } else {
            rest.join(", ")
        }),
        email,
        which: second
            .map(|s| s.to_lowercase())
            .filter(|s| sub == DigestSub::Off && matches!(s.as_str(), "team" | "me" | "email")),
        url: second
            .filter(|s| sub == DigestSub::Email && !s.is_empty())
            .cloned(),
    }
}

/// digest.ts:76 canonicalZone: the zone as the time-zone database spells it, None when it isn't one.
pub fn canonical_zone(tz: &str) -> Option<String> {
    if !valid_time_zone(tz) {
        return None;
    }
    Some(
        jiff::tz::db()
            .available()
            .map(|name| name.to_string())
            .find(|name| name.eq_ignore_ascii_case(tz))
            .unwrap_or_else(|| tz.into()),
    )
}
