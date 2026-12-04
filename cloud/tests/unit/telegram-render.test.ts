import { describe, expect, it } from "vitest";
import { applyPrFact, type PrFact, type PrSnapshot, type PrState, TIMELINE } from "../../src/core/pr";
import {
  applyRunFact,
  type JobSnapshot,
  type RunFact,
  type RunSnapshot,
  type RunState,
} from "../../src/core/run";
import type { DiscordMessage } from "../../src/discord/message";
import { renderPr, renderRun } from "../../src/discord/render";
import {
  callbackFits,
  card,
  clipLines,
  code,
  type InlineButton,
  MAX_CALLBACK_BYTES,
  MAX_HEAD,
  MAX_TEXT,
  type TelegramMessage,
  when,
} from "../../src/telegram/cards";
import {
  renderTelegramPr,
  renderTelegramRun,
  telegramEventText,
  telegramOwnershipButtons,
} from "../../src/telegram/render";

/**
 * Contract T3 of #7: Telegram's PR and run cards, drawn from the same core state as Discord's (render.test.ts) and
 * Slack's (slack-render.test.ts). HTML text within 4096 characters, an inline keyboard of link buttons, and
 * ownership callback buttons that fit Telegram's 64 bytes.
 */

const REPO = "Northwind-Co-Software/shipyard";
const T = Date.parse("2026-09-24T10:00:00Z");
const WJ = "\u2060";
/** The only tags a card may carry: ours. */
const OWN_TAGS = /<\/?b>|<\/?i>|<\/?code>|<tg-time unix="\d+" format="r">|<\/tg-time>/g;

function count(text: string, tag: RegExp): number {
  return (text.match(tag) ?? []).length;
}

/** Checks every Telegram limit and safety rule a card must meet, and returns what a reader sees. */
function inspect(msg: TelegramMessage | undefined) {
  expect(msg).toBeDefined();
  expect(Object.keys(msg!).sort()).toEqual(["reply_markup", "text"]);
  const { text, reply_markup } = msg!;
  expect(Object.keys(reply_markup ?? {})).toEqual(["inline_keyboard"]);
  expect(text.length).toBeGreaterThan(0);
  expect(text.length).toBeLessThanOrEqual(MAX_TEXT);
  // Balanced tags: a cut never leaves an open bold, italic, code or time entity (Telegram refuses the message).
  for (const [open, close] of [
    [/<b>/g, /<\/b>/g],
    [/<i>/g, /<\/i>/g],
    [/<code>/g, /<\/code>/g],
    [/<tg-time /g, /<\/tg-time>/g],
  ] as const)
    expect(count(text, open)).toBe(count(text, close));
  // Nothing from GitHub becomes a tag, a link or a mention.
  expect(text.replace(OWN_TAGS, "")).not.toMatch(/[<>]/);
  for (const at of text.matchAll(/@/g)) expect(text[at.index + 1]).toBe(WJ);
  const buttons: InlineButton[] = (reply_markup?.inline_keyboard ?? []).flat();
  for (const row of reply_markup?.inline_keyboard ?? []) expect(row.length).toBeGreaterThan(0);
  for (const b of buttons) {
    expect(b.text.length).toBeGreaterThan(0);
    if ("url" in b) expect(new URL(b.url).protocol).toBe("https:");
    else {
      expect(Object.keys(b).sort()).toEqual(["callback_data", "text"]);
      expect(new TextEncoder().encode(b.callback_data).length).toBeGreaterThan(0);
      expect(new TextEncoder().encode(b.callback_data).length).toBeLessThanOrEqual(MAX_CALLBACK_BYTES);
    }
  }
  return {
    text,
    lines: text.split("\n"),
    rows: (reply_markup?.inline_keyboard ?? []).map((row) => row.map((b) => b.text)),
    links: buttons.flatMap((b) => ("url" in b ? [b.text] : [])),
    callbacks: buttons.flatMap((b) => ("callback_data" in b ? [b.callback_data] : [])),
  };
}

const NASTY = '<b>x</b> @everyone hi <a href="tg://user?id=1">you</a> & </code> @channel';

