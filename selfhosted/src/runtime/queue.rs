//! The work queue, standing in for the Cloudflare Queue `github-discord-notify` and its consumer settings
//! (cloud/wrangler.jsonc, "queues"), plus the parts of cloud/src/queue.ts that do not need an integration.
//!
//! Messages are facts and intents with a tag, never a GitHub payload. Delivery is at least once: a message is
//! claimed with a lease, then acked or retried. Facts stay idempotent by their delivery id in core (`applied`),
//! and ingress refuses a repeated GitHub delivery with `record_delivery`.
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use tokio::sync::{Notify, Semaphore};
use tokio::task::JoinHandle;

use super::clock::Clock;
use super::{BoxFuture, SendResult};
use crate::core::store::StoreError;
use crate::core::types::{EntityFact, Intent};

/// `max_batch_size`.
pub const MAX_BATCH_SIZE: usize = 10;
/// `max_batch_timeout`: a smaller batch goes once its oldest message has waited this long.
pub const MAX_BATCH_TIMEOUT_MS: i64 = 3_000;
/// `max_concurrency`: batches handled at once.
pub const MAX_CONCURRENCY: usize = 10;
/// `max_retries` (queue.ts:38): past it, a retried message goes to the dead-letter table.
pub const MAX_RETRIES: i64 = 8;
/// How long a consumer holds a claimed message: the Queues consumer wall time limit.
pub const LEASE_MS: i64 = 15 * 60 * 1000;
/// The longest retry delay Queues accepts (12 hours).
pub const MAX_DELAY_S: i64 = 12 * 60 * 60;

/// Where a message came from, for logs (queue.ts:25).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tag {
    pub delivery_id: String,
    pub event: String,
    pub repo: String,
}

/// A fact for one entity (queue.ts:31).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FactJob {
    #[serde(flatten)]
    pub tag: Tag,
    #[serde(flatten)]
    pub fact: EntityFact,
}

/// "Tell this GitHub user about this" (queue.ts:32).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IntentJob {
    #[serde(flatten)]
    pub tag: Tag,
    pub intent: Intent,
}

/// Discord's `/setup` or `/gitnotify access` run for one wizard session (discord/setup.ts:45). `token` is the
/// interaction token whose private reply the job edits when it is done.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupJob {
    pub session_id: String,
    pub token: String,
    #[serde(flatten)]
    pub tag: Tag,
}

/// Discord's repair of one server (discord/setup.ts:53). No `token` when GitNotify repairs by itself (a re-added
/// server, or the admin API): then nothing is edited and lost access is never rebuilt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepairJob {
    pub guild_id: String,
    pub user_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(flatten)]
    pub tag: Tag,
}

/// Slack's `/gitnotify setup` or `/gitnotify repair` for one workspace (slack/setup.ts:8 SlackSetupJob, :17
/// SlackRepairJob). `response_url` is the command's, where the job posts its private follow-up.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlackWorkJob {
    pub team_id: String,
    pub user_id: String,
    pub response_url: String,
    #[serde(flatten)]
    pub tag: Tag,
}

/// Telegram's `/setup` or `/repair` for one group (telegram/setup.ts:16 TelegramSetupJob, :26 TelegramRepairJob).
/// `message_id` and `thread_id` are the command's, where the job posts its result as a reply. `thread_id` is None
/// outside a forum topic and is sent as JSON `null`, as the Worker's.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TelegramWorkJob {
    pub chat_id: i64,
    pub user_id: i64,
    pub message_id: i64,
    pub thread_id: Option<i64>,
    #[serde(flatten)]
    pub tag: Tag,
}

/// One scheduled digest send (discord/digest.ts:34 DigestJob, slack/digest.ts:57 SlackDigestJob,
/// telegram/digest.ts:54 TelegramDigestJob): the schedule's id and the slot (UTC ms) it is for. The tag's
/// delivery id is `{type}:{id}:{slot}`, the claim in `sends`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DigestJob {
    pub id: i64,
    pub slot: i64,
    #[serde(flatten)]
    pub tag: Tag,
}

/// A queue message. The platform rows add their setup, repair and digest jobs here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
// Short-lived values that mirror the Worker's unions: no boxing.
#[allow(clippy::large_enum_variant)]
pub enum Job {
    Fact(FactJob),
    Intent(IntentJob),
    Setup(SetupJob),
    Repair(RepairJob),
    SlackSetup(SlackWorkJob),
    SlackRepair(SlackWorkJob),
    TelegramSetup(TelegramWorkJob),
    TelegramRepair(TelegramWorkJob),
    Digest(DigestJob),
    SlackDigest(DigestJob),
    TelegramDigest(DigestJob),
}

