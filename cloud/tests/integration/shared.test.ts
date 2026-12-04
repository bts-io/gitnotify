import { env } from "cloudflare:test";
import { beforeAll, describe, expect, it } from "vitest";
import type { IncidentRow } from "../../src/core/incidents";
import { applyPrFact } from "../../src/core/pr";
import { digestForRepos } from "../../src/shared/digest";
import { changeIncidentOwner, incidentById, ownershipFollowUps } from "../../src/shared/ownership";

const REPO = 81001;
const NOW = Date.UTC(2026, 10, 17, 9);
let row: IncidentRow;

beforeAll(async () => {
  await env.DB.prepare(
    `INSERT INTO incidents (key, repo_id, repo, kind, scope, status, owner, pr, pr_url,
       first_run, last_run, failures, opened_at, updated_at)
     VALUES ('shared-ownership', ?, 'o/shared', 'ci', 'main', 'open', 'old-owner', 42,
       'https://github.com/o/shared/pull/42', ?, ?, 2, ?, ?)`,
  )
    .bind(REPO, `run:${REPO}:1:1`, `run:${REPO}:2:1`, NOW - 1000, NOW)
    .run();
  row = (await env.DB.prepare(
    "SELECT * FROM incidents WHERE key = 'shared-ownership'",
  ).first<IncidentRow>())!;
});

describe("shared incident ownership", () => {
  it("takes ownership and produces both failed-run facts and the PR timeline without a self-notification", async () => {
    expect(await incidentById(env.DB, row.id)).toEqual(row);
    expect(await incidentById(env.DB, -1)).toBeNull();
    const fresh = (await changeIncidentOwner(env.DB, row, "reader", NOW))!;
    expect(fresh.owner).toBe("reader");
    expect(
      await env.DB.prepare("SELECT owner, updated_at FROM incidents WHERE id = ?").bind(row.id).first(),
    ).toEqual({ owner: "reader", updated_at: NOW });
    const out = ownershipFollowUps(fresh, { interaction: "take-1", clicker: "Reader", newOwner: "reader" });
    expect(out.facts.map((f) => f.entity)).toEqual([`run:${REPO}:1:1`, `run:${REPO}:2:1`, `pr:${REPO}:42`]);
    expect(out.facts[0]!.fact).toMatchObject({
      id: `own:take-1:run:${REPO}:1:1`,
      incident: { owner: "reader" },
    });
    expect(out.facts[2]!.fact).toMatchObject({
      id: "own:take-1:pr",
      onlyIfExists: true,
      event: { type: "incident_owner", by: "Reader", to: "reader" },
    });
    expect(out.intents).toEqual([]);
  });

  it("hands ownership to another GitHub user, deduplicates a single failed run and notifies the new owner", async () => {
    const fresh = (await changeIncidentOwner(env.DB, row, "next-owner", NOW + 1))!;
    const out = ownershipFollowUps(
      { ...fresh, last_run: fresh.first_run },
      {
        interaction: "give-1",
        clicker: "reader",
        newOwner: "next-owner",
      },
    );
    expect(out.facts.map((f) => f.entity)).toEqual([`run:${REPO}:1:1`, `pr:${REPO}:42`]);
    expect(out.intents).toEqual([
      expect.objectContaining({
        kind: "incident_handed",
        key: "own:give-1:handed",
        to: { login: "next-owner" },
        by: "reader",
        incident: expect.objectContaining({ owner: "next-owner" }),
      }),
    ]);
  });

  it("refuses a stale open row when resolution has already won in the database", async () => {
    await env.DB.prepare("UPDATE incidents SET status = 'resolved' WHERE id = ?").bind(row.id).run();
    expect(await changeIncidentOwner(env.DB, row, "too-late", NOW + 2)).toBeUndefined();
    expect(
      await env.DB.prepare("SELECT owner, status FROM incidents WHERE id = ?").bind(row.id).first(),
    ).toEqual({ owner: "next-owner", status: "resolved" });
  });
});

describe("shared digest selection", () => {
  it("uses only supplied repository ids and narrows personal work by GitHub login", async () => {
    for (const repoId of [REPO, REPO + 1]) {
      const state = applyPrFact(undefined, {
        kind: "pr",
        id: `shared:${repoId}`,
        at: NOW - 1000,
        pr: {
          repo: `o/${repoId}`,
          repoId,
          number: 42,
          title: "Review me",
          url: `https://github.com/o/${repoId}/pull/42`,
          author: "author",
          base: "main",
          head: "change",
          status: "open",
        },
        reviewer: { login: "reader", state: "requested" },
      });
      await env.DB.prepare(
        "INSERT INTO entities (key, repo_id, state, updated_at, version) VALUES (?, ?, ?, ?, 1)",
      )
        .bind(`pr:${repoId}:42`, repoId, JSON.stringify(state), NOW)
        .run();
    }
    const team = await digestForRepos(env.DB, [REPO], undefined, NOW - 1000, NOW);
    expect(team.reader).toBeUndefined();
    expect(team.reviews.map((p) => p.repo)).toEqual([`o/${REPO}`]);
    const personal = await digestForRepos(env.DB, [REPO], "READER", NOW - 1000, NOW);
    expect(personal.reader).toBe("READER");
    expect(personal.reviews).toEqual(team.reviews);
    expect((await digestForRepos(env.DB, [REPO], "stranger", NOW - 1000, NOW)).reviews).toEqual([]);
    const empty = await digestForRepos(env.DB, [], undefined, NOW - 1000, NOW);
    expect(empty).toMatchObject({ open: [], resolved: [], reviews: [], changes: [] });
  });
});
