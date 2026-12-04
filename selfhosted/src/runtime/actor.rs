//! One serial task per Discord server, Slack workspace and Telegram group, standing in for GuildDO
//! (cloud/src/discord/guild-do.ts), SlackWorkspaceDO (cloud/src/slack/workspace-do.ts) and TelegramGroupDO
//! (cloud/src/telegram/group-do.ts). Each serialises and paces its own card posts and edits, so a 429 or an
//! outage in one space never holds up another. "Entity X changed" marks it pending, and an alarm a moment later
//! delivers every pending entity once, from the latest state, which folds a burst into a single edit.
//!
//! The state the DOs keep in their storage (sequence counter, pending marks, alarm, Telegram's hold) lives in
//! `runtime_spaces` and `runtime_marks`, so it survives a restart.
use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

use sqlx::SqlitePool;
use tokio::sync::{Mutex, Notify};
use tokio::task::JoinHandle;

use super::clock::Clock;
use super::{BoxFuture, SendResult};
use crate::core::store::StoreError;

/// How long a space's task waits with nothing to do before it stops. `sync` starts it again.
pub const IDLE_MS: i64 = 60_000;
/// The wait after a delivery error (all three DOs).
pub const ERROR_WAIT_MS: i64 = 30_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Platform {
    Discord,
    Slack,
    Telegram,
}

impl Platform {
    pub fn as_str(self) -> &'static str {
        match self {
            Platform::Discord => "discord",
            Platform::Slack => "slack",
            Platform::Telegram => "telegram",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "discord" => Some(Platform::Discord),
            "slack" => Some(Platform::Slack),
            "telegram" => Some(Platform::Telegram),
            _ => None,
        }
    }

    /// `DEBOUNCE_MS` of each DO.
    pub fn debounce_ms(self) -> i64 {
        match self {
            Platform::Discord | Platform::Slack => 1_000,
            Platform::Telegram => 3_000,
        }
    }

    /// Only TelegramGroupDO keeps a hold that its alarm and `notify` share.
    fn holds(self) -> bool {
        self == Platform::Telegram
    }
}

/// One pending mark to deliver: what each DO passes to `deliverToGuild`, `deliverToWorkspace` or
/// `deliverToGroup`. `space` is the guild id, the team id, or the Telegram chat id in decimal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardTarget {
    pub platform: Platform,
    pub space: String,
    pub entity: String,
    pub repo_id: i64,
}

/// A delivery that threw. Deliberately empty: exception text can hold remote content, so it is never logged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeliverError;

/// The seam: render and send one entity's card to one space, from the latest stored state.
pub type DeliverCard =
    Arc<dyn Fn(CardTarget) -> BoxFuture<Result<SendResult, DeliverError>> + Send + Sync>;

/// One deliverer per platform, provided by the integration rows.
#[derive(Clone)]
pub struct Deliverers {
    pub discord: DeliverCard,
    pub slack: DeliverCard,
    pub telegram: DeliverCard,
}

impl Deliverers {
    fn get(&self, p: Platform) -> &DeliverCard {
        match p {
            Platform::Discord => &self.discord,
            Platform::Slack => &self.slack,
            Platform::Telegram => &self.telegram,
        }
    }
}

type Key = (Platform, String);

struct Running {
    wake: Arc<Notify>,
    task: JoinHandle<()>,
}

struct Inner {
    db: SqlitePool,
    clock: Clock,
    deliverers: Deliverers,
    running: Mutex<HashMap<Key, Running>>,
}

#[derive(Clone)]
pub struct Actors {
    inner: Arc<Inner>,
}

