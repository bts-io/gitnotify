//! Self-hosted GitNotify: the same core and integrations as the Cloudflare Worker in `cloud/`,
//! in one process with SQLite. Behaviour is held to the Worker's by the shared golden fixtures.

pub mod config;
pub mod core;
pub mod crypto;
pub mod db;
pub mod discord;
pub mod github;
pub mod ingest;
pub mod runtime;
pub mod server;
pub mod shared;
pub mod slack;
pub mod telegram;
pub mod verify;

/// The version reported by the binary and `/health`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    #[test]
    fn version_is_set() {
        assert!(!super::VERSION.is_empty());
    }
}
