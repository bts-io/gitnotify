//! Discord Components V2 messages (flags 32768) and the text escaping for them, as in
//! cloud/src/discord/message.ts. One container with an accent colour, text displays, separators and rows of
//! buttons. With this flag Discord refuses `content` and `embeds`, so a message is only its components.

use serde::Serialize;

/// `1 << 15`, the Components V2 message flag.
pub const IS_COMPONENTS_V2: u32 = 1 << 15;
/// Characters (UTF-16 units) across all text displays of one message.
pub const MAX_TEXT: usize = 4000;

/// The accent colours of the cards.
pub mod colours {
    pub const SUCCESS: u32 = 0x22c55e;
    pub const FAILURE: u32 = 0x7f1d1d;
    pub const WAITING: u32 = 0xf59e0b;
    pub const MERGED: u32 = 0x8b5cf6;
    pub const CANCELLED: u32 = 0x6b7280;
    pub const NEUTRAL: u32 = 0x94a3b8;
}

/// The message body the Worker sends: `{ flags, allowed_mentions, components: [container] }`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DiscordMessage {
    pub flags: u32,
    pub allowed_mentions: AllowedMentions,
    pub components: [Container; 1],
}

/// Always `{ "parse": [] }` from the renderers: nothing GitHub wrote may ping.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AllowedMentions {
    pub parse: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub users: Option<Vec<String>>,
}

/// `{ type: 17, accent_color, components }`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Container {
    #[serde(rename = "type")]
    pub kind: u8,
    pub accent_color: u32,
    pub components: Vec<Component>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Component {
    Text(TextDisplay),
    Separator(Separator),
    Row(ActionRow),
}

/// `{ type: 10, content }`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TextDisplay {
    #[serde(rename = "type")]
    pub kind: u8,
    pub content: String,
}

/// `{ type: 14, divider, spacing }`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Separator {
    #[serde(rename = "type")]
    pub kind: u8,
    pub divider: bool,
    pub spacing: u8,
}

/// `{ type: 1, components }`, at most 5 buttons.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ActionRow {
    #[serde(rename = "type")]
    pub kind: u8,
    pub components: Vec<Button>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Button {
    Link(LinkButton),
    Action(ActionButton),
}

/// `{ type: 2, style: 5, label, url }`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LinkButton {
    #[serde(rename = "type")]
    pub kind: u8,
    pub style: u8,
    pub label: String,
    pub url: String,
}

/// `{ type: 2, style: 1 | 2, label, custom_id }`: primary or secondary, calls the interactions endpoint.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ActionButton {
    #[serde(rename = "type")]
    pub kind: u8,
    pub style: u8,
    pub label: String,
    pub custom_id: String,
}

/// A link button before clipping and the https filter.
#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub label: String,
    pub url: String,
}

/// An ownership button before clipping and the custom id filter.
#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub label: String,
    pub custom_id: String,
    pub primary: bool,
}

/// message.ts Card. `heading` is written by us and not escaped. `lines` and `sections` hold Markdown whose
/// GitHub text is already escaped with `md()` or `code()`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Card {
    pub accent: u32,
    pub heading: String,
    pub lines: Vec<String>,
    pub sections: Vec<String>,
    pub footer: Option<String>,
    pub buttons: Vec<Link>,
    pub actions: Vec<Action>,
}

use crate::core::text::{clip, js_trim, one_line, utf16_len};

pub fn message(card: &Card) -> DiscordMessage {
    let text = |content| Component::Text(TextDisplay { kind: 10, content });
    let sep = || {
        Component::Separator(Separator {
            kind: 14,
            divider: true,
            spacing: 1,
        })
    };
    let mut components = vec![text(clip(
        &std::iter::once(format!("### {}", card.heading))
            .chain(card.lines.iter().cloned())
            .collect::<Vec<_>>()
            .join("\n"),
        1200,
    ))];
    let budget = (MAX_TEXT - 1400) / card.sections.len().max(1);
    for section in &card.sections {
        components.push(sep());
        components.push(text(clip_lines(section, budget)));
    }
    if let Some(f) = card.footer.as_ref().filter(|f| !f.is_empty()) {
        components.push(text(format!("-# {f}")));
    }
    let buttons: Vec<_> = card
        .buttons
        .iter()
        .filter(|b| url::Url::parse(&b.url).is_ok_and(|u| u.scheme() == "https"))
        .take(5)
        .map(|b| {
            Button::Link(LinkButton {
                kind: 2,
                style: 5,
                label: clip(&b.label, 80),
                url: b.url.clone(),
            })
        })
        .collect();
    let actions: Vec<_> = card
        .actions
        .iter()
        .filter(|a| utf16_len(&a.custom_id) <= 100)
        .take(5)
        .map(|a| {
            Button::Action(ActionButton {
                kind: 2,
                style: if a.primary { 1 } else { 2 },
                label: clip(&a.label, 80),
                custom_id: a.custom_id.clone(),
            })
        })
        .collect();
    if !buttons.is_empty() || !actions.is_empty() {
        components.push(sep());
    }
    for row in [actions, buttons] {
        if !row.is_empty() {
            components.push(Component::Row(ActionRow {
                kind: 1,
                components: row,
            }));
        }
    }
    DiscordMessage {
        flags: IS_COMPONENTS_V2,
        allowed_mentions: AllowedMentions {
            parse: vec![],
            users: None,
        },
        components: [Container {
            kind: 17,
            accent_color: card.accent,
            components,
        }],
    }
}
pub fn md(text: &str, max: usize) -> String {
    let mut out = String::new();
    for c in clip(&one_line(text), max).chars() {
        if "\\*_~`|>#[]()<:@-".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}
pub fn first_line(text: Option<&str>, max: usize) -> String {
    md(
        text.unwrap_or("")
            .split('\n')
            .find(|l| !js_trim(l).is_empty())
            .unwrap_or(""),
        max,
    )
}
pub fn code(text: &str, max: usize) -> String {
    format!("`{}`", clip(&text.replace('`', ""), max))
}
fn clip_lines(text: &str, max: usize) -> String {
    if utf16_len(text) <= max {
        return text.into();
    }
    let mut lines: Vec<_> = text.split('\n').collect();
    while lines.len() > 1 && utf16_len(&lines.join("\n")) > max.saturating_sub(20) {
        lines.pop();
    }
    format!("{}\n-# …", clip(&lines.join("\n"), max.saturating_sub(20)))
}
pub fn text_length(msg: &DiscordMessage) -> usize {
    msg.components[0]
        .components
        .iter()
        .map(|c| match c {
            Component::Text(t) => utf16_len(&t.content),
            _ => 0,
        })
        .sum()
}
