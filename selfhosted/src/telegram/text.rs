//! Telegram text safety, as in cloud/src/telegram/text.ts. Cards use `parse_mode: "HTML"`, so every text from
//! outside GitNotify goes through `html()`.

/// text.ts:39 html: one line, clipped to `max`, `&<>` escaped and a word joiner (U+2060) after every `@`.
pub fn html(text: &str, max: usize) -> String {
    crate::core::text::clip(&crate::core::text::one_line(text), max)
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('@', "@\u{2060}")
}

/// text.ts:7 the bot's commands, in the order help lists them. Telegram allows no `-` in commands, hence
/// `forget_me`. Every command is live and listed by setMyCommands (text.ts:21 LIVE_COMMANDS).
pub const COMMANDS: [&str; 9] = [
    "connect",
    "setup",
    "status",
    "repair",
    "link",
    "notify",
    "digest",
    "forget_me",
    "help",
];

/// text.ts:27 ParsedCommand: `name` is a `COMMANDS` entry, `start` (Telegram's own first command) or `unknown`.
/// `addressed` is true when the command named this bot (`/help@gitnotify_app_bot`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCommand {
    pub name: &'static str,
    pub addressed: bool,
    pub args: Vec<String>,
}

/// text.ts:53 parseCommand over a message's `text` and `entities`: None without a `bot_command` entity at offset
/// 0, or for a command addressed to a different bot. Bot usernames compare case-insensitively.
pub fn parse_command(message: &serde_json::Value, bot_username: &str) -> Option<ParsedCommand> {
    use crate::core::text::{is_js_space, utf16_prefix};
    let text = message["text"].as_str().filter(|s| !s.is_empty())?;
    let entity = &message["entities"][0];
    if entity["type"] != "bot_command" || entity["offset"].as_f64() != Some(0.0) {
        return None;
    }
    let head = utf16_prefix(text, usize::try_from(entity["length"].as_u64()?).ok()?);
    let command = head.chars().next().map_or("", |c| &head[c.len_utf8()..]);
    let (name, target) = command
        .split_once('@')
        .map_or((command, None), |(n, t)| (n, Some(t)));
    if target.is_some_and(|t| t.to_lowercase() != bot_username.to_lowercase()) {
        return None;
    }
    let lower = name.to_lowercase();
    let name = if lower == "start" {
        "start"
    } else {
        COMMANDS
            .into_iter()
            .find(|c| *c == lower)
            .unwrap_or("unknown")
    };
    Some(ParsedCommand {
        name,
        addressed: target.is_some(),
        args: text[head.len()..]
            .split(is_js_space)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
    })
}
