//! From a GitHub event to facts and intents. Pure, with no platform dependencies.
use super::github::events::{self, Event, Field, PullRequest, User, WorkflowRun};
use super::pr::{
    PrEvent, PrFact, PrSnapshot, PrSnapshotPatch, PrStatus, PrTag, ReviewerFact, ReviewerFactState,
    TeamFact,
};
use super::run::{JobSnapshot, RunFact, RunKind, RunSnapshot, RunTag};
use super::text::{first_line_raw, word_bounded};
use super::time::parse_iso_ms;
use super::types::{
    EntityFact, IgnoredReason, Intent, Person, RepoRef, RepoSettings, ReviewOutcome, Routed,
    pr_entity, run_entity, safe_int,
};

/// Route a signature-checked payload, using `now` when it carries no usable time.
pub fn route(
    settings: Option<&RepoSettings>,
    event: &str,
    payload: &[u8],
    delivery: &str,
    now: i64,
) -> Routed {
    let repository = events::repository_of(payload).and_then(|e| {
        Some(RepoRef {
            id: safe_int(e.repository.id)?,
            full_name: e.repository.full_name,
            installation_id: match value(&e.installation) {
                Some(i) => Some(safe_int(i.id)?),
                None => None,
            },
        })
    });
    let Some(repo) = repository else {
        return Routed::Ignored {
            repo: None,
            reason: IgnoredReason::Unparsed,
        };
    };
    let Some(settings) = settings.filter(|s| s.repo_id == repo.id) else {
        return Routed::Ignored {
            repo: Some(repo),
            reason: IgnoredReason::UntrackedRepository,
        };
    };
    let parsed = match events::parse_event(event, payload) {
        Ok(e) => e,
        Err(reason) => {
            return Routed::Ignored {
                repo: Some(repo),
                reason: match reason {
                    events::IgnoreReason::Unparsed => IgnoredReason::Unparsed,
                    events::IgnoreReason::Unhandled => IgnoredReason::Unhandled,
                },
            };
        }
    };
    match route_event(settings, &repo, parsed, delivery, now) {
        Some((facts, intents)) if !facts.is_empty() || !intents.is_empty() => Routed::Work {
            repo,
            facts,
            intents,
        },
        Some(_) => Routed::Ignored {
            repo: Some(repo),
            reason: IgnoredReason::Unhandled,
        },
        None => Routed::Ignored {
            repo: Some(repo),
            reason: IgnoredReason::Unparsed,
        },
    }
}