const pr: PrSnapshot = {
  repo: REPO,
  repoId: 1,
  number: 42,
  title: "Bring staging up to main",
  url: `https://github.com/${REPO}/pull/42`,
  author: "h1n054ur",
  base: "staging",
  head: "feature/x",
  draft: false,
  status: "open",
  additions: 120,
  deletions: 30,
  changedFiles: 4,
  commits: 3,
};
let n = 0;
const fact = (over: Partial<PrFact> = {}): PrFact => ({
  kind: "pr",
  id: `d${++n}`,
  at: T + n * 1000,
  pr,
  ...over,
});
const fold = (...facts: PrFact[]) =>
  facts.reduce<PrState | undefined>((s, f) => applyPrFact(s, f), undefined)!;

const run: RunSnapshot = {
  repo: REPO,
  repoId: 1,
  kind: "deploy",
  ignored: false,
  title: "Deploy to production · Give the migration machine the CA",
  number: 57,
  status: "in_progress",
  branch: "main",
  sha: "6d7392a000000000000000000000000000000000",
  commit: "Give the migration machine the CA",
  url: `https://github.com/${REPO}/actions/runs/555`,
  actor: "Arsh1a",
  startedAt: T,
  updatedAt: T + 1000,
  site: "https://shipyard-web.fly.dev",
};
let m = 0;
const rf = (over: Partial<RunFact>): RunFact => ({ kind: "run", id: `r${++m}`, at: T + m, ...over });
const job = (id: number, name: string, over: Partial<JobSnapshot> = {}): JobSnapshot => ({
  id,
  name,
  status: "completed",
  conclusion: "success",
  startedAt: T + id * 1000,
  completedAt: T + id * 1000 + 48_000,
  ...over,
});
const foldRun = (...facts: RunFact[]) =>
  facts.reduce<RunState | undefined>((s, f) => applyRunFact(s, f, { runId: 555, attempt: 1 }), undefined)!;

describe("Telegram PR card", () => {
  it("renders heading, status, people, sizes and timeline as HTML lines, the repository last, links in one row", () => {
    const s = fold(fact({ event: { type: "opened", actor: "h1n054ur", draft: false } }));
    expect(renderTelegramPr(s)).toEqual({
      text: [
        "<b>⚪ #42 Bring staging up to main</b>",
        "<b>open</b>",
        "h1n054ur · <code>staging</code> ← <code>feature/x</code> · +120 −30 · 4 files · 3 commits",
        "",
        `${when(s.timeline[0]!.at)} opened by h1n054ur`,
        "",
        `<i>${REPO}</i>`,
      ].join("\n"),
      reply_markup: {
        inline_keyboard: [
          [
            { text: "Review changes", url: `${pr.url}/files` },
            { text: "Open PR", url: pr.url },
          ],
        ],
      },
    });
  });

  it("merged: only Open PR, and the merge in the status", () => {
    const s = fold(
      fact({
        pr: { ...pr, status: "merged", mergedBy: "Arsh1a" },
        event: { type: "merged", base: "staging", by: "Arsh1a" },
      }),
    );
    const c = inspect(renderTelegramPr(s));
    expect(c.lines[0]).toBe("<b>🟣 #42 Bring staging up to main</b>");
    expect(c.lines[1]).toBe("<b>merged into <code>staging</code> by Arsh1a</b>");
    expect(c.rows).toEqual([["Open PR"]]);
  });

  it("escapes every piece of GitHub text, and a title can never ping anyone", () => {
    const evil: PrSnapshot = {
      ...pr,
      title: NASTY,
      author: "@admin",
      base: "main<b>",
      head: "x&@y",
      repo: "o/<i>@r",
    };
    const s = fold(
      fact({ pr: evil, event: { type: "opened", actor: "@here", draft: false } }),
      fact({
        pr: evil,
        reviewer: { login: "<code>", state: "changes_requested" },
        event: { type: "changes_requested", reviewer: "<code>", said: NASTY },
      }),
      fact({ pr: evil, event: { type: "commented", reviewer: "a", said: "</b></i> & @all" } }),
    );
    const c = inspect(renderTelegramPr(s));
    expect(c.text).toContain(`&lt;b&gt;x&lt;/b&gt; @${WJ}everyone`);
    expect(c.text).toContain("&lt;a href=");
    expect(c.text).toContain(`<code>x&amp;@${WJ}y</code>`);
    expect(c.text).toContain(`<i>o/&lt;i&gt;@${WJ}r</i>`);
    expect(c.text).not.toMatch(/@(?!\u2060)/);
  });

  it("every timeline event type has a line, escaped, with <b> instead of **", () => {
    const lines = [
      telegramEventText({ type: "approved", reviewer: "Arsh1a" }),
      telegramEventText({ type: "merged", base: "main", by: "Arsh1a" }),
      telegramEventText({ type: "pushed", actor: "h1n054ur", sha: "abcdef1234567", commits: 2 }),
      telegramEventText({ type: "review_requested", team: "<b>@web" }),
    ];
    expect(lines).toEqual([
      "✅ approved by <b>Arsh1a</b>",
      "🟣 merged into <code>main</code> by Arsh1a",
      "h1n054ur pushed <code>abcdef1</code> · 2 commits in total",
      `review requested → team &lt;b&gt;@${WJ}web`,
    ]);
    for (const l of lines) expect(l).not.toContain("**");
  });

  it("a full timeline with long review comments stays within 4096 characters", () => {
    const s = fold(
      ...Array.from({ length: TIMELINE + 10 }, (_, i) =>
        fact({ event: { type: "changes_requested", reviewer: `r${i}`, said: "<&@>".repeat(60) } }),
      ),
    );
    const c = inspect(renderTelegramPr(s));
    expect(c.text).toContain("10 earlier · full history on GitHub");
  });
});

