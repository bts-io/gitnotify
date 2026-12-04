import { env } from "cloudflare:test";
import { afterEach, describe, expect, it, vi } from "vitest";
import { route } from "../../src/core/route";
import type { RepoSettings } from "../../src/core/types";
import { purge } from "../../src/index";
import type { IngressJob as Job } from "../../src/queue";
import {
  pullRequest,
  pullRequestEvent,
  reviewEvent,
  SETTINGS,
  workflowJobEvent,
  workflowRunEvent,
} from "../fixtures/github";
import { consume, discord, flushGuilds, G1, G2, hook, json, seedGuild } from "./helpers";

/** What the fetch handler would enqueue for this event, for a repository tracked with `settings`. */
function jobs(event: string, payload: unknown, deliveryId: string, settings: RepoSettings = SETTINGS): Job[] {
  const r = route(settings, event, payload, deliveryId);
  if (r.kind !== "work") throw new Error(`expected work, got ${r.reason}`);
  const tag = { deliveryId, event, repo: r.repo.fullName };
  return [
    ...r.facts.map((f) => ({ ...tag, type: "fact" as const, ...f })),
    ...r.intents.map((intent) => ({ ...tag, type: "intent" as const, intent })),
  ];
}
const prEvent = (number: number, action = "opened", extra = {}) =>
  pullRequestEvent(action, extra, pullRequest({ number, html_url: `https://github.com/o/r/pull/${number}` }));
const messageRow = (entity: string, channel: string) =>
  env.DB.prepare("SELECT message_id FROM discord_messages WHERE entity = ? AND channel_id = ?")
    .bind(entity, channel)
    .first<{ message_id: string }>();

afterEach(() => vi.restoreAllMocks());

