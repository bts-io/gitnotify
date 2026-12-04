//! CI and deploy breakages on pushed branches, as in cloud/src/core/incidents.ts.
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use super::pr::{PrEvent, PrFact, PrSnapshotPatch, PrState, PrStatus, PrTag};
use super::run::{FAILED, IncidentView, RunFact, RunKind, RunSnapshot, RunState, RunTag};
use super::store::StoreError;
use super::text::utf16_prefix;
use super::types::{
    EntityFact, FailedJob, IncidentInfo, IncidentRole, IncidentStatus, Intent, Person, RepoRef,
    pr_entity,
};

/// A row of the `incidents` table, without `updated_at`. NULL columns are `None` and serialise as null.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, sqlx::FromRow)]
pub struct IncidentRow {
    pub id: i64,
    pub key: String,
    pub repo_id: i64,
    pub repo: String,
    pub kind: RunKind,
    pub scope: String,
    pub label: Option<String>,
    pub status: IncidentStatus,
    pub owner: Option<String>,
    pub merger: Option<String>,
    pub author: Option<String>,
    pub pr: Option<i64>,
    pub pr_url: Option<String>,
    pub first_run: String,
    pub first_number: Option<i64>,
    pub last_run: String,
    pub failures: i64,
    pub opened_at: i64,
    pub resolved_run: Option<String>,
    pub resolved_number: Option<i64>,
    pub resolved_at: Option<i64>,
}

/// What a completed run's check returns: its own card's view, follow-up facts and intents.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Outcome {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<IncidentView>,
    pub facts: Vec<EntityFact>,
    pub intents: Vec<Intent>,
}

/// An `Outcome` without a view (ownership follow-ups).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct FollowUps {
    pub facts: Vec<EntityFact>,
    pub intents: Vec<Intent>,
}

/// Checks a completed run against its incident. `now` is the opened, resolved and updated time and the `at` of
/// every follow-up fact.
pub async fn on_run_completed(
    db: &SqlitePool,
    state: &RunState,
    run_key: &str,
    now: i64,
) -> Result<Outcome, StoreError> {
    let Some(run) = &state.run else {
        return Ok(Outcome::default());
    };
    if run.ignored || run.status != "completed" {
        return Ok(Outcome::default());
    }
    let failed = FAILED.contains(&run.conclusion.as_deref().unwrap_or(""));
    if !failed && run.conclusion.as_deref() != Some("success") {
        return Ok(Outcome::default());
    }
    let scope = run
        .scope
        .as_deref()
        .or(run.branch.as_deref())
        .unwrap_or("?");
    let kind = match run.kind {
        RunKind::Ci => "ci",
        RunKind::Deploy => "deploy",
    };
    let key = format!("{}:{kind}:{scope}", run.repo_id);
    let label = (run.kind == RunKind::Deploy)
        .then(|| utf16_prefix(run.title.split(" · ").next().unwrap_or(&run.title), 120));
    let repo = RepoRef {
        id: run.repo_id,
        full_name: run.repo.clone(),
        installation_id: None,
    };
    let tag = format!("incident:{key}:{run_key}");
    let row = sqlx::query_as::<_, IncidentRow>("SELECT * FROM incidents WHERE key = ?")
        .bind(&key)
        .fetch_optional(db)
        .await?;
    if failed {
        if let Some(mut row) = row {
            if row.status != IncidentStatus::Open
                && (row.first_run == run_key || row.last_run == run_key)
            {
                return Ok(Outcome {
                    view: Some(view(&row)),
                    ..Outcome::default()
                });
            }
            if row.status == IncidentStatus::Open {
                if row.last_run != run_key && row.first_run != run_key {
                    sqlx::query("UPDATE incidents SET failures = failures + 1, last_run = ?, updated_at = ? WHERE key = ?")
                        .bind(run_key).bind(now).bind(&key).execute(db).await?;
                    row.failures += 1;
                    row.last_run = run_key.into();
                }
                let follow = if row.first_run == run_key {
                    opening(&row, state, run, &repo, &tag, now)
                } else {
                    FollowUps::default()
                };
                return Ok(Outcome {
                    view: Some(view(&row)),
                    facts: follow.facts,
                    intents: follow.intents,
                });
            }
        }
        let merge = if let Some(pr) = run.pr.filter(|&n| n != 0) {
            sqlx::query_as::<_, Merge>("SELECT pr, pr_url, merger, author FROM merges WHERE repo_id = ? AND pr = ? ORDER BY merged_at DESC")
                .bind(run.repo_id).bind(pr).fetch_optional(db).await?
        } else if run.commit_known == Some(false) {
            None
        } else {
            sqlx::query_as::<_, Merge>(
                "SELECT pr, pr_url, merger, author FROM merges WHERE sha = ?",
            )
            .bind(&run.sha)
            .fetch_optional(db)
            .await?
        };
        let owner = merge
            .as_ref()
            .and_then(|m| m.merger.as_deref())
            .or(run.actor.as_deref());
        sqlx::query("INSERT INTO incidents (key, repo_id, repo, kind, scope, label, status, owner, merger, author, pr, pr_url,
           first_run, first_number, last_run, failures, opened_at, resolved_run, resolved_number, resolved_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, 'open', ?, ?, ?, ?, ?, ?, ?, ?, 1, ?, NULL, NULL, NULL, ?)
         ON CONFLICT (key) DO UPDATE SET repo = excluded.repo, label = excluded.label, status = 'open',
           owner = excluded.owner, merger = excluded.merger, author = excluded.author, pr = excluded.pr,
           pr_url = excluded.pr_url, first_run = excluded.first_run, first_number = excluded.first_number,
           last_run = excluded.last_run, failures = 1, opened_at = excluded.opened_at, resolved_run = NULL,
           resolved_number = NULL, resolved_at = NULL, updated_at = excluded.updated_at")
            .bind(&key).bind(run.repo_id).bind(&run.repo).bind(kind).bind(scope).bind(label)
            .bind(owner).bind(merge.as_ref().and_then(|m| m.merger.as_deref()))
            .bind(merge.as_ref().map(|m| m.author.as_str())).bind(merge.as_ref().map(|m| m.pr))
            .bind(merge.as_ref().map(|m| m.pr_url.as_str())).bind(run_key).bind(run.number).bind(run_key).bind(now).bind(now)
            .execute(db).await?;
        let opened = sqlx::query_as::<_, IncidentRow>("SELECT * FROM incidents WHERE key = ?")
            .bind(&key)
            .fetch_optional(db)
            .await?;
        return Ok(match opened {
            Some(row) => {
                let follow = opening(&row, state, run, &repo, &tag, now);
                Outcome {
                    view: Some(view(&row)),
                    facts: follow.facts,
                    intents: follow.intents,
                }
            }
            None => Outcome::default(),
        });
    }
    let Some(mut row) = row else {
        return Ok(Outcome::default());
    };
    if row.status == IncidentStatus::Open {
        sqlx::query("UPDATE incidents SET status = 'resolved', resolved_run = ?, resolved_number = ?, resolved_at = ?, updated_at = ? WHERE key = ?")
            .bind(run_key).bind(run.number).bind(now).bind(now).bind(&key).execute(db).await?;
        row.status = IncidentStatus::Resolved;
        row.resolved_run = Some(run_key.into());
        row.resolved_number = run.number;
        row.resolved_at = Some(now);
    } else if row.resolved_run.as_deref() != Some(run_key) {
        return Ok(Outcome::default());
    }
    let follow = resolved(&row, run, &repo, &tag, run_key, now);
    Ok(Outcome {
        view: Some(view(&row)),
        facts: follow.facts,
        intents: follow.intents,
    })
}