fn route_event(
    settings: &RepoSettings,
    repo: &RepoRef,
    event: Event,
    id: &str,
    now: i64,
) -> Option<(Vec<EntityFact>, Vec<Intent>)> {
    let mut facts = Vec::new();
    let mut intents = Vec::new();
    match event {
        Event::PullRequest(e) => {
            let pr = &e.pull_request;
            let snap = snapshot(repo, pr)?;
            if let Some(u) = value(&e.requested_reviewer) {
                person(u)?;
            }
            let actor = value(&e.sender)
                .map(|u| u.login.clone())
                .unwrap_or_else(|| pr.user.login.clone());
            let at = opt_time(match e.action.as_str() {
                "opened" => &pr.created_at,
                "closed" => &pr.closed_at,
                _ => &pr.updated_at,
            })
            .unwrap_or(now);
            let mut reviewer = None;
            let mut team = None;
            let event = match e.action.as_str() {
                "opened" => Some(PrEvent::Opened {
                    actor: pr.user.login.clone(),
                    draft: value(&pr.draft) == Some(&true),
                }),
                "ready_for_review" => Some(PrEvent::Ready { actor }),
                "converted_to_draft" => Some(PrEvent::Draft { actor }),
                "reopened" => Some(PrEvent::Reopened { actor }),
                "synchronize" => Some(PrEvent::Pushed {
                    actor,
                    sha: value(&e.after)
                        .or_else(|| value(&pr.head.sha))
                        .filter(|s| !s.is_empty())
                        .cloned(),
                    commits: snap.commits,
                }),
                "closed" if value(&pr.merged) == Some(&true) => Some(PrEvent::Merged {
                    base: pr.base.r#ref.clone(),
                    by: value(&pr.merged_by).map(|u| u.login.clone()),
                }),
                "closed" => Some(PrEvent::Closed { actor }),
                "edited" if value(&e.changes).and_then(|c| value(&c.title)).is_some() => {
                    Some(PrEvent::Title { actor })
                }
                "review_requested" | "review_request_removed" => {
                    let add = e.action == "review_requested";
                    let (login, name) = if let Some(t) = value(&e.requested_team) {
                        team = Some(TeamFact {
                            name: t.name.clone(),
                            add,
                        });
                        (None, Some(t.name.clone()))
                    } else if let Some(u) =
                        value(&e.requested_reviewer).filter(|u| add || !u.login.is_empty())
                    {
                        reviewer = Some(ReviewerFact {
                            login: u.login.clone(),
                            state: if add {
                                ReviewerFactState::Requested
                            } else {
                                ReviewerFactState::Removed
                            },
                        });
                        if add {
                            intents.push(Intent::ReviewRequested {
                                key: format!("{id}:review:{}", u.login),
                                to: person(u)?,
                                repo: repo.clone(),
                                pr: snap.clone(),
                            });
                        }
                        (Some(u.login.clone()), None)
                    } else {
                        return Some((facts, intents));
                    };
                    Some(if add {
                        PrEvent::ReviewRequested {
                            reviewer: login,
                            team: name,
                        }
                    } else {
                        PrEvent::ReviewRequestRemoved {
                            reviewer: login,
                            team: name,
                        }
                    })
                }
                _ => None,
            };
            if let Some(event) = event {
                facts.push(pr_fact(repo, &snap, id, at, event, reviewer, team));
            }
        }
        Event::PullRequestReview(e) => {
            let pr = &e.pull_request;
            let snap = snapshot(repo, pr)?;
            let reviewer = e.review.user.login.clone();
            let at = value(&e.review.submitted_at)
                .or_else(|| value(&pr.updated_at))
                .and_then(|s| parse_iso_ms(s))
                .unwrap_or(now);
            let said = first_line_raw(value(&e.review.body).map(String::as_str), 300);
            let (event, state) = if e.action == "dismissed" {
                (
                    PrEvent::Dismissed {
                        reviewer: reviewer.clone(),
                    },
                    ReviewerFactState::Dismissed,
                )
            } else if e.action == "submitted" {
                match e.review.state.to_lowercase().as_str() {
                    "approved" | "changes_requested" => {
                        let approved = e.review.state.to_lowercase() == "approved";
                        intents.push(Intent::ReviewResult {
                            key: format!("{id}:result:{}", pr.user.login),
                            to: person(&pr.user)?,
                            repo: repo.clone(),
                            pr: snap.clone(),
                            state: if approved {
                                ReviewOutcome::Approved
                            } else {
                                ReviewOutcome::ChangesRequested
                            },
                            reviewer: reviewer.clone(),
                            said: said.clone(),
                            review_url: e.review.html_url.0.clone(),
                        });
                        if approved {
                            (
                                PrEvent::Approved {
                                    reviewer: reviewer.clone(),
                                },
                                ReviewerFactState::Approved,
                            )
                        } else {
                            (
                                PrEvent::ChangesRequested {
                                    reviewer: reviewer.clone(),
                                    said,
                                },
                                ReviewerFactState::ChangesRequested,
                            )
                        }
                    }
                    "commented" => (
                        PrEvent::Commented {
                            reviewer: reviewer.clone(),
                            said,
                        },
                        ReviewerFactState::Commented,
                    ),
                    _ => return Some((facts, intents)),
                }
            } else {
                return Some((facts, intents));
            };
            facts.push(pr_fact(
                repo,
                &snap,
                id,
                at,
                event,
                Some(ReviewerFact {
                    login: reviewer,
                    state,
                }),
                None,
            ));
        }
        Event::WorkflowRun(e) => {
            let run = &e.workflow_run;
            let run_id = safe_int(run.id)?;
            let run_number = number(&run.run_number)?;
            let attempt = number(&run.run_attempt)?.unwrap_or(1);
            let file = run.path.split('@').next().unwrap_or(&run.path);
            let kind = if is_workflow(
                settings.deploy_path.as_deref(),
                file,
                file.ends_with("deploy.yml") || file.ends_with("deploy.yaml"),
            ) {
                RunKind::Deploy
            } else if is_workflow(
                settings.ci_path.as_deref(),
                file,
                file == "ci.yml"
                    || file == "ci.yaml"
                    || file.ends_with("/ci.yml")
                    || file.ends_with("/ci.yaml"),
            ) {
                RunKind::Ci
            } else {
                return Some((facts, intents));
            };
            let via_ci = kind == RunKind::Deploy && run.event == "workflow_run";
            let environment = environment_for(settings, run);
            let branch = if via_ci {
                None
            } else {
                value(&run.head_branch).cloned()
            };
            let site = if kind == RunKind::Deploy {
                environment
                    .as_deref()
                    .filter(|e| !e.is_empty())
                    .and_then(|e| settings.sites.as_ref()?.get(e))
                    .cloned()
            } else {
                None
            };
            let scope = if kind == RunKind::Deploy {
                environment
                    .or_else(|| branch.clone())
                    .or_else(|| Some("deploy".into()))
            } else {
                branch.clone()
            };
            let snap = RunSnapshot {
                repo: repo.full_name.clone(),
                repo_id: repo.id,
                kind,
                ignored: kind == RunKind::Ci && run.event != "push",
                title: run.display_title.clone(),
                number: run_number,
                status: value(&run.status)
                    .cloned()
                    .unwrap_or_else(|| "queued".into()),
                conclusion: value(&run.conclusion).cloned(),
                branch,
                sha: run.head_sha.clone(),
                commit: if via_ci {
                    None
                } else {
                    first_line_raw(value(&run.head_commit).map(|c| c.message.as_str()), 200)
                },
                commit_known: Some(!via_ci),
                pr: merge_pr(&run.display_title),
                url: run.html_url.0.clone(),
                actor: value(&run.triggering_actor)
                    .or_else(|| value(&run.actor))
                    .map(|u| u.login.clone()),
                started_at: opt_time(&run.run_started_at),
                updated_at: opt_time(&run.updated_at),
                site,
                scope,
            };
            facts.push(EntityFact::Run {
                entity: run_entity(repo.id, run_id, attempt),
                repo_id: repo.id,
                run_id,
                attempt,
                fact: RunFact {
                    kind: RunTag::Run,
                    id: id.into(),
                    at: snap.updated_at.unwrap_or(now),
                    run: Some(snap),
                    job: None,
                    incident: None,
                },
            });
        }
        Event::WorkflowJob(e) => {
            let job = &e.workflow_job;
            let job_id = safe_int(job.id)?;
            let run_id = safe_int(job.run_id)?;
            let attempt = number(&job.run_attempt)?.unwrap_or(1);
            let failed = value(&job.steps).and_then(|steps| {
                steps.iter().find(|s| {
                    matches!(
                        value(&s.conclusion).map(String::as_str),
                        Some("failure" | "timed_out" | "cancelled")
                    )
                })
            });
            let started_at = opt_time(&job.started_at);
            let completed_at = opt_time(&job.completed_at);
            facts.push(EntityFact::Run {
                entity: run_entity(repo.id, run_id, attempt),
                repo_id: repo.id,
                run_id,
                attempt,
                fact: RunFact {
                    kind: RunTag::Run,
                    id: id.into(),
                    at: completed_at.or(started_at).unwrap_or(now),
                    run: None,
                    incident: None,
                    job: Some(JobSnapshot {
                        id: job_id,
                        name: job.name.clone(),
                        status: job.status.clone(),
                        conclusion: value(&job.conclusion).cloned(),
                        started_at,
                        completed_at,
                        failed_step: failed.map(|s| s.name.clone()),
                        url: value(&job.html_url).cloned(),
                    }),
                },
            });
        }
    }
    Some((facts, intents))
}

