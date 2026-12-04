//! The scheduler that stands in for Cron Triggers (cloud/wrangler.jsonc:87, cloud/src/index.ts:201 to 240).
mod support;

use std::sync::{Arc, Mutex};

use gitnotify::runtime::clock::Clock;
use gitnotify::runtime::scheduler::{Cron, Job, Scheduler, next_fire, purge};
use support::{NOW, eventually, memory_db, settle};

const MIN: i64 = 60_000;
const HOUR: i64 = 60 * MIN;
const DAY: i64 = 24 * HOUR;

#[test]
fn the_crons_are_the_workers() {
    assert_eq!(Cron::Daily.expr(), "17 3 * * *");
    assert_eq!(Cron::QuarterHour.expr(), "*/15 * * * *");
}

#[test]
fn next_fire_is_strictly_after_in_utc() {
    // NOW is 2026-09-24T12:00:00Z.
    assert_eq!(next_fire(Cron::QuarterHour, NOW), NOW + 15 * MIN);
    assert_eq!(next_fire(Cron::QuarterHour, NOW - 1), NOW);
    assert_eq!(next_fire(Cron::QuarterHour, NOW + 7 * MIN), NOW + 15 * MIN);
    let daily = NOW + 15 * HOUR + 17 * MIN;
    assert_eq!(next_fire(Cron::Daily, NOW), daily);
    assert_eq!(next_fire(Cron::Daily, daily - 1), daily);
    assert_eq!(next_fire(Cron::Daily, daily), daily + DAY);
}

#[tokio::test]
async fn jobs_fire_on_the_injected_clock_with_their_scheduled_time() {
    let (clock, manual) = Clock::manual(NOW);
    let fired: Arc<Mutex<Vec<(Cron, i64)>>> = Arc::default();
    let job = |cron: Cron| -> Job {
        let fired = fired.clone();
        Arc::new(move |at| {
            let fired = fired.clone();
            Box::pin(async move { fired.lock().unwrap().push((cron, at)) })
        })
    };
    let handle = Scheduler::new(clock)
        .on(Cron::Daily, job(Cron::Daily))
        .on(Cron::QuarterHour, job(Cron::QuarterHour))
        .on(Cron::QuarterHour, job(Cron::QuarterHour))
        .spawn();
    settle().await;
    manual.advance(15 * MIN - 1);
    settle().await;
    assert!(fired.lock().unwrap().is_empty());
    manual.advance(1);
    eventually("quarter", || async { fired.lock().unwrap().len() == 2 }).await;
    assert!(
        fired
            .lock()
            .unwrap()
            .iter()
            .all(|f| *f == (Cron::QuarterHour, NOW + 15 * MIN))
    );
    // Wake on each quarter hour up to 03:15, then on the daily fire at 03:17.
    for quarter in 2..=61 {
        manual.set(NOW + quarter * 15 * MIN);
        eventually("quarter", || async {
            fired.lock().unwrap().len() == 2 * quarter as usize
        })
        .await;
    }
    manual.set(NOW + 15 * HOUR + 17 * MIN);
    eventually("daily", || async {
        fired.lock().unwrap().iter().any(|f| f.0 == Cron::Daily)
    })
    .await;
    eventually("quarters", || async {
        fired
            .lock()
            .unwrap()
            .iter()
            .filter(|f| f.0 == Cron::QuarterHour)
            .count()
            == 2 + 2 * 60
    })
    .await;
    let daily: Vec<i64> = fired
        .lock()
        .unwrap()
        .iter()
        .filter(|f| f.0 == Cron::Daily)
        .map(|f| f.1)
        .collect();
    assert_eq!(daily, [NOW + 15 * HOUR + 17 * MIN]);
    handle.abort();
}

