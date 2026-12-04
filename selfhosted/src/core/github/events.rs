//! Minimal GitHub webhook shapes, matching cloud/src/core/github/events.ts.
use serde::{Deserialize, Deserializer, Serialize};

/// Preserve absent fields separately from explicit JSON null.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
#[serde(untagged)]
pub enum Field<T> {
    #[default]
    Missing,
    Null,
    Value(T),
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Field<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(match Option::<T>::deserialize(d)? {
            Some(value) => Self::Value(value),
            None => Self::Null,
        })
    }
}

fn missing<T>(field: &Field<T>) -> bool {
    matches!(field, Field::Missing)
}

fn optional<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Field<T>, D::Error> {
    T::deserialize(d).map(Field::Value)
}

/// Match Zod URL validation and its whitespace cleanup.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(transparent)]
pub struct Url(pub String);

impl<'de> Deserialize<'de> for Url {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let value = String::deserialize(d)?;
        let value = value
            .trim_matches(|c: char| {
                matches!(c,
            '\u{0009}'..='\u{000d}' | ' ' | '\u{00a0}' | '\u{1680}' |
            '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' |
            '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
            })
            .replace(['\t', '\n', '\r'], "");
        url::Url::parse(&value).map_err(|_| serde::de::Error::custom("invalid URL"))?;
        Ok(Self(value))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct User {
    pub login: String,
    #[serde(
        default,
        skip_serializing_if = "missing",
        deserialize_with = "optional"
    )]
    pub id: Field<f64>,
}

impl<'de> Deserialize<'de> for User {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            login: String,
            #[serde(
                default,
                skip_serializing_if = "missing",
                deserialize_with = "optional"
            )]
            id: Field<f64>,
        }
        let value = serde_json::Value::deserialize(d)?;
        if !value.is_object() {
            return Err(serde::de::Error::custom("expected object"));
        }
        let fields = Fields::deserialize(value).map_err(serde::de::Error::custom)?;
        Ok(Self {
            login: fields.login,
            id: fields.id,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Repository {
    pub id: f64,
    pub full_name: String,
}

impl<'de> Deserialize<'de> for Repository {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            id: f64,
            full_name: String,
        }
        let value = serde_json::Value::deserialize(d)?;
        if !value.is_object() {
            return Err(serde::de::Error::custom("expected object"));
        }
        let fields = Fields::deserialize(value).map_err(serde::de::Error::custom)?;
        Ok(Self {
            id: fields.id,
            full_name: fields.full_name,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Installation {
    pub id: f64,
}

impl<'de> Deserialize<'de> for Installation {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            id: f64,
        }
        let value = serde_json::Value::deserialize(d)?;
        if !value.is_object() {
            return Err(serde::de::Error::custom("expected object"));
        }
        let fields = Fields::deserialize(value).map_err(serde::de::Error::custom)?;
        Ok(Self { id: fields.id })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RepositoryEvent {
    pub repository: Repository,
    #[serde(default, skip_serializing_if = "missing")]
    pub installation: Field<Installation>,
}

impl<'de> Deserialize<'de> for RepositoryEvent {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            repository: Repository,
            #[serde(default, skip_serializing_if = "missing")]
            installation: Field<Installation>,
        }
        let value = serde_json::Value::deserialize(d)?;
        if !value.is_object() {
            return Err(serde::de::Error::custom("expected object"));
        }
        let fields = Fields::deserialize(value).map_err(serde::de::Error::custom)?;
        Ok(Self {
            repository: fields.repository,
            installation: fields.installation,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Base {
    pub r#ref: String,
}

impl<'de> Deserialize<'de> for Base {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            r#ref: String,
        }
        let value = serde_json::Value::deserialize(d)?;
        if !value.is_object() {
            return Err(serde::de::Error::custom("expected object"));
        }
        let fields = Fields::deserialize(value).map_err(serde::de::Error::custom)?;
        Ok(Self {
            r#ref: fields.r#ref,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Head {
    pub r#ref: String,
    #[serde(
        default,
        skip_serializing_if = "missing",
        deserialize_with = "optional"
    )]
    pub sha: Field<String>,
}

impl<'de> Deserialize<'de> for Head {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            r#ref: String,
            #[serde(
                default,
                skip_serializing_if = "missing",
                deserialize_with = "optional"
            )]
            sha: Field<String>,
        }
        let value = serde_json::Value::deserialize(d)?;
        if !value.is_object() {
            return Err(serde::de::Error::custom("expected object"));
        }
        let fields = Fields::deserialize(value).map_err(serde::de::Error::custom)?;
        Ok(Self {
            r#ref: fields.r#ref,
            sha: fields.sha,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PullRequest {
    pub number: f64,
    pub title: String,
    pub html_url: Url,
    #[serde(
        default,
        skip_serializing_if = "missing",
        deserialize_with = "optional"
    )]
    pub state: Field<String>,
    #[serde(
        default,
        skip_serializing_if = "missing",
        deserialize_with = "optional"
    )]
    pub draft: Field<bool>,
    pub user: User,
    pub base: Base,
    pub head: Head,
    #[serde(
        default,
        skip_serializing_if = "missing",
        deserialize_with = "optional"
    )]
    pub additions: Field<f64>,
    #[serde(
        default,
        skip_serializing_if = "missing",
        deserialize_with = "optional"
    )]
    pub deletions: Field<f64>,
    #[serde(
        default,
        skip_serializing_if = "missing",
        deserialize_with = "optional"
    )]
    pub changed_files: Field<f64>,
    #[serde(
        default,
        skip_serializing_if = "missing",
        deserialize_with = "optional"
    )]
    pub commits: Field<f64>,
    #[serde(default, skip_serializing_if = "missing")]
    pub merged: Field<bool>,
    #[serde(default, skip_serializing_if = "missing")]
    pub merged_by: Field<User>,
    #[serde(default, skip_serializing_if = "missing")]
    pub merge_commit_sha: Field<String>,
    #[serde(default, skip_serializing_if = "missing")]
    pub created_at: Field<String>,
    #[serde(default, skip_serializing_if = "missing")]
    pub updated_at: Field<String>,
    #[serde(default, skip_serializing_if = "missing")]
    pub closed_at: Field<String>,
}