/// Why a setup or repair job did not finish (queue.ts:204 handleWork's catch).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WorkError {
    /// The platform asked to wait `after` seconds (`RetryLater`).
    RetryLater(f64),
    /// Anything else that threw: retried with the backoff.
    Failed,
}

/// Runs one setup or repair job. Integration rows provide it (`ingest::entity::Pipeline::work`), other jobs are not passed in.
pub type RunWork = Arc<dyn Fn(Job) -> BoxFuture<Result<(), WorkError>> + Send + Sync>;

/// The entity a fact job is for.
pub fn entity_of(job: &Job) -> Option<&str> {
    match job {
        Job::Fact(FactJob {
            fact: EntityFact::Run { entity, .. } | EntityFact::Pr { entity, .. },
            ..
        }) => Some(entity),
        _ => None,
    }
}

/// A claimed message. `attempts` starts at 1.
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub id: i64,
    pub attempts: i64,
    /// The claim's lease, absent for a dead letter.
    pub leased_until: Option<i64>,
    pub job: Job,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryOutcome {
    Retried,
    DeadLettered,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settle {
    Ack,
    Retry { delay_s: i64 },
}

#[derive(Clone)]
pub struct Queue {
    db: SqlitePool,
    clock: Clock,
    wake: Arc<Notify>,
}

impl Queue {
    pub fn new(db: SqlitePool, clock: Clock) -> Self {
        Self {
            db,
            clock,
            wake: Arc::new(Notify::new()),
        }
    }

    pub fn db(&self) -> &SqlitePool {
        &self.db
    }

    pub fn clock(&self) -> &Clock {
        &self.clock
    }

    pub async fn send(&self, job: &Job) -> Result<(), StoreError> {
        self.send_batch(std::slice::from_ref(job)).await
    }

    /// All or nothing, like `sendBatch`.
    pub async fn send_batch(&self, jobs: &[Job]) -> Result<(), StoreError> {
        let now = self.clock.now_ms();
        let bodies = jobs
            .iter()
            .map(serde_json::to_string)
            .collect::<Result<Vec<_>, _>>()?;
        let mut tx = self.db.begin().await?;
        for body in bodies {
            sqlx::query(
                "INSERT INTO runtime_queue (body, attempts, visible_at, enqueued_at) VALUES (?, 0, ?, ?)",
            )
            .bind(body)
            .bind(now)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        self.wake.notify_one();
        Ok(())
    }

    /// Up to `max` ready messages in order, each leased and counted as an attempt. A message whose lease ran out
    /// after its last allowed attempt is dead-lettered here. A body that is not a known job is acked and dropped
    /// (queue.ts:66).
    pub async fn claim(&self, max: usize) -> Result<Vec<Message>, StoreError> {
        let now = self.clock.now_ms();
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        // Expired or recovered last attempts still count, so these are done.
        let spent: Vec<(i64, Option<i64>)> = sqlx::query_as(
            "SELECT id, leased_until FROM runtime_queue
             WHERE (leased_until IS NULL OR leased_until <= ?) AND attempts > ?",
        )
        .bind(now)
        .bind(MAX_RETRIES)
        .fetch_all(&mut *tx)
        .await?;
        for (id, leased_until) in spent {
            dead_letter(&mut tx, id, leased_until, now).await?;
        }
        let rows: Vec<(i64, String, i64, i64)> = sqlx::query_as(
            "UPDATE runtime_queue SET attempts = attempts + 1, leased_until = ?1
             WHERE id IN (
               SELECT id FROM runtime_queue
               WHERE visible_at <= ?2 AND (leased_until IS NULL OR leased_until <= ?2)
               ORDER BY id LIMIT ?3)
             RETURNING id, body, attempts, leased_until",
        )
        .bind(now + LEASE_MS)
        .bind(now)
        .bind(max as i64)
        .fetch_all(&mut *tx)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for (id, body, attempts, leased_until) in rows {
            match serde_json::from_str::<Job>(&body) {
                Ok(job) => out.push(Message {
                    id,
                    attempts,
                    leased_until: Some(leased_until),
                    job,
                }),
                Err(_) => {
                    tracing::warn!(
                        msg = "queue",
                        outcome = "dropped",
                        reason = "legacy-message"
                    );
                    sqlx::query("DELETE FROM runtime_queue WHERE id = ?")
                        .bind(id)
                        .execute(&mut *tx)
                        .await?;
                }
            }
        }
        tx.commit().await?;
        out.sort_by_key(|m| m.id);
        Ok(out)
    }

    /// A batch when one is due: 10 ready messages, or fewer once the oldest has waited the batch timeout.
    pub async fn ready_batch(&self) -> Result<Option<Vec<Message>>, StoreError> {
        let now = self.clock.now_ms();
        let (count, oldest) = self.ready(now).await?;
        let due = count >= MAX_BATCH_SIZE as i64
            || oldest.is_some_and(|t| t + MAX_BATCH_TIMEOUT_MS <= now);
        if !due {
            return Ok(None);
        }
        let batch = self.claim(MAX_BATCH_SIZE).await?;
        Ok((!batch.is_empty()).then_some(batch))
    }

    /// Ready messages and the oldest one's visible time.
    async fn ready(&self, now: i64) -> Result<(i64, Option<i64>), StoreError> {
        Ok(sqlx::query_as(
            "SELECT COUNT(*), MIN(visible_at) FROM runtime_queue
             WHERE visible_at <= ?1 AND (leased_until IS NULL OR leased_until <= ?1)",
        )
        .bind(now)
        .fetch_one(&self.db)
        .await?)
    }

    /// When the consumer should look again: the next message to become visible or the next lease to run out.
    async fn next_wake(&self) -> Result<Option<i64>, StoreError> {
        let now = self.clock.now_ms();
        let (count, oldest) = self.ready(now).await?;
        let batch_due = (count > 0).then(|| oldest.unwrap_or(now) + MAX_BATCH_TIMEOUT_MS);
        let later: Option<i64> = sqlx::query_scalar(
            "SELECT MIN(CASE WHEN leased_until IS NOT NULL AND leased_until > ?1 THEN leased_until
                             WHEN visible_at > ?1 THEN visible_at END)
             FROM runtime_queue",
        )
        .bind(now)
        .fetch_one(&self.db)
        .await?;
        Ok(match (batch_due, later) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        })
    }

    /// Acknowledge this claim. A stale claim changes nothing.
    pub async fn ack(&self, message: &Message) -> Result<(), StoreError> {
        sqlx::query("DELETE FROM runtime_queue WHERE id = ? AND leased_until = ?")
            .bind(message.id)
            .bind(message.leased_until)
            .execute(&self.db)
            .await?;
        Ok(())
    }

    /// Visible again after `delay_s`, or to the dead-letter table once the retries are spent.
    /// A stale claim changes nothing, as with `ack`.
    pub async fn retry(&self, message: &Message, delay_s: i64) -> Result<RetryOutcome, StoreError> {
        let now = self.clock.now_ms();
        let mut tx = self.db.begin_with("BEGIN IMMEDIATE").await?;
        let attempts: Option<i64> = sqlx::query_scalar(
            "SELECT attempts FROM runtime_queue WHERE id = ? AND leased_until = ?",
        )
        .bind(message.id)
        .bind(message.leased_until)
        .fetch_optional(&mut *tx)
        .await?;
        let outcome = if attempts.is_some_and(|a| a > MAX_RETRIES) {
            dead_letter(&mut tx, message.id, message.leased_until, now).await?;
            RetryOutcome::DeadLettered
        } else {
            let delay = delay_s.clamp(0, MAX_DELAY_S);
            sqlx::query(
                "UPDATE runtime_queue SET visible_at = ?, leased_until = NULL
                 WHERE id = ? AND leased_until = ?",
            )
            .bind(now + delay * 1000)
            .bind(message.id)
            .bind(message.leased_until)
            .execute(&mut *tx)
            .await?;
            RetryOutcome::Retried
        };
        tx.commit().await?;
        self.wake.notify_one();
        Ok(outcome)
    }

    /// At start: one process owns the database, so every lease belongs to a process that died mid-batch.
    pub async fn recover(&self) -> Result<(), StoreError> {
        sqlx::query("UPDATE runtime_queue SET leased_until = NULL WHERE leased_until IS NOT NULL")
            .execute(&self.db)
            .await?;
        Ok(())
    }

    /// Messages still in the queue, leased or not.
    pub async fn pending(&self) -> Result<i64, StoreError> {
        Ok(sqlx::query_scalar("SELECT COUNT(*) FROM runtime_queue")
            .fetch_one(&self.db)
            .await?)
    }

    /// The dead-letter table, oldest first. Bodies that no longer decode are left out.
    pub async fn dead_letters(&self) -> Result<Vec<Message>, StoreError> {
        let rows: Vec<(i64, String, i64)> =
            sqlx::query_as("SELECT id, body, attempts FROM runtime_dead_letters ORDER BY id")
                .fetch_all(&self.db)
                .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, body, attempts)| {
                let job = serde_json::from_str(&body).ok()?;
                Some(Message {
                    id,
                    attempts,
                    leased_until: None,
                    job,
                })
            })
            .collect())
    }
}

