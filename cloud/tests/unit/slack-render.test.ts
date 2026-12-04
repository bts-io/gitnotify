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
  type Block,
  COLOURS,
  card,
  code,
  MAX_BLOCKS,
  MAX_BUTTON_LABEL,
  MAX_SECTION_TEXT,
  type MrkdwnText,
  type SlackMessage,
  when,
} from "../../src/slack/blocks";
import { renderSlackPr, renderSlackRun, slackEventText } from "../../src/slack/render";

/** Contract S4 of #6: Slack's PR and run cards, drawn from the same core state as Discord's (render.test.ts). */

const REPO = "Northwind-Co-Software/shipyard";
const T = Date.parse("2026-09-24T10:00:00Z");
const BLOCK_TYPES = new Set(["section", "divider", "context", "actions"]);
/** Our own date tokens are the only angle brackets a card may carry. */
const DATE_TOKEN = /<!date\^\d+\^\{date_short_pretty\} at \{time\}\|\d{4}-\d\d-\d\d \d\d:\d\d UTC>/g;

function mrkdwnTexts(blocks: Block[]): MrkdwnText[] {
  return blocks.flatMap((b) => (b.type === "section" ? [b.text] : b.type === "context" ? b.elements : []));
}

/** Checks every Block Kit limit and safety rule a card must meet, and returns what a reader sees. */
function inspect(msg: SlackMessage | undefined) {
  expect(msg).toBeDefined();
  expect(Object.keys(msg!).sort()).toEqual(["attachments"]);
  expect(msg!.attachments).toHaveLength(1);
  const [{ color, blocks, fallback, ...rest }] = msg!.attachments;
  expect(Object.keys(rest)).toEqual([]);
  expect(color).toMatch(/^#[0-9a-f]{6}$/);
  expect(blocks.length).toBeGreaterThan(0);
  expect(blocks.length).toBeLessThanOrEqual(MAX_BLOCKS);
  for (const b of blocks) expect(BLOCK_TYPES.has(b.type)).toBe(true);
  expect(blocks[0]!.type).toBe("section");
  const texts = mrkdwnTexts(blocks);
  for (const t of texts) {
    expect(t.type).toBe("mrkdwn");
    expect(t.verbatim).toBe(true);
    expect(t.text.length).toBeGreaterThan(0);
    expect(t.text.length).toBeLessThanOrEqual(MAX_SECTION_TEXT);
  }
  const buttons = blocks.flatMap((b) => (b.type === "actions" ? b.elements : []));
  expect(buttons.length).toBeLessThanOrEqual(5);
  for (const btn of buttons) {
    expect(btn.type).toBe("button");
    expect(btn.text.type).toBe("plain_text");
    expect(btn.text.text.length).toBeLessThanOrEqual(MAX_BUTTON_LABEL);
    expect(new URL(btn.url as string).protocol).toBe("https:");
  }
  expect(new Set(buttons.map((b) => b.action_id)).size).toBe(buttons.length);
  expect(fallback.length).toBeGreaterThan(0);
  return {
    text: texts.map((t) => t.text).join("\n"),
    header: (blocks[0] as Extract<Block, { type: "section" }>).text.text,
    context: blocks.flatMap((b) => (b.type === "context" ? b.elements.map((e) => e.text) : [])).join("\n"),
    types: blocks.map((b) => b.type),
    color,
    buttons: buttons.map((b) => b.text.text),
    urls: buttons.map((b) => b.url),
    fallback,
  };
}

/** No `<` or `>` outside our own date tokens: nothing from GitHub can become a mention, channel link or link. */
function expectNoInjection(seen: { text: string; fallback: string }) {
  const visible = `${seen.text}\n${seen.fallback}`.replace(DATE_TOKEN, "");
  expect(visible).not.toMatch(/[<>]/);
}

const NASTY = "<!channel> hi <@U0123ABC> see <#C0123ABC|general> & <https://evil.example|click> <!here>";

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

describe("Slack PR card", () => {
  it("renders the heading, phase, sizes, reviewers and timeline like Discord's card", () => {
    const s = fold(
      fact({ event: { type: "opened", actor: "h1n054ur", draft: false } }),
      fact({
        reviewer: { login: "Arsh1a", state: "requested" },
        event: { type: "review_requested", reviewer: "Arsh1a" },
      }),
    );
    const c = inspect(renderSlackPr(s));
    expect(c.color).toBe(COLOURS.waiting);
    expect(c.header).toBe("*🟡 #42 Bring staging up to main*\n*waiting for review → Arsh1a*");
    expect(c.context).toContain("h1n054ur · `staging` ← `feature/x` · +120 −30 · 4 files · 3 commits");
    expect(c.context).toContain("Reviewers: 🟡 Arsh1a");
    expect(c.types).toEqual(["section", "context", "divider", "section", "context", "actions"]);
    expect(c.text).toContain("opened by h1n054ur");
    expect(c.text).toContain("review requested → *Arsh1a*");
    expect(c.text).toMatch(DATE_TOKEN);
    expect(c.text).toContain(REPO);
    expect(c.buttons).toEqual(["Review changes", "Open PR"]);
    expect(c.urls).toEqual([`${pr.url}/files`, pr.url]);
    expect(c.fallback).toContain("#42 Bring staging up to main");
  });

  it("merged: only Open PR, and the merge in the status", () => {
    const s = fold(fact({ pr: { ...pr, status: "merged", mergedBy: "Arsh1a" } }));
    const c = inspect(renderSlackPr(s));
    expect(c.color).toBe(COLOURS.merged);
    expect(c.header).toBe("*🟣 #42 Bring staging up to main*\n*merged into `staging` by Arsh1a*");
    expect(c.buttons).toEqual(["Open PR"]);
  });

  it("escapes every piece of GitHub text: title, author, branches, reviewers, review comments, repository", () => {
    const evil: PrSnapshot = {
      ...pr,
      title: NASTY,
      author: "<!everyone>",
      base: "main<@U1>",
      head: "x`<!channel>`y",
      repo: "o/<!channel>",
    };
    const s = fold(
      fact({ pr: evil, event: { type: "opened", actor: "<@U999>", draft: false } }),
      fact({
        pr: evil,
        reviewer: { login: "<#C1>", state: "changes_requested" },
        event: { type: "changes_requested", reviewer: "<#C1>", said: NASTY },
      }),
      fact({
        pr: evil,
        event: { type: "commented", reviewer: "a", said: "<!subteam^S1> & <mailto:x@y|x>" },
      }),
    );
    const c = inspect(renderSlackPr(s));
    expectNoInjection(c);
    expect(c.text).toContain("&lt;!channel&gt;");
    expect(c.text).toContain("&lt;@U0123ABC&gt;");
    expect(c.text).toContain("&amp;");
    // Backticks can't be escaped inside a code span, so they are dropped from branch names.
    expect(c.text).toContain("`x&lt;!channel&gt;y`");
  });

  it("every timeline event type has a Slack line, escaped, with *bold* instead of **bold**", () => {
    const lines = [
      slackEventText({ type: "approved", reviewer: "Arsh1a" }),
      slackEventText({ type: "merged", base: "main", by: "Arsh1a" }),
      slackEventText({ type: "pushed", actor: "h1n054ur", sha: "abcdef1234567", commits: 2 }),
      slackEventText({ type: "review_requested", team: "<!channel>" }),
    ];
    expect(lines).toEqual([
      "✅ approved by *Arsh1a*",
      "🟣 merged into `main` by Arsh1a",
      "h1n054ur pushed `abcdef1` · 2 commits in total",
      "review requested → team &lt;!channel&gt;",
    ]);
    for (const l of lines) expect(l).not.toContain("**");
  });

  it("a full timeline with long review comments stays inside Block Kit's limits", () => {
    const s = fold(
      ...Array.from({ length: TIMELINE + 10 }, (_, i) =>
        fact({
          event: { type: "commented", reviewer: `reviewer-${i}`, said: "x".repeat(400) },
        }),
      ),
    );
    const c = inspect(renderSlackPr(s));
    expect(c.text).toContain("10 earlier · full history on GitHub");
  });
});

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

describe("Slack run card", () => {
  it("running: every job with its state; View run and Commit", () => {
    const s = foldRun(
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
    );
    const c = inspect(renderSlackRun(s));
    expect(c.color).toBe(COLOURS.waiting);
    expect(c.header).toBe("*🟡 Deploy to production · Give the migration machine the CA*\n*running*");
    expect(c.context).toMatch(/^run #57 · by Arsh1a · started <!date\^/m);
    expect(c.context).toContain("`6d7392a` Give the migration machine the CA · `main`");
    expect(c.types).toEqual(["section", "context", "divider", "section", "context", "actions"]);
    expect(c.text).toContain("✅ *What changed* · 48s");
    expect(c.text).toMatch(/⏳ \*Deploy the web app\* · running since <!date\^\d+\^/);
    expect(c.text).toContain("⏸️ *Deploy the worker* · queued");
    expect(c.buttons).toEqual(["View run", "Commit"]);
    expect(c.urls[1]).toBe(`https://github.com/${REPO}/commit/${run.sha}`);
  });

  it("success: Open site; failure: the failing step; a CI-started deploy: its PR instead of a commit", () => {
    expect(
      inspect(renderSlackRun(foldRun(rf({ run: { ...run, status: "completed", conclusion: "success" } }))))
        .buttons,
    ).toEqual(["View run", "Commit", "Open site"]);
    const failed = inspect(
      renderSlackRun(
        foldRun(
          rf({ run: { ...run, status: "completed", conclusion: "failure" } }),
          rf({ job: job(1, "Deploy", { conclusion: "failure", failedStep: "wrangler deploy" }) }),
        ),
      ),
    );
    expect(failed.header.startsWith("*🔴 ")).toBe(true);
    expect(failed.color).toBe(COLOURS.failure);
    expect(failed.text).toContain("❌ *Deploy* · 48s · failed at “wrangler deploy”");
    const viaCi = inspect(
      renderSlackRun(
        foldRun(
          rf({ run: { ...run, commitKnown: false, pr: 43, branch: undefined, commit: undefined } }),
          rf({ job: job(1, "Deploy", { status: "in_progress" }) }),
        ),
      ),
    );
    expect(viaCi.context).toContain("from #43");
    expect(viaCi.buttons).toEqual(["View run", "Open PR #43"]);
  });

  it("CI on a branch: the branch in the heading, the title in bold", () => {
    const c = inspect(
      renderSlackRun(
        foldRun(
          rf({ run: { ...run, kind: "ci", title: "Add the billing page" } }),
          rf({ job: job(1, "Test") }),
        ),
      ),
    );
    expect(c.header).toBe("*🟡 CI on `main`*\n*Add the billing page*\n*running*");
  });

  it("hidden until something runs: skipped deploys and PR CI render nothing", () => {
    expect(renderSlackRun(foldRun(rf({ run: { ...run, status: "queued" } })))).toBeUndefined();
    expect(
      renderSlackRun(foldRun(rf({ run: { ...run, status: "completed", conclusion: "skipped" } }))),
    ).toBeUndefined();
    expect(
      renderSlackRun(foldRun(rf({ run: { ...run, kind: "ci", ignored: true } }), rf({ job: job(1, "x") }))),
    ).toBeUndefined();
  });

  it("an open incident shows its owner, but no ownership buttons before S5", () => {
    const s = foldRun(
      rf({
        run: { ...run, kind: "ci", status: "completed", conclusion: "failure" },
        incident: { id: 7, status: "open", owner: "Arsh1a", author: "h1n054ur", pr: 43, failures: 2 },
      }),
    );
    const c = inspect(renderSlackRun(s));
    expect(c.header).toContain("🔧 *owner: Arsh1a* · from #43 by h1n054ur · still failing (2 failed runs)");
    expect(c.buttons).toEqual(["View run", "Commit"]);
  });

  it("escapes run title, actor, branch, commit message, job names and failed steps", () => {
    const s = foldRun(
      rf({
        run: {
          ...run,
          status: "completed",
          conclusion: "failure",
          title: NASTY,
          actor: "<!here>",
          branch: "b<@U1>",
          commit: NASTY,
          repo: "o/<#C1>",
        },
      }),
      rf({ job: job(1, NASTY, { conclusion: "failure", failedStep: "<!channel> step" }) }),
      rf({ job: job(2, "<@U2>", { status: "in_progress", conclusion: undefined }) }),
    );
    const c = inspect(renderSlackRun(s));
    expectNoInjection(c);
    expect(c.text).toContain("&lt;!channel&gt; step");
  });

  it("60 jobs with long names stay inside Block Kit's limits", () => {
    const s = foldRun(
      rf({ run }),
      ...Array.from({ length: 60 }, (_, i) =>
        rf({ job: job(i + 1, `${"Web tests, a long matrix name ".repeat(3)}part ${i + 1} of 60`) }),
      ),
    );
    const c = inspect(renderSlackRun(s));
    expect(c.text).toMatch(/more jobs on GitHub|_…_/);
  });
});

describe("card builder", () => {
  it("one section for heading and lines, a divider before each further section, footer as context, links as buttons", () => {
    const msg = card({
      color: COLOURS.success,
      heading: "🟢 Heading",
      lines: ["one", "two"],
      context: ["meta one", "meta two"],
      sections: ["a\nb"],
      footer: "o/r",
      buttons: [{ label: "View run", url: "https://github.com/o/r/actions/runs/1" }],
    });
    const c = inspect(msg);
    expect(c.types).toEqual(["section", "context", "divider", "section", "context", "actions"]);
    expect(c.color).toBe(COLOURS.success);
    expect(c.header).toBe("*🟢 Heading*\none\ntwo");
    expect(msg.attachments[0].blocks[1]).toEqual({
      type: "context",
      elements: [
        { type: "mrkdwn", text: "meta one", verbatim: true },
        { type: "mrkdwn", text: "meta two", verbatim: true },
      ],
    });
    expect(msg.attachments[0].fallback).toBe("🟢 Heading");
  });

  it("never more than 50 blocks or 3000 characters a section, whatever it is given", () => {
    const msg = card({
      color: COLOURS.neutral,
      heading: "h".repeat(5000),
      context: Array.from({ length: 15 }, (_, i) => `c${i}`),
      lines: Array.from({ length: 100 }, () => "l".repeat(100)),
      sections: Array.from({ length: 70 }, (_, i) =>
        Array.from({ length: 80 }, () => `${i}`.repeat(60)).join("\n"),
      ),
      footer: "f",
      buttons: [{ label: "x", url: "https://github.com" }],
    });
    const c = inspect(msg);
    expect(msg.attachments[0].blocks.at(-1)!.type).toBe("actions");
    // Slack takes at most 10 elements in a context block.
    for (const b of msg.attachments[0].blocks)
      if (b.type === "context") expect(b.elements.length).toBeLessThanOrEqual(10);
    expect(c.header.length).toBeLessThanOrEqual(1200);
  });

  it("drops non-https links, keeps five buttons, clips labels to 75 characters, unique action ids", () => {
    const msg = card({
      color: COLOURS.neutral,
      heading: "h",
      lines: [],
      buttons: [
        { label: "http", url: "http://example.com" },
        { label: "js", url: "javascript:alert(1)" },
        ...Array.from({ length: 7 }, (_, i) => ({
          label: `${"L".repeat(100)}${i}`,
          url: `https://e.com/${i}`,
        })),
      ],
    });
    const c = inspect(msg);
    expect(c.urls).toEqual([0, 1, 2, 3, 4].map((i) => `https://e.com/${i}`));
    for (const b of c.buttons) expect(b.length).toBeLessThanOrEqual(MAX_BUTTON_LABEL);
  });

  it("no buttons: no actions block; an empty section is left out", () => {
    const msg = card({ color: COLOURS.neutral, heading: "h", lines: [], sections: [""], buttons: [] });
    expect(msg.attachments[0].blocks.map((b) => b.type)).toEqual(["section"]);
  });
});

describe("text helpers", () => {
  it("code drops backticks and escapes &, < and >", () => {
    expect(code("feat/`a`<b>&c")).toBe("`feat/a&lt;b&gt;&amp;c`");
    expect(code("x".repeat(150), 10)).toBe(`\`${"x".repeat(9)}…\``);
  });

  it("when is Slack's date token with a UTC fallback", () => {
    expect(when(T + 59_000)).toBe(
      `<!date^${T / 1000 + 59}^{date_short_pretty} at {time}|2026-09-24 10:00 UTC>`,
    );
  });
});

// ── Parity with Discord ─────────────────────────────────────────────────────────────────────────────────────
// Every fact a Discord card shows (status, people, branches, counts, timeline, jobs, durations, failing steps,
// incident, repository) must be on the Slack card too, with the same colour and the same link buttons. Facts are
// compared as " · " separated pieces of each line, after removing each platform's own markup, so a change to one
// renderer that the other doesn't follow fails here.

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
  return {
    colour: `#${container.accent_color.toString(16).padStart(6, "0")}`,
    facts: segments(lines),
    buttons,
  };
}

function slackFacts(msg: SlackMessage | undefined) {
  inspect(msg);
  const [{ color, blocks }] = msg!.attachments;
  const lines = mrkdwnTexts(blocks)
    .flatMap((t) => t.text.split("\n"))
    .map((l) =>
      l
        .replace(DATE_TOKEN, "⏱")
        .replace(/\*/g, "")
        .replace(/^_(.*)_$/, "$1")
        .replace(/&lt;/g, "<")
        .replace(/&gt;/g, ">")
        .replace(/&amp;/g, "&"),
    );
  const buttons = blocks.flatMap((b) =>
    b.type === "actions" ? b.elements.map((e) => `${e.text.text} ${e.url}`) : [],
  );
  return { colour: color, facts: segments(lines), buttons };
}

function expectParity(discord: DiscordMessage | undefined, slack: SlackMessage | undefined) {
  const d = discordFacts(discord);
  const s = slackFacts(slack);
  expect(s.colour).toBe(d.colour);
  const have = new Set(s.facts);
  expect(d.facts.filter((f) => !have.has(f))).toEqual([]);
  expect(s.buttons).toEqual(d.buttons);
}

describe("parity: a Slack card carries every fact of the Discord card", () => {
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
    expectParity(renderPr(state), renderSlackPr(state));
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
    expectParity(renderRun(state), renderSlackRun(state));
  });
});
