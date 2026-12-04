//! Telegram DMs for intents, as in cloud/src/telegram/intents.ts.

use super::cards::TelegramMessage;
use super::render::TelegramRenderOptions;
use crate::core::types::Intent;

/// intents.ts:15 renderTelegramIntent.
pub fn render_telegram_intent(intent: &Intent, opts: &TelegramRenderOptions) -> TelegramMessage {
    use super::cards::{Link, TelegramCard, card};
    use super::render::*;
    use crate::core::types::{IncidentRole, IncidentStatus, ReviewOutcome};
    let mut out = TelegramCard::default();
    match intent {
        Intent::ReviewRequested { to, repo, pr, .. } => {
            out.heading = format!("🟡 Review requested: #{}", pr.number);
            out.lines = vec![
                format!("<b>{}</b>", h(&pr.title)),
                format!(
                    "{} → {} · {}{}",
                    h(&pr.author),
                    h(&to.login),
                    branches(pr),
                    size(pr)
                ),
            ];
            out.footer = Some(h(&repo.full_name));
            out.buttons = vec![
                Link {
                    label: "Review changes".into(),
                    url: format!("{}/files", pr.url),
                },
                Link {
                    label: "Open PR".into(),
                    url: pr.url.clone(),
                },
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
            let ok = *state == ReviewOutcome::Approved;
            out.heading = format!(
                "{}: #{}",
                if ok {
                    "✅ Approved"
                } else {
                    "🔴 Changes requested"
                },
                pr.number
            );
            out.lines = vec![
                format!("<b>{}</b>", h(&pr.title)),
                format!("by {}", h(reviewer)),
            ];
            if !ok {
                if let Some(s) = truth(said.as_deref()) {
                    out.lines.push(format!(
                        "<blockquote>{}</blockquote>",
                        super::text::html(s, 300)
                    ));
                }
                out.buttons.push(Link {
                    label: "Open review".into(),
                    url: review_url.clone(),
                });
            }
            out.buttons.push(Link {
                label: "Open PR".into(),
                url: pr.url.clone(),
            });
            out.footer = Some(h(&repo.full_name));
        }
        Intent::IncidentOpened {
            repo,
            role,
            incident: i,
            run: r,
            failed_jobs,
            ..
        } => {
            out.footer = Some(h(&repo.full_name));
            out.buttons.push(Link {
                label: "View run".into(),
                url: r.url.clone(),
            });
            if let Some(u) = truth(i.pr_url.as_deref()) {
                out.buttons.push(Link {
                    label: format!("Open PR #{}", num(i.pr)),
                    url: u.into(),
                });
            }
            out.buttons.extend(
                commit_button(r)
                    .into_iter()
                    .filter(|b| !b.label.starts_with("Open PR")),
            );
            if *role == IncidentRole::Author {
                out.heading = format!(
                    "🔴 Your PR #{} broke {}",
                    num(i.pr),
                    label(&i.kind, &i.scope, i.label.as_deref())
                );
                out.lines.push(format!(
                    "run #{} · owner: <b>{}</b> (merged it)",
                    num(r.number),
                    truth(i.owner.as_deref()).map_or("unknown".into(), h)
                ));
            } else {
                out.heading = format!(
                    "🔴 {} failed: you own this",
                    label(&i.kind, &i.scope, i.label.as_deref())
                );
                out.lines.push(format!(
                    "run #{}{}",
                    num(r.number),
                    if r.commit_known == Some(false) {
                        String::new()
                    } else {
                        format!(
                            " · {}{}",
                            c(&crate::core::text::utf16_prefix(&r.sha, 7)),
                            truth(r.commit.as_deref()).map_or(String::new(), |s| format!(
                                " {}",
                                super::text::html(s, 120)
                            ))
                        )
                    }
                ));
                let from = from(i);
                if !from.is_empty() {
                    out.lines.push(from);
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
            out.lines.extend(failed_jobs.iter().map(|j| {
                format!(
                    "❌ <b>{}</b>{}",
                    super::text::html(&j.name, 80),
                    truth(j.step.as_deref()).map_or(String::new(), |s| format!(
                        " · failed at “{}”",
                        super::text::html(s, 80)
                    ))
                )
            }));
            if *role != IncidentRole::Author {
                out.lines.push("<i>Fix it or hand it back. The incident closes itself on the next green run.</i>".into());
            }
        }
        Intent::IncidentHanded {
            repo,
            by,
            incident: i,
            ..
        } => {
            out.heading = format!(
                "👉 {} handed you: {}",
                h(by),
                label(&i.kind, &i.scope, i.label.as_deref())
            );
            out.lines.push(format!(
                "{} since run #{}",
                plural(i.failures, "failed run"),
                num(i.first_number)
            ));
            if let Some(n) = i.pr.filter(|n| *n != 0) {
                out.lines.push(format!(
                    "from #{n}{}",
                    truth(i.author.as_deref()).map_or(String::new(), |s| format!(" by {}", h(s)))
                ));
            }
            out.lines.push(format!(
                "<i>Fix it or hand it on. It closes itself on the next green run of {}.</i>",
                if i.kind == crate::core::run::RunKind::Ci {
                    c(&i.scope)
                } else {
                    h(&i.scope)
                }
            ));
            out.footer = Some(h(&repo.full_name));
            if let Some(u) = truth(i.pr_url.as_deref()) {
                out.buttons.push(Link {
                    label: format!("Open PR #{}", num(i.pr)),
                    url: u.into(),
                });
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
            out.heading = format!(
                "✅ Resolved: {}",
                label(&i.kind, &i.scope, i.label.as_deref())
            );
            out.lines.push(format!(
                "fixed by run #{} · {}{}",
                num(run.number),
                plural(i.failures, "failed run"),
                i.resolved_at
                    .filter(|n| *n != 0)
                    .map_or(String::new(), |t| format!(
                        " · broken for {}",
                        since(i.opened_at, t)
                    ))
            ));
            out.footer = Some(h(&repo.full_name));
            out.buttons.push(Link {
                label: "View run".into(),
                url: run.url.clone(),
            });
        }
    }
    card(&out)
}

fn from(i: &crate::core::types::IncidentInfo) -> String {
    use super::render::*;
    if i.pr.is_some_and(|n| n != 0) {
        origin(i.pr, i.author.as_deref(), i.merger.as_deref(), false)
            .trim_start_matches(" · ")
            .into()
    } else {
        truth(i.owner.as_deref()).map_or(String::new(), |s| format!("pushed by {}", h(s)))
    }
}