describe("Telegram run card", () => {
  it("running: every job with its state; View run and Commit in one row", () => {
    const s = foldRun(
      rf({ run }),
      rf({ job: job(1, "What changed") }),
      rf({ job: job(2, "Deploy", { status: "in_progress", conclusion: undefined, completedAt: undefined }) }),
    );
    const c = inspect(renderTelegramRun(s));
    expect(c.lines[0]).toBe("<b>🟡 Deploy to production · Give the migration machine the CA</b>");
    expect(c.text).toContain("✅ <b>What changed</b> · 48s");
    expect(c.text).toContain(`⏳ <b>Deploy</b> · running since ${when(T + 2000)}`);
    expect(c.rows).toEqual([["View run", "Commit"]]);
    expect(c.callbacks).toEqual([]);
  });

  it("success: Open site; failure: the failing step; a CI-started deploy: its PR instead of a commit", () => {
    const done = { status: "completed" as const };
    const ok = inspect(
      renderTelegramRun(
        foldRun(rf({ run: { ...run, ...done, conclusion: "success" } }), rf({ job: job(1, "Deploy") })),
      ),
    );
    expect(ok.links).toEqual(["View run", "Commit", "Open site"]);
    const failed = inspect(
      renderTelegramRun(
        foldRun(
          rf({ run: { ...run, ...done, conclusion: "failure" } }),
          rf({ job: job(1, "Deploy", { conclusion: "failure", failedStep: "wrangler deploy" }) }),
        ),
      ),
    );
    expect(failed.lines[0]!.startsWith("<b>🔴 ")).toBe(true);
    expect(failed.text).toContain("❌ <b>Deploy</b> · 48s · failed at “wrangler deploy”");
    const fromPr = inspect(
      renderTelegramRun(
        foldRun(
          rf({ run: { ...run, commitKnown: false, pr: 43, branch: undefined, commit: undefined } }),
          rf({ job: job(1, "Deploy", { status: "in_progress" }) }),
        ),
      ),
    );
    expect(fromPr.text).toContain("from #43");
    expect(fromPr.links).toEqual(["View run", "Open PR #43"]);
  });

  it("hidden until something runs: skipped deploys and PR CI render nothing", () => {
    expect(renderTelegramRun(foldRun(rf({ run: { ...run, status: "queued" } })))).toBeUndefined();
    expect(
      renderTelegramRun(foldRun(rf({ run: { ...run, status: "completed", conclusion: "skipped" } }))),
    ).toBeUndefined();
    expect(
      renderTelegramRun(
        foldRun(rf({ run: { ...run, kind: "ci", ignored: true } }), rf({ job: job(1, "x") })),
      ),
    ).toBeUndefined();
  });

  it("an open incident shows its owner; ownership buttons only when interactive (T4), below the links", () => {
    const s = foldRun(
      rf({
        run: { ...run, kind: "ci", status: "completed", conclusion: "failure" },
        incident: { id: 7, status: "open", owner: "Arsh1a", author: "h1n054ur", pr: 43, failures: 2 },
      }),
    );
    const plain = inspect(renderTelegramRun(s));
    expect(plain.text).toContain(
      "🔧 <b>owner: Arsh1a</b> · from #43 by h1n054ur · still failing (2 failed runs)",
    );
    expect(plain.callbacks).toEqual([]);
    const live = inspect(
      renderTelegramRun(s, { interactive: true, people: ["Arsh1a", "h1n054ur", "dan", "eve"] }),
    );
    expect(live.rows).toEqual([
      ["View run", "Commit"],
      ["🔧 I'll take it"],
      ["↩️ Hand back to h1n054ur", "👉 Hand to dan"],
      ["👉 Hand to eve"],
    ]);
    expect(live.callbacks).toEqual(["own:take:7", "own:give:h1n054ur:7", "own:give:dan:7", "own:give:eve:7"]);
  });

  it("escapes run title, actor, branch, commit message, job names and failed steps", () => {
    const s = foldRun(
      rf({
        run: {
          ...run,
          kind: "ci",
          title: NASTY,
          actor: "@actor",
          branch: "b<i>",
          commit: NASTY,
          status: "completed",
          conclusion: "failure",
        },
      }),
      rf({ job: job(1, NASTY, { conclusion: "failure", failedStep: "</b>@step" }) }),
    );
    const c = inspect(renderTelegramRun(s));
    expect(c.lines[0]).toBe("<b>🔴 CI on <code>b&lt;i&gt;</code></b>");
    expect(c.text).toContain(`by @${WJ}actor`);
    expect(c.text).toContain(`failed at “&lt;/b&gt;@${WJ}step”`);
  });

  it("60 jobs with long names stay within 4096 characters, cut at a whole line with a marker", () => {
    const s = foldRun(
      rf({ run }),
      ...Array.from({ length: 60 }, (_, i) =>
        rf({
          job: job(i + 1, `${"<&@>".repeat(20)} ${i}`, { conclusion: "failure", failedStep: "x".repeat(80) }),
        }),
      ),
    );
    const c = inspect(renderTelegramRun(s));
    expect(c.text).toContain("<i>…</i>");
    expect(c.lines.at(-1)).toBe(`<i>${REPO}</i>`);
  });
});

