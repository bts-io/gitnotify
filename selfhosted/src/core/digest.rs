//! The digest's selection, as in cloud/src/core/digest.ts. Pure over stored rows.
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use super::incidents::IncidentRow;
use super::pr::{PrState, PrStatus, ReviewerState};
use super::run::RunKind;
use super::store::StoreError;
use super::types::IncidentStatus;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DigestIncident {
    pub id: i64,
    pub repo: String,
    pub kind: RunKind,
    pub scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    pub failures: i64,
    pub opened_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_number: Option<i64>,
    /// The reader owns it (always, in a personal digest).
    pub yours: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DigestPr {
    pub repo: String,
    pub number: i64,
    pub title: String,
    pub url: String,
    pub author: String,
    /// Who it waits on (reviews), or who asked for changes.
    pub people: Vec<String>,
    /// The oldest pending request, or the latest change request.
    pub since: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Digest {
    pub at: i64,
    pub since: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reader: Option<String>,
    pub open: Vec<DigestIncident>,
    pub resolved: Vec<DigestIncident>,
    pub reviews: Vec<DigestPr>,
    pub changes: Vec<DigestPr>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DigestInput {
    pub now: i64,
    pub since: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reader: Option<String>,
    pub prs: Vec<PrState>,
    pub incidents: Vec<IncidentRow>,
}

pub fn build_digest(input: &DigestInput) -> Digest {
    let reader = input.reader.as_deref();
    let mine = |row: &&IncidentRow| reader.is_none() || same(row.owner.as_deref(), reader);
    let item = |row: &IncidentRow| DigestIncident {
        id: row.id,
        repo: row.repo.clone(),
        kind: row.kind,
        scope: row.scope.clone(),
        label: row.label.clone().filter(|s| !s.is_empty()),
        owner: row.owner.clone().filter(|s| !s.is_empty()),
        pr: row.pr.filter(|&n| n != 0),
        pr_url: row.pr_url.clone().filter(|s| !s.is_empty()),
        failures: row.failures,
        opened_at: row.opened_at,
        resolved_at: row.resolved_at.filter(|&n| n != 0),
        resolved_number: row.resolved_number.filter(|&n| n != 0),
        yours: same(row.owner.as_deref(), reader),
    };
    let mut open: Vec<_> = input
        .incidents
        .iter()
        .filter(mine)
        .filter(|row| row.status == IncidentStatus::Open)
        .map(item)
        .collect();
    open.sort_by_key(|row| row.opened_at);
    let mut resolved: Vec<_> = input
        .incidents
        .iter()
        .filter(mine)
        .filter(|row| {
            let at = row.resolved_at.unwrap_or(0);
            row.status == IncidentStatus::Resolved && input.since < at && at <= input.now
        })
        .map(item)
        .collect();
    resolved.sort_by_key(|row| row.resolved_at.unwrap_or(0));

    let mut reviews = Vec::new();
    let mut changes = Vec::new();
    for state in &input.prs {
        let pr = &state.pr;
        if pr.status.is_some_and(|s| s != PrStatus::Open) || pr.draft == Some(true) {
            continue;
        }
        let entries = |status| {
            state
                .reviewers
                .iter()
                .filter(move |(_, r)| r.state == status)
                .collect::<Vec<_>>()
        };
        let asked = entries(ReviewerState::ChangesRequested);
        let (pending, since, destination) = if !asked.is_empty() {
            // A change request waits on the author, even if another reviewer is still requested.
            if reader.is_some() && !same(Some(&pr.author), reader) {
                continue;
            }
            let since = asked.iter().map(|(_, r)| r.at).max().unwrap();
            (asked, since, &mut changes)
        } else {
            let waiting = entries(ReviewerState::Requested);
            if waiting.is_empty()
                || (reader.is_some() && !waiting.iter().any(|(login, _)| same(Some(login), reader)))
            {
                continue;
            }
            let since = waiting.iter().map(|(_, r)| r.at).min().unwrap();
            (waiting, since, &mut reviews)
        };
        destination.push(DigestPr {
            repo: pr.repo.clone(),
            number: pr.number,
            title: pr.title.clone(),
            url: pr.url.clone(),
            author: pr.author.clone(),
            people: pending
                .into_iter()
                .map(|(login, _)| login.to_owned())
                .collect(),
            since,
        });
    }
    reviews.sort_by_key(|pr| pr.since);
    changes.sort_by_key(|pr| pr.since);
    Digest {
        at: input.now,
        since: input.since,
        reader: input.reader.clone(),
        open,
        resolved,
        reviews,
        changes,
    }
}

fn same(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) if !a.is_empty() && !b.is_empty() => {
            a.to_lowercase() == b.to_lowercase()
        }
        _ => false,
    }
}

pub fn is_empty(digest: &Digest) -> bool {
    digest.open.is_empty()
        && digest.resolved.is_empty()
        && digest.reviews.is_empty()
        && digest.changes.is_empty()
}

pub async fn digest_rows(
    db: &SqlitePool,
    repo_ids: &[i64],
    since: i64,
) -> Result<(Vec<PrState>, Vec<IncidentRow>), StoreError> {
    if repo_ids.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let ids = vec!["?"; repo_ids.len()].join(", ");
    let pr_sql = format!("SELECT state FROM entities WHERE repo_id IN ({ids}) AND key LIKE 'pr:%'");
    let mut prs = sqlx::query_scalar::<_, String>(&pr_sql);
    for id in repo_ids {
        prs = prs.bind(id);
    }
    let prs = prs
        .fetch_all(db)
        .await?
        .into_iter()
        .map(|state| serde_json::from_str(&state))
        .collect::<Result<Vec<_>, _>>()?;

    let incident_sql = format!(
        "SELECT * FROM incidents WHERE repo_id IN ({ids}) AND (status = 'open' OR resolved_at > ?) ORDER BY id"
    );
    let mut incidents = sqlx::query_as::<_, IncidentRow>(&incident_sql);
    for id in repo_ids {
        incidents = incidents.bind(id);
    }
    let incidents = incidents.bind(since).fetch_all(db).await?;
    Ok((prs, incidents))
}
