import { createExecutionContext, env, waitOnExecutionContext } from "cloudflare:test";
import { afterEach, describe, expect, it, vi } from "vitest";
import { applyPrFact } from "../../src/core/pr";
import { route } from "../../src/core/route";
import { loadEntity, saveEntity } from "../../src/core/store";
import { markRemoved, purgeRemoved } from "../../src/discord/health";
import worker from "../../src/index";
import type { IngressJob } from "../../src/queue";
import { pullRequest, pullRequestEvent } from "../fixtures/github";
import { consume, deliver, discord, json, seedGuild } from "./helpers";

afterEach(() => vi.restoreAllMocks());

function jobs(repoId: number, number: number, action: string, id: string): IngressJob[] {
  const r = route(
    { repoId, fullName: "o/scale" },
    "pull_request",
    {
      ...pullRequestEvent(
        action,
        {},
        pullRequest({ number, html_url: `https://github.com/o/scale/pull/${number}` }),
      ),
      repository: { id: repoId, full_name: "o/scale" },
    },
    id,
  );
  if (r.kind !== "work") throw new Error(`expected work: ${r.reason}`);
  return r.facts.map((f) => ({
    deliveryId: id,
    event: "pull_request",
    repo: "o/scale",
    type: "fact" as const,
    ...f,
  }));
}

describe("core state under concurrency", () => {
  it("a save on a stale version is refused, so nothing is lost", async () => {
    const [job] = jobs(7001, 1, "opened", "cas-1") as [Extract<IngressJob, { type: "fact" }>];
    if (job.fact.kind !== "pr") throw new Error("pr");
    const state = applyPrFact(undefined, job.fact);
    expect(await saveEntity(env.DB, "pr:7001:1", 7001, state, undefined)).toBe(true);
    expect(await saveEntity(env.DB, "pr:7001:1", 7001, state, undefined)).toBe(false);
    const loaded = await loadEntity(env.DB, "pr:7001:1");
    expect(await saveEntity(env.DB, "pr:7001:1", 7001, state, loaded!.version)).toBe(true);
    expect(await saveEntity(env.DB, "pr:7001:1", 7001, state, loaded!.version)).toBe(false);
  });

  it("two consumers applying different facts to one entity at once keep both", async () => {
    await seedGuild("700000000000000001", {
      repoId: 7002,
      fullName: "o/scale",
      channels: { activity: "cc-a" },
    });
    discord();
    await Promise.all([
      consume(jobs(7002, 5, "opened", "cc-1")),
      consume(jobs(7002, 5, "ready_for_review", "cc-2")),
    ]);
    const loaded = await loadEntity(env.DB, "pr:7002:5");
    expect(loaded?.state.kind === "pr" && loaded.state.timeline.map((e) => e.id).sort()).toEqual([
      "cc-1",
      "cc-2",
    ]);
  });
});

describe("load: 50 servers following one repository", () => {
  it("one core state, one card per server, no duplicates", async () => {
    for (let g = 0; g < 50; g++)
      await seedGuild(`75000000000000${String(g).padStart(4, "0")}`, {
        repoId: 7500,
        fullName: "o/scale",
        channels: { activity: `load-${g}` },
        people: [],
      });
    const calls = discord((c) => json(200, { id: `m-${c.url}` }));
    await consume(jobs(7500, 1, "opened", "load-1"));
    const posts = calls.filter((c) => c.method === "POST" && c.url.includes("/webhooks/load-"));
    expect(posts).toHaveLength(50);
    expect(new Set(posts.map((c) => c.url)).size).toBe(50);
    expect(await env.DB.prepare("SELECT count(*) n FROM entities WHERE key = 'pr:7500:1'").first()).toEqual({
      n: 1,
    });
    // Again, with nothing new: no re-posts, only edits.
    calls.length = 0;
    await consume(jobs(7500, 1, "ready_for_review", "load-2"));
    expect(calls.filter((c) => c.method === "POST" && c.url.includes("/webhooks/load-"))).toEqual([]);
    expect(calls.filter((c) => c.method === "PATCH")).toHaveLength(50);
  }, 60_000);
});

describe("servers that removed GitNotify", () => {
  const admin = async (path: string, body: unknown) => {
    const ctx = createExecutionContext();
    const res = await worker.fetch(
      new Request(`https://notify.test/admin${path}`, {
        method: "POST",
        headers: { authorization: "Bearer test-admin-token" },
        body: JSON.stringify(body),
      }) as never,
      env,
      ctx,
    );
    await waitOnExecutionContext(ctx);
    return res.json();
  };

  it("a 404 from Discord marks it removed and pauses routes; re-adding reactivates; 30 days later it is deleted", async () => {
    const G = "760000000000000001";
    await seedGuild(G, { repoId: 7600, fullName: "o/gone", channels: { activity: "gone-a" } });
    vi.spyOn(globalThis, "fetch").mockImplementation(async () => json(404, { code: 10004 }));
    expect(await admin("/discord/health", { guildId: G })).toMatchObject({ removed: [G] });
    expect(
      await env.DB.prepare("SELECT status FROM discord_guilds WHERE guild_id = ?").bind(G).first(),
    ).toEqual({ status: "removed" });
    expect(
      await env.DB.prepare("SELECT paused FROM discord_routes WHERE guild_id = ?").bind(G).first(),
    ).toEqual({ paused: 1 });

    const { reactivate } = await import("../../src/discord/health");
    await reactivate(env.DB, G);
    expect(
      await env.DB.prepare("SELECT paused FROM discord_routes WHERE guild_id = ?").bind(G).first(),
    ).toEqual({ paused: 0 });

    await markRemoved(env.DB, G, Date.now() - 31 * 24 * 60 * 60 * 1000);
    expect(await purgeRemoved(env.DB)).toBeGreaterThanOrEqual(1);
    for (const t of ["discord_routes", "discord_webhooks", "discord_people", "discord_guilds"])
      expect(await env.DB.prepare(`SELECT count(*) n FROM ${t} WHERE guild_id = ?`).bind(G).first()).toEqual({
        n: 0,
      });
  });

  it("a server that is still there is only marked checked", async () => {
    const G = "760000000000000002";
    await seedGuild(G, { repoId: 7601, fullName: "o/here", channels: { activity: "here-a" } });
    vi.spyOn(globalThis, "fetch").mockImplementation(async () => json(200, { id: G }));
    expect(await admin("/discord/health", { guildId: G })).toMatchObject({ checked: 1, removed: [] });
  });
});

describe("GitHub revocation", () => {
  it("removes that GitHub user's links everywhere", async () => {
    await seedGuild("770000000000000001", {
      repoId: 7700,
      fullName: "o/rev",
      channels: { activity: "rev-a" },
      people: ["Arsh1a"],
    });
    await seedGuild("770000000000000002", {
      repoId: 7700,
      fullName: "o/rev",
      channels: { activity: "rev-b" },
      people: ["Arsh1a", "h1n054ur"],
    });
    const res = await deliver("github_app_authorization", {
      action: "revoked",
      sender: { id: 42667460, login: "Arsh1a" },
    });
    expect(res.status).toBe(202);
    const left = await env.DB.prepare(
      "SELECT github_login FROM discord_people WHERE guild_id IN ('770000000000000001','770000000000000002')",
    ).all();
    expect(left.results).toEqual([{ github_login: "h1n054ur" }]);
  });
});