impl<'de> Deserialize<'de> for PullRequest {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            number: f64,
            title: String,
            html_url: Url,
            #[serde(
                default,
                skip_serializing_if = "missing",
                deserialize_with = "optional"
            )]
            state: Field<String>,
            #[serde(
                default,
                skip_serializing_if = "missing",
                deserialize_with = "optional"
            )]
            draft: Field<bool>,
            user: User,
            base: Base,
            head: Head,
            #[serde(
                default,
                skip_serializing_if = "missing",
                deserialize_with = "optional"
            )]
            additions: Field<f64>,
            #[serde(
                default,
                skip_serializing_if = "missing",
                deserialize_with = "optional"
            )]
            deletions: Field<f64>,
            #[serde(
                default,
                skip_serializing_if = "missing",
                deserialize_with = "optional"
            )]
            changed_files: Field<f64>,
            #[serde(
                default,
                skip_serializing_if = "missing",
                deserialize_with = "optional"
            )]
            commits: Field<f64>,
            #[serde(default, skip_serializing_if = "missing")]
            merged: Field<bool>,
            #[serde(default, skip_serializing_if = "missing")]
            merged_by: Field<User>,
            #[serde(default, skip_serializing_if = "missing")]
            merge_commit_sha: Field<String>,
            #[serde(default, skip_serializing_if = "missing")]
            created_at: Field<String>,
            #[serde(default, skip_serializing_if = "missing")]
            updated_at: Field<String>,
            #[serde(default, skip_serializing_if = "missing")]
            closed_at: Field<String>,
        }
        let value = serde_json::Value::deserialize(d)?;
        if !value.is_object() {
            return Err(serde::de::Error::custom("expected object"));
        }
        let fields = Fields::deserialize(value).map_err(serde::de::Error::custom)?;
        Ok(Self {
            number: fields.number,
            title: fields.title,
            html_url: fields.html_url,
            state: fields.state,
            draft: fields.draft,
            user: fields.user,
            base: fields.base,
            head: fields.head,
            additions: fields.additions,
            deletions: fields.deletions,
            changed_files: fields.changed_files,
            commits: fields.commits,
            merged: fields.merged,
            merged_by: fields.merged_by,
            merge_commit_sha: fields.merge_commit_sha,
            created_at: fields.created_at,
            updated_at: fields.updated_at,
            closed_at: fields.closed_at,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RequestedTeam {
    pub name: String,
    pub slug: String,
}

impl<'de> Deserialize<'de> for RequestedTeam {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            name: String,
            slug: String,
        }
        let value = serde_json::Value::deserialize(d)?;
        if !value.is_object() {
            return Err(serde::de::Error::custom("expected object"));
        }
        let fields = Fields::deserialize(value).map_err(serde::de::Error::custom)?;
        Ok(Self {
            name: fields.name,
            slug: fields.slug,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TitleChange {
    pub from: String,
}

impl<'de> Deserialize<'de> for TitleChange {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            from: String,
        }
        let value = serde_json::Value::deserialize(d)?;
        if !value.is_object() {
            return Err(serde::de::Error::custom("expected object"));
        }
        let fields = Fields::deserialize(value).map_err(serde::de::Error::custom)?;
        Ok(Self { from: fields.from })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Changes {
    #[serde(
        default,
        skip_serializing_if = "missing",
        deserialize_with = "optional"
    )]
    pub title: Field<TitleChange>,
}

impl<'de> Deserialize<'de> for Changes {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            #[serde(
                default,
                skip_serializing_if = "missing",
                deserialize_with = "optional"
            )]
            title: Field<TitleChange>,
        }
        let value = serde_json::Value::deserialize(d)?;
        if !value.is_object() {
            return Err(serde::de::Error::custom("expected object"));
        }
        let fields = Fields::deserialize(value).map_err(serde::de::Error::custom)?;
        Ok(Self {
            title: fields.title,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PullRequestEvent {
    pub action: String,
    pub pull_request: PullRequest,
    #[serde(default, skip_serializing_if = "missing")]
    pub requested_reviewer: Field<User>,
    #[serde(default, skip_serializing_if = "missing")]
    pub requested_team: Field<RequestedTeam>,
    #[serde(default, skip_serializing_if = "missing")]
    pub after: Field<String>,
    #[serde(default, skip_serializing_if = "missing")]
    pub changes: Field<Changes>,
    #[serde(
        default,
        skip_serializing_if = "missing",
        deserialize_with = "optional"
    )]
    pub sender: Field<User>,
}