describe("PR cards across servers", () => {
  it("a card edited after 29 days survives the purge on day 31", async () => {
    const day = 24 * 60 * 60 * 1000;
    const started = Date.now();
    await seedGuild(G1);
    const calls = discord(() => json(200, { id: "retained-card" }));
    const entity = `pr:${SETTINGS.repoId}:109`;
    await consume(jobs("pull_request", prEvent(109), "retention-post"));

    vi.spyOn(Date, "now").mockReturnValue(started + 29 * day);
    await consume(jobs("pull_request", prEvent(109, "ready_for_review"), "retention-edit"));
    expect(calls.map((c) => c.method)).toEqual(["POST", "PATCH"]);

    await purge(env, started + 31 * day);
    expect(await messageRow(entity, `${G1}-a`)).toEqual({ message_id: "retained-card" });
  });

  it("posts once, remembers the message per channel, then edits it", async () => {
    await seedGuild(G1);
    const calls = discord(() => json(200, { id: "m-101" }));
    await consume(jobs("pull_request", prEvent(101), "c1"));
    expect(calls.map((c) => [c.method, c.url])).toEqual([
      ["POST", `${hook(`${G1}-a`)}?with_components=true&wait=true`],
    ]);
    expect((await messageRow(`pr:${SETTINGS.repoId}:101`, `${G1}-a`))?.message_id).toBe("m-101");
    calls.length = 0;
    await consume(jobs("pull_request", prEvent(101, "ready_for_review"), "c2"));
    expect(calls.map((c) => [c.method, c.url])).toEqual([
      ["PATCH", `${hook(`${G1}-a`)}/messages/m-101?with_components=true`],
    ]);
    expect(JSON.stringify(calls[0]!.body)).toContain("marked ready for review by h1n054ur");
  });

  it("two servers following one repository: one core state, one card in each", async () => {
    await seedGuild(G1);
    await seedGuild(G2);
    const calls = discord();
    await consume(jobs("pull_request", prEvent(102), "c3"));
    expect(calls.map((c) => c.url).sort()).toEqual(
      [
        `${hook(`${G1}-a`)}?with_components=true&wait=true`,
        `${hook(`${G2}-a`)}?with_components=true&wait=true`,
      ].sort(),
    );
    const states = await env.DB.prepare("SELECT count(*) n FROM entities WHERE key = ?")
      .bind(`pr:${SETTINGS.repoId}:102`)
      .first<{ n: number }>();
    expect(states?.n).toBe(1);
  });

  it("isolation: a server that follows another repository gets nothing", async () => {
    const other = { repoId: 777, fullName: "someone/other" };
    await seedGuild("300000000000000003", {
      repoId: 777,
      fullName: "someone/other",
      channels: { activity: "iso-a" },
    });
    const calls = discord();
    await consume(jobs("pull_request", prEvent(103), "c4"));
    expect(calls.some((c) => c.url.includes("iso-a"))).toBe(false);
    calls.length = 0;
    const own = { ...prEvent(1), repository: { id: 777, full_name: "someone/other" } };
    await consume(jobs("pull_request", own, "c5", other));
    expect(calls.map((c) => c.url)).toEqual([`${hook("iso-a")}?with_components=true&wait=true`]);
  });

  it("coalesces a burst into one call per channel, re-posts a deleted card, honours 429 and applies once", async () => {
    await seedGuild(G1, { channels: { activity: "co-a" } });
    const burst = [
      ...jobs("pull_request", prEvent(104), "b1"),
      ...jobs("pull_request", prEvent(104, "synchronize", { after: "a".repeat(40) }), "b2"),
    ];
    const c1 = discord();
    await consume(burst);
    expect(c1.filter((c) => c.url.includes("co-a"))).toHaveLength(1);

    const c2 = discord((c) =>
      c.method === "PATCH" ? json(404, { code: 10008 }) : json(200, { id: "m-again" }),
    );
    await consume(jobs("pull_request", prEvent(104, "reopened"), "b3"));
    expect(c2.filter((c) => c.url.includes("co-a")).map((c) => c.method)).toEqual(["PATCH", "POST"]);
    expect((await messageRow(`pr:${SETTINGS.repoId}:104`, "co-a"))?.message_id).toBe("m-again");

    // A 429 no longer bounces the queue message: that server's GuildDO keeps the card pending and waits.
    const limited = discord(() => json(429, { retry_after: 2.2 }));
    const slow = jobs("pull_request", prEvent(104, "converted_to_draft"), "b4");
    const r = await consume(slow);
    expect(r.retryMessages).toEqual([]);
    expect(limited.length).toBeGreaterThan(0);
    const later = discord();
    await flushGuilds();
    expect(later.filter((c) => c.url.includes("co-a"))).toHaveLength(1);
    const state = await env.DB.prepare("SELECT state FROM entities WHERE key = ?")
      .bind(`pr:${SETTINGS.repoId}:104`)
      .first<{ state: string }>();
    expect(JSON.parse(state!.state).timeline.filter((e: { id: string }) => e.id === "b4")).toHaveLength(1);
  });

  it("a 429 in one server doesn't hold up another server following the same repository", async () => {
    await seedGuild("610000000000000001", {
      repoId: 6100,
      fullName: "o/iso",
      channels: { activity: "iso1-a" },
    });
    await seedGuild("610000000000000002", {
      repoId: 6100,
      fullName: "o/iso",
      channels: { activity: "iso2-a" },
    });
    const calls = discord((c) =>
      c.url.includes("iso1-a") ? json(429, { retry_after: 30 }) : json(200, { id: "ok" }),
    );
    const own = { ...prEvent(1), repository: { id: 6100, full_name: "o/iso" } };
    await consume(jobs("pull_request", own, "iso-1", { repoId: 6100, fullName: "o/iso" }));
    expect(calls.filter((c) => c.url.includes("iso2-a")).map((c) => c.method)).toEqual(["POST"]);
    expect(
      await env.DB.prepare("SELECT 1 FROM discord_messages WHERE channel_id = 'iso2-a'").first(),
    ).not.toBeNull();
    expect(
      await env.DB.prepare("SELECT 1 FROM discord_messages WHERE channel_id = 'iso1-a'").first(),
    ).toBeNull();
  });
});

