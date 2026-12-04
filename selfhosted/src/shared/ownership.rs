//! Incident ownership follow-ups, as in cloud/src/shared/ownership.ts.
use crate::core::incidents::{FollowUps, IncidentRow, info, pr_line, view};
use crate::core::pr::PrEvent;
use crate::core::run::{RunFact, RunTag};
use crate::core::types::{EntityFact, Intent, Person, RepoRef, run_entity};

/// Updated incident on the failed runs' state, a PR timeline line, and an intent for a new owner who didn't
/// click. `row` already holds the new owner. `now` is the `at` of every fact.
pub fn ownership_follow_ups(
    row: &IncidentRow,
    interaction: &str,
    clicker: &str,
    new_owner: &str,
    now: i64,
) -> FollowUps {
    let delivery = format!("own:{interaction}");
    let mut facts = Vec::new();
    for (i, key) in [&row.first_run, &row.last_run].into_iter().enumerate() {
        if i == 1 && key == &row.first_run {
            continue;
        }
        if let Some((repo_id, run_id, attempt)) = run_parts(key) {
            facts.push(EntityFact::Run {
                entity: run_entity(repo_id, run_id, attempt),
                repo_id,
                run_id,
                attempt,
                fact: RunFact {
                    kind: RunTag::Run,
                    id: format!("{delivery}:{key}"),
                    at: now,
                    run: None,
                    job: None,
                    incident: Some(view(row)),
                },
            });
        }
    }
    facts.extend(pr_line(
        row,
        &format!("{delivery}:pr"),
        PrEvent::IncidentOwner {
            kind: row.kind,
            scope: row.scope.clone(),
            label: row.label.clone().filter(|s| !s.is_empty()),
            by: clicker.into(),
            to: new_owner.into(),
        },
        now,
    ));
    let mut intents = Vec::new();
    if new_owner.to_lowercase() != clicker.to_lowercase() {
        intents.push(Intent::IncidentHanded {
            key: format!("{delivery}:handed"),
            to: Person {
                login: new_owner.into(),
                id: None,
            },
            repo: RepoRef {
                id: row.repo_id,
                full_name: row.repo.clone(),
                installation_id: None,
            },
            by: clicker.into(),
            incident: info(row),
        });
    }
    FollowUps { facts, intents }
}

fn run_parts(key: &str) -> Option<(i64, i64, i64)> {
    let mut parts = key.split(':');
    if parts.next()? != "run" {
        return None;
    }
    let mut number = || {
        let part = parts.next()?;
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        part.parse::<i64>().ok()
    };
    let result = (number()?, number()?, number()?);
    parts.next().is_none().then_some(result)
}
