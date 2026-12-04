//! A workflow run attempt's state as core keeps it, as in cloud/src/core/run.ts. Pure.
use serde::{Deserialize, Serialize};

use super::jsmap::JsMap;
use super::types::IncidentStatus;

/// The JSON tag `"run"` on run facts and states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum RunTag {
    #[default]
    #[serde(rename = "run")]
    Run,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "TEXT", rename_all = "lowercase")]
pub enum RunKind {
    Deploy,
    Ci,
}

/// What a `workflow_run` event says about the run. Text fields are raw.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunSnapshot {
    pub repo: String,
    pub repo_id: i64,
    pub kind: RunKind,
    pub ignored: bool,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<i64>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conclusion: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub sha: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_known: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<i64>,
}

/// The ownership of a breakage, as shown on the run cards it touches.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IncidentView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<RunKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    pub status: IncidentStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merger: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    pub failures: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_by: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_failure: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobSnapshot {
    pub id: i64,
    pub name: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conclusion: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_step: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// A job as stored: its snapshot plus `seen`, the `at` of its first fact.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobState {
    pub id: i64,
    pub name: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conclusion: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_step: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub seen: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunFact {
    pub kind: RunTag,
    pub id: String,
    pub at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<RunSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<JobSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incident: Option<IncidentView>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunIds {
    pub run_id: i64,
    pub attempt: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunState {
    pub kind: RunTag,
    pub run_id: i64,
    pub attempt: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<RunSnapshot>,
    pub jobs: JsMap<JobState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incident: Option<IncidentView>,
    /// Set once this run's completion has been checked against incidents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incident_done: Option<bool>,
    pub applied: Vec<String>,
}

pub const APPLIED: usize = 400;

/// Conclusions that count as a failure.
pub const FAILED: [&str; 3] = ["failure", "timed_out", "startup_failure"];

/// queued, waiting, pending (0), in_progress (1), completed (2).
pub fn rank(status: Option<&str>) -> u8 {
    match status {
        Some("completed") => 2,
        Some("in_progress") => 1,
        _ => 0,
    }
}

pub fn apply_run_fact(state: Option<&RunState>, fact: &RunFact, ids: RunIds) -> RunState {
    let mut s = state.cloned().unwrap_or_else(|| RunState {
        kind: RunTag::Run,
        run_id: ids.run_id,
        attempt: ids.attempt,
        run: None,
        jobs: JsMap::new(),
        incident: None,
        incident_done: None,
        applied: Vec::new(),
    });
    if s.applied.contains(&fact.id) {
        return s;
    }
    s.applied.push(fact.id.clone());
    if s.applied.len() > APPLIED {
        s.applied.drain(..s.applied.len() - APPLIED);
    }
    if let Some(run) = &fact.run
        && s.run.as_ref().is_none_or(|prev| {
            rank(Some(&run.status)) > rank(Some(&prev.status))
                || (rank(Some(&run.status)) == rank(Some(&prev.status))
                    && run.updated_at.unwrap_or(0) >= prev.updated_at.unwrap_or(0))
        })
    {
        let mut next = run.clone();
        if let Some(prev) = &s.run {
            next.number = next.number.or(prev.number);
            next.conclusion = next.conclusion.or_else(|| prev.conclusion.clone());
            next.branch = next.branch.or_else(|| prev.branch.clone());
            next.commit = next.commit.or_else(|| prev.commit.clone());
            next.actor = next.actor.or_else(|| prev.actor.clone());
            next.started_at = next.started_at.or(prev.started_at);
            next.updated_at = next.updated_at.or(prev.updated_at);
            next.site = next.site.or_else(|| prev.site.clone());
            next.scope = next.scope.or_else(|| prev.scope.clone());
            next.commit_known = next.commit_known.or(prev.commit_known);
            next.pr = next.pr.or(prev.pr);
        }
        s.run = Some(next);
    }
    if let Some(incident) = &fact.incident {
        s.incident = Some(incident.clone());
    }
    if let Some(job) = &fact.job {
        let key = job.id.to_string();
        let prev = s.jobs.get(&key);
        if prev.is_none_or(|p| rank(Some(&job.status)) >= rank(Some(&p.status))) {
            let next = JobState {
                id: job.id,
                name: job.name.clone(),
                status: job.status.clone(),
                conclusion: job
                    .conclusion
                    .clone()
                    .or_else(|| prev.and_then(|p| p.conclusion.clone())),
                started_at: job.started_at.or_else(|| prev.and_then(|p| p.started_at)),
                completed_at: job
                    .completed_at
                    .or_else(|| prev.and_then(|p| p.completed_at)),
                failed_step: job
                    .failed_step
                    .clone()
                    .or_else(|| prev.and_then(|p| p.failed_step.clone())),
                url: job.url.clone().or_else(|| prev.and_then(|p| p.url.clone())),
                seen: prev.map_or(fact.at, |p| p.seen),
            };
            s.jobs.insert(key, next);
        }
    }
    s
}

/// Posted only once something actually runs.
pub fn run_visible(state: &RunState) -> bool {
    let Some(run) = &state.run else {
        return false;
    };
    if run.ignored {
        return false;
    }
    let worked = state.jobs.iter().any(|(_, job)| {
        rank(Some(&job.status)) >= 1 && job.conclusion.as_deref() != Some("skipped")
    });
    if run.status == "completed" {
        run.conclusion.as_deref() != Some("skipped") || worked
    } else {
        worked
    }
}

/// "1h 2m", "3m 4s" or "5s", or None.
pub fn duration(from: Option<i64>, to: Option<i64>) -> Option<String> {
    let from = from.filter(|&v| v != 0)?;
    let to = to.filter(|&v| v != 0)?;
    let seconds = (((to as f64 - from as f64) / 1000.0) + 0.5).floor();
    if seconds < 0.0 {
        return None;
    }
    let seconds = seconds as i64;
    let h = seconds / 3600;
    let m = (seconds % 3600) / 60;
    let sec = seconds % 60;
    Some(if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m {sec}s")
    } else {
        format!("{sec}s")
    })
}