fn value<T>(field: &Field<T>) -> Option<&T> {
    if let Field::Value(v) = field {
        Some(v)
    } else {
        None
    }
}

fn number(field: &Field<f64>) -> Option<Option<i64>> {
    match value(field) {
        Some(&v) => safe_int(v).map(Some),
        None => Some(None),
    }
}

fn person(u: &User) -> Option<Person> {
    Some(Person {
        login: u.login.clone(),
        id: number(&u.id)?.filter(|&n| n != 0),
    })
}

fn opt_time(field: &Field<String>) -> Option<i64> {
    value(field).and_then(|s| parse_iso_ms(s))
}

fn snapshot(repo: &RepoRef, pr: &PullRequest) -> Option<PrSnapshot> {
    person(&pr.user)?;
    Some(PrSnapshot {
        repo: repo.full_name.clone(),
        repo_id: repo.id,
        number: safe_int(pr.number)?,
        title: pr.title.clone(),
        url: pr.html_url.0.clone(),
        author: pr.user.login.clone(),
        base: pr.base.r#ref.clone(),
        head: pr.head.r#ref.clone(),
        draft: value(&pr.draft).copied(),
        status: if value(&pr.merged) == Some(&true) {
            Some(PrStatus::Merged)
        } else {
            match value(&pr.state).map(String::as_str) {
                Some("closed") => Some(PrStatus::Closed),
                Some("open") => Some(PrStatus::Open),
                _ => None,
            }
        },
        merged_by: value(&pr.merged_by).map(|u| u.login.clone()),
        merge_sha: if value(&pr.merged) == Some(&true) {
            value(&pr.merge_commit_sha).cloned()
        } else {
            None
        },
        additions: number(&pr.additions)?,
        deletions: number(&pr.deletions)?,
        changed_files: number(&pr.changed_files)?,
        commits: number(&pr.commits)?,
    })
}

