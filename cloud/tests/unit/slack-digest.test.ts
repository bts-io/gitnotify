import { describe, expect, it, vi } from "vitest";
import type { Digest, DigestIncident, DigestPr } from "../../src/core/digest";
import { localLabel } from "../../src/core/schedule";
import * as audit from "../../src/shared/audit";
import * as email from "../../src/shared/email";
import { COLOURS, MAX_BLOCKS, MAX_SECTION_TEXT } from "../../src/slack/blocks";
import {
  canonicalZone,
  parseDigestArgs,
  renderSlackDigest,
  slackDigestCommand,
} from "../../src/slack/digest";
import * as gate from "../../src/slack/gate";
import * as people from "../../src/slack/people";
import * as store from "../../src/slack/store";

/**
 * Contract S6 of #6: the Slack digest card is Discord's `renderDigest` (src/discord/digest.ts:54-104) through S4's
 * `card()`: same facts, same order, same caps, Slack's mrkdwn and escaping.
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

type AnyBlock = {
  type: string;
  text?: { type: string; text: string; verbatim?: boolean };
  elements?: unknown[];
};
const blocks = (m: ReturnType<typeof renderSlackDigest>) => m.attachments[0].blocks as unknown as AnyBlock[];
const texts = (m: ReturnType<typeof renderSlackDigest>) =>
  blocks(m).flatMap((b) => [
    ...(b.text ? [b.text.text] : []),
    ...((b.elements ?? []) as { text?: string | { text: string } }[]).map((e) =>
      typeof e.text === "string" ? e.text : (e.text?.text ?? ""),
    ),
  ]);
const all = (m: ReturnType<typeof renderSlackDigest>) => texts(m).join("\n");

describe("renderSlackDigest", () => {
  it("a team digest: heading with the local slot, counts, every section in Discord's order, the footer", () => {
    const m = renderSlackDigest(
      digest({
        open: [incident({ pr: 40 })],
        reviews: [pr()],
        changes: [pr({ number: 13, title: "Fix it", people: ["dan"] })],
        resolved: [incident({ id: 2, scope: "dev", resolvedAt: NOW - H, resolvedNumber: 77 })],
      }),
      { tz: TZ, slot: NOW },
    );
    const t = texts(m);
    expect(t[0]).toBe(
      `*📬 GitNotify digest · ${localLabel(NOW, TZ)}*\n🔴 1 broken · 👀 1 waiting for review · 🔧 1 PR with changes requested · ✅ 1 fixed`,
    );
    const body = all(m);
    const order = [
      "*🔴 Broken*",
      "*👀 Waiting for review*",
      "*🔧 Changes requested*",
      "*✅ Fixed since the last digest*",
    ];
    const at = order.map((s) => body.indexOf(s));
    expect(at.every((i) => i > 0)).toBe(true);
    expect([...at].sort((a, b) => a - b)).toEqual(at);
    expect(body).toContain(
      "• CI on `main` in o/digest · owner Arsh1a · broken 5h 0m · 2 failed runs · from #40",
    );
    expect(body).toContain("• o/digest #12 Add billing · by Arsh1a · waiting on h1n054ur · 3h 0m");
    expect(body).toContain("• o/digest #13 Fix it · by Arsh1a · by dan · 3h 0m");
    expect(body).toContain("• CI on `dev` in o/digest · fixed by run #77");
    expect(t.at(-1)).toBe("Asia/Tashkent · `/gitnotify digest team` changes it");
    expect(m.attachments[0].color).toBe(COLOURS.failure);
    // Sections after dividers, the footer as context, no buttons (Discord's digest has none).
    expect(blocks(m).map((b) => b.type)).toEqual([
      "section",
      "divider",
      "section",
      "divider",
      "section",
      "divider",
      "section",
      "divider",
      "section",
      "context",
    ]);
  });

  it("a personal digest says so in the heading, the section titles and the footer", () => {
    const m = renderSlackDigest(
      digest({
        reader: "h1n054ur",
        open: [incident({ owner: "h1n054ur", yours: true })],
        reviews: [pr()],
        changes: [pr({ number: 13, author: "h1n054ur", people: ["dan"] })],
      }),
      { tz: "UTC", slot: NOW },
    );
    const body = all(m);
    expect(texts(m)[0]).toContain(`*📬 Your GitNotify digest · ${localLabel(NOW, "UTC")}*`);
    expect(body).toContain("*🔴 Broken, and yours to fix*");
    expect(body).toContain("*👀 Waiting for your review*");
    expect(body).toContain("*🔧 Your PRs with changes requested*");
    expect(body).toContain("· asked h1n054ur ·");
    expect(texts(m).at(-1)).toBe("UTC · `/gitnotify digest me` changes it");
  });

  it("the colour follows Discord's accent: broken, then waiting, then all good", () => {
    const opts = { tz: "UTC", slot: NOW };
    expect(
      renderSlackDigest(digest({ open: [incident()], reviews: [pr()] }), opts).attachments[0].color,
    ).toBe(COLOURS.failure);
    expect(renderSlackDigest(digest({ changes: [pr()] }), opts).attachments[0].color).toBe(COLOURS.waiting);
    expect(renderSlackDigest(digest({ resolved: [incident()] }), opts).attachments[0].color).toBe(
      COLOURS.success,
    );
  });

  it("each section shows 8 items and says how many more", () => {
    const reviews = Array.from({ length: 11 }, (_, i) => pr({ number: i + 1 }));
    const body = all(renderSlackDigest(digest({ reviews }), { tz: "UTC", slot: NOW }));
    expect(body.match(/^• /gm)).toHaveLength(8);
    expect(body).toContain("_… and 3 more_");
    expect(body).toContain("👀 11 waiting for review");
  });

  it("escapes every GitHub text, writes no mention, link or channel token, and keeps Slack's limits", () => {
    const evil = "<!channel> <@U123> <#C1|x> <https://evil.example|click> & *bold*";
    const many = Array.from({ length: 8 }, (_, i) =>
      pr({ number: i, title: `${evil} ${"x".repeat(400)}`, author: evil, people: [evil, evil], repo: evil }),
    );
    const m = renderSlackDigest(
      digest({
        open: Array.from({ length: 8 }, (_, i) =>
          incident({ id: i, repo: evil, owner: evil, label: evil, kind: "deploy" }),
        ),
        reviews: many,
        changes: many,
        resolved: Array.from({ length: 8 }, (_, i) => incident({ id: i, repo: evil, scope: evil })),
      }),
      { tz: "UTC", slot: NOW },
    );
    const json = JSON.stringify(m);
    expect(json).not.toMatch(/<[!@#]/);
    expect(json).not.toContain("<https://evil");
    expect(all(m)).toContain("&lt;!channel&gt;");
    expect(json).not.toMatch(/[–—]/);
    expect(blocks(m).length).toBeLessThanOrEqual(MAX_BLOCKS);
    for (const b of blocks(m)) {
      if (b.text) {
        expect(b.text.type).toBe("mrkdwn");
        expect(b.text.verbatim).toBe(true);
        expect(b.text.text.length).toBeLessThanOrEqual(MAX_SECTION_TEXT);
      }
    }
    expect(blocks(m).some((b) => b.type === "actions")).toBe(false);
  });

  it("names the digest in the notification text Slack shows outside the card", () => {
    const m = renderSlackDigest(digest({ reviews: [pr()] }), { tz: "UTC", slot: NOW });
    expect(JSON.stringify({ ...m, attachments: [{ ...m.attachments[0], blocks: [] }] })).toContain(
      "GitNotify digest",
    );
  });
});

describe("parseDigestArgs", () => {
  it("team and me take a time zone, then times (default 09:00), and me takes dm or email last", () => {
    expect(parseDigestArgs(["team", "Asia/Tashkent", "21:00,", "9:00"])).toMatchObject({
      sub: "team",
      tz: "Asia/Tashkent",
      times: ["09:00", "21:00"],
    });
    expect(parseDigestArgs(["TEAM", "UTC"])).toMatchObject({ sub: "team", tz: "UTC", times: ["09:00"] });
    expect(parseDigestArgs(["me", "UTC", "9:00", "EMAIL"])).toMatchObject({
      sub: "me",
      tz: "UTC",
      times: ["09:00"],
      via: "email",
    });
    expect(parseDigestArgs(["me", "UTC", "dm"])).toMatchObject({ times: ["09:00"], via: "dm" });
    expect(parseDigestArgs(["me", "UTC"])).toMatchObject({ via: "dm" });
    expect(parseDigestArgs(["team", "UTC", "9am"]).times).toBeUndefined();
    expect(parseDigestArgs(["team", "UTC", "1:00", "2:00", "3:00", "4:00", "5:00"]).times).toBeUndefined();
    expect(parseDigestArgs(["team"])).toMatchObject({ sub: "team", tz: "" });
  });

  it("off says which, email takes an address without Slack's angle brackets, anything else is usage", () => {
    expect(parseDigestArgs(["off", "TEAM"])).toMatchObject({ sub: "off", which: "team" });
    expect(parseDigestArgs(["off", "me"])).toMatchObject({ sub: "off", which: "me" });
    expect(parseDigestArgs(["off", "email"])).toMatchObject({ sub: "off", which: "email" });
    expect(parseDigestArgs(["off", "nope"]).which).toBeUndefined();
    expect(parseDigestArgs(["email"]).url).toBeUndefined();
    expect(parseDigestArgs(["email", "<https://relay.example.com>"]).url).toBe("https://relay.example.com");
    expect(parseDigestArgs(["email", "<https://relay.example.com|relay.example.com>"]).url).toBe(
      "https://relay.example.com",
    );
    expect(parseDigestArgs(["email", "https://relay.example.com"]).url).toBe("https://relay.example.com");
    expect(parseDigestArgs(["preview"]).sub).toBe("preview");
    expect(parseDigestArgs([]).sub).toBe("usage");
    expect(parseDigestArgs(["weekly"]).sub).toBe("usage");
  });
});

describe("canonicalZone", () => {
  it("takes Slack's typed zone in any case and stores the runtime's spelling", () => {
    expect(canonicalZone("asia/tashkent")).toBe("Asia/Tashkent");
    expect(canonicalZone("UTC")).toBe("UTC");
    expect(canonicalZone("Mars/Base")).toBeUndefined();
    expect(canonicalZone("")).toBeUndefined();
    expect(canonicalZone("x".repeat(65))).toBeUndefined();
  });
});

describe("Slack relay explanations", () => {
  it("contains no semicolons or lowercase sentence starts for every relay outcome", async () => {
    try {
      vi.spyOn(store, "workspaceByTeam").mockResolvedValue({
        teamId: "T1",
        teamName: null,
        appId: "A1",
        botUserId: "U1",
        installedBy: "U2",
        installedAt: NOW,
        scopes: "",
        status: "active",
        removedAt: null,
        createdAt: NOW,
      });
      vi.spyOn(gate, "mayManage").mockResolvedValue("ok");
      vi.spyOn(people, "slackPersonByUser").mockResolvedValue({
        teamId: "T1",
        slackUserId: "U2",
        githubLogin: "reader",
        notify: "dm",
      });
      vi.spyOn(email, "loadRelay").mockResolvedValue({
        url: "https://relay.example.com",
        secret: "test-only",
        status: "pending",
        failures: 0,
      });
      vi.spyOn(email, "saveRelayTest").mockResolvedValue();
      vi.spyOn(audit, "audit").mockResolvedValue();
      const post = vi.spyOn(email, "postRelay");
      const env = {
        RL_COMMANDS: { limit: async () => ({ success: true }) },
      } as unknown as Env;
      const outcomes = [
        { status: 202 },
        { status: 302 },
        { status: 401 },
        { status: 404, error: "no recipient" },
        { status: 404 },
        { status: 503 },
        { status: 429 },
        { status: 502 },
        { status: 502, reason: "mail refused; try again;tomorrow" },
        { status: 0, error: "timeout" },
        { status: 0, error: "network" },
        { status: 500 },
      ];
      for (const outcome of outcomes) {
        post.mockResolvedValueOnce(outcome);
        const reply = await slackDigestCommand(
          env,
          { teamId: "T1", userId: "U2", args: ["email", "https://relay.example.com"] },
          NOW,
        );
        expect.soft(reply.text).toContain(outcome.status === 202 ? "Email digests on" : "The test failed:");
        expect.soft(reply.text).not.toContain(";");
        expect.soft(reply.text).not.toMatch(/\. [a-z]/);
      }
    } finally {
      vi.restoreAllMocks();
    }
  });
});
