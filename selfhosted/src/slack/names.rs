//! Names of the private channels `/gitnotify setup` creates, as cloud/src/slack/names.ts: `gn-<repo>-activity` and
//! `gn-<repo>-deploys`. Slack channel names are lowercase letters, digits, hyphens and underscores, at most 80
//! characters.
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

/// names.ts:6.
pub const MAX_CHANNEL_NAME: usize = 80;
/// names.ts:8.
pub const NAME_ATTEMPTS: u32 = 5;

/// names.ts:3 SlackRouteKind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RouteKind {
    Activity,
    Deploys,
}

impl RouteKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Activity => "activity",
            Self::Deploys => "deploys",
        }
    }

    /// `activity` or `deploys`, else None.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "activity" => Some(Self::Activity),
            "deploys" => Some(Self::Deploys),
            _ => None,
        }
    }
}

/// names.ts:11 channelName. `attempt` 2 and up add `-<attempt>` before the kind.
pub fn channel_name(full_name: &str, kind: RouteKind, attempt: u32) -> String {
    let rest = full_name
        .split_once('/')
        .map_or(full_name, |(_, rest)| rest);
    let normalized = rest
        .nfkd()
        .filter(|&c| !is_combining_mark(c))
        .collect::<String>()
        .to_lowercase();
    let mut slug = String::new();
    for c in normalized.chars() {
        let c = if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' {
            c
        } else {
            '-'
        };
        if c != '-' || !slug.ends_with('-') {
            slug.push(c);
        }
    }
    let slug = slug.trim_matches(['-', '_']);
    let slug = if slug.is_empty() { "repo" } else { slug };
    let suffix = if attempt == 1 {
        format!("-{}", kind.as_str())
    } else {
        format!("-{attempt}-{}", kind.as_str())
    };
    let slug =
        slug[..slug.len().min(MAX_CHANNEL_NAME - 3 - suffix.len())].trim_end_matches(['-', '_']);
    let slug = if slug.is_empty() { "repo" } else { slug };
    format!("gn-{slug}{suffix}")
}
