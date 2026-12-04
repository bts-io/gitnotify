import { describe, expect, it } from "vitest";
import type { PrSnapshot } from "../../src/core/pr";
import { applyRunFact, type RunFact, type RunSnapshot, type RunState } from "../../src/core/run";
import type { IncidentInfo, Intent, RepoRef } from "../../src/core/types";
import { parseOwnershipId } from "../../src/shared/ownership";
import {
  COLOURS,
  MAX_BLOCKS,
  MAX_BUTTON_LABEL,
  MAX_SECTION_TEXT,
  type SlackMessage,
} from "../../src/slack/blocks";
import { renderSlackIntent, slackOwnershipActions } from "../../src/slack/intents";
import { slackMention } from "../../src/slack/notify";
import { renderSlackRun } from "../../src/slack/render";

/**
 * Contract S5 of #6: what a linked person gets in Slack (render.test.ts's intents, drawn as Block Kit), and the
 * ownership buttons on incident cards and DMs.
 */

const REPO = "Northwind-Co-Software/shipyard";
const T = Date.parse("2026-09-24T10:00:00Z");
const NASTY = "<!channel> & <@U0BADBAD> <https://evil.example|click> <#C0SECRET>";
/** Our own date tokens are the only `<!` a message may carry. */
const DATE_TOKEN = /<!date\^\d+\^\{date_short_pretty\} at \{time\}\|\d{4}-\d\d-\d\d \d\d:\d\d UTC>/g;

/** Loose view of the blocks: link buttons carry `url`, ownership buttons `value` and maybe `style`. */
type Button = {
  type: string;
  text: { type: string; text: string; emoji?: boolean };
  action_id: string;
  url?: string;
  value?: string;
  style?: string;
};
type LooseBlock = {
  type: string;
  text?: { type: string; text: string; verbatim?: boolean };
  elements?: (Button | { type: string; text: string; verbatim?: boolean })[];
};

function inspect(msg: SlackMessage | undefined) {
  expect(msg).toBeDefined();
  expect(Object.keys(msg!).sort()).toEqual(["attachments"]);
  expect(msg!.attachments).toHaveLength(1);
  const { color, blocks: raw, fallback } = msg!.attachments[0];
  const blocks = raw as unknown as LooseBlock[];
  expect(Object.values(COLOURS)).toContain(color);
  expect(blocks.length).toBeGreaterThan(0);
  expect(blocks.length).toBeLessThanOrEqual(MAX_BLOCKS);
  const texts = blocks.flatMap((b) =>
    b.type === "section" && b.text
      ? [b.text]
      : b.type === "context"
        ? ((b.elements ?? []) as { type: string; text: string; verbatim?: boolean }[])
        : [],
  );
  for (const t of texts) {
    expect(t.type).toBe("mrkdwn");
    expect(t.verbatim).toBe(true);
    expect(t.text.length).toBeGreaterThan(0);
    expect(t.text.length).toBeLessThanOrEqual(MAX_SECTION_TEXT);
  }
  const actionBlocks = blocks.filter((b) => b.type === "actions");
  const buttons = actionBlocks.flatMap((b) => (b.elements ?? []) as Button[]);
  for (const b of buttons) {
    expect(b.type).toBe("button");
    expect(b.text.type).toBe("plain_text");
    expect(b.text.text.length).toBeLessThanOrEqual(MAX_BUTTON_LABEL);
    if (b.url !== undefined) {
      expect(new URL(b.url).protocol).toBe("https:");
      expect(b.value).toBeUndefined();
    } else {
      // An ownership button: it calls /slack/interactions with its own id, never a link.
      expect(b.value).toBe(b.action_id);
      expect(parseOwnershipId(b.action_id)).toBeDefined();
    }
  }
  expect(new Set(buttons.map((b) => b.action_id)).size).toBe(buttons.length);
  const all = [fallback, ...texts.map((t) => t.text), ...buttons.map((b) => b.text.text)].join("\n");
  return {
    text: texts.map((t) => t.text).join("\n"),
    all,
    fallback,
    color,
    links: buttons.filter((b) => b.url !== undefined).map((b) => b.text.text),
    own: buttons.filter((b) => b.url === undefined),
    actionBlocks: actionBlocks.length,
  };
}

