//! In-process stand-ins for the Cloudflare primitives the Worker relies on: Queues (`queue`), the per-space
//! Durable Objects (`actor`) and Cron Triggers (`scheduler`), all on SQLite so they survive a restart.
use std::future::Future;
use std::pin::Pin;

pub mod actor;
pub mod clock;
pub mod ownership;
pub mod queue;
pub mod scheduler;

/// A boxed, sendable future, for the seams platform code plugs into.
pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// What one send to Discord, Slack or Telegram came to, as `SendResult` in cloud/src/discord/send.ts:14 (Slack's
/// and Telegram's results have the same shape).
#[derive(Debug, Clone, PartialEq)]
pub enum SendResult {
    Sent {
        status: u16,
    },
    /// Try again later: `after` is the platform's wait in seconds when it gave one.
    Retry {
        status: u16,
        after: Option<f64>,
    },
    /// Will never work as it is. Logged, not retried.
    Drop {
        status: u16,
        reason: String,
    },
}
