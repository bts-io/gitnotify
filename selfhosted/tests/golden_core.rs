//! Golden runner for every `core.*` case in `tests/golden/core/`, as `tests/golden/README.md` describes. One test
//! per kind, so a build part can run its own kinds: `cargo test --test golden_core core_route`. Set
//! `GOLDEN_CASE=<substring>` to run only the cases whose name contains it.

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use gitnotify::core::digest::{DigestInput, build_digest};
use gitnotify::core::incidents::{IncidentRow, on_run_completed};
use gitnotify::core::pr::{PrFact, PrState, apply_pr_fact, pr_phase};
use gitnotify::core::route::route;
use gitnotify::core::run::{RunFact, RunIds, RunState, apply_run_fact, run_visible};
use gitnotify::core::types::RepoSettings;
use gitnotify::shared::ownership::ownership_follow_ups;
use serde_json::{Map, Value, json};
use sqlx::sqlite::SqliteRow;
use sqlx::{Column, Row, SqlitePool, TypeInfo, ValueRef};

/// The fixed clock every case runs under (2026-09-24T12:00:00Z).
const NOW: i64 = 1_790_251_200_000;

/// How many cases each kind has today. A changed count means the export changed: update it with the cases.
const COUNTS: [(&str, usize); 5] = [
    ("core.route", 35),
    ("core.apply", 18),
    ("core.incident", 13),
    ("core.ownership", 3),
    ("core.digest", 4),
];

struct Case {
    name: String,
    input: Value,
    output: Value,
}

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/core")
}

/// Every case file of the core area, by kind, sorted by name.
fn all_cases() -> BTreeMap<String, Vec<Case>> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(golden_dir())
        .expect("tests/golden/core exists")
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();
    let mut by_kind: BTreeMap<String, Vec<Case>> = BTreeMap::new();
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        let mut case: Value = serde_json::from_str(&text).unwrap();
        let name = case["name"].as_str().unwrap().to_string();
        let stem = file.file_stem().unwrap().to_str().unwrap();
        assert_eq!(name, format!("core/{stem}"), "a case's name is its path");
        let kind = case["kind"].as_str().unwrap().to_string();
        by_kind.entry(kind).or_default().push(Case {
            name,
            input: case["input"].take(),
            output: case["output"].take(),
        });
    }
    by_kind
}

/// The cases of one kind, after the `GOLDEN_CASE` filter. The full count is checked when no filter is set.
fn cases(kind: &str) -> Vec<Case> {
    let mut all = all_cases();
    let cases = all.remove(kind).unwrap_or_default();
    let filter = std::env::var("GOLDEN_CASE").ok();
    match filter {
        Some(f) => cases.into_iter().filter(|c| c.name.contains(&f)).collect(),
        None => {
            let want = COUNTS.iter().find(|(k, _)| *k == kind).unwrap().1;
            assert_eq!(cases.len(), want, "{kind}: case count");
            cases
        }
    }
}

/// Structural comparison as the README says: objects by member set, arrays in order, and the member order of
/// every `reviewers` object as well.
fn compare(expected: &Value, actual: &Value, path: &str) -> Result<(), String> {
    match (expected, actual) {
        (Value::Object(e), Value::Object(a)) => {
            let ek: Vec<&String> = e.keys().collect();
            let ak: Vec<&String> = a.keys().collect();
            let mut es = ek.clone();
            let mut as_ = ak.clone();
            es.sort();
            as_.sort();
            if es != as_ {
                return Err(format!("{path}: members {es:?} expected, got {as_:?}"));
            }
            if path.ends_with(".reviewers") && ek != ak {
                return Err(format!(
                    "{path}: reviewers order {ek:?} expected, got {ak:?}"
                ));
            }
            for (k, v) in e {
                compare(v, &a[k], &format!("{path}.{k}"))?;
            }
            Ok(())
        }
        (Value::Array(e), Value::Array(a)) => {
            if e.len() != a.len() {
                return Err(format!(
                    "{path}: {} items expected, got {}",
                    e.len(),
                    a.len()
                ));
            }
            for (i, (ev, av)) in e.iter().zip(a).enumerate() {
                compare(ev, av, &format!("{path}[{i}]"))?;
            }
            Ok(())
        }
        (Value::Number(e), Value::Number(a)) => {
            let same = match (e.as_i64(), a.as_i64()) {
                (Some(x), Some(y)) => x == y,
                _ => e == a,
            };
            if same {
                Ok(())
            } else {
                Err(format!("{path}: {e} expected, got {a}"))
            }
        }
        (e, a) if e == a => Ok(()),
        (e, a) => Err(format!("{path}: {e} expected, got {a}")),
    }
}

