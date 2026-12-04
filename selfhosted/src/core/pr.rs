//! A pull request's state as core keeps it, as in cloud/src/core/pr.ts. Pure.
use serde::{Deserialize, Serialize};

use super::jsmap::JsMap;
use super::run::RunKind;

/// The JSON tag `"pr"` on PR facts and states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PrTag {
    #[default]
    #[serde(rename = "pr")]
    Pr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewerState {
    Requested,
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
}

/// A reviewer change in a fact: a state, or `removed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewerFactState {
    Requested,
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
    Removed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrStatus {
    Open,
    Closed,
    Merged,
}

/// A full PR snapshot, as stored in `PrState` and carried by intents.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrSnapshot {
    pub repo: String,
    pub repo_id: i64,
    pub number: i64,
    pub title: String,
    pub url: String,
    pub author: String,
    pub base: String,
    pub head: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<PrStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additions: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletions: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_files: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commits: Option<i64>,
}

/// The snapshot a fact carries. Facts from route carry every field, a line from an incident only
/// repo, repoId, number and url.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrSnapshotPatch {
    pub repo: String,
    pub repo_id: i64,
    pub number: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<PrStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additions: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletions: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_files: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commits: Option<i64>,
}

/// What happened, in data. `said` is a review's first line, raw.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PrEvent {
    Opened {
        actor: String,
        draft: bool,
    },
    Ready {
        actor: String,
    },
    Draft {
        actor: String,
    },
    Reopened {
        actor: String,
    },
    Pushed {
        actor: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sha: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        commits: Option<i64>,
    },
    Closed {
        actor: String,
    },
    Merged {
        base: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
    Title {
        actor: String,
    },
    ReviewRequested {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reviewer: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        team: Option<String>,
    },
    ReviewRequestRemoved {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reviewer: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        team: Option<String>,
    },
    Approved {
        reviewer: String,
    },
    ChangesRequested {
        reviewer: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        said: Option<String>,
    },
    Commented {
        reviewer: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        said: Option<String>,
    },
    Dismissed {
        reviewer: String,
    },
    IncidentOpened {
        kind: RunKind,
        scope: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner: Option<String>,
    },
    IncidentFixed {
        kind: RunKind,
        scope: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run: Option<i64>,
    },
    IncidentOwner {
        kind: RunKind,
        scope: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        by: String,
        to: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewerFact {
    pub login: String,
    pub state: ReviewerFactState,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TeamFact {
    pub name: String,
    pub add: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrFact {
    pub kind: PrTag,
    /// The delivery id (or another unique id): applying the same fact twice changes nothing.
    pub id: String,
    /// When it happened on GitHub (ms), for ordering.
    pub at: i64,
    pub pr: PrSnapshotPatch,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<PrEvent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<ReviewerFact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<TeamFact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub only_if_exists: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReviewerEntry {
    pub state: ReviewerState,
    pub at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimelineEntry {
    pub id: String,
    pub at: i64,
    pub event: PrEvent,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrState {
    pub kind: PrTag,
    pub pr: PrSnapshot,
    pub snapshot_at: i64,
    pub reviewers: JsMap<ReviewerEntry>,
    pub teams: Vec<String>,
    pub timeline: Vec<TimelineEntry>,
    /// How many timeline events were dropped to keep the state small.
    pub earlier: i64,
    pub applied: Vec<String>,
}

pub const TIMELINE: usize = 10;
pub const APPLIED: usize = 200;

/// The pull request's overall state, for any renderer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum PrPhase {
    Merged {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
    Closed,
    Draft,
    ChangesRequested {
        by: Vec<String>,
    },
    Waiting {
        reviewers: Vec<String>,
        teams: Vec<String>,
    },
    Approved {
        by: Vec<String>,
    },
    Open,
}

pub fn apply_pr_fact(state: Option<&PrState>, fact: &PrFact) -> PrState {
    let mut s = state.cloned().unwrap_or_else(|| PrState {
        kind: PrTag::Pr,
        pr: full(&fact.pr),
        snapshot_at: 0,
        reviewers: JsMap::new(),
        teams: Vec::new(),
        timeline: Vec::new(),
        earlier: 0,
        applied: Vec::new(),
    });
    if s.applied.contains(&fact.id) {
        return s;
    }
    s.applied.push(fact.id.clone());
    if s.applied.len() > APPLIED {
        s.applied.drain(..s.applied.len() - APPLIED);
    }
    if fact.at >= s.snapshot_at {
        let patch = &fact.pr;
        s.pr.repo = patch.repo.clone();
        s.pr.repo_id = patch.repo_id;
        s.pr.number = patch.number;
        s.pr.url = patch.url.clone();
        if let Some(value) = &patch.title {
            s.pr.title = value.clone();
        }
        if let Some(value) = &patch.author {
            s.pr.author = value.clone();
        }
        if let Some(value) = &patch.base {
            s.pr.base = value.clone();
        }
        if let Some(value) = &patch.head {
            s.pr.head = value.clone();
        }
        if patch.draft.is_some() {
            s.pr.draft = patch.draft;
        }
        if patch.status.is_some() {
            s.pr.status = patch.status;
        }
        if patch.merged_by.is_some() {
            s.pr.merged_by = patch.merged_by.clone();
        }
        if patch.merge_sha.is_some() {
            s.pr.merge_sha = patch.merge_sha.clone();
        }
        if patch.additions.is_some() {
            s.pr.additions = patch.additions;
        }
        if patch.deletions.is_some() {
            s.pr.deletions = patch.deletions;
        }
        if patch.changed_files.is_some() {
            s.pr.changed_files = patch.changed_files;
        }
        if patch.commits.is_some() {
            s.pr.commits = patch.commits;
        }
        s.snapshot_at = fact.at;
    }
    if let Some(reviewer) = &fact.reviewer
        && s.reviewers
            .get(&reviewer.login)
            .is_none_or(|prev| fact.at >= prev.at)
    {
        let state = match reviewer.state {
            ReviewerFactState::Requested => Some(ReviewerState::Requested),
            ReviewerFactState::Approved => Some(ReviewerState::Approved),
            ReviewerFactState::ChangesRequested => Some(ReviewerState::ChangesRequested),
            ReviewerFactState::Commented => Some(ReviewerState::Commented),
            ReviewerFactState::Dismissed => Some(ReviewerState::Dismissed),
            ReviewerFactState::Removed => None,
        };
        if let Some(state) = state {
            s.reviewers
                .insert(reviewer.login.clone(), ReviewerEntry { state, at: fact.at });
        } else {
            s.reviewers.remove(&reviewer.login);
        }
    }
    if let Some(team) = &fact.team {
        if team.add {
            s.teams.push(team.name.clone());
            let mut seen = std::collections::HashSet::new();
            s.teams.retain(|name| seen.insert(name.clone()));
        } else {
            s.teams.retain(|name| name != &team.name);
        }
    }
    if let Some(event) = &fact.event {
        s.timeline.push(TimelineEntry {
            id: fact.id.clone(),
            at: fact.at,
            event: event.clone(),
        });
        s.timeline.sort_by_key(|entry| entry.at);
        if s.timeline.len() > TIMELINE {
            let excess = s.timeline.len() - TIMELINE;
            s.earlier += excess as i64;
            s.timeline.drain(..excess);
        }
    }
    s
}

pub fn pr_phase(state: &PrState) -> PrPhase {
    if state.pr.status == Some(PrStatus::Merged) {
        return PrPhase::Merged {
            by: state.pr.merged_by.clone().filter(|s| !s.is_empty()),
        };
    }
    if state.pr.status == Some(PrStatus::Closed) {
        return PrPhase::Closed;
    }
    if state.pr.draft == Some(true) {
        return PrPhase::Draft;
    }
    let by = |state_| {
        state
            .reviewers
            .iter()
            .filter(|(_, r)| r.state == state_)
            .map(|(login, _)| login.to_owned())
            .collect::<Vec<_>>()
    };
    let changes = by(ReviewerState::ChangesRequested);
    if !changes.is_empty() {
        return PrPhase::ChangesRequested { by: changes };
    }
    let requested = by(ReviewerState::Requested);
    if !requested.is_empty() || !state.teams.is_empty() {
        return PrPhase::Waiting {
            reviewers: requested,
            teams: state.teams.clone(),
        };
    }
    let approved = by(ReviewerState::Approved);
    if !approved.is_empty() {
        return PrPhase::Approved { by: approved };
    }
    PrPhase::Open
}

fn full(p: &PrSnapshotPatch) -> PrSnapshot {
    PrSnapshot {
        repo: p.repo.clone(),
        repo_id: p.repo_id,
        number: p.number,
        title: p.title.clone().unwrap_or_default(),
        url: p.url.clone(),
        author: p.author.clone().unwrap_or_default(),
        base: p.base.clone().unwrap_or_default(),
        head: p.head.clone().unwrap_or_default(),
        draft: p.draft,
        status: p.status,
        merged_by: p.merged_by.clone(),
        merge_sha: p.merge_sha.clone(),
        additions: p.additions,
        deletions: p.deletions,
        changed_files: p.changed_files,
        commits: p.commits,
    }
}
