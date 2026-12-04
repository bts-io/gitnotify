import { describe, expect, it } from "vitest";
import type { Digest, DigestIncident, DigestPr } from "../../src/core/digest";
import { localLabel } from "../../src/core/schedule";
import { canonicalZone, parseDigestArgs } from "../../src/shared/digest";
import { MAX_TEXT } from "../../src/telegram/cards";
import { renderTelegramDigest } from "../../src/telegram/digest";

/**
 * Contract T5 of #7: the Telegram digest is Slack's `renderSlackDigest` (src/slack/digest.ts:100-150) and Discord's
 * `renderDigest` through T3's `card()`: same facts, same order, same caps, Telegram's HTML and escaping, one message
 * within 4096 characters, no buttons.
 */

const H = 60 * 60 * 1000;
const NOW = Date.UTC(2026, 8, 24, 4, 0);
const TZ = "Asia/Tashkent";

const incident = (over: Partial<DigestIncident> = {}): DigestIncident => ({
  id: 1,
  repo: "o/digest",
  kind: "ci",
  scope: "main",
  owner: "Arsh1a",
  failures: 2,
  openedAt: NOW - 5 * H,
  yours: false,
  ...over,
});
const pr = (over: Partial<DigestPr> = {}): DigestPr => ({
  repo: "o/digest",
  number: 12,
  title: "Add billing",
  url: "https://github.com/o/digest/pull/12",
  author: "Arsh1a",
  people: ["h1n054ur"],
  since: NOW - 3 * H,
  ...over,
});
const digest = (over: Partial<Digest> = {}): Digest => ({
  at: NOW,
  since: NOW - 24 * H,
  open: [],
  resolved: [],
  reviews: [],
  changes: [],
  ...over,
});

/** Every tag in the text, as `b`, `/b`, `i`, … */
const tags = (text: string) =>
  [...text.matchAll(/<\/?([a-z-]+)[^>]*>/g)].map((m) => m[0].replace(/\s.*>/, ">"));
const balanced = (text: string) => {
  for (const t of ["b", "i", "code", "blockquote", "pre"])
    expect(text.split(`<${t}>`).length, `<${t}> balanced`).toBe(text.split(`</${t}>`).length);
};