pub fn info(row: &IncidentRow) -> IncidentInfo {
    IncidentInfo {
        id: row.id,
        kind: row.kind,
        scope: row.scope.clone(),
        label: truthy(&row.label),
        owner: truthy(&row.owner),
        merger: truthy(&row.merger),
        author: truthy(&row.author),
        pr: row.pr.filter(|&n| n != 0),
        pr_url: truthy(&row.pr_url),
        failures: row.failures,
        first_number: row.first_number.filter(|&n| n != 0),
        opened_at: row.opened_at,
        resolved_number: row.resolved_number.filter(|&n| n != 0),
        resolved_at: row.resolved_at.filter(|&n| n != 0),
    }
}

pub fn view(row: &IncidentRow) -> IncidentView {
    IncidentView {
        id: Some(row.id),
        kind: Some(row.kind),
        scope: Some(row.scope.clone()),
        status: row.status,
        owner: truthy(&row.owner),
        merger: truthy(&row.merger),
        author: truthy(&row.author),
        pr: row.pr.filter(|&n| n != 0),
        pr_url: truthy(&row.pr_url),
        failures: row.failures,
        resolved_by: row.resolved_number.filter(|&n| n != 0),
        first_failure: row.first_number.filter(|&n| n != 0),
    }
}

/// A line on the PR's timeline, when the incident came from a merged PR.
pub fn pr_line(row: &IncidentRow, id: &str, event: PrEvent, now: i64) -> Vec<EntityFact> {
    let (Some(pr), Some(url)) = (row.pr.filter(|&n| n != 0), truthy(&row.pr_url)) else {
        return Vec::new();
    };
    vec![EntityFact::Pr {
        entity: pr_entity(row.repo_id, pr),
        repo_id: row.repo_id,
        fact: PrFact {
            kind: PrTag::Pr,
            id: id.into(),
            at: now,
            pr: PrSnapshotPatch {
                repo: row.repo.clone(),
                repo_id: row.repo_id,
                number: pr,
                url,
                title: None,
                author: None,
                base: None,
                head: None,
                draft: None,
                status: None,
                merged_by: None,
                merge_sha: None,
                additions: None,
                deletions: None,
                changed_files: None,
                commits: None,
            },
            event: Some(event),
            reviewer: None,
            team: None,
            only_if_exists: Some(true),
        },
    }]
}

