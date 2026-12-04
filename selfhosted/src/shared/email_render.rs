//! The relay's "Ember" email (cloud/relay/src/render.ts), byte for byte: GitNotify's built-in email uses the same
//! template, so there is one design. Table HTML with inline styles plus a plain-text part. Everything from GitHub is
//! escaped, and only `https://github.com/` links are made.
use jiff::{Timestamp, tz::TimeZone};

use super::email::{PayloadKind, Platform, RelayPayload};
use crate::core::digest::{Digest, DigestIncident, DigestPr};
use crate::core::run::RunKind;
use crate::core::schedule::local_label;

/// render.ts:63 PER_SECTION.
pub const PER_SECTION: usize = 10;

/// render.ts:9 Palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub page: &'static str,
    pub card: &'static str,
    pub amber: &'static str,
    pub tile: &'static str,
    pub text: &'static str,
    pub muted: &'static str,
    pub line: &'static str,
}

/// render.ts:21 PALETTES.ember, the default and the only one GitNotify sends.
pub const EMBER: Palette = Palette {
    page: "#F3EEE4",
    card: "#1B2029",
    amber: "#F6B956",
    tile: "#453724",
    text: "#F9FAFC",
    muted: "#C9CFD9",
    line: "#2C384A",
};

/// One rendered email.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedEmail {
    pub subject: String,
    pub html: String,
    pub text: String,
}

/// render.ts:65 renderEmail with the Ember palette.
pub fn render_email(p: &RelayPayload) -> RenderedEmail {
    let Some(d) = p.digest.as_ref().filter(|_| p.kind != PayloadKind::Test) else {
        return test(p);
    };
    let when = local(p.slot, &p.tz);
    let part = if hour_in(p.slot, &p.tz) < 12 {
        "Morning"
    } else {
        "Evening"
    };
    let personal = d.reader.as_ref().is_some_and(|r| !r.is_empty());
    let counts = [
        (
            d.open.len(),
            if personal { "Yours, broken" } else { "Broken" },
        ),
        (d.reviews.len(), "Awaiting review"),
        (d.changes.len(), "Changes requested"),
        (d.resolved.len(), "Fixed"),
    ];
    let shown: Vec<_> = counts.into_iter().filter(|(n, _)| *n > 0).collect();
    let labels: Vec<_> = shown
        .iter()
        .map(|(n, l)| format!("{n} {}", l.to_lowercase()))
        .collect();
    let subject = format!("GitNotify: {}", labels.join(" · "));
    let sections = [
        section(
            if personal {
                "Broken, and yours to fix"
            } else {
                "Broken"
            },
            &d.open,
            |i| incident_row(i, d.at),
        ),
        section(
            if personal {
                "Waiting for your review"
            } else {
                "Waiting for review"
            },
            &d.reviews,
            |r| {
                pr_row(
                    r,
                    d.at,
                    &if personal {
                        "asked of you".into()
                    } else {
                        format!("waiting on {}", r.people.join(", "))
                    },
                )
            },
        ),
        section(
            if personal {
                "Your PRs with changes requested"
            } else {
                "Changes requested"
            },
            &d.changes,
            |r| {
                pr_row(
                    r,
                    d.at,
                    &format!("changes requested by {}", r.people.join(", ")),
                )
            },
        ),
        section("Fixed since the last digest", &d.resolved, fixed_row),
    ]
    .join("");
    let per_row = if shown.len() == 4 { 2 } else { shown.len() };
    let mut tiles = String::new();
    // An empty digest has no tiles, and is still renderable for a preview.
    for chunk in shown.chunks(per_row.max(1)) {
        tiles.push_str("<tr>");
        for (n, label) in chunk {
            let Palette {
                tile, amber, text, ..
            } = EMBER;
            let width = 100 / per_row;
            let label = esc(&label.to_uppercase());
            tiles.push_str(&format!(r#"<td width="{width}%" valign="top" style="padding:6px 8px 6px 0"><div style="background:{tile};border-radius:10px;padding:16px;min-height:62px"><div style="font-size:27px;font-weight:800;color:{amber};line-height:1">{n:02}</div><div style="color:{text};font-size:11px;font-weight:700;letter-spacing:0.5px;padding-top:8px">{label}</div></div></td>"#));
        }
        tiles.push_str("</tr>");
    }
    let Palette { text, muted, .. } = EMBER;
    let heading = esc(&headline(d));
    let rows = format!(
        r#"<tr><td style="padding:24px 34px 8px"><h1 style="margin:0;font-size:30px;line-height:1.14;letter-spacing:-1px;color:{text}">{heading}</h1><p style="margin:12px 0 0;color:{muted};font-size:14px;line-height:1.5">{part} digest · {} ({})</p></td></tr>
<tr><td style="padding:16px 34px 22px"><table role="presentation" width="100%" cellpadding="0" cellspacing="0">{tiles}</table></td></tr>
{sections}"#,
        esc(&when),
        esc(&p.tz)
    );
    let html = shell(
        &format!("GitNotify digest · {when}"),
        &labels.join(", "),
        &rows,
        &footer(p),
    );
    let mut lines = vec![
        format!(
            "GitNotify {} digest · {when} ({})",
            part.to_lowercase(),
            p.tz
        ),
        String::new(),
    ];
    lines.extend(text_section("BROKEN", &d.open, |i| {
        format!("{} · {}", incident_title(i), incident_meta(i, d.at))
    }));
    let pr_line = |r: &DigestPr| format!("{} #{} {} · {}", r.repo, r.number, r.title, r.url);
    lines.extend(text_section("WAITING FOR REVIEW", &d.reviews, pr_line));
    lines.extend(text_section("CHANGES REQUESTED", &d.changes, pr_line));
    lines.extend(text_section("FIXED", &d.resolved, |i| {
        format!("{} in {}", incident_title(i), i.repo)
    }));
    lines.push(footer_text(p));
    RenderedEmail {
        subject,
        html,
        text: lines.join("\n"),
    }
}

/// render.ts:254 esc: `&`, `<`, `>`, `"` and `'`.
pub fn esc(s: &str) -> String {
    let mut escaped = String::new();
    for c in s.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            c => escaped.push(c),
        }
    }
    escaped
}

