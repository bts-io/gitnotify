//! Helpers shared by the runtime test targets.
#![allow(dead_code)]
use std::future::Future;
use std::time::Duration;

use sqlx::SqlitePool;

pub const NOW: i64 = 1_790_251_200_000;

pub async fn memory_db() -> SqlitePool {
    gitnotify::db::init("sqlite::memory:").await.unwrap()
}

/// A fresh file database under cargo's per-target temp directory.
pub fn file_url(name: &str) -> (String, std::path::PathBuf) {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("runtime-tests");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{name}-{}.sqlite", std::process::id()));
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    (format!("sqlite://{}", path.display()), path)
}

pub fn remove_file_db(path: &std::path::Path) {
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

/// Polls `check` in real time until it holds, for at most five seconds.
pub async fn eventually<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    for _ in 0..1000 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("timed out waiting for: {what}");
}

/// Lets spawned tasks run for a short real-time moment, to show that something did not happen.
pub async fn settle() {
    tokio::time::sleep(Duration::from_millis(60)).await;
}
