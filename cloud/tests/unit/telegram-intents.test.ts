import { describe, expect, it } from "vitest";
import type { PrSnapshot } from "../../src/core/pr";
import type { RunSnapshot } from "../../src/core/run";
import type { IncidentInfo, Intent, RepoRef } from "../../src/core/types";
import { parseOwnershipId } from "../../src/shared/ownership";
import { callbackFits, MAX_TEXT, type TelegramMessage } from "../../src/telegram/cards";
import { renderTelegramIntent } from "../../src/telegram/intents";
import { telegramMention } from "../../src/telegram/notify";

/**
 * Contract T4 of #7: what a linked person gets in Telegram (Discord's renderIntent and Slack's renderSlackIntent,
 * drawn with T3's card()), and the one mention GitNotify writes on top of it.
 */

const REPO = "Northwind-Co-Software/shipyard";
const T = Date.parse("2026-09-24T10:00:00Z");
const WJ = "⁠";
const NASTY = '<b>x</b> @everyone <a href="tg://user?id=1">you</a> & </code> </blockquote>';
/** The only tags an intent card may carry: ours. A mention adds exactly one tg://user link on top. */
const OWN_TAGS = /<\/?b>|<\/?i>|<\/?code>|<\/?blockquote>|<tg-time unix="\d+" format="r">|<\/tg-time>/g;

type Button = { text: string; url?: string; callback_data?: string };

