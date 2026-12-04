//! Pure Discord cards with escaping at the integration boundary.
use super::message::{colours::*, *};
use crate::core::{pr::*, run::*, text::utf16_prefix, types::*};
use serde::Deserialize;
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(default)]
pub struct RenderOptions {
    pub interactive: bool,
    pub people: Vec<String>,
}
fn m(s: &str) -> String {
    md(s, 200)
}
fn c(s: &str) -> String {
    code(s, 100)
}
fn truth(s: &Option<String>) -> Option<&str> {
    s.as_deref().filter(|s| !s.is_empty())
}
fn suffix(s: &Option<String>, prefix: &str) -> String {
    truth(s)
        .map(|s| format!("{prefix}{}", m(s)))
        .unwrap_or_default()
}
fn num(n: Option<i64>) -> String {
    n.map(|n| n.to_string()).unwrap_or("?".into())
}
fn link(label: &str, url: &str) -> Link {
    Link {
        label: label.into(),
        url: url.into(),
    }
}
pub(super) fn plural(n: i64, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}
pub(super) fn since(from: i64, to: i64) -> String {
    let m = (((to - from) as f64 / 60000.0 + 0.5).floor().max(0.0)) as i64;
    let h = m / 60;
    if m < 60 {
        format!("{m}m")
    } else if h < 48 {
        format!("{h}h {}m", m % 60)
    } else {
        format!("{}d {}h", h / 24, h % 24)
    }
}
pub(super) fn label(kind: &RunKind, scope: &str, label: Option<&str>) -> String {
    if *kind == RunKind::Ci {
        format!("CI on {}", c(scope))
    } else {
        md(label.unwrap_or(&format!("deploy to {scope}")), 120)
    }
}
fn branches(p: &PrSnapshot) -> String {
    format!("{} ← {}", c(&p.base), c(&p.head))
}
fn size(p: &PrSnapshot) -> String {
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
pub fn render_pr(s: &PrState) -> DiscordMessage {
    let p = &s.pr;
    let names = |xs: Vec<String>| xs.iter().map(|x| m(x)).collect::<Vec<_>>().join(", ");
    let (emoji, accent, status) = match pr_phase(s) {
        PrPhase::Merged { by } => (
            "🟣",
            MERGED,
            format!("merged into {}{}", c(&p.base), suffix(&by, " by ")),
        ),
        PrPhase::Closed => ("⚫", CANCELLED, "closed".into()),
        PrPhase::Draft => ("⚪", NEUTRAL, "draft".into()),
        PrPhase::ChangesRequested { by } => {
            ("🔴", FAILURE, format!("changes requested by {}", names(by)))
        }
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
        PrPhase::Approved { by } => ("✅", SUCCESS, format!("approved by {}", names(by))),
        PrPhase::Open => ("⚪", NEUTRAL, "open".into()),
    };
    let mut lines = vec![
        format!("**{status}**"),
        format!(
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
        ),
    ];
    let reviewers = s
        .reviewers
        .iter()
        .map(|(login, r)| {
            format!(
                "{} {}",
                match r.state {
                    ReviewerState::Requested => "🟡",
                    ReviewerState::Approved => "✅",
                    ReviewerState::ChangesRequested => "🔴",
                    ReviewerState::Commented => "💬",
                    ReviewerState::Dismissed => "⚪",
                },
                m(login)
            )
        })
        .chain(s.teams.iter().map(|t| format!("🟡 team {}", m(t))))
        .collect::<Vec<_>>();
    if !reviewers.is_empty() {
        lines.push(format!("Reviewers: {}", reviewers.join(" · ")));
    }
    let mut timeline = vec![];
    if s.earlier > 0 {
        timeline.push(format!(
            "-# … {} earlier · full history on GitHub",
            s.earlier
        ));
    }
    timeline.extend(
        s.timeline
            .iter()
            .map(|e| format!("<t:{}:R> {}", e.at.div_euclid(1000), event_text(&e.event))),
    );
    let mut buttons = vec![];
    if !matches!(p.status, Some(PrStatus::Merged | PrStatus::Closed)) {
        buttons.push(link("Review changes", &format!("{}/files", p.url)));
    }
    buttons.push(link("Open PR", &p.url));
    message(&Card {
        accent,
        heading: format!("{emoji} #{} {}", p.number, md(&p.title, 150)),
        lines,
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
            "opened {}by {}",
            if *draft { "as a draft " } else { "" },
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
            truth(sha)
                .map(|s| c(&utf16_prefix(s, 7)))
                .unwrap_or("new commits".into()),
            commits
                .map(|n| format!(" · {} in total", plural(n, "commit")))
                .unwrap_or_default()
        ),
        PrEvent::Merged { base, by } => format!("🟣 merged into {}{}", c(base), suffix(by, " by ")),
        PrEvent::ReviewRequested { reviewer, team } => {
            if let Some(t) = truth(team) {
                format!("review requested → team {}", m(t))
            } else {
                format!(
                    "review requested → **{}**",
                    m(reviewer.as_deref().unwrap_or("?"))
                )
            }
        }
        PrEvent::ReviewRequestRemoved { reviewer, team } => {
            if let Some(t) = truth(team) {
                format!("review request removed: team {}", m(t))
            } else {
                format!(
                    "review request removed: {}",
                    m(reviewer.as_deref().unwrap_or("?"))
                )
            }
        }
        PrEvent::Approved { reviewer } => format!("✅ approved by **{}**", m(reviewer)),
        PrEvent::ChangesRequested { reviewer, said } => format!(
            "🔴 changes requested by **{}**{}",
            m(reviewer),
            truth(said)
                .map(|s| format!(": “{}”", md(s, 140)))
                .unwrap_or_default()
        ),
        PrEvent::Commented { reviewer, said } => truth(said)
            .map(|s| format!("💬 {}: “{}”", m(reviewer), md(s, 140)))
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
            truth(owner).map(m).unwrap_or("unknown".into())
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
fn ownership_actions(
    id: Option<i64>,
    open: bool,
    owner: &Option<String>,
    author: &Option<String>,
    people: &[String],
) -> Vec<Action> {
    let Some(id) = id.filter(|id| *id != 0 && open) else {
        return vec![];
    };
    let mut out = vec![Action {
        label: "🔧 I'll take it".into(),
        custom_id: format!("own:take:{id}"),
        primary: true,
    }];
    out.extend(
        people
            .iter()
            .filter(|p| p.to_lowercase() != owner.as_deref().unwrap_or("").to_lowercase())
            .take(4)
            .map(|p| Action {
                label: format!(
                    "{} {p}",
                    if p.to_lowercase() == author.as_deref().unwrap_or("").to_lowercase() {
                        "↩️ Hand back to"
                    } else {
                        "👉 Hand to"
                    }
                ),
                custom_id: format!("own:give:{p}:{id}"),
                primary: false,
            }),
    );
    out
}
fn commit_line(r: &RunSnapshot) -> String {
    if r.commit_known == Some(false) {
        return r
            .pr
            .filter(|n| *n != 0)
            .map(|n| format!("from #{n}"))
            .unwrap_or_default();
    }
    format!(
        "{}{}{}",
        c(&utf16_prefix(&r.sha, 7)),
        truth(&r.commit)
            .map(|s| format!(" {}", md(s, 120)))
            .unwrap_or_default(),
        if r.kind != RunKind::Ci {
            truth(&r.branch)
                .map(|b| format!(" · {}", c(b)))
                .unwrap_or_default()
        } else {
            String::new()
        }
    )
}
fn commit_button(r: &RunSnapshot) -> Vec<Link> {
    if r.commit_known == Some(false) {
        r.pr.filter(|n| *n != 0)
            .map(|n| {
                vec![link(
                    &format!("Open PR #{n}"),
                    &format!("https://github.com/{}/pull/{n}", r.repo),
                )]
            })
            .unwrap_or_default()
    } else {
        vec![link(
            "Commit",
            &format!("https://github.com/{}/commit/{}", r.repo, r.sha),
        )]
    }
}
fn incident_line(i: &IncidentView, r: &RunSnapshot) -> String {
    let from =
        i.pr.filter(|n| *n != 0)
            .map(|n| {
                format!(
                    " · from #{n}{}{}",
                    suffix(&i.author, " by "),
                    if truth(&i.merger).is_some() && i.merger != i.author {
                        suffix(&i.merger, ", merged by ")
                    } else {
                        String::new()
                    }
                )
            })
            .unwrap_or_default();
    if i.status == IncidentStatus::Resolved {
        if r.conclusion.as_deref() == Some("success") {
            format!(
                "✅ **fixes** the failure since run #{}{}",
                num(i.first_failure),
                suffix(&i.owner, " · owner was ")
            )
        } else {
            format!(
                "✅ **fixed** by run #{}{}{from}",
                num(i.resolved_by),
                suffix(&i.owner, " · owner ")
            )
        }
    } else {
        format!(
            "🔧 **owner: {}**{from}{}",
            truth(&i.owner).map(m).unwrap_or("unknown".into()),
            if i.failures > 1 {
                format!(" · still failing ({} failed runs)", i.failures)
            } else {
                String::new()
            }
        )
    }
}
fn job_line(j: &JobState) -> String {
    let name = format!("**{}**", md(&j.name, 80));
    let co = j.conclusion.as_deref().unwrap_or("");
    let took = duration(j.started_at, j.completed_at)
        .map(|s| format!(" · {s}"))
        .unwrap_or_default();
    if j.status == "completed" {
        match co {
            "success" => format!("✅ {name}{took}"),
            "skipped" => format!("⏭️ {name} · skipped"),
            x if FAILED.contains(&x) => format!(
                "❌ {name}{took}{}",
                truth(&j.failed_step)
                    .map(|s| format!(" · failed at “{}”", md(s, 80)))
                    .unwrap_or_default()
            ),
            _ => format!(
                "⏹️ {name} · {}",
                m(if co.is_empty() { "finished" } else { co }
                    .replace('_', " ")
                    .as_str())
            ),
        }
    } else if j.status == "in_progress" {
        format!(
            "⏳ {name} · running{}",
            j.started_at
                .filter(|n| *n != 0)
                .map(|n| format!(" since <t:{}:R>", n.div_euclid(1000)))
                .unwrap_or_default()
        )
    } else {
        format!("⏸️ {name} · {}", m(&j.status.replace('_', " ")))
    }
}
pub fn render_run(s: &RunState, opts: &RenderOptions) -> Option<DiscordMessage> {
    if !run_visible(s) {
        return None;
    }
    let r = s.run.as_ref()?;
    let co = r.conclusion.as_deref().unwrap_or("");
    let (emoji, accent, status) = if r.status != "completed" {
        ("🟡", WAITING, "running".into())
    } else if co == "success" {
        ("🟢", SUCCESS, "success".into())
    } else if FAILED.contains(&co) {
        ("🔴", FAILURE, co.replace('_', " "))
    } else {
        (
            "⚪",
            CANCELLED,
            m(&if co.is_empty() { "finished" } else { co }.replace('_', " ")),
        )
    };
    let mut jobs = s.jobs.iter().map(|(_, j)| j).collect::<Vec<_>>();
    jobs.sort_by(|a, b| {
        a.started_at
            .unwrap_or(a.seen)
            .cmp(&b.started_at.unwrap_or(b.seen))
            .then(a.name.cmp(&b.name))
    });
    let mut jl = jobs
        .iter()
        .take(30)
        .map(|j| job_line(j))
        .collect::<Vec<_>>();
    if jobs.len() > 30 {
        jl.push(format!("-# … {} more jobs on GitHub", jobs.len() - 30));
    }
    let mut meta = vec![format!("**{status}**")];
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
    if let Some(a) = truth(&r.actor) {
        meta.push(format!("by {}", m(a)));
    }
    if let Some(t) = r.started_at.filter(|n| *n != 0) {
        meta.push(format!("started <t:{}:R>", t.div_euclid(1000)));
    }
    if r.status == "completed"
        && let Some(d) = duration(r.started_at, r.updated_at)
    {
        meta.push(format!("took {d}"));
    }
    let mut lines = vec![];
    if r.kind == RunKind::Ci {
        lines.push(format!("**{}**", md(&r.title, 150)));
    }
    lines.push(meta.join(" · "));
    if let Some(i) = &s.incident {
        lines.push(incident_line(i, r));
    }
    let commit = commit_line(r);
    if !commit.is_empty() {
        lines.push(commit);
    }
    let mut buttons = vec![link("View run", &r.url)];
    buttons.extend(commit_button(r));
    if r.status == "completed"
        && co == "success"
        && r.kind == RunKind::Deploy
        && let Some(site) = truth(&r.site)
    {
        buttons.push(link("Open site", site));
    }
    let actions = if opts.interactive {
        s.incident
            .as_ref()
            .map(|i| {
                ownership_actions(
                    i.id,
                    i.status == IncidentStatus::Open,
                    &i.owner,
                    &i.author,
                    &opts.people,
                )
            })
            .unwrap_or_default()
    } else {
        vec![]
    };
    Some(message(&Card {
        accent,
        heading: if r.kind == RunKind::Ci {
            format!("{emoji} CI on {}", c(r.branch.as_deref().unwrap_or("?")))
        } else {
            format!("{emoji} {}", md(&r.title, 150))
        },
        lines,
        sections: if jl.is_empty() {
            vec![]
        } else {
            vec![jl.join("\n")]
        },
        footer: Some(m(&r.repo)),
        buttons,
        actions,
    }))
}
fn from(i: &IncidentInfo) -> String {
    if let Some(n) = i.pr.filter(|n| *n != 0) {
        format!(
            "from #{n}{}{}",
            suffix(&i.author, " by "),
            suffix(&i.merger, ", merged by ")
        )
    } else {
        suffix(&i.owner, "pushed by ")
    }
}
pub fn render_intent(intent: &Intent, opts: &RenderOptions) -> DiscordMessage {
    let mut card = Card::default();
    match intent {
        Intent::ReviewRequested { to, repo, pr, .. } => {
            card.accent = WAITING;
            card.heading = format!("🟡 Review requested: #{}", pr.number);
            card.lines = vec![
                format!("**{}**", m(&pr.title)),
                format!(
                    "{} → {} · {}{}",
                    m(&pr.author),
                    m(&to.login),
                    branches(pr),
                    size(pr)
                ),
            ];
            card.footer = Some(m(&repo.full_name));
            card.buttons = vec![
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
            card.accent = if approved { SUCCESS } else { FAILURE };
            card.heading = format!(
                "{}: #{}",
                if approved {
                    "✅ Approved"
                } else {
                    "🔴 Changes requested"
                },
                pr.number
            );
            card.lines = vec![
                format!("**{}**", m(&pr.title)),
                format!("by {}", m(reviewer)),
            ];
            if !approved {
                if let Some(s) = truth(said) {
                    card.lines.push(format!("> {}", md(s, 300)));
                }
                card.buttons.push(link("Open review", review_url));
            }
            card.buttons.push(link("Open PR", &pr.url));
            card.footer = Some(m(&repo.full_name));
        }
        Intent::IncidentOpened {
            repo,
            role,
            incident: i,
            run: r,
            failed_jobs,
            ..
        } => {
            card.accent = FAILURE;
            card.footer = Some(m(&repo.full_name));
            card.buttons.push(link("View run", &r.url));
            if let Some(url) = truth(&i.pr_url) {
                card.buttons
                    .push(link(&format!("Open PR #{}", num(i.pr)), url));
            }
            card.buttons.extend(
                commit_button(r)
                    .into_iter()
                    .filter(|b| !b.label.starts_with("Open PR")),
            );
            let failed = failed_jobs
                .iter()
                .map(|j| {
                    format!(
                        "❌ **{}**{}",
                        md(&j.name, 80),
                        truth(&j.step)
                            .map(|s| format!(" · failed at “{}”", md(s, 80)))
                            .unwrap_or_default()
                    )
                })
                .collect::<Vec<_>>();
            if *role == IncidentRole::Author {
                card.heading = format!(
                    "🔴 Your PR #{} broke {}",
                    num(i.pr),
                    label(&i.kind, &i.scope, i.label.as_deref())
                );
                card.lines.push(format!(
                    "run #{} · owner: **{}** (merged it)",
                    num(r.number),
                    truth(&i.owner).map(m).unwrap_or("unknown".into())
                ));
                card.lines.extend(failed);
            } else {
                card.heading = format!(
                    "🔴 {} failed: you own this",
                    label(&i.kind, &i.scope, i.label.as_deref())
                );
                card.lines.push(format!(
                    "run #{}{}",
                    num(r.number),
                    if r.commit_known == Some(false) {
                        String::new()
                    } else {
                        format!(
                            " · {}{}",
                            c(&utf16_prefix(&r.sha, 7)),
                            truth(&r.commit)
                                .map(|s| format!(" {}", md(s, 120)))
                                .unwrap_or_default()
                        )
                    }
                ));
                let f = from(i);
                if !f.is_empty() {
                    card.lines.push(f);
                }
                card.lines.extend(failed);
                card.lines.push(
                    "-# Fix it or hand it back. The incident closes itself on the next green run."
                        .into(),
                );
                if opts.interactive {
                    card.actions =
                        ownership_actions(Some(i.id), true, &i.owner, &i.author, &opts.people);
                }
            }
        }
        Intent::IncidentHanded {
            repo,
            by,
            incident: i,
            ..
        } => {
            card.accent = FAILURE;
            card.heading = format!(
                "👉 {} handed you: {}",
                m(by),
                label(&i.kind, &i.scope, i.label.as_deref())
            );
            card.lines.push(format!(
                "{} since run #{}",
                plural(i.failures, "failed run"),
                num(i.first_number)
            ));
            if let Some(n) = i.pr.filter(|n| *n != 0) {
                card.lines
                    .push(format!("from #{n}{}", suffix(&i.author, " by ")));
            }
            card.lines.push(format!(
                "-# Fix it or hand it on. It closes itself on the next green run of {}.",
                if i.kind == RunKind::Ci {
                    c(&i.scope)
                } else {
                    m(&i.scope)
                }
            ));
            card.footer = Some(m(&repo.full_name));
            if let Some(url) = truth(&i.pr_url) {
                card.buttons
                    .push(link(&format!("Open PR #{}", num(i.pr)), url));
            }
            if opts.interactive {
                card.actions =
                    ownership_actions(Some(i.id), true, &i.owner, &i.author, &opts.people);
            }
        }
        Intent::IncidentResolved {
            repo,
            incident: i,
            run: r,
            ..
        } => {
            card.accent = SUCCESS;
            card.heading = format!(
                "✅ Resolved: {}",
                label(&i.kind, &i.scope, i.label.as_deref())
            );
            card.lines.push(format!(
                "fixed by run #{} · {}{}",
                num(r.number),
                plural(i.failures, "failed run"),
                i.resolved_at
                    .filter(|n| *n != 0)
                    .map(|t| format!(" · broken for {}", since(i.opened_at, t)))
                    .unwrap_or_default()
            ));
            card.footer = Some(m(&repo.full_name));
            card.buttons.push(link("View run", &r.url));
        }
    }
    message(&card)
}
