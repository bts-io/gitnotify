//! Telegram cards, as in cloud/src/telegram/cards.ts: one HTML message with an inline keyboard. Heading and
//! status lines first, further sections after a blank line, the repository in italics at the end.

use serde::Serialize;

/// Telegram's limit on a message's text, in UTF-16 units.
pub const MAX_TEXT: usize = 4096;
/// The heading part (heading and status lines) is kept short.
pub const MAX_HEAD: usize = 1200;
/// Telegram's limit on a callback button's data, in UTF-8 bytes.
pub const MAX_CALLBACK_BYTES: usize = 64;

/// What sendMessage and editMessageText carry besides the chat, topic and message id. `reply_markup` is absent
/// when there are no buttons.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TelegramMessage {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_markup: Option<InlineKeyboard>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct InlineKeyboard {
    pub inline_keyboard: Vec<Vec<InlineButton>>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum InlineButton {
    Url { text: String, url: String },
    Callback { text: String, callback_data: String },
}

/// A link button before the https filter.
#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub label: String,
    pub url: String,
}

/// A callback button before the 64 byte filter.
#[derive(Debug, Clone, PartialEq)]
pub struct CallbackAction {
    pub label: String,
    pub data: String,
}

/// cards.ts:23 TelegramCard. Everything holds HTML whose outside text is already escaped.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TelegramCard {
    pub heading: String,
    pub lines: Vec<String>,
    pub sections: Vec<String>,
    pub footer: Option<String>,
    pub buttons: Vec<Link>,
    pub actions: Vec<CallbackAction>,
}

/// cards.ts:38 card.
pub fn card(c: &TelegramCard) -> TelegramMessage {
    let mut text = clip_lines(
        &std::iter::once(format!("<b>{}</b>", c.heading))
            .chain(c.lines.iter().cloned())
            .collect::<Vec<_>>()
            .join("\n"),
        MAX_HEAD,
        None,
    );
    let footer = c
        .footer
        .as_deref()
        .filter(|s| !crate::core::text::js_trim(s).is_empty())
        .map(|s| format!("<i>{s}</i>"));
    for section in &c.sections {
        if crate::core::text::js_trim(section).is_empty() {
            continue;
        }
        let used = crate::core::text::utf16_len(&text)
            + footer
                .as_ref()
                .map_or(0, |s| 2 + crate::core::text::utf16_len(s))
            + 2;
        let room = MAX_TEXT as isize - used as isize;
        if room < 40 {
            break;
        }
        text.push_str("\n\n");
        text.push_str(&clip_lines(section, room as usize, None));
    }
    if let Some(f) = footer {
        text.push_str("\n\n");
        text.push_str(&f);
    }
    let mut rows = Vec::new();
    let links: Vec<_> = c
        .buttons
        .iter()
        .filter(|b| url::Url::parse(&b.url).is_ok_and(|u| u.scheme() == "https"))
        .take(5)
        .map(|b| InlineButton::Url {
            text: b.label.clone(),
            url: b.url.clone(),
        })
        .collect();
    if !links.is_empty() {
        rows.push(links);
    }
    let actions: Vec<_> = c
        .actions
        .iter()
        .filter(|a| callback_fits(&a.data))
        .take(5)
        .map(|a| InlineButton::Callback {
            text: a.label.clone(),
            callback_data: a.data.clone(),
        })
        .collect();
    if let Some(first) = actions.first() {
        rows.push(vec![first.clone()]);
        for pair in actions[1..].chunks(2) {
            rows.push(pair.to_vec());
        }
    }
    TelegramMessage {
        text,
        reply_markup: if rows.is_empty() {
            None
        } else {
            Some(InlineKeyboard {
                inline_keyboard: rows,
            })
        },
    }
}

/// cards.ts:63 code: `<code>` around `html(text, max)`.
pub fn code(text: &str, max: usize) -> String {
    format!("<code>{}</code>", super::text::html(text, max))
}

/// cards.ts:68 when: Telegram's relative time entity with a `YYYY-MM-DD HH:MM UTC` fallback.
pub fn when(ms: i64) -> String {
    let fallback = jiff::Timestamp::from_millisecond(ms)
        .expect("timestamp in range")
        .strftime("%Y-%m-%d %H:%M")
        .to_string();
    format!(
        "<tg-time unix=\"{}\" format=\"r\">{fallback} UTC</tg-time>",
        ms.div_euclid(1000)
    )
}

/// cards.ts:74 clipLines: whole lines and an overflow marker. `overflow` gets the count of omitted nonempty
/// lines; None means the marker `<i>…</i>`.
pub fn clip_lines(text: &str, max: usize, overflow: Option<&dyn Fn(usize) -> String>) -> String {
    use crate::core::text::{js_trim, utf16_len};
    if utf16_len(text) <= max {
        return text.to_owned();
    }
    let mut lines: Vec<_> = text.split('\n').collect();
    let mut omitted = 0;
    let marker = |n| overflow.map_or_else(|| "<i>…</i>".to_owned(), |f| f(n));
    while !lines.is_empty() && utf16_len(&lines.join("\n")) + 1 + utf16_len(&marker(omitted)) > max
    {
        if !js_trim(lines.pop().unwrap()).is_empty() {
            omitted += 1;
        }
    }
    if lines.is_empty() {
        marker(omitted)
    } else {
        format!("{}\n{}", lines.join("\n"), marker(omitted))
    }
}

/// cards.ts:87 callbackFits: 1 to 64 bytes of UTF-8.
pub fn callback_fits(data: &str) -> bool {
    !data.is_empty() && data.len() <= MAX_CALLBACK_BYTES
}
