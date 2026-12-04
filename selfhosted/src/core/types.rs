//! Shared core types, as in cloud/src/core/types.ts. GitHub ids are `i64`.
use serde::{Deserialize, Serialize};

use super::jsmap::JsMap;
use super::pr::{PrFact, PrSnapshot};
use super::run::{RunFact, RunKind, RunSnapshot};

/// A GitHub repository, by its stable numeric id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoRef {
    pub id: i64,
    pub full_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installation_id: Option<i64>,
}

/// What core knows about a tracked repository. No settings means not tracked.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoSettings {
    pub repo_id: i64,
    pub full_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deploy_path: Option<String>,
    /// Environment name to site URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sites: Option<JsMap<String>>,
    /// Branch to environment name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branches: Option<JsMap<String>>,
}

/// A GitHub user, with `id` when the payload carries a non-zero one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Person {
    pub login: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
}

/// A change to one entity's state. `Run` is listed first so untagged deserialising tries it first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
// Short-lived values that mirror the Worker's unions: no boxing.
#[allow(clippy::large_enum_variant)]
pub enum EntityFact {
    #[serde(rename_all = "camelCase")]
    Run {
        entity: String,
        repo_id: i64,
        run_id: i64,
        attempt: i64,
        fact: RunFact,
    },
    #[serde(rename_all = "camelCase")]
    Pr {
        entity: String,
        repo_id: i64,
        fact: PrFact,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "TEXT", rename_all = "lowercase")]
pub enum IncidentStatus {
    Open,
    Resolved,
}

/// Core's view of an incident, for intents.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IncidentInfo {
    pub id: i64,
    pub kind: RunKind,
    pub scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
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
    pub first_number: Option<i64>,
    pub opened_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_number: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewOutcome {
    Approved,
    ChangesRequested,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IncidentRole {
    Owner,
    Author,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FailedJob {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
}

/// "Tell this GitHub user about this." `key` is unique per notification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum Intent {
    ReviewRequested {
        key: String,
        to: Person,
        repo: RepoRef,
        pr: PrSnapshot,
    },
    ReviewResult {
        key: String,
        to: Person,
        repo: RepoRef,
        pr: PrSnapshot,
        state: ReviewOutcome,
        reviewer: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        said: Option<String>,
        review_url: String,
    },
    IncidentOpened {
        key: String,
        to: Person,
        repo: RepoRef,
        role: IncidentRole,
        incident: IncidentInfo,
        run: RunSnapshot,
        failed_jobs: Vec<FailedJob>,
    },
    IncidentHanded {
        key: String,
        to: Person,
        repo: RepoRef,
        by: String,
        incident: IncidentInfo,
    },
    IncidentResolved {
        key: String,
        to: Person,
        repo: RepoRef,
        incident: IncidentInfo,
        run: RunSnapshot,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IgnoredReason {
    UntrackedRepository,
    Unhandled,
    Unparsed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Routed {
    Work {
        repo: RepoRef,
        facts: Vec<EntityFact>,
        intents: Vec<Intent>,
    },
    Ignored {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        repo: Option<RepoRef>,
        reason: IgnoredReason,
    },
}

/// `pr:<repo id>:<number>`
pub fn pr_entity(repo_id: i64, number: i64) -> String {
    format!("pr:{repo_id}:{number}")
}

/// `run:<repo id>:<run id>:<attempt>`
pub fn run_entity(repo_id: i64, run_id: i64, attempt: i64) -> String {
    format!("run:{repo_id}:{run_id}:{attempt}")
}

/// Convert a finite, integral JavaScript safe number to a core id.
pub fn safe_int(x: f64) -> Option<i64> {
    (x.is_finite() && x.fract() == 0.0 && x.abs() <= 9_007_199_254_740_991.0).then_some(x as i64)
}
