//! Slack text safety, as in cloud/src/slack/text.ts. Slack has no `allowed_mentions`: `<!channel>`, `<@U…>` and
//! links are written with angle brackets, so every text from outside GitNotify goes through `mrkdwn()`.

/// text.ts:23 mrkdwn: one line, clipped to `max`, with `&`, `<` and `>` escaped.
pub fn mrkdwn(text: &str, max: usize) -> String {
    crate::core::text::clip(&crate::core::text::one_line(text), max)
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

// p4-slack: the subcommands of `/gitnotify`.

/// text.ts:9 SUBCOMMANDS, in the order help lists them.
pub const SUBCOMMANDS: [&str; 9] = [
    "connect",
    "setup",
    "status",
    "repair",
    "link",
    "notify",
    "digest",
    "forget-me",
    "help",
];

/// text.ts:31 parseCommand: the subcommand (one of `SUBCOMMANDS`, or `unknown`) and the words after it. An empty
/// text is `help`.
pub fn parse_command(text: Option<&str>) -> (&'static str, Vec<String>) {
    let mut words = text
        .unwrap_or("")
        .split(crate::core::text::is_js_space)
        .filter(|s| !s.is_empty());
    let Some(first) = words.next() else {
        return ("help", vec![]);
    };
    let first = first.to_lowercase();
    let sub = SUBCOMMANDS
        .into_iter()
        .find(|s| *s == first)
        .unwrap_or("unknown");
    (sub, words.map(str::to_owned).collect())
}