impl Actors {
    pub fn new(db: SqlitePool, clock: Clock, deliverers: Deliverers) -> Self {
        Self {
            inner: Arc::new(Inner {
                db,
                clock,
                deliverers,
                running: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// Marks an entity pending for this space, and sets the alarm `now + debounce` when none is set
    /// (guild-do.ts:13). Never waits on a delivery.
    pub async fn sync(
        &self,
        platform: Platform,
        space: &str,
        entity: &str,
        repo_id: i64,
    ) -> Result<(), StoreError> {
        let db = &self.inner.db;
        let now = self.inner.clock.now_ms();
        let mut tx = db.begin().await?;
        let seq: i64 = sqlx::query_scalar(
            "INSERT INTO runtime_spaces (platform, space, seq, alarm_at) VALUES (?1, ?2, 1, ?3)
             ON CONFLICT (platform, space) DO UPDATE
               SET seq = seq + 1, alarm_at = COALESCE(alarm_at, excluded.alarm_at)
             RETURNING seq",
        )
        .bind(platform.as_str())
        .bind(space)
        .bind(now + platform.debounce_ms())
        .fetch_one(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO runtime_marks (platform, space, entity, repo_id, seq) VALUES (?, ?, ?, ?, ?)
             ON CONFLICT (platform, space, entity) DO UPDATE SET repo_id = excluded.repo_id, seq = excluded.seq",
        )
        .bind(platform.as_str())
        .bind(space)
        .bind(entity)
        .bind(repo_id)
        .bind(seq)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.nudge(platform, space).await;
        Ok(())
    }

    /// At start: a task for every space with an alarm, including one that was running when the process died.
    pub async fn resume(&self) -> Result<(), StoreError> {
        let spaces: Vec<(String, String)> =
            sqlx::query_as("SELECT platform, space FROM runtime_spaces WHERE alarm_at IS NOT NULL")
                .fetch_all(&self.inner.db)
                .await?;
        for (platform, space) in spaces {
            if let Some(p) = Platform::parse(&platform) {
                self.nudge(p, &space).await;
            }
        }
        Ok(())
    }

    /// TelegramGroupDO.notify (group-do.ts:19): a private or group message that shares the group's hold with its
    /// cards. While held it answers 429 with the seconds left. `send` makes the call, and a 429 it returns
    /// holds the group for `after` (default 30) seconds.
    pub async fn telegram_notify<F, Fut>(
        &self,
        chat: &str,
        send: F,
    ) -> Result<SendResult, StoreError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = SendResult>,
    {
        let db = &self.inner.db;
        let now = self.inner.clock.now_ms();
        let hold: Option<i64> = sqlx::query_scalar(
            "SELECT hold_until FROM runtime_spaces WHERE platform = 'telegram' AND space = ?",
        )
        .bind(chat)
        .fetch_optional(db)
        .await?
        .flatten();
        let hold = hold.unwrap_or(0);
        if hold > now {
            return Ok(SendResult::Retry {
                status: 429,
                after: Some(((hold - now) as f64 / 1000.0).ceil()),
            });
        }
        let result = send().await;
        if let SendResult::Retry { status: 429, after } = &result {
            let until = now + (after.unwrap_or(30.0) * 1000.0) as i64;
            set_hold(db, chat, until).await?;
        }
        Ok(result)
    }

    pub async fn is_running(&self, platform: Platform, space: &str) -> bool {
        self.inner
            .running
            .lock()
            .await
            .get(&(platform, space.to_string()))
            .is_some_and(|r| !r.task.is_finished())
    }

    /// Stops every task. Pending marks and alarms stay in the database for `resume`.
    pub async fn shutdown(&self) {
        let mut running = self.inner.running.lock().await;
        for (_, r) in running.drain() {
            r.task.abort();
            let _ = r.task.await;
        }
    }

    async fn nudge(&self, platform: Platform, space: &str) {
        let key = (platform, space.to_string());
        let mut running = self.inner.running.lock().await;
        if let Some(r) = running.get(&key)
            && !r.task.is_finished()
        {
            r.wake.notify_one();
            return;
        }
        let wake = Arc::new(Notify::new());
        let task = tokio::spawn(run_space(self.clone(), key.clone(), wake.clone()));
        running.insert(key, Running { wake, task });
    }
}

async fn set_hold(db: &SqlitePool, chat: &str, until: i64) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO runtime_spaces (platform, space, hold_until) VALUES ('telegram', ?1, ?2)
         ON CONFLICT (platform, space) DO UPDATE SET hold_until = excluded.hold_until",
    )
    .bind(chat)
    .bind(until)
    .execute(db)
    .await?;
    Ok(())
}

/// The space's task: sleeps until its alarm, runs it, and stops once idle with no alarm.
async fn run_space(actors: Actors, key: Key, wake: Arc<Notify>) {
    let inner = &actors.inner;
    let (platform, space) = (key.0, key.1.as_str());
    loop {
        let alarm: Result<Option<i64>, sqlx::Error> = sqlx::query_scalar(
            "SELECT alarm_at FROM runtime_spaces WHERE platform = ? AND space = ?",
        )
        .bind(platform.as_str())
        .bind(space)
        .fetch_optional(&inner.db)
        .await
        .map(Option::flatten);
        match alarm {
            Ok(Some(at)) => {
                let notified = wake.notified();
                tokio::select! {
                    _ = inner.clock.sleep_until(at) => {}
                    // A newer alarm time (after the task's own end-of-round update) is read again.
                    _ = notified => continue,
                }
                if run_alarm(inner, platform, space).await.is_err() {
                    tracing::error!(
                        msg = "card",
                        platform = platform.as_str(),
                        outcome = "alarm-failed"
                    );
                    let at = inner.clock.now_ms() + ERROR_WAIT_MS;
                    inner.clock.sleep_until(at).await;
                }
            }
            Ok(None) => {
                let notified = wake.notified();
                let idle_until = inner.clock.now_ms() + IDLE_MS;
                tokio::select! {
                    _ = notified => continue,
                    _ = inner.clock.sleep_until(idle_until) => {}
                }
                // Stop, unless a sync slipped in: its mark and alarm are written before its nudge, and the nudge
                // needs this lock, so a re-read under the lock sees it or the nudge starts a new task.
                let mut running = inner.running.lock().await;
                let again: Option<i64> = sqlx::query_scalar(
                    "SELECT alarm_at FROM runtime_spaces WHERE platform = ? AND space = ?",
                )
                .bind(platform.as_str())
                .bind(space)
                .fetch_optional(&inner.db)
                .await
                .ok()
                .flatten()
                .flatten();
                if again.is_none() {
                    running.remove(&key);
                    return;
                }
            }
            Err(_) => {
                tracing::error!(
                    msg = "card",
                    platform = platform.as_str(),
                    outcome = "alarm-failed"
                );
                let at = inner.clock.now_ms() + ERROR_WAIT_MS;
                inner.clock.sleep_until(at).await;
            }
        }
    }
}

/// The DOs' `alarm()`. The alarm row stays set while it runs and is replaced in one statement at the end, so a
/// crash mid-round runs it again at restart.
async fn run_alarm(inner: &Inner, platform: Platform, space: &str) -> Result<(), StoreError> {
    let db = &inner.db;
    let p = platform.as_str();
    if platform.holds() {
        let hold: Option<i64> = sqlx::query_scalar(
            "SELECT hold_until FROM runtime_spaces WHERE platform = ? AND space = ?",
        )
        .bind(p)
        .bind(space)
        .fetch_one(db)
        .await?;
        if let Some(hold) = hold
            && hold > inner.clock.now_ms()
        {
            sqlx::query("UPDATE runtime_spaces SET alarm_at = ? WHERE platform = ? AND space = ?")
                .bind(hold)
                .bind(p)
                .bind(space)
                .execute(db)
                .await?;
            return Ok(());
        }
    }
    // Key order, as DO storage lists `p:<entity>` (BINARY collation is byte order).
    let pending: Vec<(String, i64, i64)> = sqlx::query_as(
        "SELECT entity, repo_id, seq FROM runtime_marks WHERE platform = ? AND space = ? ORDER BY entity",
    )
    .bind(p)
    .bind(space)
    .fetch_all(db)
    .await?;
    let deliver = inner.deliverers.get(platform);
    let mut wait_ms = 0;
    for (entity, repo_id, seq) in pending {
        let target = CardTarget {
            platform,
            space: space.to_string(),
            entity: entity.clone(),
            repo_id,
        };
        match deliver(target).await {
            Ok(SendResult::Retry { after, .. }) => {
                // The rest of this space would hit the same limit: wait and resume.
                wait_ms = 1_000.max((after.unwrap_or(30.0) * 1000.0).ceil() as i64);
                if platform.holds() {
                    set_hold(db, space, inner.clock.now_ms() + wait_ms).await?;
                }
                break;
            }
            Ok(_) => {}
            Err(DeliverError) => {
                tracing::error!(msg = "card", platform = p, outcome = "error");
                wait_ms = ERROR_WAIT_MS;
                break;
            }
        }
        // Done, unless it changed again while it was being delivered (the next alarm sends the newer state).
        sqlx::query(
            "DELETE FROM runtime_marks WHERE platform = ? AND space = ? AND entity = ? AND seq = ?",
        )
        .bind(p)
        .bind(space)
        .bind(&entity)
        .bind(seq)
        .execute(db)
        .await?;
    }
    let next = inner.clock.now_ms()
        + if wait_ms > 0 {
            wait_ms
        } else {
            platform.debounce_ms()
        };
    sqlx::query(
        "UPDATE runtime_spaces SET alarm_at = CASE WHEN EXISTS (
           SELECT 1 FROM runtime_marks WHERE platform = ?1 AND space = ?2) THEN ?3 ELSE NULL END
         WHERE platform = ?1 AND space = ?2",
    )
    .bind(p)
    .bind(space)
    .bind(next)
    .execute(db)
    .await?;
    Ok(())
}