describe("ownership buttons fit Telegram's 64 bytes", () => {
  it("take and give, as Discord's ownershipActions: four people at most, never the owner", () => {
    expect(
      telegramOwnershipButtons({ id: 7, status: "open", owner: "dan", author: "h1n054ur" }, [
        "dan",
        "h1n054ur",
        "a",
        "b",
        "c",
        "d",
      ]),
    ).toEqual([
      { label: "🔧 I'll take it", data: "own:take:7" },
      { label: "↩️ Hand back to h1n054ur", data: "own:give:h1n054ur:7" },
      { label: "👉 Hand to a", data: "own:give:a:7" },
      { label: "👉 Hand to b", data: "own:give:b:7" },
      { label: "👉 Hand to c", data: "own:give:c:7" },
    ]);
    expect(telegramOwnershipButtons({ id: 7, status: "resolved" }, ["dan"])).toEqual([]);
    expect(telegramOwnershipButtons({ status: "open" }, ["dan"])).toEqual([]);
  });

  it("a 39-character login (GitHub's longest) with a ten-digit incident id fits", () => {
    const login = "a".repeat(39);
    const buttons = telegramOwnershipButtons({ id: 1_234_567_890, status: "open" }, [login]);
    expect(buttons.map((b) => b.data)).toEqual(["own:take:1234567890", `own:give:${login}:1234567890`]);
    for (const b of buttons) expect(callbackFits(b.data)).toBe(true);
  });

  it("a button whose data would pass 64 bytes is left off the card, the rest stay", () => {
    const login = "a".repeat(39);
    const s = foldRun(
      rf({
        run: { ...run, kind: "ci", status: "completed", conclusion: "failure" },
        incident: { id: Number.MAX_SAFE_INTEGER, status: "open", owner: "dan", failures: 1 },
      }),
    );
    const c = inspect(renderTelegramRun(s, { interactive: true, people: [login, "bo"] }));
    expect(c.callbacks).toEqual([
      `own:take:${Number.MAX_SAFE_INTEGER}`,
      `own:give:bo:${Number.MAX_SAFE_INTEGER}`,
    ]);
  });

  it("callbackFits counts UTF-8 bytes, 1 to 64", () => {
    expect(callbackFits("")).toBe(false);
    expect(callbackFits("x".repeat(64))).toBe(true);
    expect(callbackFits("x".repeat(65))).toBe(false);
    expect(callbackFits("é".repeat(32))).toBe(true);
    expect(callbackFits("é".repeat(33))).toBe(false);
  });
});