#[tokio::test]
async fn a_late_wake_skips_missed_quarter_hours_and_resumes_at_the_next_fire() {
    let (clock, manual) = Clock::manual(NOW);
    let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
    let job: Job = Arc::new(move |at| {
        let sent = sent.clone();
        Box::pin(async move { sent.send(at).unwrap() })
    });
    let handle = Scheduler::new(clock).on(Cron::QuarterHour, job).spawn();
    settle().await;
    manual.advance(62 * MIN);
    assert_eq!(received.recv().await, Some(NOW + 15 * MIN));
    settle().await;
    let extra = received.try_recv();
    if extra.is_ok() {
        handle.abort();
    }
    assert!(extra.is_err(), "missed quarter hour fired: {extra:?}");
    manual.set(NOW + 75 * MIN - 1);
    settle().await;
    assert!(received.try_recv().is_err());
    manual.advance(1);
    assert_eq!(received.recv().await, Some(NOW + 75 * MIN));
    handle.abort();
}

#[tokio::test]
async fn purge_forgets_what_the_worker_forgets() {
    let db = memory_db().await;
    let old7 = NOW - 7 * DAY - 1;
    let new7 = NOW - 7 * DAY;
    let old30 = NOW - 30 * DAY - 1;
    let new30 = NOW - 30 * DAY;
    for (id, at) in [("old", old7), ("new", new7)] {
        sqlx::query("INSERT INTO deliveries (id, received_at) VALUES (?, ?)")
            .bind(id)
            .bind(at)
            .execute(&db)
            .await
            .unwrap();
        sqlx::query("INSERT INTO sends (delivery_id, target, sent_at) VALUES (?, 't', ?)")
            .bind(id)
            .bind(at)
            .execute(&db)
            .await
            .unwrap();
    }
    for (key, at) in [("old", old30), ("new", new30)] {
        sqlx::query(
            "INSERT INTO entities (key, repo_id, state, updated_at) VALUES (?, 1, '{}', ?)",
        )
        .bind(key)
        .bind(at)
        .execute(&db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO discord_messages (entity, channel_id, guild_id, message_id, updated_at)
             VALUES (?, 'c', 'g', 'm', ?)",
        )
        .bind(key)
        .bind(at)
        .execute(&db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO merges (sha, repo_id, pr, pr_url, author, merged_at) VALUES (?, 1, 1, 'u', 'a', ?)",
        )
        .bind(key)
        .bind(at)
        .execute(&db)
        .await
        .unwrap();
    }
    for (key, status, at) in [
        ("resolved-old", "resolved", old30),
        ("resolved-new", "resolved", new30),
        ("open-old", "open", old30),
    ] {
        sqlx::query(
            "INSERT INTO incidents (key, repo_id, repo, kind, scope, status, first_run, last_run, failures,
               opened_at, updated_at) VALUES (?, 1, 'o/r', 'ci', 'main', ?, 'r', 'r', 1, 0, ?)",
        )
        .bind(key)
        .bind(status)
        .bind(at)
        .execute(&db)
        .await
        .unwrap();
    }
    for (state, expires) in [("old", NOW - DAY - 1), ("new", NOW - DAY)] {
        sqlx::query(
            "INSERT INTO slack_install_sessions (state, created_at, expires_at) VALUES (?, 0, ?)",
        )
        .bind(state)
        .bind(expires)
        .execute(&db)
        .await
        .unwrap();
    }

    purge(&db, NOW).await.unwrap();

    let keys = |sql: &'static str| {
        let db = db.clone();
        async move {
            sqlx::query_scalar::<_, String>(sql)
                .fetch_all(&db)
                .await
                .unwrap()
        }
    };
    assert_eq!(keys("SELECT id FROM deliveries").await, ["new"]);
    assert_eq!(keys("SELECT delivery_id FROM sends").await, ["new"]);
    assert_eq!(keys("SELECT key FROM entities").await, ["new"]);
    assert_eq!(keys("SELECT entity FROM discord_messages").await, ["new"]);
    assert_eq!(keys("SELECT sha FROM merges").await, ["new"]);
    assert_eq!(
        keys("SELECT key FROM incidents ORDER BY key").await,
        ["open-old", "resolved-new"]
    );
    assert_eq!(
        keys("SELECT state FROM slack_install_sessions").await,
        ["new"]
    );
}
