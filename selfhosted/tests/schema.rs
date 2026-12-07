use std::process::Command;

use sqlx::{Connection, SqliteConnection};

#[tokio::test]
async fn initial_schema_matches_d1_snapshot() {
    let mut db = SqliteConnection::connect("sqlite::memory:").await.unwrap();
    // The migrations that mirror D1; 0002_runtime.sql holds self-hosted runtime tables only.
    for sql in [
        include_str!("../migrations/0001_initial.sql"),
        include_str!("../migrations/0003_ops.sql"),
    ] {
        sqlx::raw_sql(sql).execute(&mut db).await.unwrap();
    }
    let lines: Vec<String> = sqlx::query_scalar(include_str!("schema-query.sql"))
        .fetch_all(&mut db)
        .await
        .unwrap();
    assert_eq!(
        format!("{}\n", lines.join("\n")),
        include_str!("schema.snapshot")
    );
}

#[test]
fn current_d1_migrations_match_snapshot() {
    if !std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../cloud/migrations")).exists() {
        eprintln!("Skipping D1 schema comparison because cloud/migrations is absent");
        return;
    }
    let output = Command::new("bash")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/scripts/schema-snapshot.sh"
        ))
        .output()
        .expect("schema snapshot requires bash and sqlite3");
    assert!(
        output.status.success(),
        "snapshot failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        include_str!("schema.snapshot"),
        "D1 schema changed. Port the migration and regenerate the snapshot"
    );
}