function inspect(msg: TelegramMessage | undefined) {
  expect(msg).toBeDefined();
  expect(Object.keys(msg!).sort()).toEqual(["reply_markup", "text"]);
  const { text } = msg!;
  expect(text.length).toBeGreaterThan(0);
  expect(text.length).toBeLessThanOrEqual(MAX_TEXT);
  expect(text.replace(OWN_TAGS, "")).not.toMatch(/[<>]/);
  expect(text).not.toMatch(/<a\s[^>]*href="tg:\/\//);
  expect(text).not.toContain("—");
  expect(text).not.toContain("–");
  for (const [, after] of text.matchAll(/@(.)/gu)) expect(after).toBe(WJ);
  const buttons = (msg!.reply_markup?.inline_keyboard ?? []).flat() as Button[];
  for (const b of buttons) {
    if (b.url !== undefined) {
      expect(new URL(b.url).protocol).toBe("https:");
      expect(b.callback_data).toBeUndefined();
    } else {
      expect(callbackFits(b.callback_data ?? "")).toBe(true);
      expect(parseOwnershipId(b.callback_data ?? "")).toBeDefined();
    }
  }
  return {
    text,
    links: buttons.filter((b) => b.url !== undefined).map((b) => b.text),
    own: buttons.filter((b) => b.callback_data !== undefined).map((b) => b.callback_data),
    rows: msg!.reply_markup?.inline_keyboard ?? [],
  };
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

describe("Telegram intents", () => {
  const cases: [string, Intent, { heading: string; links: string[] }][] = [
    [
      "review requested",
      reviewRequested,
      { heading: "<b>🟡 Review requested: #42</b>", links: ["Review changes", "Open PR"] },
    ],
    ["approved", approved, { heading: "<b>✅ Approved: #42</b>", links: ["Open PR"] }],
    [
      "changes requested",
      changes,
      { heading: "<b>🔴 Changes requested: #42</b>", links: ["Open review", "Open PR"] },
    ],
    [
      "incident opened, owner",
      ownerOpened,
      {
        heading: "<b>🔴 CI on <code>main</code> failed: you own this</b>",
        links: ["View run", "Open PR #42", "Commit"],
      },
    ],
    [
      "incident opened, author",
      authorOpened,
      {
        heading: "<b>🔴 Your PR #42 broke CI on <code>main</code></b>",
        links: ["View run", "Open PR #42", "Commit"],
      },
    ],
    [
      "incident handed",
      handed,
      { heading: "<b>👉 Arsh1a handed you: CI on <code>main</code></b>", links: ["Open PR #42"] },
    ],
    [
      "incident resolved",
      resolved,
      { heading: "<b>✅ Resolved: CI on <code>main</code></b>", links: ["View run"] },
    ],
  ];

  it.each(cases)(
    "%s: heading first, Slack's link buttons, the repository last, no mention",
    (_n, intent, want) => {
      const c = inspect(renderTelegramIntent(intent, { interactive: true, people: PEOPLE }));
      expect(c.text.split("\n")[0]).toBe(want.heading);
      expect(c.links).toEqual(want.links);
      expect(c.text.split("\n").at(-1)).toBe(`<i>${REPO}</i>`);
    },
  );

  it("carries Discord's facts: who, branches, size, failing step, quote, failures and how long", () => {
    expect(inspect(renderTelegramIntent(reviewRequested)).text).toContain(
      "h1n054ur → Arsh1a · <code>staging</code> ← <code>feature/x</code> · +120 −30 · 4 files",
    );
    expect(inspect(renderTelegramIntent(approved)).text).toContain("by Arsh1a");
    expect(inspect(renderTelegramIntent(changes)).text).toContain("<blockquote>split</blockquote>");
    const owner = inspect(renderTelegramIntent(ownerOpened)).text;
    expect(owner).toContain("❌ <b>Worker tests</b> · failed at “bun test”");
    expect(owner).toContain("run #91 · <code>6d7392a</code> Give the migration machine the CA");
    expect(owner).toContain("from #42 by h1n054ur, merged by Arsh1a");
    expect(owner).toContain(
      "<i>Fix it or hand it back. The incident closes itself on the next green run.</i>",
    );
    expect(inspect(renderTelegramIntent(authorOpened)).text).toContain("owner: <b>Arsh1a</b> (merged it)");
    expect(inspect(renderTelegramIntent(handed)).text).toContain("1 failed run since run #90");
    expect(inspect(renderTelegramIntent(resolved)).text).toContain(
      "fixed by run #92 · 1 failed run · broken for 1h 0m",
    );
  });

  it("ownership buttons only on the owner's incident and a hand-over, only when interactive, after the links", () => {
    const owner = inspect(renderTelegramIntent(ownerOpened, { interactive: true, people: PEOPLE }));
    expect(owner.own).toEqual(["own:take:7", "own:give:h1n054ur:7", "own:give:dan:7"]);
    // Link row first, then "I'll take it" alone, then the hand-to buttons two per row (T3's card()).
    expect(owner.rows[0]!.every((b) => "url" in b)).toBe(true);
    expect(owner.rows[1]!.map((b) => b.text)).toEqual(["🔧 I'll take it"]);
    expect(inspect(renderTelegramIntent(handed, { interactive: true, people: PEOPLE })).own[0]).toBe(
      "own:take:7",
    );
    for (const i of [reviewRequested, approved, changes, authorOpened, resolved])
      expect(inspect(renderTelegramIntent(i, { interactive: true, people: PEOPLE })).own).toEqual([]);
    expect(inspect(renderTelegramIntent(ownerOpened, { people: PEOPLE })).own).toEqual([]);
  });

  it("escapes every GitHub text: title, logins, branches, review quote, job names, steps, label, repository", () => {
    const evilPr = { ...pr, title: NASTY, author: NASTY, base: "</code>", head: "a@b<i>" };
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
      { ...authorOpened, incident: evilIncident, run: evilRun },
      { ...handed, by: NASTY, incident: evilIncident },
      { ...resolved, incident: { ...evilIncident, resolvedAt: T + 1 }, run: evilRun },
    ];
    const texts = intents.map(
      (i) => inspect(renderTelegramIntent(i, { interactive: true, people: PEOPLE })).text,
    );
    // Shown escaped wherever it appears: the title, the reviewer and quote, the job, the hand-over.
    for (const n of [0, 1, 2, 4]) expect(texts[n]).toContain("&lt;b&gt;x&lt;/b&gt;");
  });

  it("stays within 4096 characters with dozens of failed jobs, cut at whole lines", () => {
    const many: Intent = {
      ...ownerOpened,
      failedJobs: Array.from({ length: 80 }, (_, n) => ({
        name: `job ${n} ${"x".repeat(70)}`,
        step: "s".repeat(70),
      })),
    };
    const c = inspect(renderTelegramIntent(many, { interactive: true, people: PEOPLE }));
    expect(c.text).toContain("<i>…</i>");
    expect(c.text.split("\n").at(-1)).toBe(`<i>${REPO}</i>`);
  });
});

describe("telegramMention", () => {
  // Built inside each test, so a missing renderer fails the test rather than the file.
  const card = () => renderTelegramIntent(reviewRequested);

  it("puts exactly one tg://user link for that id on top, the login escaped; the card itself is unchanged", () => {
    const body = card();
    const m = telegramMention(body, 5000000001, "Arsh1a");
    expect(m.text).toBe(`<a href="tg://user?id=5000000001">Arsh1a</a>\n${body.text}`);
    expect(m.reply_markup).toEqual(body.reply_markup);
    expect(m.text.match(/tg:\/\//g)).toHaveLength(1);
    const evil = telegramMention(body, 5000000001, '"><b>@x');
    expect(evil.text.split("\n")[0]).toBe(`<a href="tg://user?id=5000000001">"&gt;&lt;b&gt;@${WJ}x</a>`);
  });

  it("an id that isn't a Telegram user id is never written as a mention", () => {
    for (const bad of [0, -1001000000001, 1.5, Number.NaN, 2 ** 60])
      expect(telegramMention(card(), bad, "Arsh1a")).toEqual(card());
  });

  it("keeps the whole message within 4096 characters", () => {
    const big = renderTelegramIntent({
      ...ownerOpened,
      failedJobs: Array.from({ length: 80 }, (_, n) => ({
        name: `job ${n} ${"y".repeat(70)}`,
        step: "z".repeat(70),
      })),
    });
    const m = telegramMention(big, 5000000001, "a".repeat(39));
    expect(m.text.length).toBeLessThanOrEqual(MAX_TEXT);
    expect(m.text.startsWith('<a href="tg://user?id=5000000001">')).toBe(true);
    expect(m.text.split("\n").at(-1)).toBe(`<i>${REPO}</i>`);
  });
});