async fn dead_letter(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    id: i64,
    leased_until: Option<i64>,
    now: i64,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO runtime_dead_letters (id, body, attempts, enqueued_at, dead_at)
         SELECT id, body, attempts, enqueued_at, ?1 FROM runtime_queue
         WHERE id = ?2 AND (leased_until = ?3 OR (leased_until IS NULL AND ?3 IS NULL))",
    )
    .bind(now)
    .bind(id)
    .bind(leased_until)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "DELETE FROM runtime_queue
         WHERE id = ?1 AND (leased_until = ?2 OR (leased_until IS NULL AND ?2 IS NULL))",
    )
    .bind(id)
    .bind(leased_until)
    .execute(&mut **tx)
    .await?;
    tracing::warn!(msg = "queue", outcome = "dead-letter", id);
    Ok(())
}

/// One claimed batch as the handler sees it: `ack` or `retry` each message, as `Message.ack()` and
/// `Message.retry()`. The last call for a message wins.
#[derive(Clone)]
pub struct Batch {
    messages: Arc<Vec<Message>>,
    settled: Arc<Mutex<HashMap<i64, Settle>>>,
}

impl Batch {
    pub fn new(messages: Vec<Message>) -> Self {
        Self {
            messages: Arc::new(messages),
            settled: Arc::default(),
        }
    }

    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    pub fn ack(&self, id: i64) {
        self.settled.lock().unwrap().insert(id, Settle::Ack);
    }

