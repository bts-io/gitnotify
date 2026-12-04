//! The runtime's clock: the system clock, or a manual one that tests move by hand.
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::sync::watch;

#[derive(Clone, Debug)]
pub enum Clock {
    System,
    Manual(ManualClock),
}

/// A clock that stands still until `advance` or `set`. Sleepers wake when it passes their time.
#[derive(Clone, Debug)]
pub struct ManualClock {
    now: Arc<watch::Sender<i64>>,
}

impl ManualClock {
    pub fn now(&self) -> i64 {
        *self.now.borrow()
    }

    pub fn advance(&self, ms: i64) {
        self.now.send_modify(|now| *now += ms);
    }

    pub fn set(&self, ms: i64) {
        self.now.send_replace(ms);
    }
}

impl Clock {
    /// A manual clock at `start` (ms since the epoch), and the handle that moves it.
    pub fn manual(start: i64) -> (Clock, ManualClock) {
        let manual = ManualClock {
            now: Arc::new(watch::channel(start).0),
        };
        (Clock::Manual(manual.clone()), manual)
    }

    /// Milliseconds since the Unix epoch, as `Date.now()`.
    pub fn now_ms(&self) -> i64 {
        match self {
            Clock::System => SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0),
            Clock::Manual(m) => m.now(),
        }
    }

    /// Returns once the clock reads `at` or later.
    pub async fn sleep_until(&self, at: i64) {
        match self {
            Clock::System => loop {
                let left = at - self.now_ms();
                if left <= 0 {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(left as u64)).await;
            },
            Clock::Manual(m) => {
                let mut rx = m.now.subscribe();
                while *rx.borrow_and_update() < at {
                    if rx.changed().await.is_err() {
                        // The clock is gone: nothing will ever move it again.
                        std::future::pending::<()>().await;
                    }
                }
            }
        }
    }
}
