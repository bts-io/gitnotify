//! JavaScript text operations used by core, before platform escaping.

pub fn js_trim(s: &str) -> &str {
    s.trim_matches(|c| {
        matches!(c,
        '\u{0009}'..='\u{000d}' | ' ' | '\u{00a0}' | '\u{1680}' |
        '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' |
        '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
    })
}

pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

pub fn utf16_prefix(s: &str, n: usize) -> String {
    let mut units = 0;
    s.chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= n
        })
        .collect()
}

pub fn clip(s: &str, max: usize) -> String {
    if utf16_len(s) <= max {
        s.to_owned()
    } else {
        format!("{}…", utf16_prefix(s, max.saturating_sub(1)))
    }
}

pub fn first_line_raw(text: Option<&str>, max: usize) -> Option<String> {
    text?
        .split('\n')
        .map(js_trim)
        .find(|s| !s.is_empty())
        .map(|s| clip(s, max))
}

pub fn word_bounded(hay: &str, needle: &str) -> bool {
    fn word(c: Option<char>) -> bool {
        c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
    }
    let boundary = |i| word(hay[..i].chars().next_back()) != word(hay[i..].chars().next());
    hay.char_indices()
        .map(|(i, _)| i)
        .chain(std::iter::once(hay.len()))
        .any(|p| hay[p..].starts_with(needle) && boundary(p) && boundary(p + needle.len()))
}

/// JavaScript's `\s`: the same set as `js_trim`.
pub fn is_js_space(c: char) -> bool {
    matches!(c,
        '\u{0009}'..='\u{000d}' | ' ' | '\u{00a0}' | '\u{1680}' |
        '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' |
        '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

/// JavaScript's `text.replace(/\s+/g, " ").trim()`: every run of whitespace becomes one space, ends trimmed.
/// The first step of each platform's escaping (`md()`, `mrkdwn()`, `html()`).
pub fn one_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_space = false;
    for c in text.chars() {
        if is_js_space(c) {
            if !in_space {
                out.push(' ');
            }
            in_space = true;
        } else {
            out.push(c);
            in_space = false;
        }
    }
    js_trim(&out).to_owned()
}

#[cfg(test)]
mod tests {
    use super::one_line;

    #[test]
    fn one_line_folds_and_trims_like_javascript() {
        assert_eq!(one_line("  a \n\t b\u{00a0}\u{2028}c  "), "a b c");
        assert_eq!(one_line("\u{feff}x\u{0085}y"), "x\u{0085}y");
        assert_eq!(one_line(""), "");
        assert_eq!(one_line(" \n "), "");
    }
}
