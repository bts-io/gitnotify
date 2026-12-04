//! Golden runner for every `render.*` case in `tests/golden/{discord,slack,telegram}/`, as
//! `tests/golden/README.md` describes, plus the card limits of each platform checked over every rendered case.
//! One test per platform and kind, so a build part runs its own platform: `cargo test --test golden_render
//! discord`. Set `GOLDEN_CASE=<substring>` to run only the cases whose name contains it.

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use gitnotify::core::digest::Digest;
use gitnotify::core::pr::PrState;
use gitnotify::core::run::RunState;
use gitnotify::core::types::Intent;
use gitnotify::{discord, slack, telegram};
use serde_json::Value;

const PLATFORMS: [&str; 3] = ["discord", "slack", "telegram"];

/// How many cases each kind has on every platform today. A changed count means the export changed: update it
/// with the cases.
const COUNTS: [(&str, usize); 5] = [
    ("render.pr", 9),
    ("render.run", 11),
    ("render.intent", 8),
    ("render.digest", 2),
    ("render.text", 5),
];

struct Case {
    name: String,
    kind: String,
    input: Value,
    output: Value,
}

/// Every case file of one platform's folder, sorted by name.
fn platform_cases(platform: &str) -> Vec<Case> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(platform);
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{} exists: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();
    files
        .into_iter()
        .map(|file| {
            let text = std::fs::read_to_string(&file).unwrap();
            let mut case: Value = serde_json::from_str(&text).unwrap();
            let name = case["name"].as_str().unwrap().to_string();
            let stem = file.file_stem().unwrap().to_str().unwrap();
            assert_eq!(
                name,
                format!("{platform}/{stem}"),
                "a case's name is its path"
            );
            assert_eq!(
                case["input"]["platform"], platform,
                "{name}: input.platform"
            );
            Case {
                name,
                kind: case["kind"].as_str().unwrap().to_string(),
                input: case["input"].take(),
                output: case["output"].take(),
            }
        })
        .collect()
}

/// The cases of one platform and kind, after the `GOLDEN_CASE` filter. The full count is checked when no filter
/// is set.
fn cases(platform: &str, kind: &str) -> Vec<Case> {
    let cases: Vec<Case> = platform_cases(platform)
        .into_iter()
        .filter(|c| c.kind == kind)
        .collect();
    match std::env::var("GOLDEN_CASE").ok() {
        Some(f) => cases.into_iter().filter(|c| c.name.contains(&f)).collect(),
        None => {
            let want = COUNTS.iter().find(|(k, _)| *k == kind).unwrap().1;
            assert_eq!(cases.len(), want, "{platform} {kind}: case count");
            cases
        }
    }
}

/// Structural comparison as the README says: objects by member set, arrays in order.
fn compare(expected: &Value, actual: &Value, path: &str) -> Result<(), String> {
    match (expected, actual) {
        (Value::Object(e), Value::Object(a)) => {
            let mut es: Vec<&String> = e.keys().collect();
            let mut as_: Vec<&String> = a.keys().collect();
            es.sort();
            as_.sort();
            if es != as_ {
                return Err(format!("{path}: members {es:?} expected, got {as_:?}"));
            }
            for (k, v) in e {
                compare(v, &a[k], &format!("{path}.{k}"))?;
            }
            Ok(())
        }
        (Value::Array(e), Value::Array(a)) => {
            if e.len() != a.len() {
                return Err(format!(
                    "{path}: {} items expected, got {}",
                    e.len(),
                    a.len()
                ));
            }
            for (i, (ev, av)) in e.iter().zip(a).enumerate() {
                compare(ev, av, &format!("{path}[{i}]"))?;
            }
            Ok(())
        }
        (Value::Number(e), Value::Number(a)) => {
            let same = match (e.as_i64(), a.as_i64()) {
                (Some(x), Some(y)) => x == y,
                _ => e == a,
            };
            if same {
                Ok(())
            } else {
                Err(format!("{path}: {e} expected, got {a}"))
            }
        }
        (e, a) if e == a => Ok(()),
        (e, a) => Err(format!("{path}: {e} expected, got {a}")),
    }
}

fn panic_text(p: Box<dyn std::any::Any + Send>) -> String {
    p.downcast_ref::<String>()
        .cloned()
        .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
        .unwrap_or_else(|| "panic".to_string())
}

fn from<T: serde::de::DeserializeOwned>(v: &Value) -> T {
    serde_json::from_value(v.clone()).unwrap_or_else(|e| panic!("input does not deserialise: {e}"))
}

fn json<T: serde::Serialize>(v: T) -> Value {
    serde_json::to_value(v).unwrap()
}