fn footer(p: &RelayPayload) -> String {
    let (platform, command) = footer_copy(p);
    format!(
        "GitNotify · sent from your team's own domain<br>Change or stop it in {platform} with <strong>{command}</strong>."
    )
}

fn footer_text(p: &RelayPayload) -> String {
    let (platform, command) = footer_copy(p);
    format!(
        "GitNotify · sent from your team's own domain. Change or stop it in {platform} with {command}."
    )
}

fn footer_copy(p: &RelayPayload) -> (&'static str, &'static str) {
    match p.platform.unwrap_or(Platform::Discord) {
        Platform::Discord => ("Discord", "/digest me"),
        Platform::Slack => ("Slack", "/gitnotify digest me"),
        Platform::Telegram => ("Telegram", "/digest me"),
    }
}

fn headline(d: &Digest) -> String {
    let yours = d.open.len() + d.reviews.len() + d.changes.len();
    if yours == 0 {
        return "All fixed. Nice work.".into();
    }
    match (d.reader.as_ref().is_some_and(|r| !r.is_empty()), yours) {
        (true, 1) => "One thing needs you.".into(),
        (true, _) => format!("{yours} things need you."),
        (false, 1) => "One thing needs the team.".into(),
        (false, _) => format!("{yours} things need the team."),
    }
}

fn test(p: &RelayPayload) -> RenderedEmail {
    let line = format!(
        "Email digests for {} will arrive at this address.",
        p.reader
    );
    let Palette { text, muted, .. } = EMBER;
    let rows = format!(
        r#"<tr><td style="padding:24px 34px 30px"><h1 style="margin:0;font-size:30px;line-height:1.14;letter-spacing:-1px;color:{text}">Email digests work.</h1><p style="margin:12px 0 0;color:{muted};font-size:14px;line-height:1.5">{}</p></td></tr>"#,
        esc(&line)
    );
    RenderedEmail {
        subject: "GitNotify: email digests work".into(),
        html: shell("GitNotify relay test", &line, &rows, &footer(p)),
        text: format!(
            "Your GitNotify email digests work.\n{line}\n\n{}",
            footer_text(p)
        ),
    }
}

fn shell(title: &str, preheader: &str, rows: &str, footer: &str) -> String {
    let Palette {
        page,
        card,
        amber,
        tile,
        text,
        muted,
        ..
    } = EMBER;
    let title = esc(title);
    let preheader = esc(preheader);
    format!(
        r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="color-scheme" content="light dark"><title>{title}</title></head>
<body style="margin:0;padding:0;background:{page};font-family:Arial,Helvetica,sans-serif;color:{text}">
<div style="display:none;font-size:1px;color:{page};max-height:0;opacity:0;overflow:hidden">{preheader}</div>
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" style="background:{page}"><tr><td align="center" style="padding:28px 12px">
<table role="presentation" width="600" cellpadding="0" cellspacing="0" style="width:100%;max-width:600px;background:{card};border-radius:18px;overflow:hidden">
<tr><td style="padding:28px 34px 8px"><div style="font-size:11px;letter-spacing:2px;font-weight:800;color:{amber}">GITNOTIFY  /  DIGEST</div></td></tr>
{rows}
<tr><td style="padding:22px 34px;background:{tile};font-size:11px;font-weight:700;letter-spacing:0.5px;line-height:1.7;color:{muted}">{footer}</td></tr></table></td></tr></table></body></html>"#
    )
}

