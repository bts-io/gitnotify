//! Slack DMs for intents, as in cloud/src/slack/intents.ts (rendering only).

use serde::Deserialize;

use super::blocks::SlackMessage;
use crate::core::types::Intent;

/// intents.ts:6 SlackRenderOptions. Absent means not interactive and nobody linked.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(default)]
pub struct SlackRenderOptions {
    pub interactive: bool,
    /// GitHub logins linked in this workspace, in the order they are offered.
    pub people: Vec<String>,
}

use super::{
    blocks::{colours::*, *},
    render::*,
    text::mrkdwn,
};
use crate::core::{run::RunKind, text::utf16_prefix, types::*};
pub(super) fn ownership(
    id: Option<i64>,
    status: IncidentStatus,
    owner: Option<&str>,
    author: Option<&str>,
    people: &[String],
) -> Vec<SlackAction> {
    let Some(id) = id.filter(|n| *n != 0) else {
        return vec![];
    };
    if status != IncidentStatus::Open {
        return vec![];
    }
    let mut out = vec![SlackAction {
        label: "🔧 I'll take it".into(),
        action_id: format!("own:take:{id}"),
        primary: true,
    }];
    out.extend(
        people
            .iter()
            .filter(|p| p.to_lowercase() != owner.unwrap_or("").to_lowercase())
            .take(4)
            .map(|p| SlackAction {
                label: format!(
                    "{} {p}",
                    if p.to_lowercase() == author.unwrap_or("").to_lowercase() {
                        "↩️ Hand back to"
                    } else {
                        "👉 Hand to"
                    }
                ),
                action_id: format!("own:give:{p}:{id}"),
                primary: false,
            }),
    );
    out
}
fn link(label: &str, url: &str) -> Link {
    Link {
        label: label.into(),
        url: url.into(),
    }
}
fn from(i: &IncidentInfo) -> String {
    if let Some(n) = i.pr.filter(|n| *n != 0) {
        format!(
            "from #{n}{}{}",
            non(&i.author)
                .map(|s| format!(" by {}", m(s)))
                .unwrap_or_default(),
            non(&i.merger)
                .map(|s| format!(", merged by {}", m(s)))
                .unwrap_or_default()
        )
    } else {
        non(&i.owner)
            .map(|s| format!("pushed by {}", m(s)))
            .unwrap_or_default()
    }
}
pub fn render_slack_intent(intent: &Intent, opts: &SlackRenderOptions) -> SlackMessage {
    let mut out = SlackCard::default();
    match intent {
        Intent::ReviewRequested { to, repo, pr, .. } => {
            out.color = WAITING.into();
            out.heading = format!("🟡 Review requested: #{}", pr.number);
            out.lines = vec![
                format!("*{}*", m(&pr.title)),
                format!(
                    "{} → {} · {}{}",
                    m(&pr.author),
                    m(&to.login),
                    branches(pr),
                    size(pr)
                ),
            ];
            out.footer = Some(m(&repo.full_name));
            out.buttons = vec![
                link("Review changes", &format!("{}/files", pr.url)),
                link("Open PR", &pr.url),
            ];
        }
        Intent::ReviewResult {
            repo,
            pr,
            state,
            reviewer,
            said,
            review_url,
            ..
        } => {
            let approved = *state == ReviewOutcome::Approved;
            out.color = if approved { SUCCESS } else { FAILURE }.into();
            out.heading = format!(
                "{}: #{}",
                if approved {
                    "✅ Approved"
                } else {
                    "🔴 Changes requested"
                },
                pr.number
            );
            out.lines = vec![format!("*{}*", m(&pr.title)), format!("by {}", m(reviewer))];
            if !approved {
                if let Some(s) = non(said) {
                    out.lines.push(format!("> {}", mrkdwn(s, 300)));
                }
                out.buttons.push(link("Open review", review_url));
            }
            out.buttons.push(link("Open PR", &pr.url));
            out.footer = Some(m(&repo.full_name));
        }
        Intent::IncidentOpened {
            repo,
            role,
            incident: i,
            run: r,
            failed_jobs,
            ..
        } => {
            out.color = FAILURE.into();
            out.footer = Some(m(&repo.full_name));
            out.buttons.push(link("View run", &r.url));
            if let Some(url) = non(&i.pr_url) {
                out.buttons.push(link(
                    &format!(
                        "Open PR #{}",
                        i.pr.map(|n| n.to_string()).unwrap_or("undefined".into())
                    ),
                    url,
                ));
            }
            out.buttons.extend(
                commit_button(r)
                    .into_iter()
                    .filter(|b| !b.label.starts_with("Open PR")),
            );
            let failed = failed_jobs
                .iter()
                .map(|j| {
                    format!(
                        "❌ *{}*{}",
                        mrkdwn(&j.name, 80),
                        non(&j.step)
                            .map(|s| format!(" · failed at “{}”", mrkdwn(s, 80)))
                            .unwrap_or_default()
                    )
                })
                .collect::<Vec<_>>();
            let number = r.number.map(|n| n.to_string()).unwrap_or("?".into());
            if *role == IncidentRole::Author {
                out.heading = format!(
                    "🔴 Your PR #{} broke {}",
                    i.pr.map(|n| n.to_string()).unwrap_or("undefined".into()),
                    label(&i.kind, &i.scope, i.label.as_deref())
                );
                out.lines.push(format!(
                    "run #{number} · owner: *{}* (merged it)",
                    non(&i.owner).map(m).unwrap_or("unknown".into())
                ));
                out.lines.extend(failed);
            } else {
                out.heading = format!(
                    "🔴 {} failed: you own this",
                    label(&i.kind, &i.scope, i.label.as_deref())
                );
                out.lines.push(format!(
                    "run #{number}{}",
                    if r.commit_known == Some(false) {
                        String::new()
                    } else {
                        format!(
                            " · {}{}",
                            c(&utf16_prefix(&r.sha, 7)),
                            non(&r.commit)
                                .map(|s| format!(" {}", mrkdwn(s, 120)))
                                .unwrap_or_default()
                        )
                    }
                ));
                let f = from(i);
                if !f.is_empty() {
                    out.lines.push(f);
                }
                out.lines.extend(failed);
                out.lines.push(
                    "_Fix it or hand it back. The incident closes itself on the next green run._"
                        .into(),
                );
                if opts.interactive {
                    out.actions = ownership(
                        Some(i.id),
                        IncidentStatus::Open,
                        i.owner.as_deref(),
                        i.author.as_deref(),
                        &opts.people,
                    );
                }
            }
        }
        Intent::IncidentHanded {
            repo,
            by,
            incident: i,
            ..
        } => {
            out.color = FAILURE.into();
            out.heading = format!(
                "👉 {} handed you: {}",
                m(by),
                label(&i.kind, &i.scope, i.label.as_deref())
            );
            out.lines.push(format!(
                "{} since run #{}",
                plural(i.failures, "failed run"),
                i.first_number.map(|n| n.to_string()).unwrap_or("?".into())
            ));
            if let Some(n) = i.pr.filter(|n| *n != 0) {
                out.lines.push(format!(
                    "from #{n}{}",
                    non(&i.author)
                        .map(|s| format!(" by {}", m(s)))
                        .unwrap_or_default()
                ));
            }
            out.lines.push(format!(
                "_Fix it or hand it on. It closes itself on the next green run of {}._",
                if i.kind == RunKind::Ci {
                    c(&i.scope)
                } else {
                    m(&i.scope)
                }
            ));
            out.footer = Some(m(&repo.full_name));
            if let Some(url) = non(&i.pr_url) {
                out.buttons.push(link(
                    &format!(
                        "Open PR #{}",
                        i.pr.map(|n| n.to_string()).unwrap_or("undefined".into())
                    ),
                    url,
                ));
            }
            if opts.interactive {
                out.actions = ownership(
                    Some(i.id),
                    IncidentStatus::Open,
                    i.owner.as_deref(),
                    i.author.as_deref(),
                    &opts.people,
                );
            }
        }
        Intent::IncidentResolved {
            repo,
            incident: i,
            run,
            ..
        } => {
            out.color = SUCCESS.into();
            out.heading = format!(
                "✅ Resolved: {}",
                label(&i.kind, &i.scope, i.label.as_deref())
            );
            out.lines.push(format!(
                "fixed by run #{} · {}{}",
                run.number.map(|n| n.to_string()).unwrap_or("?".into()),
                plural(i.failures, "failed run"),
                i.resolved_at
                    .filter(|n| *n != 0)
                    .map(|t| format!(" · broken for {}", since(i.opened_at, t)))
                    .unwrap_or_default()
            ));
            out.footer = Some(m(&repo.full_name));
            out.buttons.push(link("View run", &run.url));
        }
    }
    card(&out)
}
