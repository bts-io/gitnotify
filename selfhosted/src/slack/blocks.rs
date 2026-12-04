//! Slack Block Kit cards, as in cloud/src/slack/blocks.ts: a section with the heading and facts, context lines,
//! further sections after dividers, a context footer and actions blocks. Every mrkdwn text is `verbatim`.

use serde::Serialize;

pub const MAX_BLOCKS: usize = 50;
pub const MAX_SECTION_TEXT: usize = 3000;
pub const MAX_BUTTON_LABEL: usize = 75;
pub const MAX_HEADER_TEXT: usize = 1200;

/// The status colours, Discord's accents as Slack's hex strings.
pub mod colours {
    pub const SUCCESS: &str = "#22c55e";
    pub const FAILURE: &str = "#7f1d1d";
    pub const WAITING: &str = "#f59e0b";
    pub const MERGED: &str = "#8b5cf6";
    pub const CANCELLED: &str = "#6b7280";
    pub const NEUTRAL: &str = "#94a3b8";
}

/// What chat.postMessage and chat.update carry besides the channel (and ts): `{ attachments: [one] }`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SlackMessage {
    pub attachments: [Attachment; 1],
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Attachment {
    pub color: String,
    pub blocks: Vec<Block>,
    pub fallback: String,
}

/// `{ "type": "mrkdwn", text, verbatim: true }`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename = "mrkdwn")]
pub struct MrkdwnText {
    pub text: String,
    pub verbatim: bool,
}

/// `{ "type": "plain_text", text, emoji: true }`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename = "plain_text")]
pub struct PlainText {
    pub text: String,
    pub emoji: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Block {
    Section { text: MrkdwnText },
    Divider,
    Context { elements: Vec<MrkdwnText> },
    Actions { elements: Vec<SlackButton> },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum SlackButton {
    Link(LinkButton),
    Action(ActionButton),
}

/// `{ "type": "button", text, url, action_id: "link-<i>" }`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename = "button")]
pub struct LinkButton {
    pub text: PlainText,
    pub url: String,
    pub action_id: String,
}

/// `{ "type": "button", text, action_id, value, style? }`. `style` is only ever `"primary"`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename = "button")]
pub struct ActionButton {
    pub text: PlainText,
    pub action_id: String,
    pub value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
}

/// A link button before clipping and the https filter.
#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub label: String,
    pub url: String,
}

/// intents.ts:7 SlackAction: an ownership button before clipping and the action id filter.
#[derive(Debug, Clone, PartialEq)]
pub struct SlackAction {
    pub label: String,
    pub action_id: String,
    pub primary: bool,
}

/// blocks.ts:49 SlackCard. Everything but `color` holds mrkdwn whose outside text is already escaped.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SlackCard {
    pub color: String,
    pub heading: String,
    pub lines: Vec<String>,
    pub context: Vec<String>,
    pub sections: Vec<String>,
    pub footer: Option<String>,
    pub buttons: Vec<Link>,
    pub actions: Vec<SlackAction>,
}

use crate::core::text::{is_js_space, js_trim, utf16_len, utf16_prefix};
fn text(s: String) -> MrkdwnText {
    MrkdwnText {
        text: s,
        verbatim: true,
    }
}
pub fn card(c: &SlackCard) -> SlackMessage {
    let mut blocks = vec![Block::Section {
        text: text(clip(
            &std::iter::once(format!("*{}*", c.heading))
                .chain(c.lines.clone())
                .collect::<Vec<_>>()
                .join("\n"),
            1200,
        )),
    }];
    let context = c
        .context
        .iter()
        .filter(|s| !js_trim(s).is_empty())
        .take(10)
        .map(|s| text(clip(s, 3000)))
        .collect::<Vec<_>>();
    if !context.is_empty() {
        blocks.push(Block::Context { elements: context });
    }
    let buttons = c
        .buttons
        .iter()
        .filter(|b| {
            utf16_len(&b.url) <= 3000
                && url::Url::parse(&b.url).is_ok_and(|u| u.scheme() == "https")
        })
        .take(5)
        .collect::<Vec<_>>();
    let actions = c
        .actions
        .iter()
        .filter(|a| utf16_len(&a.action_id) <= 255)
        .take(5)
        .collect::<Vec<_>>();
    for section in &c.sections {
        if js_trim(section).is_empty() {
            continue;
        }
        if blocks.len() + 3 + usize::from(!buttons.is_empty()) + usize::from(!actions.is_empty())
            > 50
        {
            break;
        }
        blocks.push(Block::Divider);
        blocks.push(Block::Section {
            text: text(clip_lines(section, 3000)),
        });
    }
    if let Some(f) = c.footer.as_ref().filter(|s| !js_trim(s).is_empty()) {
        blocks.push(Block::Context {
            elements: vec![text(clip(f, 3000))],
        });
    }
    if !buttons.is_empty() {
        blocks.push(Block::Actions {
            elements: buttons
                .iter()
                .enumerate()
                .map(|(i, b)| {
                    SlackButton::Link(LinkButton {
                        text: PlainText {
                            text: clip(&b.label, 75),
                            emoji: true,
                        },
                        url: b.url.clone(),
                        action_id: format!("link-{i}"),
                    })
                })
                .collect(),
        });
    }
    if !actions.is_empty() {
        blocks.push(Block::Actions {
            elements: actions
                .iter()
                .map(|a| {
                    SlackButton::Action(ActionButton {
                        text: PlainText {
                            text: clip(&a.label, 75),
                            emoji: true,
                        },
                        action_id: a.action_id.clone(),
                        value: a.action_id.clone(),
                        style: a.primary.then(|| "primary".into()),
                    })
                })
                .collect(),
        });
    }
    SlackMessage {
        attachments: [Attachment {
            color: c.color.clone(),
            blocks,
            fallback: clip(&c.heading.replace('`', ""), 300),
        }],
    }
}
pub fn code(text: &str, max: usize) -> String {
    format!(
        "`{}`",
        clip(&text.replace('`', ""), max)
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    )
}
pub fn when(ms: i64) -> String {
    let stamp = jiff::Timestamp::from_millisecond(ms).expect("valid timestamp");
    format!(
        "<!date^{}^{{date_short_pretty}} at {{time}}|{} UTC>",
        ms.div_euclid(1000),
        stamp.strftime("%Y-%m-%d %H:%M")
    )
}
pub fn clip_lines(text: &str, max: usize) -> String {
    if utf16_len(text) <= max {
        return text.into();
    }
    let mut lines = text.split('\n').collect::<Vec<_>>();
    while lines.len() > 1 && utf16_len(&lines.join("\n")) > max.saturating_sub(20) {
        lines.pop();
    }
    format!("{}\n_…_", clip(&lines.join("\n"), max.saturating_sub(20)))
}
pub fn clip(text: &str, max: usize) -> String {
    if utf16_len(text) <= max {
        return text.into();
    }
    let mut s = utf16_prefix(text, max.saturating_sub(1)).to_string();
    if let Some(i) = s.rfind('&')
        && s[i + 1..]
            .chars()
            .all(|c| c != ';' && c != '&' && !is_js_space(c))
    {
        s.truncate(i);
    }
    s.push('…');
    s
}
