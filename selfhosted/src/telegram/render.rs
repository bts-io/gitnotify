//! Telegram's PR and run cards, as in cloud/src/telegram/render.ts. Pure. All text from GitHub is escaped here.

use serde::Deserialize;

use super::cards::TelegramMessage;
use crate::core::pr::PrState;
use crate::core::run::RunState;

/// render.ts:20 TelegramRenderOptions. Absent means not interactive and nobody linked.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(default)]
pub struct TelegramRenderOptions {
    pub interactive: bool,
    /// GitHub logins linked in this group, in the order they are offered.
    pub people: Vec<String>,
}

/// render.ts:39 renderTelegramPr.
pub fn render_telegram_pr(s: &PrState) -> TelegramMessage {
    let p = &s.pr;
    let names = |v: Vec<String>| v.iter().map(|s| h(s)).collect::<Vec<_>>().join(", ");
    let (emoji, status) = match pr_phase(s) {
        PrPhase::Merged { by } => (
            "🟣",
            format!(
                "merged into {}{}",
                c(&p.base),
                truth(by.as_deref()).map_or(String::new(), |s| format!(" by {}", h(s)))
            ),
        ),
        PrPhase::Closed => ("⚫", "closed".into()),
        PrPhase::Draft => ("⚪", "draft".into()),
        PrPhase::ChangesRequested { by } => ("🔴", format!("changes requested by {}", names(by))),
        PrPhase::Approved { by } => ("✅", format!("approved by {}", names(by))),
        PrPhase::Waiting { reviewers, teams } => {
            let mut v = reviewers.iter().map(|s| h(s)).collect::<Vec<_>>();
            v.extend(teams.iter().map(|s| format!("team {}", h(s))));
            ("🟡", format!("waiting for review → {}", v.join(", ")))
        }
        PrPhase::Open => ("⚪", "open".into()),
    };
    let mut reviewers = s
        .reviewers
        .iter()
        .map(|(n, r)| {
            format!(
                "{} {}",
                match r.state {
                    ReviewerState::Requested => "🟡",
                    ReviewerState::Approved => "✅",
                    ReviewerState::ChangesRequested => "🔴",
                    ReviewerState::Commented => "💬",
                    ReviewerState::Dismissed => "⚪",
                },
                h(n)
            )
        })
        .collect::<Vec<_>>();
    reviewers.extend(s.teams.iter().map(|t| format!("🟡 team {}", h(t))));
    let mut lines = vec![
        format!("<b>{status}</b>"),
        format!(
            "{} · {}{}{}",
            h(&p.author),
            branches(p),
            size(p),
            if p.additions.is_some() && p.deletions.is_some() {
                p.commits
                    .map_or(String::new(), |n| format!(" · {}", plural(n, "commit")))
            } else {
                String::new()
            }
        ),
    ];
    if !reviewers.is_empty() {
        lines.push(format!("Reviewers: {}", reviewers.join(" · ")));
    }
    let mut timeline = vec![];
    if s.earlier > 0 {
        timeline.push(format!(
            "<i>… {} earlier · full history on GitHub</i>",
            s.earlier
        ));
    }
    timeline.extend(
        s.timeline
            .iter()
            .map(|e| format!("{} {}", when(e.at), event(&e.event))),
    );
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
    card(&TelegramCard {
        heading: format!("{emoji} #{} {}", p.number, html(&p.title, 150)),
        lines,
        sections: if timeline.is_empty() {
            vec![]
        } else {
            vec![timeline.join("\n")]
        },
        footer: Some(h(&p.repo)),
        buttons,
        ..Default::default()
    })
}