describe("renderTelegramDigest", () => {
  it("a team digest: bold heading with the local slot, counts, every section in Discord's order, the footer", () => {
    const m = renderTelegramDigest(
      digest({
        open: [incident({ pr: 40 })],
        reviews: [pr()],
        changes: [pr({ number: 13, title: "Fix it", people: ["dan"] })],
        resolved: [incident({ id: 2, scope: "dev", resolvedAt: NOW - H, resolvedNumber: 77 })],
      }),
      { tz: TZ, slot: NOW },
    );
    expect(m.text).toBe(
      [
        `<b>📬 GitNotify digest · ${localLabel(NOW, TZ)}</b>`,
        "🔴 1 broken · 👀 1 waiting for review · 🔧 1 PR with changes requested · ✅ 1 fixed",
        "",
        "<b>🔴 Broken</b>",
        "• CI on <code>main</code> in o/digest · owner Arsh1a · broken 5h 0m · 2 failed runs · from #40",
        "",
        "<b>👀 Waiting for review</b>",
        "• o/digest #12 Add billing · by Arsh1a · waiting on h1n054ur · 3h 0m",
        "",
        "<b>🔧 Changes requested</b>",
        "• o/digest #13 Fix it · by Arsh1a · by dan · 3h 0m",
        "",
        "<b>✅ Fixed since the last digest</b>",
        "• CI on <code>dev</code> in o/digest · fixed by run #77",
        "",
        "<i>Asia/Tashkent · /digest team changes it</i>",
      ].join("\n"),
    );
    expect(m.reply_markup?.inline_keyboard ?? []).toEqual([]);
  });

  it("a personal digest says yours, names who asked, and points at /digest me", () => {
    const m = renderTelegramDigest(
      digest({
        reader: "h1n054ur",
        open: [incident({ owner: "h1n054ur", yours: true })],
        reviews: [pr({ people: ["dan", "Arsh1a"] })],
        changes: [pr({ number: 14, author: "h1n054ur", people: ["dan"] })],
      }),
      { tz: "UTC", slot: NOW },
    );
    expect(m.text.split("\n")[0]).toBe(`<b>📬 Your GitNotify digest · ${localLabel(NOW, "UTC")}</b>`);
    expect(m.text).toContain("<b>🔴 Broken, and yours to fix</b>");
    expect(m.text).toContain("<b>👀 Waiting for your review</b>");
    expect(m.text).toContain("• o/digest #12 Add billing · by Arsh1a · asked dan, Arsh1a · 3h 0m");
    expect(m.text).toContain("<b>🔧 Your PRs with changes requested</b>");
    expect(m.text.endsWith("<i>UTC · /digest me changes it</i>")).toBe(true);
    expect(m.text).not.toContain("Fixed since");
  });

  it("a deploy incident shows its label, and only sections with something in them appear", () => {
    const m = renderTelegramDigest(
      digest({ open: [incident({ kind: "deploy", scope: "production", label: "Deploy web" })] }),
      { tz: "UTC", slot: NOW },
    );
    expect(m.text).toContain("• Deploy web in o/digest · owner Arsh1a");
    expect(m.text.split("\n")[1]).toBe("🔴 1 broken");
    for (const absent of ["Waiting for review", "Changes requested", "Fixed since"])
      expect(m.text).not.toContain(absent);
  });

  it("shows 8 items a section, then says how many more", () => {
    const reviews = Array.from({ length: 11 }, (_, n) => pr({ number: 100 + n }));
    const m = renderTelegramDigest(digest({ reviews }), { tz: "UTC", slot: NOW });
    expect(m.text.match(/^• o\/digest #1\d\d /gm)).toHaveLength(8);
    expect(m.text).toContain("#107 ");
    expect(m.text).not.toContain("#108 ");
    expect(m.text).toContain("<i>… and 3 more</i>");
    expect(m.text.split("\n")[1]).toBe("👀 11 waiting for review");
  });

  it("escapes every GitHub text: only GitNotify's own tags, no link, no mention", () => {
    const evil = 'x <b>bold</b> </code> & @alice <a href="tg://user?id=1">y</a>';
    const m = renderTelegramDigest(
      digest({
        open: [
          incident({ repo: `o/${evil}`, owner: evil, scope: evil }),
          incident({ id: 3, kind: "deploy", label: evil, owner: undefined }),
        ],
        reviews: [pr({ repo: evil, title: evil, author: evil, people: [evil, "@bob"] })],
        changes: [pr({ number: 13, title: evil, people: [evil] })],
        resolved: [incident({ id: 4, repo: evil, resolvedNumber: 9 })],
      }),
      { tz: "UTC", slot: NOW },
    );
    for (const t of tags(m.text)) expect(["<b>", "</b>", "<i>", "</i>", "<code>", "</code>"]).toContain(t);
    balanced(m.text);
    expect(m.text).not.toContain("<a");
    expect(m.text).not.toContain("tg://");
    expect(m.text).toContain("&lt;b&gt;bold&lt;/b&gt;");
    expect(m.text).toContain("&amp;");
    for (const at of m.text.matchAll(/@/g)) expect(m.text[at.index! + 1]).toBe("⁠");
    expect(m.text).not.toMatch(/[–—]/);
  });

  it("a digest longer than 4096 characters is one message, cut at whole lines with a marker, footer kept", () => {
    const long = "word ".repeat(80);
    const many = (n: number) =>
      Array.from({ length: n }, (_, k) =>
        pr({
          number: 1000 + k,
          repo: `o/${"r".repeat(90)}`,
          title: long,
          author: "a".repeat(39),
          people: Array.from({ length: 10 }, (_, p) => `${"p".repeat(36)}${p}`),
        }),
      );
    const m = renderTelegramDigest(
      digest({
        open: Array.from({ length: 12 }, (_, k) =>
          incident({ id: k + 1, scope: `branch-${"s".repeat(80)}-${k}`, owner: "o".repeat(39) }),
        ),
        reviews: many(12),
        changes: many(12),
        resolved: Array.from({ length: 12 }, (_, k) => incident({ id: 100 + k, resolvedNumber: k })),
      }),
      { tz: TZ, slot: NOW },
    );
    expect(m.text.length).toBeLessThanOrEqual(MAX_TEXT);
    expect(m.text).toContain("<i>…</i>");
    expect(m.text.endsWith("<i>Asia/Tashkent · /digest team changes it</i>")).toBe(true);
    expect(m.text.startsWith("<b>📬 GitNotify digest")).toBe(true);
    balanced(m.text);
    // Whole lines only: every line is a heading, an item, a marker, the counts or the footer.
    for (const line of m.text.split("\n").filter(Boolean)) expect(line).toMatch(/^(<b>|• |<i>|🔴|👀|🔧|✅)/);
  });
});

describe("parseDigestArgs (shared, moved from Slack)", () => {
  it("reads team, me, email, off, preview and anything else as usage", () => {
    expect(parseDigestArgs([])).toMatchObject({ sub: "usage" });
    expect(parseDigestArgs(["nope"])).toMatchObject({ sub: "usage" });
    expect(parseDigestArgs(["Team", "Asia/Tashkent", "09:00", "21:00"])).toMatchObject({
      sub: "team",
      tz: "Asia/Tashkent",
      times: ["09:00", "21:00"],
    });
    expect(parseDigestArgs(["team", "UTC"])).toMatchObject({ sub: "team", tz: "UTC", times: ["09:00"] });
    expect(parseDigestArgs(["me", "UTC", "email"])).toMatchObject({
      sub: "me",
      via: "email",
      times: ["09:00"],
    });
    expect(parseDigestArgs(["me", "UTC", "08:30", "DM"])).toMatchObject({
      sub: "me",
      via: "dm",
      times: ["08:30"],
    });
    expect(parseDigestArgs(["me", "UTC", "25:00"]).times).toBeUndefined();
    expect(parseDigestArgs(["me"])).toMatchObject({ sub: "me", tz: "" });
    expect(parseDigestArgs(["off", "TEAM"])).toMatchObject({ sub: "off", which: "team" });
    expect(parseDigestArgs(["off"]).which).toBeUndefined();
    expect(parseDigestArgs(["off", "nope"]).which).toBeUndefined();
    expect(parseDigestArgs(["email", "https://relay.example.com"])).toMatchObject({
      sub: "email",
      url: "https://relay.example.com",
    });
    expect(parseDigestArgs(["email"]).url).toBeUndefined();
    expect(parseDigestArgs(["preview"])).toMatchObject({ sub: "preview" });
  });

  it("canonicalZone accepts any case and spells the zone as the runtime does", () => {
    expect(canonicalZone("asia/tashkent")).toBe("Asia/Tashkent");
    expect(canonicalZone("UTC")).toBe("UTC");
    expect(canonicalZone("Nowhere/Zone")).toBeUndefined();
    expect(canonicalZone("")).toBeUndefined();
  });
});
