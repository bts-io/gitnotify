import { describe, expect, it } from "vitest";
import { buildDigest, isEmpty } from "../../src/core/digest";
import type { IncidentRow } from "../../src/core/incidents";
import type { PrState, ReviewerState } from "../../src/core/pr";
import { localToUtc, nextOccurrence, parseTimes, validTimeZone } from "../../src/core/schedule";

const H = 60 * 60 * 1000;
const NOW = Date.UTC(2026, 8, 24, 4, 0);

function pr(
  number: number,
  author: string,
  reviewers: Record<string, [ReviewerState, number]>,
  extra: Partial<PrState["pr"]> = {},
): PrState {
  return {
    kind: "pr",
    pr: {
      repo: "o/app",
      repoId: 1,
      number,
      title: `PR ${number}`,
      url: `https://github.com/o/app/pull/${number}`,
      author,
      base: "main",
      head: `b${number}`,
      status: "open",
      ...extra,
    },
    snapshotAt: 0,
    reviewers: Object.fromEntries(Object.entries(reviewers).map(([l, [state, at]]) => [l, { state, at }])),
    teams: [],
    timeline: [],
    earlier: 0,
    applied: [],
  };
}

function incident(id: number, over: Partial<IncidentRow>): IncidentRow {
  return {
    id,
    key: `1:ci:main:${id}`,
    repo_id: 1,
    repo: "o/app",
    kind: "ci",
    scope: "main",
    label: null,
    status: "open",
    owner: "h1n054ur",
    merger: "h1n054ur",
    author: "Arsh1a",
    pr: 43,
    pr_url: "https://github.com/o/app/pull/43",
    first_run: "run:1:1:1",
    first_number: 7,
    last_run: "run:1:2:1",
    failures: 2,
    opened_at: NOW - 5 * H,
    resolved_run: null,
    resolved_number: null,
    resolved_at: null,
    ...over,
  };
}

const prs = [
  pr(1, "Arsh1a", { h1n054ur: ["requested", NOW - 3 * H] }),
  pr(2, "h1n054ur", { Arsh1a: ["changes_requested", NOW - 2 * H] }),
  pr(3, "Arsh1a", { someone: ["requested", NOW - 9 * H], h1n054ur: ["approved", NOW - H] }),
  pr(4, "Arsh1a", { h1n054ur: ["requested", NOW - H] }, { draft: true }),
  pr(5, "Arsh1a", { h1n054ur: ["requested", NOW - H] }, { status: "merged" }),
];
const incidents = [
  incident(1, { owner: "Arsh1a", opened_at: NOW - 9 * H }),
  incident(2, {}),
  incident(3, { status: "resolved", resolved_at: NOW - H, resolved_number: 9 }),
  incident(4, { status: "resolved", resolved_at: NOW - 30 * H }),
];

describe("buildDigest", () => {
  it("a team digest: every open incident, every PR waiting for review or changes, what was resolved since", () => {
    const d = buildDigest({ now: NOW, since: NOW - 12 * H, prs, incidents });
    expect(d.reader).toBeUndefined();
    expect(d.open.map((i) => i.id)).toEqual([1, 2]); // longest broken first
    expect(d.resolved.map((i) => i.id)).toEqual([3]); // not the one resolved before `since`
    expect(d.reviews.map((p) => [p.number, p.people, p.since])).toEqual([
      [3, ["someone"], NOW - 9 * H],
      [1, ["h1n054ur"], NOW - 3 * H],
    ]);
    // Drafts and merged PRs are nobody's review.
    expect(d.changes.map((p) => [p.number, p.people])).toEqual([[2, ["Arsh1a"]]]);
    expect(isEmpty(d)).toBe(false);
  });

  it("a personal digest: only what involves you (your incidents, reviews asked of you, your PRs)", () => {
    const d = buildDigest({ now: NOW, since: NOW - 12 * H, reader: "H1N054UR", prs, incidents });
    // Arshia's incident isn't in Hani's digest: anyone can link, so others' work stays in the team digest.
    expect(d.open.map((i) => [i.id, i.yours])).toEqual([[2, true]]);
    expect(d.resolved.map((i) => i.id)).toEqual([3]);
    expect(d.reviews.map((p) => p.number)).toEqual([1]);
    expect(d.changes.map((p) => p.number)).toEqual([2]);
    const arshia = buildDigest({ now: NOW, since: NOW - 12 * H, reader: "Arsh1a", prs, incidents });
    expect(arshia.reviews).toEqual([]);
    expect(arshia.changes).toEqual([]);
    expect(arshia.open.map((i) => i.id)).toEqual([1]);
    expect(arshia.resolved).toEqual([]);
  });

  it("nothing to say → empty (the digest is skipped)", () => {
    const quiet = buildDigest({ now: NOW, since: NOW - H, prs: [], incidents: [incidents[3]!] });
    expect(isEmpty(quiet)).toBe(true);
  });
});