impl<'de> Deserialize<'de> for PullRequestEvent {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            action: String,
            pull_request: PullRequest,
            #[serde(default, skip_serializing_if = "missing")]
            requested_reviewer: Field<User>,
            #[serde(default, skip_serializing_if = "missing")]
            requested_team: Field<RequestedTeam>,
            #[serde(default, skip_serializing_if = "missing")]
            after: Field<String>,
            #[serde(default, skip_serializing_if = "missing")]
            changes: Field<Changes>,
            #[serde(
                default,
                skip_serializing_if = "missing",
                deserialize_with = "optional"
            )]
            sender: Field<User>,
        }
        let value = serde_json::Value::deserialize(d)?;
        if !value.is_object() {
            return Err(serde::de::Error::custom("expected object"));
        }
        let fields = Fields::deserialize(value).map_err(serde::de::Error::custom)?;
        Ok(Self {
            action: fields.action,
            pull_request: fields.pull_request,
            requested_reviewer: fields.requested_reviewer,
            requested_team: fields.requested_team,
            after: fields.after,
            changes: fields.changes,
            sender: fields.sender,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Review {
    pub state: String,
    #[serde(default, skip_serializing_if = "missing")]
    pub body: Field<String>,
    pub html_url: Url,
    pub user: User,
    #[serde(default, skip_serializing_if = "missing")]
    pub submitted_at: Field<String>,
}

impl<'de> Deserialize<'de> for Review {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            state: String,
            #[serde(default, skip_serializing_if = "missing")]
            body: Field<String>,
            html_url: Url,
            user: User,
            #[serde(default, skip_serializing_if = "missing")]
            submitted_at: Field<String>,
        }
        let value = serde_json::Value::deserialize(d)?;
        if !value.is_object() {
            return Err(serde::de::Error::custom("expected object"));
        }
        let fields = Fields::deserialize(value).map_err(serde::de::Error::custom)?;
        Ok(Self {
            state: fields.state,
            body: fields.body,
            html_url: fields.html_url,
            user: fields.user,
            submitted_at: fields.submitted_at,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PullRequestReviewEvent {
    pub action: String,
    pub review: Review,
    pub pull_request: PullRequest,
    #[serde(
        default,
        skip_serializing_if = "missing",
        deserialize_with = "optional"
    )]
    pub sender: Field<User>,
}

impl<'de> Deserialize<'de> for PullRequestReviewEvent {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            action: String,
            review: Review,
            pull_request: PullRequest,
            #[serde(
                default,
                skip_serializing_if = "missing",
                deserialize_with = "optional"
            )]
            sender: Field<User>,
        }
        let value = serde_json::Value::deserialize(d)?;
        if !value.is_object() {
            return Err(serde::de::Error::custom("expected object"));
        }
        let fields = Fields::deserialize(value).map_err(serde::de::Error::custom)?;
        Ok(Self {
            action: fields.action,
            review: fields.review,
            pull_request: fields.pull_request,
            sender: fields.sender,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HeadCommit {
    pub message: String,
}

impl<'de> Deserialize<'de> for HeadCommit {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            message: String,
        }
        let value = serde_json::Value::deserialize(d)?;
        if !value.is_object() {
            return Err(serde::de::Error::custom("expected object"));
        }
        let fields = Fields::deserialize(value).map_err(serde::de::Error::custom)?;
        Ok(Self {
            message: fields.message,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WorkflowRun {
    pub id: f64,
    #[serde(default, skip_serializing_if = "missing")]
    pub name: Field<String>,
    pub display_title: String,
    pub path: String,
    pub event: String,
    #[serde(default, skip_serializing_if = "missing")]
    pub status: Field<String>,
    #[serde(default, skip_serializing_if = "missing")]
    pub conclusion: Field<String>,
    #[serde(
        default,
        skip_serializing_if = "missing",
        deserialize_with = "optional"
    )]
    pub run_number: Field<f64>,
    #[serde(
        default,
        skip_serializing_if = "missing",
        deserialize_with = "optional"
    )]
    pub run_attempt: Field<f64>,
    #[serde(default, skip_serializing_if = "missing")]
    pub head_branch: Field<String>,
    pub head_sha: String,
    #[serde(default, skip_serializing_if = "missing")]
    pub head_commit: Field<HeadCommit>,
    pub html_url: Url,
    #[serde(default, skip_serializing_if = "missing")]
    pub run_started_at: Field<String>,
    #[serde(default, skip_serializing_if = "missing")]
    pub updated_at: Field<String>,
    #[serde(default, skip_serializing_if = "missing")]
    pub actor: Field<User>,
    #[serde(default, skip_serializing_if = "missing")]
    pub triggering_actor: Field<User>,
}