/// render.ts:192 renderTelegramRun. None when the run is not shown.
pub fn render_telegram_run(s: &RunState, opts: &TelegramRenderOptions) -> Option<TelegramMessage> {
    if !run_visible(s) {
        return None;
    }
    let r = s.run.as_ref()?;
    let co = r.conclusion.as_deref().unwrap_or("");
    let (emoji, status) = if r.status != "completed" {
        ("🟡", "running".into())
    } else if co == "success" {
        ("🟢", "success".into())
    } else if FAILED.contains(&co) {
        ("🔴", co.replace('_', " "))
    } else {
        (
            "⚪",
            h(&if co.is_empty() { "finished" } else { co }.replace('_', " ")),
        )
    };
    let mut meta = vec![format!("<b>{status}</b>")];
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
    if let Some(a) = truth(r.actor.as_deref()) {
        meta.push(format!("by {}", h(a)));
    }
    if let Some(t) = r.started_at.filter(|n| *n != 0) {
        meta.push(format!("started {}", when(t)));
    }
    if r.status == "completed"
        && let Some(t) = duration(r.started_at, r.updated_at)
    {
        meta.push(format!("took {t}"));
    }
    let mut lines = vec![];
    if r.kind == RunKind::Ci {
        lines.push(format!("<b>{}</b>", html(&r.title, 150)));
    }
    lines.push(meta.join(" · "));
    if let Some(i) = &s.incident {
        lines.push(incident(i, r));
    }
    let commit = if r.commit_known == Some(false) {
        r.pr.filter(|n| *n != 0)
            .map_or(String::new(), |n| format!("from #{n}"))
    } else {
        format!(
            "{}{}{}",
            c(&utf16_prefix(&r.sha, 7)),
            truth(r.commit.as_deref()).map_or(String::new(), |s| format!(" {}", html(s, 120))),
            truth(r.branch.as_deref())
                .filter(|_| r.kind != RunKind::Ci)
                .map_or(String::new(), |s| format!(" · {}", c(s)))
        )
    };
    if !commit.is_empty() {
        lines.push(commit);
    }
    let mut jobs = s.jobs.iter().map(|(_, j)| j).collect::<Vec<_>>();
    jobs.sort_by(|a, b| {
        a.started_at
            .unwrap_or(a.seen)
            .cmp(&b.started_at.unwrap_or(b.seen))
            .then(a.name.cmp(&b.name))
    });
    let mut jl = jobs.iter().take(30).map(|j| job(j)).collect::<Vec<_>>();
    if jobs.len() > 30 {
        jl.push(format!("<i>… {} more jobs on GitHub</i>", jobs.len() - 30));
    }
    let mut buttons = vec![Link {
        label: "View run".into(),
        url: r.url.clone(),
    }];
    buttons.extend(commit_button(r));
    if r.status == "completed"
        && co == "success"
        && r.kind == RunKind::Deploy
        && let Some(site) = truth(r.site.as_deref())
    {
        buttons.push(Link {
            label: "Open site".into(),
            url: site.into(),
        });
    }
    Some(card(&TelegramCard {
        heading: if r.kind == RunKind::Ci {
            format!("{emoji} CI on {}", c(r.branch.as_deref().unwrap_or("?")))
        } else {
            format!("{emoji} {}", html(&r.title, 150))
        },
        lines,
        sections: if jl.is_empty() {
            vec![]
        } else {
            vec![jl.join("\n")]
        },
        footer: Some(h(&r.repo)),
        buttons,
        actions: if opts.interactive {
            s.incident.as_ref().map_or(vec![], |i| {
                ownership(
                    i.id,
                    i.status,
                    i.owner.as_deref(),
                    i.author.as_deref(),
                    &opts.people,
                )
            })
        } else {
            vec![]
        },
    }))
}