/// Keep the first recorded merger for each merge commit.
pub async fn record_merge(db: &SqlitePool, state: &PrState, now: i64) -> Result<(), StoreError> {
    let pr = &state.pr;
    if pr.status != Some(PrStatus::Merged) {
        return Ok(());
    }
    let Some(sha) = pr.merge_sha.as_deref().filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    sqlx::query("INSERT INTO merges (sha, repo_id, pr, pr_url, merger, author, merged_at) VALUES (?, ?, ?, ?, ?, ?, ?)
       ON CONFLICT (sha) DO NOTHING")
        .bind(sha).bind(pr.repo_id).bind(pr.number).bind(&pr.url).bind(&pr.merged_by).bind(&pr.author).bind(now)
        .execute(db).await?;
    Ok(())
}

#[derive(sqlx::FromRow)]
struct Merge {
    pr: i64,
    pr_url: String,
    merger: Option<String>,
    author: String,
}

fn truthy(s: &Option<String>) -> Option<String> {
    s.as_ref().filter(|s| !s.is_empty()).cloned()
}

fn opening(
    row: &IncidentRow,
    state: &RunState,
    run: &RunSnapshot,
    repo: &RepoRef,
    tag: &str,
    now: i64,
) -> FollowUps {
    let failed_jobs: Vec<_> = state
        .jobs
        .iter()
        .filter(|(_, job)| FAILED.contains(&job.conclusion.as_deref().unwrap_or("")))
        .map(|(_, job)| FailedJob {
            name: job.name.clone(),
            step: truthy(&job.failed_step),
        })
        .collect();
    let mut intents = Vec::new();
    if let Some(owner) = truthy(&row.owner) {
        intents.push(Intent::IncidentOpened {
            key: format!("{tag}:owner"),
            to: Person {
                login: owner,
                id: None,
            },
            repo: repo.clone(),
            role: IncidentRole::Owner,
            incident: info(row),
            run: run.clone(),
            failed_jobs: failed_jobs.clone(),
        });
    }
    if let Some(author) = truthy(&row.author)
        && author.to_lowercase() != row.owner.as_deref().unwrap_or("").to_lowercase()
    {
        intents.push(Intent::IncidentOpened {
            key: format!("{tag}:author"),
            to: Person {
                login: author,
                id: None,
            },
            repo: repo.clone(),
            role: IncidentRole::Author,
            incident: info(row),
            run: run.clone(),
            failed_jobs,
        });
    }
    let facts = pr_line(
        row,
        &format!("{tag}:pr"),
        PrEvent::IncidentOpened {
            kind: row.kind,
            scope: row.scope.clone(),
            label: truthy(&row.label),
            run: run.number.filter(|&n| n != 0),
            owner: truthy(&row.owner),
        },
        now,
    );
    FollowUps { facts, intents }
}

fn resolved(
    row: &IncidentRow,
    run: &RunSnapshot,
    repo: &RepoRef,
    tag: &str,
    run_key: &str,
    now: i64,
) -> FollowUps {
    let mut intents = Vec::new();
    if let Some(owner) = truthy(&row.owner) {
        intents.push(Intent::IncidentResolved {
            key: format!("{tag}:resolved"),
            to: Person {
                login: owner,
                id: None,
            },
            repo: repo.clone(),
            incident: info(row),
            run: run.clone(),
        });
    }
    let mut facts = Vec::new();
    for key in [&row.first_run, &row.last_run]
        .into_iter()
        .enumerate()
        .filter_map(|(i, key)| (key != run_key && (i == 0 || key != &row.first_run)).then_some(key))
    {
        if let Some((repo_id, run_id, attempt)) = run_parts(key) {
            facts.push(EntityFact::Run {
                entity: key.clone(),
                repo_id,
                run_id,
                attempt,
                fact: RunFact {
                    kind: RunTag::Run,
                    id: format!("{tag}:{key}"),
                    at: now,
                    incident: Some(view(row)),
                    run: None,
                    job: None,
                },
            });
        }
    }
    facts.extend(pr_line(
        row,
        &format!("{tag}:pr"),
        PrEvent::IncidentFixed {
            kind: row.kind,
            scope: row.scope.clone(),
            label: truthy(&row.label),
            run: run.number.filter(|&n| n != 0),
        },
        now,
    ));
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