/** No mention, broadcast, channel link or stray link anywhere: only our date tokens may use `<!`. */
function noMentions(all: string) {
  const stripped = all.replace(DATE_TOKEN, "");
  expect(stripped).not.toMatch(/<[@!#]/);
  expect(stripped).not.toMatch(/<https?:/);
  expect(stripped).not.toContain("—");
  expect(stripped).not.toContain("–");
}

const repo: RepoRef = { id: 1, fullName: REPO };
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
const run: RunSnapshot = {
  repo: REPO,
  repoId: 1,
  kind: "ci",
  ignored: false,
  title: "Give the migration machine the CA",
  number: 91,
  status: "completed",
  conclusion: "failure",
  branch: "main",
  sha: "6d7392a000000000000000000000000000000000",
  commit: "Give the migration machine the CA",
  url: `https://github.com/${REPO}/actions/runs/555`,
  actor: "Arsh1a",
  startedAt: T,
  updatedAt: T + 1000,
};
const incident: IncidentInfo = {
  id: 7,
  kind: "ci",
  scope: "main",
  owner: "Arsh1a",
  merger: "Arsh1a",
  author: "h1n054ur",
  pr: 42,
  prUrl: pr.url,
  failures: 1,
  firstNumber: 90,
  openedAt: T,
};
const PEOPLE = ["h1n054ur", "Arsh1a", "dan"];

const reviewRequested: Intent = { kind: "review_requested", key: "k", to: { login: "Arsh1a" }, repo, pr };
const approved: Intent = {
  kind: "review_result",
  key: "k",
  to: { login: "h1n054ur" },
  repo,
  pr,
  state: "approved",
  reviewer: "Arsh1a",
  reviewUrl: pr.url,
};
const changes: Intent = {
  kind: "review_result",
  key: "k",
  to: { login: "h1n054ur" },
  repo,
  pr,
  state: "changes_requested",
  reviewer: "Arsh1a",
  said: "split",
  reviewUrl: `${pr.url}#pullrequestreview-1`,
};
const ownerOpened: Intent = {
  kind: "incident_opened",
  key: "k",
  to: { login: "Arsh1a" },
  repo,
  role: "owner",
  incident,
  run,
  failedJobs: [{ name: "Worker tests", step: "bun test" }],
};
const authorOpened: Intent = { ...ownerOpened, to: { login: "h1n054ur" }, role: "author", failedJobs: [] };
const handed: Intent = {
  kind: "incident_handed",
  key: "k",
  to: { login: "h1n054ur" },
  repo,
  by: "Arsh1a",
  incident,
};
const resolved: Intent = {
  kind: "incident_resolved",
  key: "k",
  to: { login: "Arsh1a" },
  repo,
  incident: { ...incident, resolvedAt: T + 3_600_000 },
  run: { ...run, conclusion: "success", number: 92 },
};

describe("ownership button ids (shared with Discord)", () => {
  it("take and give by incident id, nothing else", () => {
    expect(parseOwnershipId("own:take:7")).toEqual({ action: "take", id: 7 });
    expect(parseOwnershipId("own:give:Arsh1a:7")).toEqual({ action: "give", to: "Arsh1a", id: 7 });
    for (const bad of [
      "",
      "own:take:",
      "own:take:x",
      "own:drop:7",
      "own:give::7",
      "own:take:7 ",
      "own:give:a b:7",
      "own:give:<@U1>:7",
      "forget:yes:U1",
      "link-0",
    ])
      expect(parseOwnershipId(bad)).toBeUndefined();
  });

  it("I'll take it first, then up to four other linked people; the author's says Hand back", () => {
    const actions = slackOwnershipActions({ id: 7, status: "open", owner: "Arsh1a", author: "h1n054ur" }, [
      "h1n054ur",
      "arsh1a",
      "a",
      "b",
      "c",
      "d",
    ]);
    expect(actions[0]).toEqual({ label: "🔧 I'll take it", actionId: "own:take:7", primary: true });
    expect(actions.slice(1).map((a) => a.label)).toEqual([
      "↩️ Hand back to h1n054ur",
      "👉 Hand to a",
      "👉 Hand to b",
      "👉 Hand to c",
    ]);
    expect(actions.slice(1).map((a) => a.actionId)).toEqual([
      "own:give:h1n054ur:7",
      "own:give:a:7",
      "own:give:b:7",
      "own:give:c:7",
    ]);
    expect(slackOwnershipActions({ id: 7, status: "resolved", owner: "Arsh1a" }, PEOPLE)).toEqual([]);
    expect(slackOwnershipActions({ status: "open", owner: "Arsh1a" }, PEOPLE)).toEqual([]);
  });
});

describe("Slack intents", () => {
  const cases: [string, Intent, { heading: string; color: string; links: string[] }][] = [
    [
      "review requested",
      reviewRequested,
      { heading: "🟡 Review requested: #42", color: COLOURS.waiting, links: ["Review changes", "Open PR"] },
    ],
    ["approved", approved, { heading: "✅ Approved: #42", color: COLOURS.success, links: ["Open PR"] }],
    [
      "changes requested",
      changes,
      { heading: "🔴 Changes requested: #42", color: COLOURS.failure, links: ["Open review", "Open PR"] },
    ],
    [
      "incident opened, owner",
      ownerOpened,
      {
        heading: "failed: you own this",
        color: COLOURS.failure,
        links: ["View run", "Open PR #42", "Commit"],
      },
    ],
    [
      "incident opened, author",
      authorOpened,
      {
        heading: "🔴 Your PR #42 broke CI on `main`",
        color: COLOURS.failure,
        links: ["View run", "Open PR #42", "Commit"],
      },
    ],
    [
      "incident handed",
      handed,
      { heading: "👉 Arsh1a handed you: CI on `main`", color: COLOURS.failure, links: ["Open PR #42"] },
    ],
    [
      "incident resolved",
      resolved,
      { heading: "✅ Resolved: CI on `main`", color: COLOURS.success, links: ["View run"] },
    ],
  ];

  it.each(cases)("%s: heading, colour, links, no mentions", (_name, intent, want) => {
    const c = inspect(renderSlackIntent(intent, { interactive: true, people: PEOPLE }));
    expect(c.text).toContain(want.heading);
    expect(c.color).toBe(want.color);
    expect(c.links).toEqual(want.links);
    expect(c.text).toContain(REPO);
    expect(c.fallback.length).toBeLessThanOrEqual(300);
    noMentions(c.all);
  });

  it("carries Discord's facts: who, branches, size, failing step, quote, failures and how long", () => {
    expect(inspect(renderSlackIntent(reviewRequested)).text).toContain(
      "h1n054ur → Arsh1a · `staging` ← `feature/x` · +120 −30 · 4 files",
    );
    expect(inspect(renderSlackIntent(approved)).text).toContain("by Arsh1a");
    expect(inspect(renderSlackIntent(changes)).text).toContain("> split");
    const owner = inspect(renderSlackIntent(ownerOpened)).text;
    expect(owner).toContain("❌ *Worker tests* · failed at “bun test”");
    expect(owner).toContain("run #91 · `6d7392a` Give the migration machine the CA");
    expect(owner).toContain("from #42 by h1n054ur, merged by Arsh1a");
    expect(inspect(renderSlackIntent(authorOpened)).text).toContain("owner: *Arsh1a* (merged it)");
    expect(inspect(renderSlackIntent(handed)).text).toContain("1 failed run since run #90");
    expect(inspect(renderSlackIntent(resolved)).text).toContain(
      "fixed by run #92 · 1 failed run · broken for 1h 0m",
    );
  });

  it("ownership buttons only on the owner's incident DM and a hand-over, and only when interactive", () => {
    const owner = inspect(renderSlackIntent(ownerOpened, { interactive: true, people: PEOPLE }));
    expect(owner.own.map((b) => b.action_id)).toEqual([
      "own:take:7",
      "own:give:h1n054ur:7",
      "own:give:dan:7",
    ]);
    expect(owner.own[0]!.style).toBe("primary");
    expect(owner.own.slice(1).every((b) => b.style === undefined)).toBe(true);
    expect(inspect(renderSlackIntent(handed, { interactive: true, people: PEOPLE })).own[0]?.action_id).toBe(
      "own:take:7",
    );
    for (const i of [reviewRequested, approved, changes, authorOpened, resolved])
      expect(inspect(renderSlackIntent(i, { interactive: true, people: PEOPLE })).own).toEqual([]);
    expect(inspect(renderSlackIntent(ownerOpened, { people: PEOPLE })).own).toEqual([]);
    // Link buttons and ownership buttons are separate actions blocks, links first.
    expect(owner.actionBlocks).toBe(2);
  });

  it("escapes every GitHub text: title, logins, branches, review quote, job names, steps, label, repository", () => {
    const evilPr = { ...pr, title: NASTY, author: NASTY, base: "<!here>", head: "a`<@U1>`b" };
    const evilIncident = { ...incident, owner: NASTY, author: NASTY, merger: NASTY, label: NASTY };
    const evilRun = { ...run, commit: NASTY, title: NASTY };
    const intents: Intent[] = [
      { ...reviewRequested, to: { login: NASTY }, pr: evilPr, repo: { id: 1, fullName: NASTY } },
      { ...changes, pr: evilPr, reviewer: NASTY, said: NASTY },
      {
        ...ownerOpened,
        incident: evilIncident,
        run: evilRun,
        failedJobs: [{ name: NASTY, step: NASTY }],
      },
      { ...authorOpened, incident: { ...evilIncident, kind: "deploy" }, run: { ...evilRun, kind: "deploy" } },
      { ...handed, by: NASTY, incident: { ...evilIncident, scope: NASTY } },
      { ...resolved, incident: { ...evilIncident, kind: "deploy", resolvedAt: T + 60_000 } },
    ];
    for (const i of intents) {
      const c = inspect(renderSlackIntent(i, { interactive: true, people: PEOPLE }));
      noMentions(c.all);
      expect(c.all).toContain("&lt;");
    }
  });
});

describe("mention", () => {
  it("puts exactly the linked person's mention in the top-level text, nothing else changes", () => {
    const base = renderSlackIntent(reviewRequested);
    const m = slackMention(base, "U0123ABCD");
    expect(m.text).toBe("<@U0123ABCD>");
    expect(m.attachments).toEqual(base.attachments);
    expect(JSON.stringify(m).match(/<@/g)).toHaveLength(1);
  });

  it("an id that isn't a Slack user id is never written as a mention", () => {
    const base = renderSlackIntent(reviewRequested);
    for (const bad of ["", "here", "!channel", "U1>", "<@U1>", "C0123ABCD", "u0123abcd"])
      expect(slackMention(base, bad)).toEqual(base);
  });
});

describe("Slack incident card ownership buttons", () => {
  let m = 0;
  const rf = (over: Partial<RunFact>): RunFact => ({ kind: "run", id: `r${++m}`, at: T + m, ...over });
  const foldRun = (...facts: RunFact[]) =>
    facts.reduce<RunState | undefined>((s, f) => applyRunFact(s, f, { runId: 555, attempt: 1 }), undefined)!;
  const open = foldRun(
    rf({
      run,
      incident: { id: 7, status: "open", owner: "Arsh1a", author: "h1n054ur", pr: 42, failures: 2 },
    }),
  );

  it("an open incident: I'll take it and Hand to buttons for people linked in this workspace", () => {
    const c = inspect(renderSlackRun(open, { interactive: true, people: PEOPLE }));
    expect(c.own.map((b) => [b.text.text, b.action_id])).toEqual([
      ["🔧 I'll take it", "own:take:7"],
      ["↩️ Hand back to h1n054ur", "own:give:h1n054ur:7"],
      ["👉 Hand to dan", "own:give:dan:7"],
    ]);
    expect(c.links).toEqual(["View run", "Commit"]);
    noMentions(c.all);
  });

  it("no buttons when not interactive, when nobody is asked (resolved), or with no incident", () => {
    expect(inspect(renderSlackRun(open)).own).toEqual([]);
    expect(inspect(renderSlackRun(open, { people: PEOPLE })).own).toEqual([]);
    const fixed = foldRun(
      rf({
        run: { ...run, conclusion: "success" },
        incident: { status: "resolved", owner: "Arsh1a", failures: 2 },
      }),
    );
    expect(inspect(renderSlackRun(fixed, { interactive: true, people: PEOPLE })).own).toEqual([]);
    expect(inspect(renderSlackRun(foldRun(rf({ run })), { interactive: true, people: PEOPLE })).own).toEqual(
      [],
    );
  });
});
