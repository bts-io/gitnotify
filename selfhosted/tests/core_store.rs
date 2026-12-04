use gitnotify::core::incidents::record_merge;
use gitnotify::core::installations::{
    AccessChange, Revoked, on_authorization_event, on_installation_event,
};
use gitnotify::core::pr::{PrState, PrStatus};
use gitnotify::core::store::{
    EntityState, load_entity, load_repo_settings, note_repo, save_entity, track_repo,
};
use gitnotify::core::types::{RepoRef, RepoSettings, pr_entity};
use serde_json::{Value, json};

fn pr_state() -> PrState {
    let case: Value =
        serde_json::from_str(include_str!("golden/core/apply-pr-review-flow.json")).unwrap();
    serde_json::from_value(case["output"]["state"].clone()).unwrap()
}

#[tokio::test]
async fn a_save_on_a_stale_version_is_refused() {
    let db = gitnotify::db::init("sqlite::memory:").await.unwrap();
    let pr = pr_state();
    let key = pr_entity(pr.pr.repo_id, pr.pr.number);
    let repo_id = pr.pr.repo_id;
    let state = EntityState::Pr(pr);
    assert!(
        save_entity(&db, &key, repo_id, &state, None, 1)
            .await
            .unwrap()
    );
    assert!(
        !save_entity(&db, &key, repo_id, &state, None, 1)
            .await
            .unwrap()
    );
    let loaded = load_entity(&db, &key).await.unwrap().unwrap();
    assert_eq!(loaded.version, 1);
    assert_eq!(loaded.state, state);
    assert!(
        save_entity(&db, &key, repo_id, &state, Some(1), 2)
            .await
            .unwrap()
    );
    assert!(
        !save_entity(&db, &key, repo_id, &state, Some(1), 2)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn track_repo_keeps_settings_not_given() {
    let db = gitnotify::db::init("sqlite::memory:").await.unwrap();
    let settings: RepoSettings = serde_json::from_value(json!({
        "repoId": 7,
        "fullName": "o/r",
        "ciPath": ".github/workflows/ci.yml",
        "sites": {"staging": "https://s", "production": "https://p"}
    }))
    .unwrap();
    track_repo(&db, &settings, 1).await.unwrap();
    let renamed: RepoSettings = serde_json::from_value(json!({
        "repoId": 7, "fullName": "o/renamed"
    }))
    .unwrap();
    track_repo(&db, &renamed, 2).await.unwrap();
    let loaded = load_repo_settings(&db, 7).await.unwrap().unwrap();
    assert_eq!(loaded.full_name, "o/renamed");
    assert_eq!(loaded.ci_path.as_deref(), Some(".github/workflows/ci.yml"));
    let sites = loaded.sites.unwrap();
    assert_eq!(
        sites.iter().map(|(key, _)| key).collect::<Vec<_>>(),
        ["staging", "production"]
    );
    assert_eq!(sites.get("staging").map(String::as_str), Some("https://s"));
    assert_eq!(
        sites.get("production").map(String::as_str),
        Some("https://p")
    );
    assert_eq!(load_repo_settings(&db, 8).await.unwrap(), None);
}

#[tokio::test]
async fn note_repo_keeps_the_installation() {
    let db = gitnotify::db::init("sqlite::memory:").await.unwrap();
    let repo = RepoRef {
        id: 7,
        full_name: "o/r".into(),
        installation_id: Some(42),
    };
    note_repo(&db, &repo, 1).await.unwrap();
    note_repo(
        &db,
        &RepoRef {
            full_name: "o/renamed".into(),
            installation_id: None,
            ..repo
        },
        2,
    )
    .await
    .unwrap();
    let row: (String, i64) =
        sqlx::query_as("SELECT full_name, installation_id FROM repos WHERE repo_id = 7")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(row, ("o/renamed".into(), 42));
}

#[tokio::test]
async fn record_merge_is_idempotent() {
    let db = gitnotify::db::init("sqlite::memory:").await.unwrap();
    let mut state = pr_state();
    state.pr.status = Some(PrStatus::Merged);
    state.pr.merge_sha = Some("abc".into());
    state.pr.merged_by = Some("first".into());
    record_merge(&db, &state, 1).await.unwrap();
    state.pr.merged_by = Some("second".into());
    record_merge(&db, &state, 2).await.unwrap();
    let rows: Vec<(String, Option<String>)> = sqlx::query_as("SELECT sha, merger FROM merges")
        .fetch_all(&db)
        .await
        .unwrap();
    assert_eq!(rows, [("abc".into(), Some("first".into()))]);
    state.pr.status = Some(PrStatus::Open);
    state.pr.merge_sha = Some("unmerged".into());
    record_merge(&db, &state, 3).await.unwrap();
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM merges")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn installation_lifecycle() {
    let db = gitnotify::db::init("sqlite::memory:").await.unwrap();
    for id in [1, 2] {
        note_repo(
            &db,
            &RepoRef {
                id,
                full_name: format!("o/r{id}"),
                installation_id: Some(42),
            },
            1,
        )
        .await
        .unwrap();
    }
    for (action, status, expected) in [
        (
            "created",
            "active",
            AccessChange::None {
                installation_id: Some(42),
            },
        ),
        (
            "suspend",
            "suspended",
            AccessChange::Suspended {
                installation_id: 42,
                repo_ids: vec![1, 2],
            },
        ),
        (
            "unsuspend",
            "active",
            AccessChange::Unsuspended {
                installation_id: 42,
                repo_ids: vec![1, 2],
            },
        ),
        (
            "deleted",
            "deleted",
            AccessChange::Removed {
                installation_id: 42,
                repo_ids: vec![1, 2],
            },
        ),
    ] {
        let payload =
            serde_json::to_vec(&json!({"action": action, "installation": {"id": 42}})).unwrap();
        assert_eq!(
            on_installation_event(&db, "installation", &payload, 2)
                .await
                .unwrap(),
            expected
        );
        let stored: String =
            sqlx::query_scalar("SELECT status FROM installations WHERE installation_id = 42")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(stored, status);
    }
    let payload = serde_json::to_vec(&json!({
        "action": "removed", "installation": {"id": 42},
        "repositories_removed": [{"id": 5, "full_name": "o/x"}]
    }))
    .unwrap();
    assert_eq!(
        on_installation_event(&db, "installation_repositories", &payload, 3)
            .await
            .unwrap(),
        AccessChange::Removed {
            installation_id: 42,
            repo_ids: vec![5]
        }
    );
    assert_eq!(
        on_installation_event(&db, "installation", b"{}", 4)
            .await
            .unwrap(),
        AccessChange::None {
            installation_id: None
        }
    );
    assert_eq!(
        on_installation_event(
            &db,
            "installation",
            br#"{"action":"renamed","installation":{"id":42}}"#,
            5
        )
        .await
        .unwrap(),
        AccessChange::None {
            installation_id: Some(42)
        }
    );
}

#[tokio::test]
async fn authorization_revoked() {
    let _db = gitnotify::db::init("sqlite::memory:").await.unwrap();
    assert_eq!(
        on_authorization_event(br#"{"action":"revoked","sender":{"id":9,"login":"u"}}"#),
        Some(Revoked {
            github_user_id: 9,
            login: "u".into()
        })
    );
    assert_eq!(
        on_authorization_event(br#"{"action":"created","sender":{"id":9,"login":"u"}}"#),
        None
    );
    assert_eq!(on_authorization_event(br#"{"action":"revoked"}"#), None);
}