fn panic_text(p: Box<dyn std::any::Any + Send>) -> String {
    p.downcast_ref::<String>()
        .cloned()
        .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
        .unwrap_or_else(|| "panic".to_string())
}

/// Compares one result, recording a failure line with both sides for the first mismatch of the case.
fn check(failures: &mut Vec<String>, case: &Case, result: Result<Value, String>) {
    match result {
        Err(e) => failures.push(format!("{}: {e}", case.name)),
        Ok(actual) => {
            if let Err(e) = compare(&case.output, &actual, "$") {
                failures.push(format!(
                    "{}: {e}\n  expected {}\n  actual   {}",
                    case.name, case.output, actual
                ));
            }
        }
    }
}

fn finish(kind: &str, total: usize, failures: Vec<String>) {
    assert!(
        failures.is_empty(),
        "{kind}: {} of {total} cases failed\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// Runs a synchronous kind over its cases, catching panics per case.
fn run_sync(kind: &str, f: impl Fn(&Value) -> Value) {
    let cases = cases(kind);
    let mut failures = Vec::new();
    for case in &cases {
        let result = catch_unwind(AssertUnwindSafe(|| f(&case.input))).map_err(panic_text);
        check(&mut failures, case, result);
    }
    finish(kind, cases.len(), failures);
}

fn from<T: serde::de::DeserializeOwned>(v: &Value) -> T {
    serde_json::from_value(v.clone()).unwrap_or_else(|e| panic!("input does not deserialise: {e}"))
}

#[test]
fn every_core_case_has_a_known_kind() {
    let kinds: Vec<String> = all_cases().keys().cloned().collect();
    let known: Vec<String> = COUNTS.iter().map(|(k, _)| k.to_string()).collect();
    assert_eq!(kinds, {
        let mut k = known;
        k.sort();
        k
    });
}

#[test]
fn core_route() {
    run_sync("core.route", |i| {
        let settings: Option<RepoSettings> = from(&i["settings"]);
        let payload = serde_json::to_vec(&i["payload"]).unwrap();
        let routed = route(
            settings.as_ref(),
            i["event"].as_str().unwrap(),
            &payload,
            i["delivery"].as_str().unwrap(),
            i["now"].as_i64().unwrap(),
        );
        serde_json::to_value(routed).unwrap()
    });
}

#[test]
fn core_apply() {
    run_sync("core.apply", |i| match i["entity"].as_str().unwrap() {
        "pr" => {
            let mut s: Option<PrState> = from(&i["state"]);
            let facts: Vec<PrFact> = from(&i["facts"]);
            for f in &facts {
                s = Some(apply_pr_fact(s.as_ref(), f));
            }
            match s {
                Some(s) => json!({ "state": s, "phase": pr_phase(&s) }),
                None => json!({ "state": null }),
            }
        }
        "run" => {
            let mut s: Option<RunState> = from(&i["state"]);
            let ids: RunIds = from(&i["ids"]);
            let facts: Vec<RunFact> = from(&i["facts"]);
            for f in &facts {
                s = Some(apply_run_fact(s.as_ref(), f, ids));
            }
            match s {
                Some(s) => json!({ "state": s, "visible": run_visible(&s) }),
                None => json!({ "state": null }),
            }
        }
        other => panic!("unknown entity {other}"),
    });
}

/// Inserts a row as it is: every member a column, JSON null as SQL NULL.
async fn insert(db: &SqlitePool, table: &str, row: &Map<String, Value>) {
    let columns: Vec<&str> = row.keys().map(String::as_str).collect();
    let marks = vec!["?"; columns.len()].join(", ");
    let sql = format!(
        "INSERT INTO {table} ({}) VALUES ({marks})",
        columns.join(", ")
    );
    let mut q = sqlx::query(&sql);
    for v in row.values() {
        q = match v {
            Value::Null => q.bind(None::<i64>),
            Value::Number(n) => q.bind(n.as_i64().expect("integer column value")),
            Value::String(s) => q.bind(s.clone()),
            other => panic!("unexpected column value {other}"),
        };
    }
    q.execute(db).await.unwrap();
}

/// A table read back with every column, by its SQLite storage class.
fn row_json(row: &SqliteRow) -> Value {
    let mut out = Map::new();
    for (i, col) in row.columns().iter().enumerate() {
        let raw = row.try_get_raw(i).unwrap();
        let value = if raw.is_null() {
            Value::Null
        } else {
            match raw.type_info().name() {
                "INTEGER" => json!(row.get::<i64, _>(i)),
                "TEXT" => json!(row.get::<String, _>(i)),
                "REAL" => json!(row.get::<f64, _>(i)),
                other => panic!("unexpected column type {other}"),
            }
        };
        out.insert(col.name().to_string(), value);
    }
    Value::Object(out)
}

async fn incident_case(i: &Value) -> Value {
    let db = gitnotify::db::init("sqlite::memory:").await.unwrap();
    for r in i["incidents"].as_array().unwrap() {
        insert(&db, "incidents", r.as_object().unwrap()).await;
    }
    for m in i["merges"].as_array().unwrap() {
        insert(&db, "merges", m.as_object().unwrap()).await;
    }
    let state: RunState = from(&i["state"]);
    let outcome = on_run_completed(
        &db,
        &state,
        i["runKey"].as_str().unwrap(),
        i["now"].as_i64().unwrap(),
    )
    .await
    .unwrap();
    let rows = sqlx::query("SELECT * FROM incidents ORDER BY id")
        .fetch_all(&db)
        .await
        .unwrap();
    db.close().await;
    json!({ "outcome": outcome, "incidents": rows.iter().map(row_json).collect::<Vec<_>>() })
}

#[tokio::test]
async fn core_incident() {
    let kind = "core.incident";
    let cases = cases(kind);
    let mut failures = Vec::new();
    for case in &cases {
        let input = case.input.clone();
        // A fresh database per case, and a task per case so one panic does not hide the others.
        let result = tokio::spawn(async move { incident_case(&input).await })
            .await
            .map_err(|e| {
                if e.is_panic() {
                    panic_text(e.into_panic())
                } else {
                    e.to_string()
                }
            });
        check(&mut failures, case, result);
    }
    finish(kind, cases.len(), failures);
}

#[test]
fn core_ownership() {
    run_sync("core.ownership", |i| {
        let row: IncidentRow = from(&i["row"]);
        let out = ownership_follow_ups(
            &row,
            i["interaction"].as_str().unwrap(),
            i["clicker"].as_str().unwrap(),
            i["newOwner"].as_str().unwrap(),
            NOW,
        );
        serde_json::to_value(out).unwrap()
    });
}

#[test]
fn core_digest() {
    run_sync("core.digest", |i| {
        let input: DigestInput = from(i);
        serde_json::to_value(build_digest(&input)).unwrap()
    });
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            walk(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// Core never imports `crate::shared` or an integration (the Worker's boundary test).
#[test]
fn core_imports_no_integration() {
    let mut files = Vec::new();
    walk(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src/core"),
        &mut files,
    );
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        for banned in [
            "crate::shared",
            "crate::discord",
            "crate::slack",
            "crate::telegram",
            "crate::server",
        ] {
            assert!(!text.contains(banned), "{} uses {banned}", file.display());
        }
    }
}

/// The three integrations never import each other, and `src/shared` imports none of them (the Worker's
/// platform boundary test). Each integration may use `crate::core` and `crate::shared`.
#[test]
fn integrations_import_no_other_integration() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let integrations = ["discord", "slack", "telegram"];
    for dir in integrations.iter().copied().chain(["shared"]) {
        let mut files = Vec::new();
        walk(&src.join(dir), &mut files);
        assert!(!files.is_empty(), "src/{dir} has Rust files");
        for file in files {
            let text = std::fs::read_to_string(&file).unwrap();
            for other in integrations.iter().filter(|o| **o != dir) {
                for banned in [format!("crate::{other}"), format!("super::{other}")] {
                    assert!(!text.contains(&banned), "{} uses {banned}", file.display());
                }
            }
        }
    }
}