fn pr_fact(
    repo: &RepoRef,
    s: &PrSnapshot,
    id: &str,
    at: i64,
    event: PrEvent,
    reviewer: Option<ReviewerFact>,
    team: Option<TeamFact>,
) -> EntityFact {
    EntityFact::Pr {
        entity: pr_entity(repo.id, s.number),
        repo_id: repo.id,
        fact: PrFact {
            kind: PrTag::Pr,
            id: id.into(),
            at,
            event: Some(event),
            reviewer,
            team,
            only_if_exists: None,
            pr: PrSnapshotPatch {
                repo: s.repo.clone(),
                repo_id: s.repo_id,
                number: s.number,
                title: Some(s.title.clone()),
                url: s.url.clone(),
                author: Some(s.author.clone()),
                base: Some(s.base.clone()),
                head: Some(s.head.clone()),
                draft: s.draft,
                status: s.status,
                merged_by: s.merged_by.clone(),
                merge_sha: s.merge_sha.clone(),
                additions: s.additions,
                deletions: s.deletions,
                changed_files: s.changed_files,
                commits: s.commits,
            },
        },
    }
}

fn is_workflow(path: Option<&str>, file: &str, fallback: bool) -> bool {
    path.filter(|s| !s.is_empty())
        .map_or(fallback, |p| p == file)
}

fn environment_for(settings: &RepoSettings, run: &WorkflowRun) -> Option<String> {
    let mut names = Vec::new();
    if let Some(sites) = &settings.sites {
        names.extend(sites.iter().map(|(k, _)| k));
    }
    if let Some(branches) = &settings.branches {
        for (_, name) in branches.iter() {
            if !names.contains(&name.as_str()) {
                names.push(name);
            }
        }
    }
    let title = run.display_title.to_lowercase();
    for name in names {
        if word_bounded(&title, &name.to_lowercase()) {
            return Some(name.to_owned());
        }
    }
    if run.event == "workflow_run" {
        return None;
    }
    settings
        .branches
        .as_ref()?
        .get(value(&run.head_branch)?)
        .cloned()
}

fn merge_pr(title: &str) -> Option<i64> {
    for (start, _) in title.match_indices("Merge pull request #") {
        let tail = &title[start + "Merge pull request #".len()..];
        let count = tail.bytes().take_while(u8::is_ascii_digit).count();
        if count > 0 {
            return safe_int(tail[..count].parse::<f64>().ok()?).filter(|&n| n != 0);
        }
    }
    None
}
