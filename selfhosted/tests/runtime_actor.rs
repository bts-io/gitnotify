//! Per-space actors that stand in for GuildDO, SlackWorkspaceDO and TelegramGroupDO.
mod support;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use gitnotify::runtime::SendResult;
use gitnotify::runtime::actor::{
    Actors, CardTarget, DeliverCard, DeliverError, Deliverers, IDLE_MS, Platform,
};
use gitnotify::runtime::clock::{Clock, ManualClock};
use sqlx::SqlitePool;
use support::{NOW, eventually, file_url, memory_db, remove_file_db, settle};
use tokio::sync::Semaphore;

type Call = (Platform, String, String, i64);
type Script = VecDeque<Result<SendResult, DeliverError>>;
type Gate = Option<(String, Arc<Semaphore>)>;

/// A fake deliverer: records each call, answers from a script (default sent), and can be held on a gate.
#[derive(Clone, Default)]
struct Fake {
    calls: Arc<Mutex<Vec<Call>>>,
    script: Arc<Mutex<Script>>,
    gate: Arc<Mutex<Gate>>,
    in_flight: Arc<Mutex<(usize, usize)>>,
}

impl Fake {
    fn deliver(&self) -> DeliverCard {
        let me = self.clone();
        Arc::new(move |t: CardTarget| {
            let me = me.clone();
            Box::pin(async move {
                {
                    let mut f = me.in_flight.lock().unwrap();
                    f.0 += 1;
                    f.1 = f.1.max(f.0);
                }
                me.calls.lock().unwrap().push((
                    t.platform,
                    t.space.clone(),
                    t.entity.clone(),
                    t.repo_id,
                ));
                let gate = me.gate.lock().unwrap().clone();
                if let Some((space, sem)) = gate
                    && space == t.space
                {
                    sem.acquire().await.unwrap().forget();
                }
                me.in_flight.lock().unwrap().0 -= 1;
                me.script
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or(Ok(SendResult::Sent { status: 200 }))
            })
        })
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    fn entities(&self) -> Vec<String> {
        self.calls().into_iter().map(|c| c.2).collect()
    }

    fn answer(&self, r: Result<SendResult, DeliverError>) {
        self.script.lock().unwrap().push_back(r);
    }

    /// Holds deliveries to `space` until `release` is called.
    fn hold(&self, space: &str) -> Arc<Semaphore> {
        let sem = Arc::new(Semaphore::new(0));
        *self.gate.lock().unwrap() = Some((space.to_string(), sem.clone()));
        sem
    }
}

fn actors(db: SqlitePool, clock: Clock, fake: &Fake) -> Actors {
    Actors::new(
        db,
        clock,
        Deliverers {
            discord: fake.deliver(),
            slack: fake.deliver(),
            telegram: fake.deliver(),
        },
    )
}

async fn setup() -> (Actors, ManualClock, Fake, SqlitePool) {
    let db = memory_db().await;
    let (clock, manual) = Clock::manual(NOW);
    let fake = Fake::default();
    (actors(db.clone(), clock, &fake), manual, fake, db)
}

async fn marks(db: &SqlitePool) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM runtime_marks")
        .fetch_one(db)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_burst_is_folded_into_one_delivery_per_entity_after_the_debounce() {
    let (a, clock, fake, db) = setup().await;
    a.sync(Platform::Discord, "g1", "run:1:2:1", 1)
        .await
        .unwrap();
    a.sync(Platform::Discord, "g1", "pr:1:5", 1).await.unwrap();
    a.sync(Platform::Discord, "g1", "run:1:2:1", 1)
        .await
        .unwrap();
    clock.advance(999);
    settle().await;
    assert!(fake.calls().is_empty());
    clock.advance(1);
    eventually("delivered", || async { fake.calls().len() == 2 }).await;
    // Key order, as DO storage lists `p:<entity>`.
    assert_eq!(
        fake.calls(),
        [
            (Platform::Discord, "g1".into(), "pr:1:5".into(), 1),
            (Platform::Discord, "g1".into(), "run:1:2:1".into(), 1),
        ]
    );
    eventually("marks cleared", || async { marks(&db).await == 0 }).await;
    let alarm: Option<i64> = sqlx::query_scalar("SELECT alarm_at FROM runtime_spaces")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(alarm, None);
    clock.advance(10_000);
    settle().await;
    assert_eq!(fake.calls().len(), 2);
}

#[tokio::test]
async fn slack_debounces_one_second_and_telegram_three() {
    let (a, clock, fake, _db) = setup().await;
    a.sync(Platform::Slack, "T1", "pr:1:5", 1).await.unwrap();
    a.sync(Platform::Telegram, "-100", "pr:1:5", 1)
        .await
        .unwrap();
    clock.advance(1_000);
    eventually("slack", || async { fake.calls().len() == 1 }).await;
    assert_eq!(fake.calls()[0].0, Platform::Slack);
    clock.advance(1_999);
    settle().await;
    assert_eq!(fake.calls().len(), 1);
    clock.advance(1);
    eventually("telegram", || async { fake.calls().len() == 2 }).await;
    assert_eq!(fake.calls()[1].0, Platform::Telegram);
    assert_eq!(fake.calls()[1].1, "-100");
}

#[tokio::test]
async fn a_retry_stops_the_round_and_resumes_after_the_wait() {
    let (a, clock, fake, db) = setup().await;
    fake.answer(Ok(SendResult::Retry {
        status: 429,
        after: Some(6.2),
    }));
    a.sync(Platform::Discord, "g1", "a", 1).await.unwrap();
    a.sync(Platform::Discord, "g1", "b", 1).await.unwrap();
    clock.advance(1_000);
    eventually("first try", || async { fake.calls().len() == 1 }).await;
    // ceil(6.2 s * 1000) ms.
    clock.advance(6_199);
    settle().await;
    assert_eq!(fake.entities(), ["a"]);
    clock.advance(1);
    eventually("resumed", || async { fake.calls().len() == 3 }).await;
    assert_eq!(fake.entities(), ["a", "a", "b"]);
    eventually("marks cleared", || async { marks(&db).await == 0 }).await;
}

#[tokio::test]
async fn a_retry_without_a_wait_resumes_after_thirty_seconds_and_an_error_too() {
    let (a, clock, fake, _db) = setup().await;
    fake.answer(Ok(SendResult::Retry {
        status: 500,
        after: None,
    }));
    fake.answer(Err(DeliverError));
    a.sync(Platform::Slack, "T1", "a", 1).await.unwrap();
    clock.advance(1_000);
    eventually("first", || async { fake.calls().len() == 1 }).await;
    clock.advance(29_999);
    settle().await;
    assert_eq!(fake.calls().len(), 1);
    clock.advance(1);
    eventually("second", || async { fake.calls().len() == 2 }).await;
    clock.advance(29_999);
    settle().await;
    assert_eq!(fake.calls().len(), 2);
    clock.advance(1);
    eventually("third", || async { fake.calls().len() == 3 }).await;
}

#[tokio::test]
async fn a_change_during_delivery_keeps_the_mark_for_the_next_alarm() {
    let (a, clock, fake, db) = setup().await;
    let gate = fake.hold("g1");
    a.sync(Platform::Discord, "g1", "a", 1).await.unwrap();
    clock.advance(1_000);
    eventually("delivering", || async { fake.calls().len() == 1 }).await;
    // Arrives while the card is being sent: never waits on the delivery.
    a.sync(Platform::Discord, "g1", "a", 1).await.unwrap();
    gate.add_permits(10);
    settle().await;
    assert_eq!(marks(&db).await, 1);
    clock.advance(1_000);
    eventually("delivered again", || async { fake.calls().len() == 2 }).await;
    eventually("marks cleared", || async { marks(&db).await == 0 }).await;
}

#[tokio::test]
async fn one_space_delivers_serially_and_never_holds_up_another() {
    let (a, clock, fake, db) = setup().await;
    let gate = fake.hold("g1");
    for e in ["a", "b", "c"] {
        a.sync(Platform::Discord, "g1", e, 1).await.unwrap();
    }
    a.sync(Platform::Discord, "g2", "a", 1).await.unwrap();
    clock.advance(1_000);
    eventually("g2 delivered while g1 is held", || async {
        fake.calls().iter().any(|c| c.1 == "g2")
    })
    .await;
    assert_eq!(fake.calls().iter().filter(|c| c.1 == "g1").count(), 1);
    gate.add_permits(10);
    eventually("g1 done", || async { marks(&db).await == 0 }).await;
    let g1: Vec<String> = fake
        .calls()
        .into_iter()
        .filter(|c| c.1 == "g1")
        .map(|c| c.2)
        .collect();
    assert_eq!(g1, ["a", "b", "c"]);
    // Two spaces at most at once, never two in one space.
    assert_eq!(fake.in_flight.lock().unwrap().1, 2);
}

#[tokio::test]
async fn pending_marks_survive_a_restart() {
    let (url, path) = file_url("actor-restart");
    let (clock, manual) = Clock::manual(NOW);
    let fake = Fake::default();
    {
        let db = gitnotify::db::init(&url).await.unwrap();
        let a = actors(db.clone(), clock.clone(), &fake);
        a.sync(Platform::Telegram, "-100", "a", 7).await.unwrap();
        a.sync(Platform::Discord, "g1", "b", 7).await.unwrap();
        a.shutdown().await;
        db.close().await;
    }
    manual.advance(5_000);
    settle().await;
    assert!(fake.calls().is_empty());
    let db = gitnotify::db::init(&url).await.unwrap();
    let a = actors(db.clone(), clock, &fake);
    a.resume().await.unwrap();
    eventually("both delivered", || async { fake.calls().len() == 2 }).await;
    let mut got = fake.calls();
    got.sort();
    assert_eq!(
        got,
        [
            (Platform::Discord, "g1".into(), "b".into(), 7),
            (Platform::Telegram, "-100".into(), "a".into(), 7),
        ]
    );
    a.shutdown().await;
    db.close().await;
    remove_file_db(&path);
}

#[tokio::test]
async fn a_telegram_card_retry_holds_the_group_for_notify_too() {
    let (a, clock, fake, _db) = setup().await;
    fake.answer(Ok(SendResult::Retry {
        status: 429,
        after: Some(7.0),
    }));
    a.sync(Platform::Telegram, "-100", "a", 1).await.unwrap();
    clock.advance(3_000);
    eventually("card tried", || async { fake.calls().len() == 1 }).await;
    clock.advance(2_500);
    let sent = Arc::new(Mutex::new(0));
    let s = sent.clone();
    let held = a
        .telegram_notify("-100", || async move {
            *s.lock().unwrap() += 1;
            SendResult::Sent { status: 200 }
        })
        .await
        .unwrap();
    assert_eq!(
        held,
        SendResult::Retry {
            status: 429,
            after: Some(5.0)
        }
    );
    assert_eq!(*sent.lock().unwrap(), 0);
    // Another group is not held.
    let other = a
        .telegram_notify("-200", || async { SendResult::Sent { status: 200 } })
        .await
        .unwrap();
    assert_eq!(other, SendResult::Sent { status: 200 });
    clock.advance(4_500);
    eventually("card resumed", || async { fake.calls().len() == 2 }).await;
    let s = sent.clone();
    let ok = a
        .telegram_notify("-100", || async move {
            *s.lock().unwrap() += 1;
            SendResult::Sent { status: 200 }
        })
        .await
        .unwrap();
    assert_eq!(ok, SendResult::Sent { status: 200 });
    assert_eq!(*sent.lock().unwrap(), 1);
}

#[tokio::test]
async fn a_notify_429_moves_the_next_card_alarm_to_the_end_of_the_hold() {
    let (a, clock, fake, db) = setup().await;
    let r = a
        .telegram_notify("-100", || async {
            SendResult::Retry {
                status: 429,
                after: Some(10.0),
            }
        })
        .await
        .unwrap();
    assert_eq!(
        r,
        SendResult::Retry {
            status: 429,
            after: Some(10.0)
        }
    );
    let hold: Option<i64> =
        sqlx::query_scalar("SELECT hold_until FROM runtime_spaces WHERE space = '-100'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(hold, Some(NOW + 10_000));
    a.sync(Platform::Telegram, "-100", "a", 1).await.unwrap();
    clock.advance(3_000);
    settle().await;
    assert!(fake.calls().is_empty());
    clock.advance(6_999);
    settle().await;
    assert!(fake.calls().is_empty());
    clock.advance(1);
    eventually("delivered after the hold", || async {
        fake.calls().len() == 1
    })
    .await;
    // A 5xx retry from notify does not hold the group.
    let r = a
        .telegram_notify("-100", || async {
            SendResult::Retry {
                status: 502,
                after: Some(30.0),
            }
        })
        .await
        .unwrap();
    assert_eq!(
        r,
        SendResult::Retry {
            status: 502,
            after: Some(30.0)
        }
    );
    let ok = a
        .telegram_notify("-100", || async { SendResult::Sent { status: 200 } })
        .await
        .unwrap();
    assert_eq!(ok, SendResult::Sent { status: 200 });
}

#[tokio::test]
async fn an_idle_space_stops_and_starts_again_on_demand() {
    let (a, clock, fake, _db) = setup().await;
    a.sync(Platform::Slack, "T1", "a", 1).await.unwrap();
    assert!(a.is_running(Platform::Slack, "T1").await);
    clock.advance(1_000);
    eventually("delivered", || async { fake.calls().len() == 1 }).await;
    settle().await;
    clock.advance(IDLE_MS);
    eventually("stopped", || async {
        !a.is_running(Platform::Slack, "T1").await
    })
    .await;
    a.sync(Platform::Slack, "T1", "b", 1).await.unwrap();
    assert!(a.is_running(Platform::Slack, "T1").await);
    clock.advance(1_000);
    eventually("delivered again", || async { fake.calls().len() == 2 }).await;
}