/// Options for `render.run` and `render.intent`: absent is the default.
fn options<T: serde::de::DeserializeOwned + Default>(i: &Value) -> T {
    match i.get("options") {
        Some(o) => from(o),
        None => T::default(),
    }
}

/// Runs one platform's renderer on a case input of any kind, as the Worker's golden exporter does
/// (`cloud/scripts/golden/run.ts`). A hidden run is JSON null.
fn render(platform: &str, kind: &str, i: &Value) -> Value {
    let max = |default: usize| {
        i.get("max")
            .map(|m| m.as_u64().unwrap() as usize)
            .unwrap_or(default)
    };
    let text = i["text"].as_str().unwrap_or_default();
    let code = i["fn"] == "code";
    let (tz, slot) = (i["tz"].as_str().unwrap_or_default(), i["slot"].as_i64());
    match (platform, kind) {
        ("discord", "render.pr") => json(discord::render::render_pr(&from::<PrState>(&i["state"]))),
        ("discord", "render.run") => json(discord::render::render_run(
            &from::<RunState>(&i["state"]),
            &options(i),
        )),
        ("discord", "render.intent") => json(discord::render::render_intent(
            &from::<Intent>(&i["intent"]),
            &options(i),
        )),
        ("discord", "render.digest") => json(discord::digest::render_digest(
            &from::<Digest>(&i["digest"]),
            tz,
            slot.unwrap(),
        )),
        ("discord", "render.text") if code => json(discord::message::code(text, max(100))),
        ("discord", "render.text") => json(discord::message::md(text, max(200))),

        ("slack", "render.pr") => json(slack::render::render_slack_pr(&from::<PrState>(
            &i["state"],
        ))),
        ("slack", "render.run") => json(slack::render::render_slack_run(
            &from::<RunState>(&i["state"]),
            &options(i),
        )),
        ("slack", "render.intent") => json(slack::intents::render_slack_intent(
            &from::<Intent>(&i["intent"]),
            &options(i),
        )),
        ("slack", "render.digest") => json(slack::digest::render_slack_digest(
            &from::<Digest>(&i["digest"]),
            tz,
            slot.unwrap(),
        )),
        ("slack", "render.text") if code => json(slack::blocks::code(text, max(100))),
        ("slack", "render.text") => json(slack::text::mrkdwn(text, max(200))),

        ("telegram", "render.pr") => json(telegram::render::render_telegram_pr(&from::<PrState>(
            &i["state"],
        ))),
        ("telegram", "render.run") => json(telegram::render::render_telegram_run(
            &from::<RunState>(&i["state"]),
            &options(i),
        )),
        ("telegram", "render.intent") => json(telegram::intents::render_telegram_intent(
            &from::<Intent>(&i["intent"]),
            &options(i),
        )),
        ("telegram", "render.digest") => json(telegram::digest::render_telegram_digest(
            &from::<Digest>(&i["digest"]),
            tz,
            slot.unwrap(),
        )),
        ("telegram", "render.text") if code => json(telegram::cards::code(text, max(100))),
        ("telegram", "render.text") => json(telegram::text::html(text, max(200))),

        other => panic!("unknown platform and kind {other:?}"),
    }
}

