//! The queue handler, as `handleQueue`, `handleEntity` and `handleIntent` in cloud/src/queue.ts:40 to 158: facts
//! for one entity are applied together and saved with compare-and-swap, then every following space is marked.
//! Intents go to the integrations' intent delivery.
use std::sync::Arc;

use sqlx::SqlitePool;

use super::fanout::{FanOut, fan_out};
use crate::core::incidents::{on_run_completed, record_merge};
use crate::core::pr::apply_pr_fact;
use crate::core::run::{RunIds, apply_run_fact};
use crate::core::store::{EntityState, StoreError, load_entity, save_entity};
use crate::core::types::{EntityFact, Intent};
use crate::runtime::actor::{Actors, CardTarget, DeliverCard, DeliverError, Deliverers};
use crate::runtime::clock::Clock;
use crate::runtime::queue::{
    Batch, FactJob, Handler, HandlerError, IntentJob, Job, Message, Queue, RunWork, Tag, WorkError,
    backoff, group_batch, handle_intent,
};
use crate::runtime::{BoxFuture, SendResult};

/// How many times an entity is read, applied and saved before the batch gives up (queue.ts:87).
pub const SAVE_ROUNDS: usize = 5;

/// One intent across the integrations: Discord's, Slack's and Telegram's result, in that order (queue.ts:149 to
/// 152). An error stands for a delivery that threw. Integration rows provide it.
pub type DeliverIntent =
    Arc<dyn Fn(Intent) -> BoxFuture<Result<Vec<SendResult>, ()>> + Send + Sync>;

/// What the queue handler works with.
#[derive(Clone)]
pub struct Pipeline {
    pub db: SqlitePool,
    pub clock: Clock,
    pub queue: Queue,
    pub actors: Actors,
    pub deliver_intent: DeliverIntent,
    pub work: RunWork,
}

/// The consumer's handler: `handle_queue` over the pipeline.
pub fn handler(pipeline: Pipeline) -> Handler {
    Arc::new(move |batch| {
        let p = pipeline.clone();
        Box::pin(async move { handle_queue(&p, batch).await })
    })
}

/// `handleQueue` (queue.ts:40): intents first in order, then each entity's facts together.
pub async fn handle_queue(pipeline: &Pipeline, batch: Batch) -> Result<(), HandlerError> {
    let grouped = group_batch(batch.messages().to_vec());
    for message in &grouped.others {
        match message.job {
            Job::Intent(_) => {
                handle_intent(&batch, message, |intent| {
                    (pipeline.deliver_intent)(intent.clone())
                })
                .await
            }
            Job::Setup(_)
            | Job::Repair(_)
            | Job::SlackSetup(_)
            | Job::SlackRepair(_)
            | Job::TelegramSetup(_)
            | Job::TelegramRepair(_)
            | Job::Digest(_)
            | Job::SlackDigest(_)
            | Job::TelegramDigest(_) => handle_work(pipeline, &batch, message).await,
            Job::Fact(_) => {}
        }
    }
    for (key, messages) in grouped.entities {
        handle_entity(pipeline, &batch, &key, &messages).await;
    }
    Ok(())
}

/// `handleWork` (queue.ts:205): one setup or repair job through `pipeline.work`, acked when done, retried after
/// Discord's wait or the backoff.
pub async fn handle_work(pipeline: &Pipeline, batch: &Batch, msg: &Message) {
    let name = match msg.job {
        Job::Setup(_) => "setup",
        Job::Repair(_) => "repair",
        Job::SlackSetup(_) => "slack-setup",
        Job::SlackRepair(_) => "slack-repair",
        Job::TelegramSetup(_) => "telegram-setup",
        Job::TelegramRepair(_) => "telegram-repair",
        Job::Digest(_) => "digest",
        Job::SlackDigest(_) => "slack-digest",
        Job::TelegramDigest(_) => "telegram-digest",
        _ => return,
    };
    match (pipeline.work)(msg.job.clone()).await {
        Ok(()) => {
            tracing::info!(msg = name, attempt = msg.attempts, outcome = "done");
            batch.ack(msg.id);
        }
        Err(e) => {
            let delay_s = match e {
                WorkError::RetryLater(after) => crate::runtime::queue::retry_later_delay(after),
                WorkError::Failed => backoff(msg.attempts),
            };
            tracing::error!(
                msg = name,
                attempt = msg.attempts,
                outcome = "retry",
                delay_s
            );
            batch.retry(msg.id, delay_s);
        }
    }
}