    pub fn retry(&self, id: i64, delay_s: i64) {
        self.settled
            .lock()
            .unwrap()
            .insert(id, Settle::Retry { delay_s });
    }

    pub fn settled(&self, id: i64) -> Option<Settle> {
        self.settled.lock().unwrap().get(&id).copied()
    }
}

pub type HandlerError = Box<dyn std::error::Error + Send + Sync>;
/// The queue handler (`handleQueue`).
pub type Handler = Arc<dyn Fn(Batch) -> BoxFuture<Result<(), HandlerError>> + Send + Sync>;

/// Applies the handler's decisions. A message it left unsettled is acked after `Ok` and retried at once after
/// `Err`, as Queues does.
pub async fn finish_batch(
    queue: &Queue,
    batch: &Batch,
    result: &Result<(), HandlerError>,
) -> Result<(), StoreError> {
    let mut first_error = None;
    for m in batch.messages() {
        let decision = batch.settled(m.id).unwrap_or(match result {
            Ok(()) => Settle::Ack,
            Err(_) => Settle::Retry { delay_s: 0 },
        });
        let settled = match decision {
            Settle::Ack => queue.ack(m).await,
            Settle::Retry { delay_s } => queue.retry(m, delay_s).await.map(|_| ()),
        };
        if let Err(error) = settled {
            first_error.get_or_insert(error);
        }
    }
    first_error.map_or(Ok(()), Err)
}

/// Runs the consumer: up to `MAX_CONCURRENCY` batches at once, woken by sends, retries and the clock.
pub fn spawn_consumer(queue: Queue, handler: Handler) -> JoinHandle<()> {
    tokio::spawn(async move {
        let slots = Arc::new(Semaphore::new(MAX_CONCURRENCY));
        loop {
            let permit = slots.clone().acquire_owned().await.expect("never closed");
            match queue.ready_batch().await {
                Ok(Some(messages)) => {
                    let (queue, handler) = (queue.clone(), handler.clone());
                    tokio::spawn(async move {
                        let batch = Batch::new(messages);
                        let result = handler(batch.clone()).await;
                        if result.is_err() {
                            tracing::error!(msg = "queue", outcome = "handler-error");
                        }
                        if finish_batch(&queue, &batch, &result).await.is_err() {
                            // The leases run out and the messages come back.
                            tracing::error!(msg = "queue", outcome = "settle-failed");
                        }
                        drop(permit);
                        queue.wake.notify_one();
                    });
                    continue;
                }
                Ok(None) => drop(permit),
                Err(_) => {
                    drop(permit);
                    tracing::error!(msg = "queue", outcome = "claim-failed");
                    let at = queue.clock.now_ms() + 1_000;
                    queue.clock.sleep_until(at).await;
                    continue;
                }
            }
            let next = queue.next_wake().await.ok().flatten();
            let wake = queue.wake.notified();
            match next {
                Some(at) => {
                    tokio::select! {
                        _ = wake => {}
                        _ = queue.clock.sleep_until(at) => {}
                    }
                }
                None => wake.await,
            }
        }
    })
}