describe("card builder", () => {
  it("heading in bold, lines, a blank line before each section and the footer, links in one row", () => {
    expect(
      card({
        heading: "🟢 Title",
        lines: ["<b>success</b>", "meta"],
        sections: ["one\ntwo", "", "three"],
        footer: "o/r",
        buttons: [
          { label: "A", url: "https://a.example" },
          { label: "B", url: "http://b.example" },
          { label: "C", url: "https://c.example" },
        ],
        actions: [{ label: "Take", data: "own:take:1" }],
      }),
    ).toEqual({
      text: "<b>🟢 Title</b>\n<b>success</b>\nmeta\n\none\ntwo\n\nthree\n\n<i>o/r</i>",
      reply_markup: {
        inline_keyboard: [
          [
            { text: "A", url: "https://a.example" },
            { text: "C", url: "https://c.example" },
          ],
          [{ text: "Take", callback_data: "own:take:1" }],
        ],
      },
    });
  });

  it("never more than 4096 characters or 1200 for the heading part, whatever it is given", () => {
    const line = "<b>x</b> ".repeat(20);
    const c = card({
      heading: "H",
      lines: Array.from({ length: 300 }, () => line),
      sections: Array.from({ length: 5 }, () => Array.from({ length: 200 }, () => line).join("\n")),
      footer: "o/r",
      buttons: [],
    });
    expect(c.text.length).toBeLessThanOrEqual(MAX_TEXT);
    expect(c.text.split("\n\n")[0]!.length).toBeLessThanOrEqual(MAX_HEAD);
    expect(c.text.endsWith("\n\n<i>o/r</i>")).toBe(true);
    expect(count(c.text, /<b>/g)).toBe(count(c.text, /<\/b>/g));
    expect(c).not.toHaveProperty("reply_markup");
  });

  it("at most five link buttons; callback buttons over 64 bytes or empty are dropped", () => {
    const c = card({
      heading: "H",
      lines: [],
      buttons: Array.from({ length: 7 }, (_, i) => ({ label: `L${i}`, url: `https://x.example/${i}` })),
      actions: [
        { label: "ok", data: "own:take:1" },
        { label: "long", data: "x".repeat(65) },
        { label: "empty", data: "" },
      ],
    });
    expect((c.reply_markup?.inline_keyboard ?? []).map((r) => r.map((b) => b.text))).toEqual([
      ["L0", "L1", "L2", "L3", "L4"],
      ["ok"],
    ]);
  });
});

