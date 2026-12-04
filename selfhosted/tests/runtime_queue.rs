//! The in-process queue that stands in for Cloudflare Queues (cloud/src/queue.ts, cloud/wrangler.jsonc).
mod support;

use std::sync::{Arc, Mutex};

use gitnotify::runtime::SendResult;
use gitnotify::runtime::clock::Clock;
use gitnotify::runtime::queue::{
    self, Batch, Handler, Job, MAX_RETRIES, Queue, RetryOutcome, Settle, backoff, combine,
    forget_delivery, group_batch, record_delivery, settle,
};
use support::{NOW, eventually, file_url, memory_db, remove_file_db};

fn fact(delivery: &str, entity: &str) -> Job {
    serde_json::from_value(serde_json::json!({
        "type": "fact",
        "deliveryId": delivery,
        "event": "workflow_job",
        "repo": "o/r",
        "entity": entity,
        "repoId": 1,
        "runId": 2,
        "attempt": 1,
        "fact": { "kind": "run", "id": delivery, "at": 5 }
    }))
    .unwrap()
}

fn delivery_of(job: &Job) -> &str {
    match job {
        Job::Fact(f) => &f.tag.delivery_id,
        Job::Intent(i) => &i.tag.delivery_id,
        Job::Setup(s) => &s.tag.delivery_id,
        Job::Repair(r) => &r.tag.delivery_id,
        Job::SlackSetup(s) | Job::SlackRepair(s) => &s.tag.delivery_id,
        Job::TelegramSetup(t) | Job::TelegramRepair(t) => &t.tag.delivery_id,
        Job::Digest(d) | Job::SlackDigest(d) | Job::TelegramDigest(d) => &d.tag.delivery_id,
    }
}

async fn queue_at(now: i64) -> (Queue, gitnotify::runtime::clock::ManualClock) {
    let (clock, manual) = Clock::manual(now);
    (Queue::new(memory_db().await, clock), manual)
}

#[tokio::test]
async fn a_fact_job_keeps_the_queue_ts_shape() {
    let job = fact("d1", "run:1:2:1");
    let json = serde_json::to_value(&job).unwrap();
    assert_eq!(json["type"], "fact");
    assert_eq!(json["deliveryId"], "d1");
    assert_eq!(json["event"], "workflow_job");
    assert_eq!(json["repo"], "o/r");
    assert_eq!(json["entity"], "run:1:2:1");
    assert_eq!(json["runId"], 2);
    assert_eq!(json["fact"]["kind"], "run");
    let back: Job = serde_json::from_value(json).unwrap();
    assert_eq!(back, job);
    assert_eq!(queue::entity_of(&back), Some("run:1:2:1"));
}

#[tokio::test]
async fn messages_are_claimed_in_order_and_acked() {
    let (q, _clock) = queue_at(NOW).await;
    q.send_batch(&[fact("d1", "run:1:2:1"), fact("d2", "run:1:2:1")])
        .await
        .unwrap();
    q.send(&fact("d3", "run:1:3:1")).await.unwrap();
    let got = q.claim(10).await.unwrap();
    assert_eq!(
        got.iter().map(|m| delivery_of(&m.job)).collect::<Vec<_>>(),
        ["d1", "d2", "d3"]
    );
    assert!(got.iter().all(|m| m.attempts == 1));
    // Leased: a second consumer gets nothing.
    assert!(q.claim(10).await.unwrap().is_empty());
    for m in &got {
        q.ack(m).await.unwrap();
    }
    assert_eq!(q.pending().await.unwrap(), 0);
}

#[tokio::test]
async fn claim_takes_at_most_max() {
    let (q, _clock) = queue_at(NOW).await;
    for i in 0..12 {
        q.send(&fact(&format!("d{i}"), "run:1:2:1")).await.unwrap();
    }
    assert_eq!(q.claim(10).await.unwrap().len(), 10);
    assert_eq!(q.claim(10).await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_retry_waits_its_delay() {
    let (q, clock) = queue_at(NOW).await;
    q.send(&fact("d1", "run:1:2:1")).await.unwrap();
    let m = q.claim(10).await.unwrap().remove(0);
    assert_eq!(q.retry(&m, 30).await.unwrap(), RetryOutcome::Retried);
    clock.advance(29_999);
    assert!(q.claim(10).await.unwrap().is_empty());
    clock.advance(1);
    let again = q.claim(10).await.unwrap();
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].attempts, 2);
}