describe("schedule", () => {
  it("parses and normalises times, refusing nonsense", () => {
    expect(parseTimes("21:00, 9:00")).toEqual(["09:00", "21:00"]);
    expect(parseTimes("09:00 09:00")).toEqual(["09:00"]);
    expect(parseTimes("25:00")).toBeUndefined();
    expect(parseTimes("9am")).toBeUndefined();
    expect(parseTimes("1:00,2:00,3:00,4:00,5:00")).toBeUndefined();
    expect(validTimeZone("Asia/Tashkent")).toBe(true);
    expect(validTimeZone("Mars/Olympus")).toBe(false);
  });

  it("09:00 and 21:00 at UTC+5 is 04:00 and 16:00 UTC; at UTC+5:30 it is 03:30 and 15:30", () => {
    const start = Date.UTC(2026, 8, 24, 0, 0);
    const whole = nextOccurrence(start, "Asia/Tashkent", ["09:00", "21:00"]);
    expect(new Date(whole).toISOString()).toBe("2026-09-24T04:00:00.000Z");
    expect(new Date(nextOccurrence(whole, "Asia/Tashkent", ["09:00", "21:00"])).toISOString()).toBe(
      "2026-09-24T16:00:00.000Z",
    );
    const half = nextOccurrence(start, "Asia/Kolkata", ["09:00", "21:00"]);
    expect(new Date(half).toISOString()).toBe("2026-09-24T03:30:00.000Z");
    expect(new Date(nextOccurrence(half, "Asia/Kolkata", ["09:00", "21:00"])).toISOString()).toBe(
      "2026-09-24T15:30:00.000Z",
    );
    // After the last slot of the day, the next is tomorrow morning.
    expect(
      new Date(
        nextOccurrence(Date.UTC(2026, 8, 24, 18, 0), "Asia/Kolkata", ["09:00", "21:00"]),
      ).toISOString(),
    ).toBe("2026-09-25T03:30:00.000Z");
  });

  it("follows daylight saving: London 09:00 is 08:00 UTC in summer and 09:00 UTC after the clocks go back", () => {
    // Clocks go back on Sunday 25 October 2026.
    const saturday = nextOccurrence(Date.UTC(2026, 9, 24, 0, 0), "Europe/London", ["09:00"]);
    expect(new Date(saturday).toISOString()).toBe("2026-10-24T08:00:00.000Z");
    const sunday = nextOccurrence(saturday, "Europe/London", ["09:00"]);
    expect(new Date(sunday).toISOString()).toBe("2026-10-25T09:00:00.000Z");
    // A local time skipped by the spring change (01:30 on 29 March 2026) still yields a real instant after the gap.
    expect(new Date(localToUtc(2026, 3, 29, 1, 30, "Europe/London")).toISOString()).toBe(
      "2026-03-29T01:30:00.000Z",
    );
  });

  it("across a month and year end", () => {
    expect(
      new Date(nextOccurrence(Date.UTC(2026, 11, 31, 23, 0), "Asia/Tashkent", ["09:00"])).toISOString(),
    ).toBe("2027-01-01T04:00:00.000Z");
  });
});