describe("run cards", () => {
  it("hidden while queued, posted when a job starts, edited as it finishes", async () => {
    await seedGuild(G1, { channels: { deploys: "run-d" } });
    const calls = discord((c) => json(200, { id: c.method === "POST" ? "run-msg" : "x" }));
    await consume(
      jobs("workflow_run", workflowRunEvent({ id: 777, status: "queued", conclusion: null }), "w1"),
    );
    expect(calls.filter((c) => c.url.includes("run-d"))).toEqual([]);
    await consume(
      jobs(
        "workflow_job",
        workflowJobEvent(
          { run_id: 777, status: "in_progress", conclusion: null, completed_at: null },
          "in_progress",
        ),
        "w2",
      ),
    );
    await consume([
      ...jobs("workflow_job", workflowJobEvent({ run_id: 777 }), "w3"),
      ...jobs(
        "workflow_run",
        workflowRunEvent({ id: 777, status: "completed", conclusion: "success" }),
        "w4",
      ),
    ]);
    const mine = calls.filter((c) => c.url.includes("run-d"));
    expect(mine.map((c) => c.method)).toEqual(["POST", "PATCH"]);
    expect(JSON.stringify(mine[1]!.body)).toContain("✅ **Migrate the database** · 48s");
  });

  it("a deploy that ends skipped (after a PR's CI) never posts, and a card already up for it is taken down", async () => {
    await seedGuild(G1, { channels: { deploys: "skip-d" } });
    const calls = discord((c) => json(200, { id: c.method === "POST" ? "skip-msg" : "x" }));
    // As a real Deploy workflow reports it: "in progress" first, then completed with every job skipped.
    await consume(
      jobs("workflow_run", workflowRunEvent({ id: 991, status: "in_progress", conclusion: null }), "s1"),
    );
    await consume(jobs("workflow_run", workflowRunEvent({ id: 991, conclusion: "skipped" }), "s2"));
    expect(calls.filter((c) => c.url.includes("skip-d"))).toEqual([]);
    // A card posted by the old rule (shown while "in progress") is deleted once the run ends skipped.
    const entity = `run:${SETTINGS.repoId}:992:1`;
    await env.DB.prepare(
      "INSERT INTO discord_messages (entity, channel_id, guild_id, message_id, updated_at) VALUES (?, 'skip-d', ?, 'old-msg', 0)",
    )
      .bind(entity, G1)
      .run();
    await consume(jobs("workflow_run", workflowRunEvent({ id: 992, conclusion: "skipped" }), "s3"));
    expect(calls.filter((c) => c.url.includes("skip-d")).map((c) => c.method)).toEqual(["DELETE"]);
    expect(calls.find((c) => c.method === "DELETE")!.url).toContain("/messages/old-msg");
    expect(await messageRow(entity, "skip-d")).toBeNull();
  });

  it("pull-request CI never posts", async () => {
    await seedGuild(G1, { channels: { deploys: "prci-d" } });
    const calls = discord();
    await consume([
      ...jobs(
        "workflow_run",
        workflowRunEvent({
          id: 888,
          name: "CI",
          path: ".github/workflows/ci.yml",
          event: "pull_request",
          status: "in_progress",
        }),
        "p1",
      ),
      ...jobs("workflow_job", workflowJobEvent({ run_id: 888 }), "p2"),
    ]);
    expect(calls.filter((c) => c.url.includes("prci-d"))).toEqual([]);
  });
});

describe("intents become DMs for linked people only", () => {
  it("DMs the linked reviewer once per notification, in servers that follow the repo; others never", async () => {
    await seedGuild(G1, { channels: { activity: "dm-a" } });
    // A server that does not follow the repo, where Arsh1a is also linked: must not matter.
    await seedGuild("400000000000000004", {
      repoId: 888,
      fullName: "x/y",
      channels: { activity: "dm-other" },
    });
    const calls = discord((c) =>
      c.url.endsWith("/users/@me/channels") ? json(200, { id: "dmc" }) : json(200, { id: "m" }),
    );
    const batch = jobs(
      "pull_request",
      prEvent(105, "review_requested", { requested_reviewer: { login: "Arsh1a", id: 42667460 } }),
      "i1",
    );
    await consume(batch);
    const recipients = calls
      .filter((c) => c.url.endsWith("/users/@me/channels"))
      .map((c) => (c.body as { recipient_id: string }).recipient_id);
    // Arsh1a is linked in G1 (and G2, if an earlier test seeded it), both following the repo: DM'd there.
    expect(recipients).toContain(`${G1}:Arsh1a`);
    // Never through the server that doesn't follow the repo, and never anyone else.
    expect(recipients.every((r) => r.endsWith(":Arsh1a") && !r.startsWith("400000000000000004"))).toBe(true);
    // Again: already sent, nobody DM'd twice.
    const again = discord();
    await consume(
      batch.filter((j) => j.type === "intent"),
      2,
    );
    expect(again.filter((c) => c.url.endsWith("/users/@me/channels"))).toEqual([]);
  });

  it("a person nobody linked is never messaged; 50007 is not retried", async () => {
    await seedGuild(G1, { channels: { activity: "dm2-a" }, people: ["h1n054ur"] });
    const calls = discord();
    const stranger = jobs(
      "pull_request",
      prEvent(106, "review_requested", { requested_reviewer: { login: "stranger", id: 5 } }),
      "i2",
    );
    await consume(stranger.filter((j) => j.type === "intent"));
    expect(calls.filter((c) => c.url.includes("/users/@me/channels"))).toEqual([]);
    discord(() => json(403, { code: 50007 }));
    const r = await consume(
      jobs("pull_request_review", reviewEvent("approved"), "i3").filter((j) => j.type === "intent"),
    );
    expect(r.retryMessages).toEqual([]);
  });
});