/// `handleEntity` (queue.ts:75). Settles every message in `msgs` on `batch`.
pub async fn handle_entity(pipeline: &Pipeline, batch: &Batch, key: &str, msgs: &[Message]) {
    let Job::Fact(first) = &msgs[0].job else {
        return;
    };
    let attempts = msgs.iter().map(|m| m.attempts).max().unwrap_or(1);
    let deliveries: Vec<&str> = msgs
        .iter()
        .filter_map(|m| match &m.job {
            Job::Fact(job) => Some(job.tag.delivery_id.as_str()),
            _ => None,
        })
        .collect();
    match rounds(pipeline, key, msgs, first).await {
        Ok(done) => {
            match done {
                Done::NoEntity => {
                    tracing::info!(msg = "card", entity = key, repo = first.tag.repo, deliveries = ?deliveries, attempt = attempts, outcome = "no-entity")
                }
                Done::Acked => {}
                Done::Saved { fan, round } => {
                    tracing::info!(msg = "card", entity = key, repo = first.tag.repo, deliveries = ?deliveries, attempt = attempts, outcome = "saved", servers = fan.servers, workspaces = fan.workspaces, groups = fan.groups, round)
                }
            }
            for m in msgs {
                batch.ack(m.id);
            }
        }
        Err(error) => {
            if let RoundsError::Store(source) = error {
                drop(source);
            }
            let delay_s = backoff(attempts);
            tracing::error!(msg = "card", entity = key, repo = first.tag.repo, deliveries = ?deliveries, attempt = attempts, outcome = "error", delay_s);
            for m in msgs {
                batch.retry(m.id, delay_s);
            }
        }
    }
}

enum Done {
    NoEntity,
    Acked,
    Saved { fan: FanOut, round: usize },
}

enum RoundsError {
    Store(StoreError),
    Conflicts,
}

impl From<StoreError> for RoundsError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

async fn rounds(
    p: &Pipeline,
    key: &str,
    msgs: &[Message],
    first: &FactJob,
) -> Result<Done, RoundsError> {
    let repo_id = match &first.fact {
        EntityFact::Pr { repo_id, .. } | EntityFact::Run { repo_id, .. } => *repo_id,
    };
    for round in 0..SAVE_ROUNDS {
        let now = p.clock.now_ms();
        let loaded = load_entity(&p.db, key).await?;
        let loaded_version = loaded.as_ref().map(|l| l.version);
        if loaded.is_none() && msgs.iter().all(|m| matches!(&m.job, Job::Fact(FactJob { fact: EntityFact::Pr { fact, .. }, .. }) if fact.only_if_exists == Some(true))) {
            return Ok(Done::NoEntity);
        }
        let mut state = loaded.map(|l| l.state);
        for message in msgs {
            let Job::Fact(job) = &message.job else {
                continue;
            };
            match &job.fact {
                EntityFact::Pr { fact, .. } => {
                    let next = apply_pr_fact(
                        match &state {
                            Some(EntityState::Pr(pr)) => Some(pr),
                            _ => None,
                        },
                        fact,
                    );
                    state = Some(EntityState::Pr(next));
                }
                EntityFact::Run {
                    run_id,
                    attempt,
                    fact,
                    ..
                } => {
                    let next = apply_run_fact(
                        match &state {
                            Some(EntityState::Run(run)) => Some(run),
                            _ => None,
                        },
                        fact,
                        RunIds {
                            run_id: *run_id,
                            attempt: *attempt,
                        },
                    );
                    state = Some(EntityState::Run(next));
                }
            }
        }
        let Some(mut entity_state) = state else {
            return Ok(Done::Acked);
        };
        match &mut entity_state {
            EntityState::Pr(pr) => record_merge(&p.db, pr, now).await?,
            EntityState::Run(run)
                if run.run.as_ref().is_some_and(|r| r.status == "completed")
                    && run.incident_done != Some(true) =>
            {
                let out = on_run_completed(&p.db, run, key, now).await?;
                if let Some(view) = out.view {
                    run.incident = Some(view);
                }
                let tag = Tag {
                    delivery_id: format!("incident:{key}"),
                    event: "incident".into(),
                    repo: first.tag.repo.clone(),
                };
                let follow: Vec<Job> = out
                    .facts
                    .into_iter()
                    .map(|fact| {
                        Job::Fact(FactJob {
                            tag: tag.clone(),
                            fact,
                        })
                    })
                    .chain(out.intents.into_iter().map(|intent| {
                        Job::Intent(IntentJob {
                            tag: tag.clone(),
                            intent,
                        })
                    }))
                    .collect();
                if !follow.is_empty() {
                    p.queue.send_batch(&follow).await?;
                }
                run.incident_done = Some(true);
            }
            _ => {}
        }
        if save_entity(&p.db, key, repo_id, &entity_state, loaded_version, now).await? {
            let fan = fan_out(&p.db, &p.actors, key, repo_id).await?;
            return Ok(Done::Saved { fan, round });
        }
    }
    Err(RoundsError::Conflicts)
}

/// Card delivery until the integration rows exist: every card is dropped.
pub fn unconfigured_deliverers() -> Deliverers {
    let deliver: DeliverCard = Arc::new(|_: CardTarget| {
        Box::pin(async {
            Ok::<_, DeliverError>(SendResult::Drop {
                status: 0,
                reason: "no-integration".into(),
            })
        })
    });
    Deliverers {
        discord: deliver.clone(),
        slack: deliver.clone(),
        telegram: deliver,
    }
}

/// Intent delivery until the integration rows exist: no integration, nothing to send.
pub fn unconfigured_intents() -> DeliverIntent {
    Arc::new(|_: Intent| Box::pin(async { Ok::<_, ()>(Vec::new()) }))
}

/// Setup and repair until an integration row provides them: nothing to run, the job is acked.
pub fn unconfigured_work() -> RunWork {
    Arc::new(|_: Job| Box::pin(async { Ok::<_, WorkError>(()) }))
}
