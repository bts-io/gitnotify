//! Ownership store helpers, ported from cloud/src/shared/ownership.ts with the tests of
//! cloud/tests/unit/discord.test.ts:50 and cloud/tests/integration/shared.test.ts.
mod support;

use gitnotify::runtime::ownership::{
    Ownership, change_incident_owner, incident_by_id, parse_ownership_id,
};
use support::memory_db;

const REPO: i64 = 81001;
const NOW: i64 = 1_794_906_000_000; // Date.UTC(2026, 10, 17, 9)

#[test]
fn button_ids_take_and_give_by_incident_id_nothing_else() {
    assert_eq!(
        parse_ownership_id("own:take:7"),
        Some(Ownership::Take { id: 7 })
    );
    assert_eq!(
        parse_ownership_id("own:give:Arsh1a:7"),
        Some(Ownership::Give {
            to: "Arsh1a".into(),
            id: 7
        })
    );
    for bad in [
        "",
        "own:take:",
        "own:take:x",
        "own:drop:7",
        "own:give::7",
        "own:take:7 ",
        "own:give:a b:7",
    ] {
        assert_eq!(parse_ownership_id(bad), None, "{bad:?}");
    }
    // The bounds of the patterns.
    assert_eq!(
        parse_ownership_id("own:take:999999999999"),
        Some(Ownership::Take {
            id: 999_999_999_999
        })
    );
    assert_eq!(parse_ownership_id("own:take:1234567890123"), None);
    assert_eq!(parse_ownership_id("own:take:7\n"), None);
    assert_eq!(parse_ownership_id("own:take:٧"), None);
    let login = "a".repeat(39);
    assert_eq!(
        parse_ownership_id(&format!("own:give:{login}:1")),
        Some(Ownership::Give { to: login, id: 1 })
    );
    assert_eq!(
        parse_ownership_id(&format!("own:give:{}:1", "a".repeat(40))),
        None
    );
}

#[tokio::test]
async fn takes_and_hands_ownership_and_refuses_a_resolved_incident() {
    let db = memory_db().await;
    sqlx::query(
        "INSERT INTO incidents (key, repo_id, repo, kind, scope, status, owner, pr, pr_url,
           first_run, last_run, failures, opened_at, updated_at)
         VALUES ('shared-ownership', ?, 'o/shared', 'ci', 'main', 'open', 'old-owner', 42,
           'https://github.com/o/shared/pull/42', ?, ?, 2, ?, ?)",
    )
    .bind(REPO)
    .bind(format!("run:{REPO}:1:1"))
    .bind(format!("run:{REPO}:2:1"))
    .bind(NOW - 1000)
    .bind(NOW)
    .execute(&db)
    .await
    .unwrap();
    let id: i64 = sqlx::query_scalar("SELECT id FROM incidents WHERE key = 'shared-ownership'")
        .fetch_one(&db)
        .await
        .unwrap();

    let row = incident_by_id(&db, id).await.unwrap().unwrap();
    assert_eq!(row.id, id);
    assert_eq!(row.owner.as_deref(), Some("old-owner"));
    assert_eq!(row.pr, Some(42));
    assert_eq!(row.first_run, format!("run:{REPO}:1:1"));
    assert!(incident_by_id(&db, -1).await.unwrap().is_none());

    let fresh = change_incident_owner(&db, &row, "reader", NOW)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fresh.owner.as_deref(), Some("reader"));
    assert_eq!(fresh.id, row.id);
    let (owner, updated): (String, i64) =
        sqlx::query_as("SELECT owner, updated_at FROM incidents WHERE id = ?")
            .bind(id)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!((owner.as_str(), updated), ("reader", NOW));

    let next = change_incident_owner(&db, &row, "next-owner", NOW + 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(next.owner.as_deref(), Some("next-owner"));

    sqlx::query("UPDATE incidents SET status = 'resolved' WHERE id = ?")
        .bind(id)
        .execute(&db)
        .await
        .unwrap();
    assert!(
        change_incident_owner(&db, &row, "too-late", NOW + 2)
            .await
            .unwrap()
            .is_none()
    );
    let (owner, status): (String, String) =
        sqlx::query_as("SELECT owner, status FROM incidents WHERE id = ?")
            .bind(id)
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(
        (owner.as_str(), status.as_str()),
        ("next-owner", "resolved")
    );
}
