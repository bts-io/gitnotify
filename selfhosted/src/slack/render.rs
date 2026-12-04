//! Pure Slack cards for core state.
use super::blocks::{colours::*, *};
use super::intents::{SlackRenderOptions, ownership};
use super::text::mrkdwn;
use crate::core::{pr::*, run::*, text::utf16_prefix, types::IncidentStatus};
pub(super) fn m(s: &str) -> String {
    mrkdwn(s, 200)
}
pub(super) fn c(s: &str) -> String {
    code(s, 100)
}
pub(super) fn non(s: &Option<String>) -> Option<&str> {
    s.as_deref().filter(|s| !s.is_empty())
}
pub(super) fn plural(n: i64, w: &str) -> String {
    format!("{n} {w}{}", if n == 1 { "" } else { "s" })
}
pub(super) fn since(from: i64, to: i64) -> String {
    let n = (((to - from) as f64 / 60000.0 + 0.5).floor().max(0.0)) as i64;
    let h = n / 60;
    if n < 60 {
        format!("{n}m")
    } else if h < 48 {
        format!("{h}h {}m", n % 60)
    } else {
        format!("{}d {}h", h / 24, h % 24)
    }
}
pub(super) fn label(kind: &RunKind, scope: &str, label: Option<&str>) -> String {
    if *kind == RunKind::Ci {
        format!("CI on {}", c(scope))
    } else {
        mrkdwn(
            &label
                .map(str::to_string)
                .unwrap_or_else(|| format!("deploy to {scope}")),
            120,
        )
    }
}
pub(super) fn branches(p: &PrSnapshot) -> String {
    format!("{} ← {}", c(&p.base), c(&p.head))
}
pub(super) fn size(p: &PrSnapshot) -> String {
    match (p.additions, p.deletions) {
        (Some(a), Some(d)) => format!(
            " · +{a} −{d}{}",
            p.changed_files
                .map(|n| format!(" · {}", plural(n, "file")))
                .unwrap_or_default()
        ),
        _ => String::new(),
    }
}
fn names(v: &[String]) -> String {
    v.iter().map(|s| m(s)).collect::<Vec<_>>().join(", ")
}
pub fn render_slack_pr(s: &PrState) -> SlackMessage {
    let p = &s.pr;
    let (emoji, color, status) = match pr_phase(s) {
        PrPhase::Merged { by } => (
            "🟣",
            MERGED,
            format!(
                "merged into {}{}",
                c(&p.base),
                non(&by)
                    .map(|b| format!(" by {}", m(b)))
                    .unwrap_or_default()
            ),
        ),
        PrPhase::Closed => ("⚫", CANCELLED, "closed".into()),
        PrPhase::Draft => ("⚪", NEUTRAL, "draft".into()),
        PrPhase::ChangesRequested { by } => (
            "🔴",
            FAILURE,
            format!("changes requested by {}", names(&by)),
        ),
        PrPhase::Waiting { reviewers, teams } => (
            "🟡",
            WAITING,
            format!(
                "waiting for review → {}",
                reviewers
                    .iter()
                    .map(|r| m(r))
                    .chain(teams.iter().map(|t| format!("team {}", m(t))))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ),
        PrPhase::Approved { by } => ("✅", SUCCESS, format!("approved by {}", names(&by))),
        PrPhase::Open => ("⚪", NEUTRAL, "open".into()),
    };
    let reviewers = s
        .reviewers
        .iter()
        .map(|(l, r)| {
            format!(
                "{} {}",
                match r.state {
                    ReviewerState::Requested => "🟡",
                    ReviewerState::Approved => "✅",
                    ReviewerState::ChangesRequested => "🔴",
                    ReviewerState::Commented => "💬",
                    ReviewerState::Dismissed => "⚪",
                },
                m(l)
            )
        })
        .chain(s.teams.iter().map(|t| format!("🟡 team {}", m(t))))
        .collect::<Vec<_>>();
    let mut context = vec![format!(
        "{} · {}{}{}",
        m(&p.author),
        branches(p),
        size(p),
        if p.additions.is_some() && p.deletions.is_some() {
            p.commits
                .map(|n| format!(" · {}", plural(n, "commit")))
                .unwrap_or_default()
        } else {
            String::new()
        }
    )];
    if !reviewers.is_empty() {
        context.push(format!("Reviewers: {}", reviewers.join(" · ")));
    }
    let mut timeline = vec![];
    if s.earlier > 0 {
        timeline.push(format!(
            "_… {} earlier · full history on GitHub_",
            s.earlier
        ));
    }
    for e in &s.timeline {
        timeline.push(format!("{} {}", when(e.at), event_text(&e.event)));
    }
    let mut buttons = vec![];
    if !matches!(p.status, Some(PrStatus::Merged | PrStatus::Closed)) {
        buttons.push(Link {
            label: "Review changes".into(),
            url: format!("{}/files", p.url),
        });
    }
    buttons.push(Link {
        label: "Open PR".into(),
        url: p.url.clone(),
    });
    card(&SlackCard {
        color: color.into(),
        heading: format!("{emoji} #{} {}", p.number, mrkdwn(&p.title, 150)),
        lines: vec![format!("*{status}*")],
        context,
        sections: if timeline.is_empty() {
            vec![]
        } else {
            vec![timeline.join("\n")]
        },
        footer: Some(m(&p.repo)),
        buttons,
        ..Default::default()
    })
}
fn event_text(e: &PrEvent) -> String {
    match e {
        PrEvent::Opened { actor, draft } => format!(
            "opened{} by {}",
            if *draft { " as a draft" } else { "" },
            m(actor)
        ),
        PrEvent::Ready { actor } => format!("marked ready for review by {}", m(actor)),
        PrEvent::Draft { actor } => format!("converted to draft by {}", m(actor)),
        PrEvent::Reopened { actor } => format!("reopened by {}", m(actor)),
        PrEvent::Closed { actor } => format!("closed by {}", m(actor)),
        PrEvent::Title { actor } => format!("title changed by {}", m(actor)),
        PrEvent::Pushed {
            actor,
            sha,
            commits,
        } => format!(
            "{} pushed {}{}",
            m(actor),
            non(sha)
                .map(|s| c(&utf16_prefix(s, 7)))
                .unwrap_or("new commits".into()),
            commits
                .map(|n| format!(" · {} in total", plural(n, "commit")))
                .unwrap_or_default()
        ),
        PrEvent::Merged { base, by } => format!(
            "🟣 merged into {}{}",
            c(base),
            non(by).map(|b| format!(" by {}", m(b))).unwrap_or_default()
        ),
        PrEvent::ReviewRequested { reviewer, team } => format!(
            "review requested → {}",
            non(team)
                .map(|t| format!("team {}", m(t)))
                .unwrap_or_else(|| format!("*{}*", m(reviewer.as_deref().unwrap_or("?"))))
        ),
        PrEvent::ReviewRequestRemoved { reviewer, team } => format!(
            "review request removed: {}",
            non(team)
                .map(|t| format!("team {}", m(t)))
                .unwrap_or_else(|| m(reviewer.as_deref().unwrap_or("?")))
        ),
        PrEvent::Approved { reviewer } => format!("✅ approved by *{}*", m(reviewer)),
        PrEvent::ChangesRequested { reviewer, said } => format!(
            "🔴 changes requested by *{}*{}",
            m(reviewer),
            non(said)
                .map(|s| format!(": “{}”", mrkdwn(s, 140)))
                .unwrap_or_default()
        ),
        PrEvent::Commented { reviewer, said } => non(said)
            .map(|s| format!("💬 {}: “{}”", m(reviewer), mrkdwn(s, 140)))
            .unwrap_or_else(|| format!("💬 {} left review comments", m(reviewer))),
        PrEvent::Dismissed { reviewer } => format!("review by {} dismissed", m(reviewer)),
        PrEvent::IncidentOpened {
            kind,
            scope,
            label: l,
            run,
            owner,
        } => format!(
            "🔴 broke {}{} · owner {}",
            label(kind, scope, l.as_deref()),
            run.filter(|n| *n != 0)
                .map(|n| format!(" (run #{n})"))
                .unwrap_or_default(),
            non(owner).map(m).unwrap_or("unknown".into())
        ),
        PrEvent::IncidentFixed {
            kind,
            scope,
            label: l,
            run,
        } => format!(
            "✅ fixed {}{}",
            label(kind, scope, l.as_deref()),
            run.filter(|n| *n != 0)
                .map(|n| format!(" (run #{n})"))
                .unwrap_or_default()
        ),
        PrEvent::IncidentOwner {
            kind,
            scope,
            label: l,
            by,
            to,
        } => {
            if by == to {
                format!("🔧 {} took {}", m(by), label(kind, scope, l.as_deref()))
            } else {
                format!(
                    "👉 {} handed {} to {}",
                    m(by),
                    label(kind, scope, l.as_deref()),
                    m(to)
                )
            }
        }
    }
}
pub(super) fn commit_button(r: &RunSnapshot) -> Vec<Link> {
    if r.commit_known == Some(false) {
        r.pr.filter(|n| *n != 0)
            .map(|n| {
                vec![Link {
                    label: format!("Open PR #{n}"),
                    url: format!("https://github.com/{}/pull/{n}", r.repo),
                }]
            })
            .unwrap_or_default()
    } else {
        vec![Link {
            label: "Commit".into(),
            url: format!("https://github.com/{}/commit/{}", r.repo, r.sha),
        }]
    }
}
fn incident_line(i: &IncidentView, r: &RunSnapshot) -> String {
    let from =
        i.pr.filter(|n| *n != 0)
            .map(|n| {
                format!(
                    " · from #{n}{}{}",
                    non(&i.author)
                        .map(|s| format!(" by {}", m(s)))
                        .unwrap_or_default(),
                    non(&i.merger)
                        .filter(|s| Some(*s) != i.author.as_deref())
                        .map(|s| format!(", merged by {}", m(s)))
                        .unwrap_or_default()
                )
            })
            .unwrap_or_default();
    if i.status == IncidentStatus::Resolved {
        if r.conclusion.as_deref() == Some("success") {
            format!(
                "✅ *fixes* the failure since run #{}{}",
                i.first_failure.map(|n| n.to_string()).unwrap_or("?".into()),
                non(&i.owner)
                    .map(|s| format!(" · owner was {}", m(s)))
                    .unwrap_or_default()
            )
        } else {
            format!(
                "✅ *fixed* by run #{}{}{from}",
                i.resolved_by.map(|n| n.to_string()).unwrap_or("?".into()),
                non(&i.owner)
                    .map(|s| format!(" · owner {}", m(s)))
                    .unwrap_or_default()
            )
        }
    } else {
        format!(
            "🔧 *owner: {}*{from}{}",
            non(&i.owner).map(m).unwrap_or("unknown".into()),
            if i.failures > 1 {
                format!(" · still failing ({} failed runs)", i.failures)
            } else {
                String::new()
            }
        )
    }
}
pub fn render_slack_run(s: &RunState, opts: &SlackRenderOptions) -> Option<SlackMessage> {
    if !run_visible(s) {
        return None;
    }
    let r = s.run.as_ref()?;
    let con = r.conclusion.as_deref().unwrap_or("");
    let (emoji, color, status) = if r.status != "completed" {
        ("🟡", WAITING, "running".into())
    } else if con == "success" {
        ("🟢", SUCCESS, "success".into())
    } else if FAILED.contains(&con) {
        ("🔴", FAILURE, con.replace('_', " "))
    } else {
        (
            "⚪",
            CANCELLED,
            m(if con.is_empty() { "finished" } else { con }
                .replace('_', " ")
                .as_str()),
        )
    };
    let mut jobs = s.jobs.iter().map(|(_, job)| job).collect::<Vec<_>>();
    jobs.sort_by(|a, b| {
        a.started_at
            .unwrap_or(a.seen)
            .cmp(&b.started_at.unwrap_or(b.seen))
            .then(a.name.cmp(&b.name))
    });
    let mut job_lines = jobs
        .iter()
        .take(30)
        .map(|j| {
            let name = format!("*{}*", mrkdwn(&j.name, 80));
            let con = j.conclusion.as_deref().unwrap_or("");
            let took = duration(j.started_at, j.completed_at)
                .map(|s| format!(" · {s}"))
                .unwrap_or_default();
            if j.status == "completed" {
                match con {
                    "success" => format!("✅ {name}{took}"),
                    "skipped" => format!("⏭️ {name} · skipped"),
                    c if FAILED.contains(&c) => format!(
                        "❌ {name}{took}{}",
                        non(&j.failed_step)
                            .map(|s| format!(" · failed at “{}”", mrkdwn(s, 80)))
                            .unwrap_or_default()
                    ),
                    _ => format!(
                        "⏹️ {name} · {}",
                        m(&if con.is_empty() { "finished" } else { con }.replace('_', " "))
                    ),
                }
            } else if j.status == "in_progress" {
                format!(
                    "⏳ {name} · running{}",
                    j.started_at
                        .filter(|n| *n != 0)
                        .map(|n| format!(" since {}", when(n)))
                        .unwrap_or_default()
                )
            } else {
                format!("⏸️ {name} · {}", m(&j.status.replace('_', " ")))
            }
        })
        .collect::<Vec<_>>();
    if jobs.len() > 30 {
        job_lines.push(format!("_… {} more jobs on GitHub_", jobs.len() - 30));
    }
    let mut meta = vec![];
    if let Some(n) = r.number {
        meta.push(format!(
            "run #{n}{}",
            if s.attempt > 1 {
                format!(" · attempt {}", s.attempt)
            } else {
                String::new()
            }
        ));
    }
    if let Some(a) = non(&r.actor) {
        meta.push(format!("by {}", m(a)));
    }
    if let Some(n) = r.started_at.filter(|n| *n != 0) {
        meta.push(format!("started {}", when(n)));
    }
    if r.status == "completed"
        && let Some(t) = duration(r.started_at, r.updated_at)
    {
        meta.push(format!("took {t}"));
    }
    let commit = if r.commit_known == Some(false) {
        r.pr.filter(|n| *n != 0)
            .map(|n| format!("from #{n}"))
            .unwrap_or_default()
    } else {
        format!(
            "{}{}{}",
            c(&utf16_prefix(&r.sha, 7)),
            non(&r.commit)
                .map(|s| format!(" {}", mrkdwn(s, 120)))
                .unwrap_or_default(),
            non(&r.branch)
                .filter(|_| r.kind != RunKind::Ci)
                .map(|s| format!(" · {}", c(s)))
                .unwrap_or_default()
        )
    };
    let mut lines = vec![];
    if r.kind == RunKind::Ci {
        lines.push(format!("*{}*", mrkdwn(&r.title, 150)));
    }
    lines.push(format!("*{status}*"));
    if let Some(i) = &s.incident {
        lines.push(incident_line(i, r));
    }
    let mut buttons = vec![Link {
        label: "View run".into(),
        url: r.url.clone(),
    }];
    buttons.extend(commit_button(r));
    if r.status == "completed"
        && con == "success"
        && r.kind == RunKind::Deploy
        && let Some(site) = non(&r.site)
    {
        buttons.push(Link {
            label: "Open site".into(),
            url: site.into(),
        });
    }
    Some(card(&SlackCard {
        color: color.into(),
        heading: if r.kind == RunKind::Ci {
            format!("{emoji} CI on {}", c(r.branch.as_deref().unwrap_or("?")))
        } else {
            format!("{emoji} {}", mrkdwn(&r.title, 150))
        },
        lines,
        context: vec![meta.join(" · "), commit]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect(),
        sections: if job_lines.is_empty() {
            vec![]
        } else {
            vec![job_lines.join("\n")]
        },
        footer: Some(m(&r.repo)),
        buttons,
        actions: if opts.interactive {
            s.incident
                .as_ref()
                .map(|i| {
                    ownership(
                        i.id,
                        i.status,
                        i.owner.as_deref(),
                        i.author.as_deref(),
                        &opts.people,
                    )
                })
                .unwrap_or_default()
        } else {
            vec![]
        },
    }))
}
