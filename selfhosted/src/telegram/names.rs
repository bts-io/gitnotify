//! Route kinds, the refusals that mean a topic is gone, and forum topic names, as cloud/src/telegram/names.ts.

/// names.ts:2 TelegramRouteKind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "activity" => Some(Self::Activity),
            "deploys" => Some(Self::Deploys),
            _ => None,
        }
    }
}

/// names.ts:9 Telegram's limit on a topic name, in UTF-16 units.
pub const MAX_TOPIC_NAME: usize = 128;

/// names.ts:12 the icon colours: blue for activity, green for deploys.
pub const TOPIC_COLORS: [(RouteKind, u32); 2] = [
    (RouteKind::Activity, 0x6fb9f0),
    (RouteKind::Deploys, 0x8eee98),
];

/// names.ts:6 TOPIC_GONE `/TOPIC_ID_INVALID|TOPIC_DELETED|thread not found/i` over a refusal's description.
pub fn topic_gone(description: &str) -> bool {
    let d = description.to_ascii_lowercase();
    d.contains("topic_id_invalid") || d.contains("topic_deleted") || d.contains("thread not found")
}

/// names.ts:15 topicName: `<repo> · <kind>`, at most `MAX_TOPIC_NAME`.
pub fn topic_name(full_name: &str, kind: RouteKind) -> String {
    use crate::core::text::{one_line, utf16_len, utf16_prefix};
    let rest = full_name
        .split_once('/')
        .map_or(full_name, |(_, rest)| rest);
    let name = one_line(rest);
    let name = if name.is_empty() { "repo" } else { &name };
    let suffix = format!(" · {}", kind.as_str());
    if utf16_len(name) + utf16_len(&suffix) > MAX_TOPIC_NAME {
        format!(
            "{}…{suffix}",
            utf16_prefix(name, MAX_TOPIC_NAME - utf16_len(&suffix) - 1)
        )
    } else {
        format!("{name}{suffix}")
    }
}