describe("text helpers", () => {
  it("code escapes with html(), so an @ in a branch can't mention anyone", () => {
    expect(code("feat/<b>&c@x")).toBe(`<code>feat/&lt;b&gt;&amp;c@${WJ}x</code>`);
    expect(code("x".repeat(150), 10)).toBe(`<code>${"x".repeat(9)}…</code>`);
  });

  it("when is Telegram's relative time entity with a UTC fallback", () => {
    expect(when(T + 59_000)).toBe(
      `<tg-time unix="${T / 1000 + 59}" format="r">2026-09-24 10:00 UTC</tg-time>`,
    );
  });

  it("clipLines keeps whole lines and marks the cut; a single line too long becomes only the marker", () => {
    expect(clipLines("a\nb", 10)).toBe("a\nb");
    const cut = clipLines(Array.from({ length: 50 }, (_, i) => `<b>line ${i}</b>`).join("\n"), 100);
    expect(cut.length).toBeLessThanOrEqual(100);
    expect(cut.endsWith("\n<i>…</i>")).toBe(true);
    for (const l of cut.split("\n").slice(0, -1)) expect(l).toMatch(/^<b>line \d+<\/b>$/);
    expect(clipLines(`<b>${"x".repeat(200)}</b>`, 100)).toBe("<i>…</i>");
  });
});

// ── Parity with Discord ─────────────────────────────────────────────────────────────────────────────────────
// Every fact a Discord card shows must be on the Telegram card too, with the same link buttons. Telegram has no
// colour bar, so the status emoji in the heading carries the colour. Facts are compared as " · " separated pieces
// of each line after removing each platform's own markup.

const segments = (lines: string[]) =>
  lines
    .flatMap((l) => l.split(" · "))
    .map((x) => x.trim())
    .filter(Boolean);