#[tokio::test]
async fn a_delay_is_clamped_to_twelve_hours() {
    let (q, clock) = queue_at(NOW).await;
    q.send(&fact("d1", "run:1:2:1")).await.unwrap();
    let m = q.claim(10).await.unwrap().remove(0);
    q.retry(&m, 100_000).await.unwrap();
    clock.advance(43_200 * 1000);
    assert_eq!(q.claim(10).await.unwrap().len(), 1);
}

#[tokio::test]
async fn the_ninth_failed_attempt_is_dead_lettered() {
    let (q, _clock) = queue_at(NOW).await;
    q.send(&fact("d1", "run:1:2:1")).await.unwrap();
    for attempt in 1..=MAX_RETRIES {
        let m = q.claim(10).await.unwrap().remove(0);
        assert_eq!(m.attempts, attempt);
        assert_eq!(q.retry(&m, 0).await.unwrap(), RetryOutcome::Retried);
    }
    let last = q.claim(10).await.unwrap().remove(0);
    assert_eq!(last.attempts, MAX_RETRIES + 1);
    assert_eq!(q.retry(&last, 0).await.unwrap(), RetryOutcome::DeadLettered);
    assert!(q.claim(10).await.unwrap().is_empty());
    assert_eq!(q.pending().await.unwrap(), 0);
    let dead = q.dead_letters().await.unwrap();
    assert_eq!(dead.len(), 1);
    assert_eq!(dead[0].attempts, MAX_RETRIES + 1);
    assert_eq!(delivery_of(&dead[0].job), "d1");
}