fn section<T>(title: &str, items: &[T], render: impl Fn(&T) -> String) -> String {
    if items.is_empty() {
        return String::new();
    }
    let Palette { amber, muted, .. } = EMBER;
    let title = esc(&title.to_uppercase());
    let rows = items
        .iter()
        .take(PER_SECTION)
        .map(render)
        .collect::<String>();
    let more = if items.len() > PER_SECTION {
        format!(
            r#"<div style="font-size:12px;color:{muted};padding-top:10px">… and {} more</div>"#,
            items.len() - PER_SECTION
        )
    } else {
        String::new()
    };
    format!(
        r#"<tr><td style="padding:0 34px 26px"><div style="border-top:3px solid {amber};padding-top:19px;font-size:12px;letter-spacing:1.5px;font-weight:800;color:{amber}">{title}</div><table role="presentation" width="100%" cellpadding="0" cellspacing="0">{rows}</table>{more}</td></tr>"#
    )
}

fn row(title: &str, url: Option<&str>, meta: &str) -> String {
    let Palette {
        text, muted, line, ..
    } = EMBER;
    let link = match url.filter(|u| is_github(u)) {
        Some(url) => format!(
            r#"<a href="{}" style="color:{text};text-decoration:none">{}</a>"#,
            esc(url),
            esc(title)
        ),
        None => esc(title),
    };
    format!(
        r#"<tr><td style="padding:15px 0;border-bottom:1px solid {line}"><div style="font-size:15px;font-weight:700;line-height:1.4">{link}</div><div style="font-size:12px;color:{muted};padding-top:5px;line-height:1.5">{}</div></td></tr>"#,
        esc(meta)
    )
}

fn incident_title(i: &DigestIncident) -> String {
    if i.kind == RunKind::Ci {
        format!("CI on {}", i.scope)
    } else {
        i.label
            .clone()
            .unwrap_or_else(|| format!("Deploy to {}", i.scope))
    }
}

fn incident_meta(i: &DigestIncident, now: i64) -> String {
    let mut parts = Vec::new();
    if !i.repo.is_empty() {
        parts.push(i.repo.clone());
    }
    if let Some(owner) = i.owner.as_deref().filter(|s| !s.is_empty()) {
        parts.push(format!("owner {owner}"));
    }
    parts.push(format!("broken {}", ago(i.opened_at, now)));
    parts.push(format!(
        "{} failed run{}",
        i.failures,
        if i.failures == 1 { "" } else { "s" }
    ));
    if let Some(pr) = i.pr.filter(|n| *n != 0) {
        parts.push(format!("from #{pr}"));
    }
    parts.join(" · ")
}

fn incident_row(i: &DigestIncident, now: i64) -> String {
    row(
        &incident_title(i),
        i.pr_url.as_deref(),
        &incident_meta(i, now),
    )
}

fn fixed_row(i: &DigestIncident) -> String {
    let fixed = i
        .resolved_number
        .filter(|n| *n != 0)
        .map(|n| format!("fixed by run #{n}"))
        .unwrap_or_else(|| "fixed".into());
    row(
        &incident_title(i),
        i.pr_url.as_deref(),
        &format!("{} · {fixed}", i.repo),
    )
}

fn pr_row(r: &DigestPr, now: i64, who: &str) -> String {
    row(
        &r.title,
        Some(&r.url),
        &format!(
            "{} · #{} by {} · {who} · {}",
            r.repo,
            r.number,
            r.author,
            ago(r.since, now)
        ),
    )
}

fn text_section<T>(title: &str, items: &[T], render: impl Fn(&T) -> String) -> Vec<String> {
    if items.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![title.into()];
    lines.extend(
        items
            .iter()
            .take(PER_SECTION)
            .map(|item| format!("- {}", render(item))),
    );
    lines.push(String::new());
    lines
}

fn ago(from: i64, to: i64) -> String {
    let minutes = (((to as f64 - from as f64) / 60_000.0 + 0.5)
        .floor()
        .max(0.0)) as i64;
    if minutes < 60 {
        return format!("{minutes}m");
    }
    let hours = minutes / 60;
    if hours < 48 {
        format!("{hours}h {}m", minutes % 60)
    } else {
        format!("{}d {}h", hours / 24, hours % 24)
    }
}

fn local(ms: i64, tz: &str) -> String {
    local_label(ms, tz).unwrap_or_else(|| {
        TimeZone::UTC
            .to_datetime(Timestamp::from_millisecond(ms).expect("valid email timestamp"))
            .strftime("%Y-%m-%d %H:%M")
            .to_string()
    })
}

fn hour_in(ms: i64, tz: &str) -> i8 {
    TimeZone::get(tz)
        .unwrap_or(TimeZone::UTC)
        .to_datetime(Timestamp::from_millisecond(ms).expect("valid email timestamp"))
        .hour()
}

fn is_github(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| u.scheme() == "https" && u.host_str() == Some("github.com"))
}
