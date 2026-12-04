//! The Worker's Cron Triggers (cloud/wrangler.jsonc, "triggers") and `scheduled` handler (cloud/src/index.ts:218), in UTC.
//! Daily at 03:17: retention and removed spaces. Every 15 minutes: digests that are due. Each cron runs its jobs
//! concurrently with the scheduled time. Fires missed while the process was down are not caught up, as with
//! Cron Triggers.
use std::sync::Arc;

use sqlx::SqlitePool;
use tokio::task::JoinHandle;

use super::BoxFuture;
use super::clock::Clock;
use crate::core::store::StoreError;

const MINUTE: i64 = 60_000;
const DAY: i64 = 24 * 60 * MINUTE;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Cron {
    /// `17 3 * * *`
    Daily,
    /// `*/15 * * * *`
    QuarterHour,
}

impl Cron {
    pub fn expr(self) -> &'static str {
        match self {
            Cron::Daily => "17 3 * * *",
            Cron::QuarterHour => "*/15 * * * *",
        }
    }
}

/// The first fire strictly after `after` (UTC ms).
pub fn next_fire(cron: Cron, after: i64) -> i64 {
    let (period, offset) = match cron {
        Cron::Daily => (DAY, (3 * 60 + 17) * MINUTE),
        Cron::QuarterHour => (15 * MINUTE, 0),
    };
    let base = (after - offset).div_euclid(period) * period + offset;
    base + period
}

/// A scheduled job, given the scheduled time (UTC ms).
pub type Job = Arc<dyn Fn(i64) -> BoxFuture<()> + Send + Sync>;

pub struct Scheduler {
    clock: Clock,
    jobs: Vec<(Cron, Job)>,
}

impl Scheduler {
    pub fn new(clock: Clock) -> Self {
        Self {
            clock,
            jobs: Vec::new(),
        }
    }

    pub fn on(mut self, cron: Cron, job: Job) -> Self {
        self.jobs.push((cron, job));
        self
    }

    pub fn spawn(self) -> JoinHandle<()> {
        tokio::spawn(self.run())
    }

    pub async fn run(self) {
        let mut after = self.clock.now_ms();
        loop {
            let next = [Cron::Daily, Cron::QuarterHour]
                .into_iter()
                .map(|c| next_fire(c, after))
                .min()
                .expect("two crons");
            self.clock.sleep_until(next).await;
            for (cron, job) in &self.jobs {
                if next_fire(*cron, after) == next {
                    tokio::spawn(job(next));
                }
            }
            after = next.max(self.clock.now_ms());
        }
    }
}

/// Forget delivery ids and the DM ledger after 7 days (GitHub only redelivers within 3), state after 30
/// (cloud/src/index.ts:201). One transaction, as the D1 batch.
pub async fn purge(db: &SqlitePool, now: i64) -> Result<(), StoreError> {
    let day = DAY;
    let statements: [(&str, i64); 10] = [
        (
            "DELETE FROM deliveries WHERE received_at < ?",
            now - 7 * day,
        ),
        ("DELETE FROM sends WHERE sent_at < ?", now - 7 * day),
        ("DELETE FROM entities WHERE updated_at < ?", now - 30 * day),
        (
            "DELETE FROM discord_messages WHERE updated_at < ?",
            now - 30 * day,
        ),
        (
            "DELETE FROM slack_messages WHERE updated_at < ?",
            now - 30 * day,
        ),
        (
            "DELETE FROM telegram_messages WHERE updated_at < ?",
            now - 30 * day,
        ),
        ("DELETE FROM merges WHERE merged_at < ?", now - 30 * day),
        (
            "DELETE FROM incidents WHERE status = 'resolved' AND updated_at < ?",
            now - 30 * day,
        ),
        ("DELETE FROM link_sessions WHERE expires_at < ?", now - day),
        (
            "DELETE FROM slack_install_sessions WHERE expires_at < ?",
            now - day,
        ),
    ];
    let mut tx = db.begin().await?;
    for (sql, bound) in statements {
        sqlx::query(sql).bind(bound).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    tracing::info!(msg = "purge", outcome = "done");
    Ok(())
}
