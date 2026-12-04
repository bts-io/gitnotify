use gitnotify::core::github::events::*;
use serde_json::{Value, json};

fn fixtures() -> Vec<Value> {
    serde_json::from_str(include_str!("fixtures/github.json")).unwrap()
}

#[test]
fn every_github_fixture_parses() {
    for fixture in fixtures() {
        let payload = &fixture["payload"];
        let repository = repository_of(&serde_json::to_vec(payload).unwrap()).unwrap();
        assert_eq!(
            repository.repository.id,
            payload["repository"]["id"].as_f64().unwrap()
        );
        assert_eq!(
            repository.repository.full_name,
            payload["repository"]["full_name"].as_str().unwrap()
        );
        assert_eq!(
            normalize(serde_json::to_value(repository.installation).unwrap()),
            normalize(payload["installation"].clone())
        );
        assert!(
            parse_event(
                fixture["name"].as_str().unwrap(),
                &serde_json::to_vec(&fixture["payload"]).unwrap()
            )
            .is_ok()
        );
    }
}

// Port of core-route.test.ts: unhandled events and unparseable payloads are ignored.
#[test]
fn unhandled_events_and_unparseable_payloads_are_ignored() {
    let payload = &fixtures()[0]["payload"];
    assert_eq!(
        parse_event("issues", &serde_json::to_vec(payload).unwrap()),
        Err(IgnoreReason::Unhandled)
    );
    assert_eq!(parse_event("pull_request", &serde_json::to_vec(&json!({
        "repository": { "id": 1234567890_u64, "full_name": "Northwind-Co-Software/shipyard" }
    })).unwrap()), Err(IgnoreReason::Unparsed));
    assert_eq!(
        parse_event("pull_request", br#""nonsense""#),
        Err(IgnoreReason::Unparsed)
    );
    assert_eq!(
        parse_event("pull_request", b"{"),
        Err(IgnoreReason::Unparsed)
    );
    assert_eq!(parse_event("issues", b"null"), Err(IgnoreReason::Unhandled));
}

#[test]
fn field_validation_and_stripping_match_zod() {
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("fixtures/github-parse-cases.json")).unwrap();
    for case in cases {
        let bytes = serde_json::to_vec(&case["payload"]).unwrap();
        let repository = repository_of(&bytes);
        let result = repository
            .as_ref()
            .ok_or(IgnoreReason::Unparsed)
            .and_then(|_| parse_event(case["name"].as_str().unwrap(), &bytes));
        if case["expected"].is_null() {
            assert_eq!(result, Err(IgnoreReason::Unparsed), "{}", case["label"]);
        } else {
            let parsed = result.unwrap_or_else(|e| panic!("{}: {e:?}", case["label"]));
            let event = match parsed {
                Event::PullRequest(e) => serde_json::to_value(e),
                Event::PullRequestReview(e) => serde_json::to_value(e),
                Event::WorkflowRun(e) => serde_json::to_value(e),
                Event::WorkflowJob(e) => serde_json::to_value(e),
            }
            .unwrap();
            assert_eq!(
                normalize(json!({"repository": repository.unwrap(), "event": event})),
                normalize(expected_repository(case["expected"].clone())),
                "{}",
                case["label"]
            );
        }
    }
}

// JSON numbers have one numeric type in JavaScript.
fn normalize(value: Value) -> Value {
    match value {
        Value::Number(n) => json!(n.as_f64().unwrap()),
        Value::Array(a) => Value::Array(a.into_iter().map(normalize).collect()),
        Value::Object(o) => Value::Object(o.into_iter().map(|(k, v)| (k, normalize(v))).collect()),
        other => other,
    }
}

// repositoryOf omits absent, null and zero installation ids after schema validation.
fn expected_repository(mut expected: Value) -> Value {
    let installation = &expected["repository"]["installation"];
    if installation.is_null() || installation["id"].as_f64() == Some(0.0) {
        expected["repository"]
            .as_object_mut()
            .unwrap()
            .remove("installation");
    }
    expected
}

#[test]
fn repository_extraction_matches_worker() {
    let base = json!({"repository": {"id": 42, "full_name": "owner/repo"}});
    for installation in [
        None,
        Some(Value::Null),
        Some(json!({"id": 0})),
        Some(json!({"id": -0.0})),
    ] {
        let mut payload = base.clone();
        if let Some(value) = installation {
            payload["installation"] = value;
        }
        let repo = repository_of(&serde_json::to_vec(&payload).unwrap()).unwrap();
        assert_eq!(repo.repository.id, 42.0);
        assert_eq!(repo.repository.full_name, "owner/repo");
        assert_eq!(repo.installation, Field::Missing);
    }
    for id in [123.0, -1.0] {
        let mut payload = base.clone();
        payload["installation"] = json!({"id": id});
        assert_eq!(
            repository_of(&serde_json::to_vec(&payload).unwrap())
                .unwrap()
                .installation,
            Field::Value(Installation { id })
        );
    }
    for payload in [
        json!(null),
        json!("nonsense"),
        json!({}),
        json!({"repository": {"id": "42", "full_name": "owner/repo"}}),
        json!({"repository": {"id": 42}}),
    ] {
        assert!(repository_of(&serde_json::to_vec(&payload).unwrap()).is_none());
    }
    assert!(repository_of(b"{").is_none());
    for installation in [json!({}), json!({"id": "123"})] {
        let mut payload = base.clone();
        payload["installation"] = installation;
        assert!(repository_of(&serde_json::to_vec(&payload).unwrap()).is_none());
    }
}

#[test]
fn repository_is_available_before_ignored_event_parsing() {
    let bytes =
        serde_json::to_vec(&json!({"repository": {"id": 42, "full_name": "owner/repo"}})).unwrap();
    let repository = repository_of(&bytes).unwrap();
    // An untracked repository can return here without parsing the event shape.
    assert_eq!(repository.repository.id, 42.0);
    assert_eq!(parse_event("issues", &bytes), Err(IgnoreReason::Unhandled));
    assert_eq!(
        parse_event("pull_request", &bytes),
        Err(IgnoreReason::Unparsed)
    );
    assert_eq!(repository.repository.full_name, "owner/repo");
}