/// Runs one platform and kind over its cases, catching panics per case, and fails with every mismatch.
fn run(platform: &str, kind: &str) {
    let cases = cases(platform, kind);
    let mut failures = Vec::new();
    for case in &cases {
        match catch_unwind(AssertUnwindSafe(|| render(platform, kind, &case.input))) {
            Err(p) => failures.push(format!("{}: {}", case.name, panic_text(p))),
            Ok(actual) => {
                if let Err(e) = compare(&case.output, &actual, "$") {
                    failures.push(format!(
                        "{}: {e}\n  expected {}\n  actual   {}",
                        case.name, case.output, actual
                    ));
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{platform} {kind}: {} of {} cases failed\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n")
    );
}

#[test]
fn every_render_case_has_a_known_kind() {
    let known: Vec<&str> = COUNTS.iter().map(|(k, _)| *k).collect();
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for platform in PLATFORMS {
        for case in platform_cases(platform) {
            assert!(
                known.contains(&case.kind.as_str()),
                "{}: kind {}",
                case.name,
                case.kind
            );
            *seen.entry(case.kind).or_default() += 1;
        }
    }
    let total: usize = seen.values().sum();
    assert_eq!(total, 105, "three platforms of 35 cases");
}

#[test]
fn discord_pr() {
    run("discord", "render.pr");
}
#[test]
fn discord_run() {
    run("discord", "render.run");
}
#[test]
fn discord_intent() {
    run("discord", "render.intent");
}
#[test]
fn discord_digest() {
    run("discord", "render.digest");
}
#[test]
fn discord_text() {
    run("discord", "render.text");
}

#[test]
fn slack_pr() {
    run("slack", "render.pr");
}
#[test]
fn slack_run() {
    run("slack", "render.run");
}
#[test]
fn slack_intent() {
    run("slack", "render.intent");
}
#[test]
fn slack_digest() {
    run("slack", "render.digest");
}
#[test]
fn slack_text() {
    run("slack", "render.text");
}

#[test]
fn telegram_pr() {
    run("telegram", "render.pr");
}
#[test]
fn telegram_run() {
    run("telegram", "render.run");
}
#[test]
fn telegram_intent() {
    run("telegram", "render.intent");
}
#[test]
fn telegram_digest() {
    run("telegram", "render.digest");
}
#[test]
fn telegram_text() {
    run("telegram", "render.text");
}

// ── Card invariants (CLAUDE.md "Code conventions"), over the Rust output for every card case ───────────────────

/// Length in UTF-16 code units, as the platforms count.
fn units(s: &str) -> usize {
    s.encode_utf16().count()
}

fn keys(v: &Value) -> Vec<&str> {
    let mut k: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    k.sort();
    k
}

fn https(url: &Value) -> bool {
    url.as_str().is_some_and(|u| u.starts_with("https://"))
}

/// Renders every card case (not `render.text`) of a platform in Rust and checks each shown card with `check`.
fn invariants(platform: &str, check: fn(&Value) -> Result<(), String>) {
    let mut failures = Vec::new();
    let mut checked = 0;
    for case in platform_cases(platform) {
        if case.kind == "render.text" {
            continue;
        }
        if let Some(f) = std::env::var("GOLDEN_CASE").ok()
            && !case.name.contains(&f)
        {
            continue;
        }
        // The Worker's own output must hold the invariants too, or the check itself is wrong.
        if !case.output.is_null() {
            check(&case.output).unwrap_or_else(|e| panic!("{}: golden output: {e}", case.name));
        }
        match catch_unwind(AssertUnwindSafe(|| {
            render(platform, &case.kind, &case.input)
        })) {
            Err(p) => failures.push(format!("{}: {}", case.name, panic_text(p))),
            Ok(Value::Null) => {}
            Ok(card) => {
                checked += 1;
                if let Err(e) = check(&card) {
                    failures.push(format!("{}: {e}\n  card {card}", case.name));
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{platform} invariants: {} cases failed\n{}",
        failures.len(),
        failures.join("\n")
    );
    if std::env::var("GOLDEN_CASE").is_err() {
        assert!(checked > 0, "{platform}: no card was checked");
    }
}

/// Components V2: `flags: 32768`, no `content` or `embeds`, empty `allowed_mentions.parse`, one container, at
/// most 4,000 characters across text displays, at most 40 components, rows of at most 5 buttons, https links.
fn discord_card(m: &Value) -> Result<(), String> {
    if keys(m) != ["allowed_mentions", "components", "flags"] {
        return Err(format!("top-level members {:?}", keys(m)));
    }
    if m["flags"] != 32768 {
        return Err(format!("flags {}", m["flags"]));
    }
    if m["allowed_mentions"] != serde_json::json!({ "parse": [] }) {
        return Err(format!("allowed_mentions {}", m["allowed_mentions"]));
    }
    let outer = m["components"].as_array().unwrap();
    if outer.len() != 1 || outer[0]["type"] != 17 || !outer[0]["accent_color"].is_u64() {
        return Err("not exactly one container with an accent colour".into());
    }
    let inner = outer[0]["components"].as_array().unwrap();
    let mut text = 0;
    let mut count = 1;
    for c in inner {
        count += 1;
        match c["type"].as_u64() {
            Some(10) => text += units(c["content"].as_str().unwrap()),
            Some(14) => {}
            Some(1) => {
                let row = c["components"].as_array().unwrap();
                count += row.len();
                if row.is_empty() || row.len() > 5 {
                    return Err(format!("action row of {} buttons", row.len()));
                }
                for b in row {
                    if units(b["label"].as_str().unwrap()) > 80 {
                        return Err(format!("button label {}", b["label"]));
                    }
                    match b["style"].as_u64() {
                        Some(5) if https(&b["url"]) => {}
                        Some(1 | 2)
                            if b["custom_id"].as_str().is_some_and(|id| units(id) <= 100) => {}
                        _ => return Err(format!("button {b}")),
                    }
                }
            }
            _ => return Err(format!("component {c}")),
        }
    }
    if text > 4000 {
        return Err(format!("{text} characters of text"));
    }
    if count > 40 {
        return Err(format!("{count} components"));
    }
    Ok(())
}

/// Block Kit: exactly one attachment of colour, blocks and fallback, no top-level text, at most 50 blocks, at
/// most 3,000 characters per section, every mrkdwn text verbatim, the heading in the fallback.
fn slack_card(m: &Value) -> Result<(), String> {
    if keys(m) != ["attachments"] {
        return Err(format!("top-level members {:?}", keys(m)));
    }
    let atts = m["attachments"].as_array().unwrap();
    if atts.len() != 1 || keys(&atts[0]) != ["blocks", "color", "fallback"] {
        return Err("not exactly one attachment of color, blocks and fallback".into());
    }
    let a = &atts[0];
    let colours = [
        "#22c55e", "#7f1d1d", "#f59e0b", "#8b5cf6", "#6b7280", "#94a3b8",
    ];
    if !colours.contains(&a["color"].as_str().unwrap_or_default()) {
        return Err(format!("colour {}", a["color"]));
    }
    let blocks = a["blocks"].as_array().unwrap();
    if blocks.is_empty() || blocks.len() > 50 {
        return Err(format!("{} blocks", blocks.len()));
    }
    let mrkdwn = |t: &Value| -> Result<(), String> {
        if t["type"] != "mrkdwn" || t["verbatim"] != true {
            return Err(format!("text object {t}"));
        }
        if units(t["text"].as_str().unwrap()) > 3000 {
            return Err("text over 3,000 characters".into());
        }
        Ok(())
    };
    for b in blocks {
        match b["type"].as_str() {
            Some("section") => mrkdwn(&b["text"])?,
            Some("divider") => {}
            Some("context") => {
                let els = b["elements"].as_array().unwrap();
                if els.is_empty() || els.len() > 10 {
                    return Err(format!("context of {} elements", els.len()));
                }
                for e in els {
                    mrkdwn(e)?;
                }
            }
            Some("actions") => {
                let els = b["elements"].as_array().unwrap();
                if els.is_empty() || els.len() > 5 {
                    return Err(format!("actions of {} elements", els.len()));
                }
                for e in els {
                    let label = &e["text"];
                    if e["type"] != "button"
                        || label["type"] != "plain_text"
                        || units(label["text"].as_str().unwrap()) > 75
                    {
                        return Err(format!("button {e}"));
                    }
                    if e.get("url").is_some() && !https(&e["url"]) {
                        return Err(format!("link {e}"));
                    }
                }
            }
            _ => return Err(format!("block {b}")),
        }
    }
    let fallback = a["fallback"].as_str().unwrap();
    if fallback.is_empty() || units(fallback) > 300 {
        return Err(format!("fallback {fallback:?}"));
    }
    let head = blocks[0]["text"]["text"]
        .as_str()
        .unwrap_or_default()
        .replace('`', "");
    if !fallback.ends_with('…') && !head.starts_with(&format!("*{fallback}")) {
        return Err(format!("fallback {fallback:?} is not the heading"));
    }
    Ok(())
}

/// One HTML message: at most 4,096 characters, `reply_markup` absent or a keyboard of nonempty rows, callback
/// data of 1 to 64 bytes, https links, and a word joiner (U+2060) after every `@` in the text.
fn telegram_card(m: &Value) -> Result<(), String> {
    let k = keys(m);
    if k != ["text"] && k != ["reply_markup", "text"] {
        return Err(format!("top-level members {k:?}"));
    }
    let text = m["text"].as_str().unwrap();
    if text.is_empty() || units(text) > 4096 {
        return Err(format!("text of {} characters", units(text)));
    }
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '@' && chars.peek() != Some(&'\u{2060}') {
            return Err("an @ without a word joiner".into());
        }
    }
    if let Some(markup) = m.get("reply_markup") {
        if keys(markup) != ["inline_keyboard"] {
            return Err(format!("reply_markup {markup}"));
        }
        let rows = markup["inline_keyboard"].as_array().unwrap();
        if rows.is_empty() {
            return Err("an empty keyboard".into());
        }
        for row in rows {
            let row = row.as_array().unwrap();
            if row.is_empty() {
                return Err("an empty keyboard row".into());
            }
            for b in row {
                match keys(b).as_slice() {
                    ["text", "url"] if https(&b["url"]) => {}
                    ["callback_data", "text"] => {
                        let bytes = b["callback_data"].as_str().unwrap().len();
                        if bytes == 0 || bytes > 64 {
                            return Err(format!("callback_data of {bytes} bytes"));
                        }
                    }
                    _ => return Err(format!("button {b}")),
                }
            }
        }
    }
    Ok(())
}

#[test]
fn discord_invariants() {
    invariants("discord", discord_card);
}

#[test]
fn slack_invariants() {
    invariants("slack", slack_card);
}

#[test]
fn telegram_invariants() {
    invariants("telegram", telegram_card);
}