use super::cards::{CallbackAction, Link, TelegramCard, callback_fits, card, code, when};
use super::text::html;
use crate::core::pr::{PrEvent, PrPhase, PrSnapshot, PrStatus, ReviewerState, pr_phase};
use crate::core::run::{
    FAILED, IncidentView, JobState, RunKind, RunSnapshot, duration, run_visible,
};
use crate::core::text::utf16_prefix;
use crate::core::types::IncidentStatus;
pub(super) fn h(s: &str) -> String {
    html(s, 200)
}
pub(super) fn c(s: &str) -> String {
    code(s, 100)
}
pub(super) fn truth(s: Option<&str>) -> Option<&str> {
    s.filter(|s| !s.is_empty())
}
pub(super) fn plural(n: i64, word: &str) -> String {
    format!(
        "{n} {}",
        if word == "person" {
            if n == 1 {
                "person".into()
            } else {
                "people".into()
            }
        } else {
            format!("{word}{}", if n == 1 { "" } else { "s" })
        }
    )
}
pub(super) fn label(kind: &RunKind, scope: &str, label: Option<&str>) -> String {
    if *kind == RunKind::Ci {
        format!("CI on {}", c(scope))
    } else {
        html(label.unwrap_or(&format!("deploy to {scope}")), 120)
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
                .map_or(String::new(), |n| format!(" · {}", plural(n, "file")))
        ),
        _ => String::new(),
    }
}
pub(super) fn since(from: i64, to: i64) -> String {
    let m = (((to as f64 - from as f64) / 60000.0 + 0.5).floor().max(0.0)) as i64;
    let h = m / 60;
    if m < 60 {
        format!("{m}m")
    } else if h < 48 {
        format!("{h}h {}m", m % 60)
    } else {
        format!("{}d {}h", h / 24, h % 24)
    }
}
fn event(e: &PrEvent) -> String {
    use PrEvent::*;
    match e {
        Opened { actor, draft } => format!(
            "opened {}by {}",
            if *draft { "as a draft " } else { "" },
            h(actor)
        ),
        Ready { actor } => format!("marked ready for review by {}", h(actor)),
        Draft { actor } => format!("converted to draft by {}", h(actor)),
        Reopened { actor } => format!("reopened by {}", h(actor)),
        Closed { actor } => format!("closed by {}", h(actor)),
        Title { actor } => format!("title changed by {}", h(actor)),
        Pushed {
            actor,
            sha,
            commits,
        } => format!(
            "{} pushed {}{}",
            h(actor),
            truth(sha.as_deref()).map_or("new commits".into(), |s| c(&utf16_prefix(s, 7))),
            commits.map_or(String::new(), |n| format!(
                " · {} in total",
                plural(n, "commit")
            ))
        ),
        Merged { base, by } => format!(
            "🟣 merged into {}{}",
            c(base),
            truth(by.as_deref()).map_or(String::new(), |s| format!(" by {}", h(s)))
        ),
        ReviewRequested { reviewer, team } => truth(team.as_deref()).map_or_else(
            || {
                format!(
                    "review requested → <b>{}</b>",
                    h(reviewer.as_deref().unwrap_or("?"))
                )
            },
            |s| format!("review requested → team {}", h(s)),
        ),
        ReviewRequestRemoved { reviewer, team } => truth(team.as_deref()).map_or_else(
            || {
                format!(
                    "review request removed: {}",
                    h(reviewer.as_deref().unwrap_or("?"))
                )
            },
            |s| format!("review request removed: team {}", h(s)),
        ),
        Approved { reviewer } => format!("✅ approved by <b>{}</b>", h(reviewer)),
        ChangesRequested { reviewer, said } => format!(
            "🔴 changes requested by <b>{}</b>{}",
            h(reviewer),
            truth(said.as_deref()).map_or(String::new(), |s| format!(": “{}”", html(s, 140)))
        ),
        Commented { reviewer, said } => truth(said.as_deref()).map_or_else(
            || format!("💬 {} left review comments", h(reviewer)),
            |s| format!("💬 {}: “{}”", h(reviewer), html(s, 140)),
        ),
        Dismissed { reviewer } => format!("review by {} dismissed", h(reviewer)),
        IncidentOpened {
            kind,
            scope,
            label: l,
            run,
            owner,
        } => format!(
            "🔴 broke {}{} · owner {}",
            label(kind, scope, l.as_deref()),
            run.filter(|n| *n != 0)
                .map_or(String::new(), |n| format!(" (run #{n})")),
            truth(owner.as_deref()).map_or("unknown".into(), h)
        ),
        IncidentFixed {
            kind,
            scope,
            label: l,
            run,
        } => format!(
            "✅ fixed {}{}",
            label(kind, scope, l.as_deref()),
            run.filter(|n| *n != 0)
                .map_or(String::new(), |n| format!(" (run #{n})"))
        ),
        IncidentOwner {
            kind,
            scope,
            label: l,
            by,
            to,
        } => {
            if by == to {
                format!("🔧 {} took {}", h(by), label(kind, scope, l.as_deref()))
            } else {
                format!(
                    "👉 {} handed {} to {}",
                    h(by),
                    label(kind, scope, l.as_deref()),
                    h(to)
                )
            }
        }
    }
}
pub(super) fn ownership(
    id: Option<i64>,
    status: IncidentStatus,
    owner: Option<&str>,
    author: Option<&str>,
    people: &[String],
) -> Vec<CallbackAction> {
    let Some(id) = id.filter(|n| *n != 0) else {
        return vec![];
    };
    if status != IncidentStatus::Open {
        return vec![];
    }
    let mut out = vec![CallbackAction {
        label: "🔧 I'll take it".into(),
        data: format!("own:take:{id}"),
    }];
    for p in people
        .iter()
        .filter(|p| p.to_lowercase() != owner.unwrap_or("").to_lowercase())
        .take(4)
    {
        out.push(CallbackAction {
            label: format!(
                "{} {p}",
                if p.to_lowercase() == author.unwrap_or("").to_lowercase() {
                    "↩️ Hand back to"
                } else {
                    "👉 Hand to"
                }
            ),
            data: format!("own:give:{p}:{id}"),
        });
    }
    out.retain(|a| callback_fits(&a.data));
    out
}
fn job(j: &JobState) -> String {
    let name = format!("<b>{}</b>", html(&j.name, 80));
    let co = j.conclusion.as_deref().unwrap_or("");
    let took = duration(j.started_at, j.completed_at).map_or(String::new(), |s| format!(" · {s}"));
    if j.status == "completed" {
        if co == "success" {
            format!("✅ {name}{took}")
        } else if co == "skipped" {
            format!("⏭️ {name} · skipped")
        } else if FAILED.contains(&co) {
            format!(
                "❌ {name}{took}{}",
                truth(j.failed_step.as_deref())
                    .map_or(String::new(), |s| format!(" · failed at “{}”", html(s, 80)))
            )
        } else {
            format!(
                "⏹️ {name} · {}",
                h(if co.is_empty() { "finished" } else { co }
                    .replace('_', " ")
                    .as_str())
            )
        }
    } else if j.status == "in_progress" {
        format!(
            "⏳ {name} · running{}",
            j.started_at
                .filter(|n| *n != 0)
                .map_or(String::new(), |n| format!(" since {}", when(n)))
        )
    } else {
        format!("⏸️ {name} · {}", h(&j.status.replace('_', " ")))
    }
}
pub(super) fn commit_button(r: &RunSnapshot) -> Vec<Link> {
    if r.commit_known == Some(false) {
        r.pr.filter(|n| *n != 0).map_or(vec![], |n| {
            vec![Link {
                label: format!("Open PR #{n}"),
                url: format!("https://github.com/{}/pull/{n}", r.repo),
            }]
        })
    } else {
        vec![Link {
            label: "Commit".into(),
            url: format!("https://github.com/{}/commit/{}", r.repo, r.sha),
        }]
    }
}
fn incident(i: &IncidentView, r: &RunSnapshot) -> String {
    let owner = truth(i.owner.as_deref());
    if i.status == IncidentStatus::Resolved {
        if r.conclusion.as_deref() == Some("success") {
            format!(
                "✅ <b>fixes</b> the failure since run #{}{}",
                num(i.first_failure),
                owner.map_or(String::new(), |s| format!(" · owner was {}", h(s)))
            )
        } else {
            format!(
                "✅ <b>fixed</b> by run #{}{}{}",
                num(i.resolved_by),
                owner.map_or(String::new(), |s| format!(" · owner {}", h(s))),
                origin(i.pr, i.author.as_deref(), i.merger.as_deref(), true)
            )
        }
    } else {
        format!(
            "🔧 <b>owner: {}</b>{}{}",
            owner.map_or("unknown".into(), h),
            origin(i.pr, i.author.as_deref(), i.merger.as_deref(), true),
            if i.failures > 1 {
                format!(" · still failing ({} failed runs)", i.failures)
            } else {
                String::new()
            }
        )
    }
}
pub(super) fn num(n: Option<i64>) -> String {
    n.map_or("?".into(), |n| n.to_string())
}
pub(super) fn origin(
    pr: Option<i64>,
    author: Option<&str>,
    merger: Option<&str>,
    distinct: bool,
) -> String {
    pr.filter(|n| *n != 0).map_or(String::new(), |n| {
        format!(
            " · from #{n}{}{}",
            truth(author).map_or(String::new(), |s| format!(" by {}", h(s))),
            truth(merger)
                .filter(|s| !distinct || Some(*s) != author)
                .map_or(String::new(), |s| format!(", merged by {}", h(s)))
        )
    })
}