#[tokio::test]
async fn an_unknown_message_is_acked_and_dropped() {
    let (q, _clock) = queue_at(NOW).await;
    sqlx::query(
        "INSERT INTO runtime_queue (body, attempts, visible_at, enqueued_at) VALUES (?, 0, ?, ?)",
    )
    .bind(r#"{"type":"card","entity":"x"}"#)
    .bind(NOW)
    .bind(NOW)
    .execute(q.db())
    .await
    .unwrap();
    q.send(&fact("d1", "run:1:2:1")).await.unwrap();
    let got = q.claim(10).await.unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(delivery_of(&got[0].job), "d1");
    assert_eq!(q.pending().await.unwrap(), 1);
    assert!(q.dead_letters().await.unwrap().is_empty());
}

#[tokio::test]
async fn an_expired_lease_is_delivered_again_and_counts_as_an_attempt() {
    let (q, clock) = queue_at(NOW).await;
    q.send(&fact("d1", "run:1:2:1")).await.unwrap();
    q.claim(10).await.unwrap();
    clock.advance(queue::LEASE_MS - 1);
    assert!(q.claim(10).await.unwrap().is_empty());
    clock.advance(1);
    let again = q.claim(10).await.unwrap();
    assert_eq!(again[0].attempts, 2);
}

#[tokio::test]
async fn a_lease_past_the_retry_limit_is_dead_lettered_not_delivered() {
    let (q, clock) = queue_at(NOW).await;
    q.send(&fact("d1", "run:1:2:1")).await.unwrap();
    for _ in 0..=MAX_RETRIES {
        assert_eq!(q.claim(10).await.unwrap().len(), 1);
        clock.advance(queue::LEASE_MS);
    }
    assert!(q.claim(10).await.unwrap().is_empty());
    assert_eq!(q.dead_letters().await.unwrap().len(), 1);
}

#[tokio::test]
async fn queued_and_in_flight_messages_survive_a_restart() {
    let (url, path) = file_url("queue-restart");
    let (clock, _manual) = Clock::manual(NOW);
    {
        let q = Queue::new(gitnotify::db::init(&url).await.unwrap(), clock.clone());
        q.send(&fact("d1", "run:1:2:1")).await.unwrap();
        q.send(&fact("d2", "run:1:2:1")).await.unwrap();
        // d1 is in flight when the process dies.
        assert_eq!(q.claim(1).await.unwrap().len(), 1);
        q.db().close().await;
    }
    let q = Queue::new(gitnotify::db::init(&url).await.unwrap(), clock);
    q.recover().await.unwrap();
    let got = q.claim(10).await.unwrap();
    assert_eq!(
        got.iter()
            .map(|m| (delivery_of(&m.job).to_string(), m.attempts))
            .collect::<Vec<_>>(),
        [("d1".to_string(), 2), ("d2".to_string(), 1)]
    );
    q.db().close().await;
    remove_file_db(&path);
}

#[tokio::test]
async fn a_last_attempt_in_flight_at_restart_is_dead_lettered_after_recover() {
    let (url, path) = file_url("queue-last-attempt-restart");
    let (clock, _manual) = Clock::manual(NOW);
    {
        let q = Queue::new(gitnotify::db::init(&url).await.unwrap(), clock.clone());
        q.send(&fact("last", "run:1:2:1")).await.unwrap();
        for _ in 0..MAX_RETRIES {
            let batch = Batch::new(q.claim(1).await.unwrap());
            batch.retry(batch.messages()[0].id, 0);
            queue::finish_batch(&q, &batch, &Ok(())).await.unwrap();
        }
        let last = q.claim(1).await.unwrap();
        assert_eq!(last[0].attempts, MAX_RETRIES + 1);
        q.db().close().await;
    }
    let q = Queue::new(gitnotify::db::init(&url).await.unwrap(), clock);
    q.recover().await.unwrap();
    let claimed = q.claim(10).await.unwrap();
    let pending = q.pending().await.unwrap();
    let dead = q.dead_letters().await.unwrap();
    q.db().close().await;
    remove_file_db(&path);
    assert!(claimed.is_empty());
    assert_eq!(pending, 0);
    assert_eq!(dead.len(), 1);
    assert_eq!(dead[0].attempts, MAX_RETRIES + 1);
    assert_eq!(delivery_of(&dead[0].job), "last");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_claims_and_settlements_on_wal_leave_no_leases() {
    let (url, path) = file_url("queue-concurrent-wal");
    let (clock, _manual) = Clock::manual(NOW);
    let q = Queue::new(gitnotify::db::init(&url).await.unwrap(), clock);
    let journal: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(q.db())
        .await
        .unwrap();
    assert_eq!(journal, "wal");
    q.send_batch(
        &(0..80)
            .map(|i| fact(&format!("d{i}"), "run:1:2:1"))
            .collect::<Vec<_>>(),
    )
    .await
    .unwrap();
    let start = Arc::new(tokio::sync::Barrier::new(8));
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let batch = Batch::new(q.claim(10).await.unwrap());
        let (q, start) = (q.clone(), start.clone());
        tasks.spawn(async move {
            let mut errors = Vec::new();
            for m in batch.messages() {
                batch.retry(m.id, 0);
            }
            start.wait().await;
            if let Err(e) = queue::finish_batch(&q, &batch, &Ok(())).await {
                errors.push(e.to_string());
            }
            for _ in 0..20 {
                match q.claim(10).await {
                    Ok(messages) => {
                        let batch = Batch::new(messages);
                        if let Err(e) = queue::finish_batch(&q, &batch, &Ok(())).await {
                            errors.push(e.to_string());
                        }
                    }
                    Err(e) => errors.push(e.to_string()),
                }
            }
            errors
        });
    }
    let mut errors = Vec::new();
    while let Some(result) = tasks.join_next().await {
        errors.extend(result.unwrap());
    }
    let leased: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM runtime_queue WHERE leased_until IS NOT NULL")
            .fetch_one(q.db())
            .await
            .unwrap();
    let pending = q.pending().await.unwrap();
    q.db().close().await;
    remove_file_db(&path);
    assert!(errors.is_empty(), "queue errors: {errors:?}");
    assert_eq!(leased, 0);
    assert_eq!(pending, 0);
}

#[tokio::test]
async fn finish_batch_settles_remaining_messages_and_returns_the_first_error() {
    let (q, _clock) = queue_at(NOW).await;
    q.send_batch(
        &(0..4)
            .map(|i| fact(&format!("d{i}"), "run:1:2:1"))
            .collect::<Vec<_>>(),
    )
    .await
    .unwrap();
    let batch = Batch::new(q.claim(10).await.unwrap());
    let messages = batch.messages();
    for (m, error) in messages
        .iter()
        .zip(["first settle error", "second settle error"])
    {
        sqlx::query(&format!(
            "CREATE TEMP TRIGGER fail_ack_{} BEFORE DELETE ON runtime_queue
             WHEN OLD.id = {} BEGIN SELECT RAISE(ABORT, '{error}'); END",
            m.id, m.id
        ))
        .execute(q.db())
        .await
        .unwrap();
    }
    batch.retry(messages[2].id, 30);
    let error = queue::finish_batch(&q, &batch, &Ok(())).await.unwrap_err();
    assert!(error.to_string().contains("first settle error"));
    let rows: Vec<(i64, Option<i64>, i64)> =
        sqlx::query_as("SELECT id, leased_until, visible_at FROM runtime_queue ORDER BY id")
            .fetch_all(q.db())
            .await
            .unwrap();
    assert_eq!(
        rows,
        [
            (messages[0].id, Some(NOW + queue::LEASE_MS), NOW),
            (messages[1].id, Some(NOW + queue::LEASE_MS), NOW),
            (messages[2].id, None, NOW + 30_000),
        ]
    );
}

async fn stale_settlement_keeps_the_new_claim(decision: Settle, attempts_before: i64) {
    let (q, clock) = queue_at(NOW).await;
    q.send(&fact("d1", "run:1:2:1")).await.unwrap();
    sqlx::query("UPDATE runtime_queue SET attempts = ?")
        .bind(attempts_before)
        .execute(q.db())
        .await
        .unwrap();
    let batch = Batch::new(q.claim(1).await.unwrap());
    let id = batch.messages()[0].id;
    // The handler has started but will return only after another consumer claims its message.
    let (done, wait) = tokio::sync::oneshot::channel();
    let handler = tokio::spawn({
        let q = q.clone();
        async move {
            wait.await.unwrap();
            match decision {
                Settle::Ack => batch.ack(id),
                Settle::Retry { delay_s } => batch.retry(id, delay_s),
            }
            queue::finish_batch(&q, &batch, &Ok(())).await.unwrap();
        }
    });
    clock.advance(queue::LEASE_MS);
    let reclaimed = q.claim(1).await.unwrap();
    assert_eq!(reclaimed[0].id, id);
    assert_eq!(reclaimed[0].attempts, attempts_before + 2);
    done.send(()).unwrap();
    handler.await.unwrap();
    let row: Option<(i64, i64, i64)> =
        sqlx::query_as("SELECT attempts, leased_until, visible_at FROM runtime_queue WHERE id = ?")
            .bind(id)
            .fetch_optional(q.db())
            .await
            .unwrap();
    assert_eq!(
        row,
        Some((attempts_before + 2, NOW + 2 * queue::LEASE_MS, NOW))
    );
    assert!(q.dead_letters().await.unwrap().is_empty());
    queue::finish_batch(&q, &Batch::new(reclaimed), &Ok(()))
        .await
        .unwrap();
    assert_eq!(q.pending().await.unwrap(), 0);
}

#[tokio::test]
async fn a_stale_handler_ack_leaves_the_new_claim_intact() {
    stale_settlement_keeps_the_new_claim(Settle::Ack, 0).await;
}

#[tokio::test]
async fn a_stale_handler_retry_leaves_the_new_claim_intact() {
    stale_settlement_keeps_the_new_claim(Settle::Retry { delay_s: 30 }, 0).await;
}

#[tokio::test]
async fn a_stale_handler_cannot_dead_letter_the_new_last_attempt() {
    stale_settlement_keeps_the_new_claim(Settle::Retry { delay_s: 30 }, MAX_RETRIES - 1).await;
}

#[tokio::test]
async fn a_batch_waits_for_ten_or_three_seconds() {
    let (q, clock) = queue_at(NOW).await;
    for i in 0..3 {
        q.send(&fact(&format!("d{i}"), "run:1:2:1")).await.unwrap();
    }
    assert!(q.ready_batch().await.unwrap().is_none());
    clock.advance(2_999);
    assert!(q.ready_batch().await.unwrap().is_none());
    clock.advance(1);
    assert_eq!(q.ready_batch().await.unwrap().unwrap().len(), 3);

    for i in 0..11 {
        q.send(&fact(&format!("e{i}"), "run:1:2:1")).await.unwrap();
    }
    assert_eq!(q.ready_batch().await.unwrap().unwrap().len(), 10);
    assert!(q.ready_batch().await.unwrap().is_none());
}

#[test]
fn backoff_doubles_from_thirty_seconds_to_an_hour() {
    assert_eq!(
        (1..=9).map(backoff).collect::<Vec<_>>(),
        [30, 60, 120, 240, 480, 960, 1920, 3600, 3600]
    );
    assert_eq!(backoff(0), 30);
}

#[test]
fn settle_acks_or_retries_like_queue_ts() {
    let retry = |after| SendResult::Retry { status: 429, after };
    assert_eq!(settle(&retry(Some(0.2)), 1), Settle::Retry { delay_s: 1 });
    assert_eq!(settle(&retry(Some(7.5)), 1), Settle::Retry { delay_s: 8 });
    assert_eq!(settle(&retry(None), 3), Settle::Retry { delay_s: 120 });
    assert_eq!(settle(&SendResult::Sent { status: 200 }, 1), Settle::Ack);
    let drop = SendResult::Drop {
        status: 404,
        reason: "gone".into(),
    };
    assert_eq!(settle(&drop, 1), Settle::Ack);
}

#[test]
fn combine_prefers_the_longest_retry_then_sent() {
    let sent = SendResult::Sent { status: 200 };
    let drop = |reason: &str| SendResult::Drop {
        status: 0,
        reason: reason.into(),
    };
    assert_eq!(
        combine(&[
            sent.clone(),
            SendResult::Retry {
                status: 429,
                after: Some(5.0)
            },
            SendResult::Retry {
                status: 500,
                after: None
            },
        ]),
        SendResult::Retry {
            status: 429,
            after: Some(5.0)
        }
    );
    assert_eq!(
        combine(&[SendResult::Retry {
            status: 502,
            after: Some(0.0)
        }]),
        SendResult::Retry {
            status: 502,
            after: None
        }
    );
    assert_eq!(combine(&[drop("a"), sent.clone()]), sent);
    assert_eq!(combine(&[drop("a"), drop("b")]), drop("a"));
}

#[tokio::test]
async fn facts_are_grouped_by_entity_in_first_seen_order() {
    let (q, _clock) = queue_at(NOW).await;
    q.send_batch(&[
        fact("a1", "run:1:2:1"),
        fact("b1", "pr:1:5"),
        fact("a2", "run:1:2:1"),
    ])
    .await
    .unwrap();
    let grouped = group_batch(q.claim(10).await.unwrap());
    assert!(grouped.others.is_empty());
    let entities: Vec<(String, Vec<String>)> = grouped
        .entities
        .iter()
        .map(|(k, ms)| {
            (
                k.clone(),
                ms.iter().map(|m| delivery_of(&m.job).to_string()).collect(),
            )
        })
        .collect();
    assert_eq!(
        entities,
        [
            ("run:1:2:1".to_string(), vec!["a1".into(), "a2".into()]),
            ("pr:1:5".to_string(), vec!["b1".into()]),
        ]
    );
}

#[tokio::test]
async fn a_delivery_id_is_recorded_once() {
    let db = memory_db().await;
    assert!(record_delivery(&db, "g-1", NOW).await.unwrap());
    assert!(!record_delivery(&db, "g-1", NOW + 1).await.unwrap());
    forget_delivery(&db, "g-1").await.unwrap();
    assert!(record_delivery(&db, "g-1", NOW + 2).await.unwrap());
}

#[tokio::test]
async fn the_consumer_settles_what_the_handler_says_and_acks_the_rest() {
    let (q, clock) = queue_at(NOW).await;
    let seen: Arc<Mutex<Vec<(String, i64, usize)>>> = Arc::default();
    let log = seen.clone();
    let handler: Handler = Arc::new(move |batch: Batch| {
        let log = log.clone();
        Box::pin(async move {
            let size = batch.messages().len();
            for m in batch.messages() {
                let d = delivery_of(&m.job).to_string();
                log.lock().unwrap().push((d.clone(), m.attempts, size));
                if d == "d0" && m.attempts == 1 {
                    batch.retry(m.id, 60);
                }
            }
            Ok(())
        })
    });
    for i in 0..12 {
        q.send(&fact(&format!("d{i}"), "run:1:2:1")).await.unwrap();
    }
    let consumer = queue::spawn_consumer(q.clone(), handler);
    // Ten go at once, the other two after the batch timeout.
    eventually("first batch", || async { seen.lock().unwrap().len() == 10 }).await;
    assert!(seen.lock().unwrap().iter().all(|(_, _, size)| *size == 10));
    clock.advance(3_000);
    eventually("second batch", || async {
        seen.lock().unwrap().len() == 12
    })
    .await;
    clock.advance(60_000);
    eventually("retried d0", || async { seen.lock().unwrap().len() == 13 }).await;
    assert_eq!(
        seen.lock().unwrap().last().unwrap(),
        &("d0".to_string(), 2, 1)
    );
    eventually("all acked", || async { q.pending().await.unwrap() == 0 }).await;
    consumer.abort();
}

#[tokio::test]
async fn a_failed_handler_retries_its_unsettled_messages_at_once() {
    let (q, _clock) = queue_at(NOW).await;
    let calls: Arc<Mutex<Vec<i64>>> = Arc::default();
    let log = calls.clone();
    let handler: Handler = Arc::new(move |batch: Batch| {
        let log = log.clone();
        Box::pin(async move {
            let m = &batch.messages()[0];
            log.lock().unwrap().push(m.attempts);
            if m.attempts == 1 {
                return Err("boom".into());
            }
            batch.ack(m.id);
            Ok(())
        })
    });
    q.send_batch(
        &(0..10)
            .map(|i| fact(&format!("d{i}"), "e"))
            .collect::<Vec<_>>(),
    )
    .await
    .unwrap();
    let consumer = queue::spawn_consumer(q.clone(), handler);
    eventually("two rounds", || async { calls.lock().unwrap().len() == 2 }).await;
    assert_eq!(*calls.lock().unwrap(), [1, 2]);
    eventually("acked", || async { q.pending().await.unwrap() == 0 }).await;
    consumer.abort();
}

#[tokio::test]
async fn handle_intent_settles_the_combined_result() {
    let (q, _clock) = queue_at(NOW).await;
    let intent_job: Job = serde_json::from_value(serde_json::json!({
        "type": "intent", "deliveryId": "d1", "event": "pull_request", "repo": "o/r",
        "intent": {
            "kind": "incident_handed", "key": "own:x:handed", "to": { "login": "u" },
            "repo": { "id": 1, "fullName": "o/r" }, "by": "v",
            "incident": { "id": 1, "kind": "ci", "scope": "main", "failures": 1, "openedAt": 5 }
        }
    }))
    .unwrap();
    q.send(&intent_job).await.unwrap();
    q.send(&intent_job).await.unwrap();
    let mut msgs = q.claim(10).await.unwrap();
    let second = msgs.pop().unwrap();
    let first = msgs.pop().unwrap();
    let batch = Batch::new(vec![first.clone(), second.clone()]);
    queue::handle_intent(&batch, &first, |_| async {
        Ok(vec![
            SendResult::Sent { status: 200 },
            SendResult::Retry {
                status: 429,
                after: Some(2.0),
            },
        ])
    })
    .await;
    queue::handle_intent(&batch, &second, |_| async { Err(()) }).await;
    assert_eq!(batch.settled(first.id), Some(Settle::Retry { delay_s: 2 }));
    assert_eq!(
        batch.settled(second.id),
        Some(Settle::Retry {
            delay_s: backoff(1)
        })
    );
}