function discordFacts(msg: DiscordMessage | undefined) {
  expect(msg).toBeDefined();
  const container = msg!.components[0];
  const lines = container.components
    .flatMap((c) => (c.type === 10 ? c.content.split("\n") : []))
    .map((l) =>
      l
        .replace(/^### /, "")
        .replace(/^-# /, "")
        .replace(/<t:\d+:R>/g, "⏱")
        .replace(/\\(.)/g, "$1")
        .replace(/\*\*/g, ""),
    );
  const buttons = container.components.flatMap((c) =>
    c.type === 1 ? c.components.flatMap((b) => ("url" in b ? [`${b.label} ${b.url}`] : [])) : [],
  );
  return { facts: segments(lines), buttons };
}

function telegramFacts(msg: TelegramMessage | undefined) {
  inspect(msg);
  const lines = msg!.text.split("\n").map((l) =>
    l
      .replace(/<tg-time unix="\d+" format="r">[^<]*<\/tg-time>/g, "⏱")
      .replace(/<code>([^<]*)<\/code>/g, "`$1`")
      .replace(/<\/?[bi]>/g, "")
      .replace(/\u2060/g, "")
      .replace(/&lt;/g, "<")
      .replace(/&gt;/g, ">")
      .replace(/&amp;/g, "&"),
  );
  const buttons = (msg!.reply_markup?.inline_keyboard ?? [])
    .flat()
    .flatMap((b) => ("url" in b ? [`${b.text} ${b.url}`] : []));
  return { facts: segments(lines), buttons };
}

function expectParity(discord: DiscordMessage | undefined, telegram: TelegramMessage | undefined) {
  const d = discordFacts(discord);
  const t = telegramFacts(telegram);
  const have = new Set(t.facts);
  expect(d.facts.filter((f) => !have.has(f))).toEqual([]);
  expect(t.buttons).toEqual(d.buttons);
}

describe("parity: a Telegram card carries every fact of the Discord card", () => {
  const prStates: Record<string, PrState> = {
    open: fold(fact({ event: { type: "opened", actor: "h1n054ur", draft: false } })),
    draft: fold(
      fact({ pr: { ...pr, draft: true }, event: { type: "opened", actor: "h1n054ur", draft: true } }),
    ),
    waiting: fold(
      fact({ event: { type: "opened", actor: "h1n054ur", draft: false } }),
      fact({
        reviewer: { login: "Arsh1a", state: "requested" },
        event: { type: "review_requested", reviewer: "Arsh1a" },
      }),
      fact({ team: { name: "web", add: true }, event: { type: "review_requested", team: "web" } }),
    ),
    changes: fold(
      fact({
        reviewer: { login: "Arsh1a", state: "changes_requested" },
        event: { type: "changes_requested", reviewer: "Arsh1a", said: "Please split this" },
      }),
      fact({ event: { type: "commented", reviewer: "dan", said: "Looks close" } }),
    ),
    approved: fold(
      fact({
        reviewer: { login: "Arsh1a", state: "approved" },
        event: { type: "approved", reviewer: "Arsh1a" },
      }),
      fact({ event: { type: "pushed", actor: "h1n054ur", sha: "abcdef1234567", commits: 4 } }),
    ),
    merged: fold(
      fact({ reviewer: { login: "Arsh1a", state: "approved" } }),
      fact({
        pr: { ...pr, status: "merged", mergedBy: "Arsh1a" },
        event: { type: "merged", base: "staging", by: "Arsh1a" },
      }),
    ),
    closed: fold(fact({ pr: { ...pr, status: "closed" }, event: { type: "closed", actor: "h1n054ur" } })),
    "long timeline": fold(
      ...Array.from({ length: TIMELINE + 3 }, (_, i) =>
        fact({ event: { type: "title", actor: `editor-${i}` } }),
      ),
    ),
  };
  it.each(Object.entries(prStates))("PR card, %s", (_, state) => {
    expectParity(renderPr(state), renderTelegramPr(state));
  });

  const done = { status: "completed" as const };
  const runStates: Record<string, RunState> = {
    running: foldRun(
      rf({ run }),
      rf({ job: job(1, "What changed") }),
      rf({
        job: job(2, "Deploy the web app", {
          status: "in_progress",
          conclusion: undefined,
          completedAt: undefined,
        }),
      }),
      rf({
        job: job(3, "Deploy the worker", {
          status: "queued",
          conclusion: undefined,
          startedAt: undefined,
          completedAt: undefined,
        }),
      }),
      rf({ job: job(4, "Lint", { conclusion: "skipped" }) }),
    ),
    success: foldRun(rf({ run: { ...run, ...done, conclusion: "success" } }), rf({ job: job(1, "Deploy") })),
    failure: foldRun(
      rf({ run: { ...run, ...done, conclusion: "failure" } }),
      rf({ job: job(1, "Deploy", { conclusion: "failure", failedStep: "wrangler deploy" }) }),
      rf({ job: job(2, "Notify", { conclusion: "cancelled" }) }),
    ),
    cancelled: foldRun(
      rf({ run: { ...run, ...done, conclusion: "cancelled" } }),
      rf({ job: job(1, "Deploy") }),
    ),
    "CI-started deploy": foldRun(
      rf({ run: { ...run, commitKnown: false, pr: 43, branch: undefined, commit: undefined } }),
      rf({ job: job(1, "Deploy", { status: "in_progress" }) }),
    ),
    "CI with an open incident": foldRun(
      rf({
        run: { ...run, kind: "ci", title: "Add the billing page", ...done, conclusion: "failure" },
        incident: {
          id: 7,
          status: "open",
          owner: "Arsh1a",
          author: "h1n054ur",
          merger: "dan",
          pr: 43,
          failures: 3,
        },
      }),
      rf({ job: job(1, "Test", { conclusion: "failure", failedStep: "bun test" }) }),
    ),
    "the run that fixed it": foldRun(
      rf({
        run: { ...run, kind: "ci", ...done, conclusion: "success" },
        incident: { status: "resolved", owner: "Arsh1a", failures: 2, firstFailure: 55 },
      }),
      rf({ job: job(1, "Test") }),
    ),
    "a failed run, fixed later": foldRun(
      rf({
        run: { ...run, ...done, conclusion: "failure" },
        incident: {
          status: "resolved",
          owner: "Arsh1a",
          author: "h1n054ur",
          pr: 43,
          failures: 2,
          resolvedBy: 58,
        },
      }),
      rf({ job: job(1, "Deploy", { conclusion: "failure" }) }),
    ),
    "40 jobs": foldRun(
      rf({ run }),
      ...Array.from({ length: 40 }, (_, i) => rf({ job: job(i + 1, `Shard ${i + 1}`) })),
    ),
  };
  it.each(Object.entries(runStates))("run card, %s", (_, state) => {
    expectParity(renderRun(state), renderTelegramRun(state));
  });
});