impl<'de> Deserialize<'de> for WorkflowRun {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            id: f64,
            #[serde(default, skip_serializing_if = "missing")]
            name: Field<String>,
            display_title: String,
            path: String,
            event: String,
            #[serde(default, skip_serializing_if = "missing")]
            status: Field<String>,
            #[serde(default, skip_serializing_if = "missing")]
            conclusion: Field<String>,
            #[serde(
                default,
                skip_serializing_if = "missing",
                deserialize_with = "optional"
            )]
            run_number: Field<f64>,
            #[serde(
                default,
                skip_serializing_if = "missing",
                deserialize_with = "optional"
            )]
            run_attempt: Field<f64>,
            #[serde(default, skip_serializing_if = "missing")]
            head_branch: Field<String>,
            head_sha: String,
            #[serde(default, skip_serializing_if = "missing")]
            head_commit: Field<HeadCommit>,
            html_url: Url,
            #[serde(default, skip_serializing_if = "missing")]
            run_started_at: Field<String>,
            #[serde(default, skip_serializing_if = "missing")]
            updated_at: Field<String>,
            #[serde(default, skip_serializing_if = "missing")]
            actor: Field<User>,
            #[serde(default, skip_serializing_if = "missing")]
            triggering_actor: Field<User>,
        }
        let value = serde_json::Value::deserialize(d)?;
        if !value.is_object() {
            return Err(serde::de::Error::custom("expected object"));
        }
        let fields = Fields::deserialize(value).map_err(serde::de::Error::custom)?;
        Ok(Self {
            id: fields.id,
            name: fields.name,
            display_title: fields.display_title,
            path: fields.path,
            event: fields.event,
            status: fields.status,
            conclusion: fields.conclusion,
            run_number: fields.run_number,
            run_attempt: fields.run_attempt,
            head_branch: fields.head_branch,
            head_sha: fields.head_sha,
            head_commit: fields.head_commit,
            html_url: fields.html_url,
            run_started_at: fields.run_started_at,
            updated_at: fields.updated_at,
            actor: fields.actor,
            triggering_actor: fields.triggering_actor,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WorkflowRunEvent {
    pub action: String,
    pub workflow_run: WorkflowRun,
}

impl<'de> Deserialize<'de> for WorkflowRunEvent {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            action: String,
            workflow_run: WorkflowRun,
        }
        let value = serde_json::Value::deserialize(d)?;
        if !value.is_object() {
            return Err(serde::de::Error::custom("expected object"));
        }
        let fields = Fields::deserialize(value).map_err(serde::de::Error::custom)?;
        Ok(Self {
            action: fields.action,
            workflow_run: fields.workflow_run,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Step {
    pub name: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "missing")]
    pub conclusion: Field<String>,
    pub number: f64,
}

impl<'de> Deserialize<'de> for Step {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            name: String,
            status: String,
            #[serde(default, skip_serializing_if = "missing")]
            conclusion: Field<String>,
            number: f64,
        }
        let value = serde_json::Value::deserialize(d)?;
        if !value.is_object() {
            return Err(serde::de::Error::custom("expected object"));
        }
        let fields = Fields::deserialize(value).map_err(serde::de::Error::custom)?;
        Ok(Self {
            name: fields.name,
            status: fields.status,
            conclusion: fields.conclusion,
            number: fields.number,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WorkflowJob {
    pub id: f64,
    pub run_id: f64,
    #[serde(
        default,
        skip_serializing_if = "missing",
        deserialize_with = "optional"
    )]
    pub run_attempt: Field<f64>,
    pub name: String,
    #[serde(default, skip_serializing_if = "missing")]
    pub workflow_name: Field<String>,
    pub status: String,
    #[serde(default, skip_serializing_if = "missing")]
    pub conclusion: Field<String>,
    #[serde(default, skip_serializing_if = "missing")]
    pub started_at: Field<String>,
    #[serde(default, skip_serializing_if = "missing")]
    pub completed_at: Field<String>,
    #[serde(default, skip_serializing_if = "missing")]
    pub html_url: Field<String>,
    #[serde(default, skip_serializing_if = "missing")]
    pub steps: Field<Vec<Step>>,
}

impl<'de> Deserialize<'de> for WorkflowJob {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            id: f64,
            run_id: f64,
            #[serde(
                default,
                skip_serializing_if = "missing",
                deserialize_with = "optional"
            )]
            run_attempt: Field<f64>,
            name: String,
            #[serde(default, skip_serializing_if = "missing")]
            workflow_name: Field<String>,
            status: String,
            #[serde(default, skip_serializing_if = "missing")]
            conclusion: Field<String>,
            #[serde(default, skip_serializing_if = "missing")]
            started_at: Field<String>,
            #[serde(default, skip_serializing_if = "missing")]
            completed_at: Field<String>,
            #[serde(default, skip_serializing_if = "missing")]
            html_url: Field<String>,
            #[serde(default, skip_serializing_if = "missing")]
            steps: Field<Vec<Step>>,
        }
        let value = serde_json::Value::deserialize(d)?;
        if !value.is_object() {
            return Err(serde::de::Error::custom("expected object"));
        }
        let fields = Fields::deserialize(value).map_err(serde::de::Error::custom)?;
        Ok(Self {
            id: fields.id,
            run_id: fields.run_id,
            run_attempt: fields.run_attempt,
            name: fields.name,
            workflow_name: fields.workflow_name,
            status: fields.status,
            conclusion: fields.conclusion,
            started_at: fields.started_at,
            completed_at: fields.completed_at,
            html_url: fields.html_url,
            steps: fields.steps,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WorkflowJobEvent {
    pub action: String,
    pub workflow_job: WorkflowJob,
}

impl<'de> Deserialize<'de> for WorkflowJobEvent {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            action: String,
            workflow_job: WorkflowJob,
        }
        let value = serde_json::Value::deserialize(d)?;
        if !value.is_object() {
            return Err(serde::de::Error::custom("expected object"));
        }
        let fields = Fields::deserialize(value).map_err(serde::de::Error::custom)?;
        Ok(Self {
            action: fields.action,
            workflow_job: fields.workflow_job,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    PullRequest(Box<PullRequestEvent>),
    PullRequestReview(Box<PullRequestReviewEvent>),
    WorkflowRun(Box<WorkflowRunEvent>),
    WorkflowJob(Box<WorkflowJobEvent>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IgnoreReason {
    Unparsed,
    Unhandled,
}

/// Extract the repository before tracking checks and event parsing.
pub fn repository_of(bytes: &[u8]) -> Option<RepositoryEvent> {
    let mut repository: RepositoryEvent = serde_json::from_slice(bytes).ok()?;
    if !matches!(&repository.installation, Field::Value(installation) if installation.id != 0.0) {
        repository.installation = Field::Missing;
    }
    Some(repository)
}

/// Parse event shapes after the caller has checked repository tracking.
pub fn parse_event(name: &str, bytes: &[u8]) -> Result<Event, IgnoreReason> {
    match name {
        "pull_request" => serde_json::from_slice(bytes).map(Event::PullRequest),
        "pull_request_review" => serde_json::from_slice(bytes).map(Event::PullRequestReview),
        "workflow_run" => serde_json::from_slice(bytes).map(Event::WorkflowRun),
        "workflow_job" => serde_json::from_slice(bytes).map(Event::WorkflowJob),
        _ => return Err(IgnoreReason::Unhandled),
    }
    .map_err(|_| IgnoreReason::Unparsed)
}