/// Facts grouped by entity in first-seen order, and every other message in order (queue.ts:42 to 72).
/// The handler runs `others` first, then each entity's facts together, so a burst becomes one edit.
#[derive(Debug, Default)]
pub struct Grouped {
    pub others: Vec<Message>,
    pub entities: Vec<(String, Vec<Message>)>,
}

pub fn group_batch(messages: Vec<Message>) -> Grouped {
    let mut out = Grouped::default();
    let mut index: HashMap<String, usize> = HashMap::new();
    for m in messages {
        match entity_of(&m.job).map(str::to_string) {
            Some(key) => match index.get(&key) {
                Some(&i) => out.entities[i].1.push(m),
                None => {
                    index.insert(key.clone(), out.entities.len());
                    out.entities.push((key, vec![m]));
                }
            },
            None => out.others.push(m),
        }
    }
    out
}

/// 30 s, 60 s, 2 min, capped at an hour. `attempts` starts at 1 (queue.ts:249).
pub fn backoff(attempts: i64) -> i64 {
    let exp = (attempts - 1).clamp(0, 16) as u32;
    (30 * 2_i64.pow(exp)).min(3600)
}

/// The wait for a `RetryLater` error (queue.ts:168).
pub fn retry_later_delay(after: f64) -> i64 {
    after.ceil() as i64
}

/// Ack on success or a permanent refusal, retry on a retry result (queue.ts:227).
pub fn settle(result: &SendResult, attempts: i64) -> Settle {
    match result {
        SendResult::Retry { status, after } => {
            let delay_s = match after {
                Some(a) => (a.ceil() as i64).max(1),
                None => backoff(attempts),
            };
            let outcome = if attempts > MAX_RETRIES {
                "dead-letter"
            } else {
                "retry"
            };
            tracing::warn!(msg = "queue", outcome, status, delay_s);
            Settle::Retry { delay_s }
        }
        _ => Settle::Ack,
    }
}

/// Any retry wins with the longest wait, else the first sent, else the first (queue.ts:253).
pub fn combine(results: &[SendResult]) -> SendResult {
    let retries: Vec<(u16, f64)> = results
        .iter()
        .filter_map(|r| match r {
            SendResult::Retry { status, after } => Some((*status, after.unwrap_or(0.0))),
            _ => None,
        })
        .collect();
    if let Some(&(status, _)) = retries.first() {
        let after = retries.iter().map(|r| r.1).fold(0.0, f64::max);
        return SendResult::Retry {
            status,
            after: (after > 0.0).then_some(after),
        };
    }
    results
        .iter()
        .find(|r| matches!(r, SendResult::Sent { .. }))
        .or(results.first())
        .cloned()
        .unwrap_or(SendResult::Sent { status: 0 })
}

/// One intent across the integrations (queue.ts:139): `deliver` returns each integration's result, an error
/// retries with the backoff.
pub async fn handle_intent<F, Fut>(batch: &Batch, msg: &Message, deliver: F)
where
    F: FnOnce(&Intent) -> Fut,
    Fut: Future<Output = Result<Vec<SendResult>, ()>>,
{
    let Job::Intent(job) = &msg.job else {
        return;
    };
    match deliver(&job.intent).await {
        Ok(results) => match settle(&combine(&results), msg.attempts) {
            Settle::Ack => batch.ack(msg.id),
            Settle::Retry { delay_s } => batch.retry(msg.id, delay_s),
        },
        Err(()) => {
            let delay_s = backoff(msg.attempts);
            tracing::error!(msg = "intent", outcome = "error", delay_s);
            batch.retry(msg.id, delay_s);
        }
    }
}

/// Records a GitHub delivery id: false when it was already seen (cloud/src/index.ts:117).
pub async fn record_delivery(db: &SqlitePool, id: &str, now: i64) -> Result<bool, StoreError> {
    let r = sqlx::query(
        "INSERT INTO deliveries (id, received_at) VALUES (?, ?) ON CONFLICT DO NOTHING",
    )
    .bind(id)
    .bind(now)
    .execute(db)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// Forgets a delivery whose jobs could not be queued, so GitHub's redelivery goes through (index.ts:133).
pub async fn forget_delivery(db: &SqlitePool, id: &str) -> Result<(), StoreError> {
    sqlx::query("DELETE FROM deliveries WHERE id = ?")
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}
