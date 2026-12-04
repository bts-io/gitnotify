import { env, listDurableObjectIds, runDurableObjectAlarm } from "cloudflare:test";
import { afterEach, describe, expect, it, vi } from "vitest";
import { route } from "../../src/core/route";
import { trackRepo } from "../../src/core/store";
import type { RepoSettings } from "../../src/core/types";
import { purge } from "../../src/index";
import type { IngressJob as Job } from "../../src/queue";
import { purgeRemovedWorkspaces } from "../../src/slack/health";
import {
  pullRequest,
  pullRequestEvent,
  SETTINGS,
  withRepository,
  workflowJobEvent,
  workflowRunEvent,
} from "../fixtures/github";
import { consume, hook, json, seedGuild } from "./helpers";
import { BOT_TOKEN, logged, seedWorkspace, T1, T2 } from "./slack-helpers";

/**
 * Contract S4 of #6: Slack cards posted with chat.postMessage, edited with chat.update, through one Durable Object
 * per workspace, fanned out from the same core state as Discord's cards (delivery.test.ts, scale.test.ts).
 */

afterEach(() => vi.restoreAllMocks());

type SlackCall = { method: string; token: string | null; args: Record<string, string> };
type DiscordCall = { method: string; url: string };

let tsSeq = 0;
/** Default Slack answers: a post gets a fresh ts, an update and a delete succeed. */
function slackOk(c: SlackCall): Response {
  if (c.method === "chat.postMessage")
    return json(200, {
      ok: true,
      channel: c.args.channel,
      ts: `1700000000.${String(++tsSeq).padStart(6, "0")}`,
    });
  if (c.method === "chat.update") return json(200, { ok: true, channel: c.args.channel, ts: c.args.ts });
  if (c.method === "chat.delete") return json(200, { ok: true, channel: c.args.channel, ts: c.args.ts });
  return json(200, { ok: false, error: "unknown_method" });
}

/** One fetch spy for Slack's Web API (form posts with the bot token) and Discord's webhooks. */
function stub(slack: (c: SlackCall) => Response = slackOk) {
  const slackCalls: SlackCall[] = [];
  const discordCalls: DiscordCall[] = [];
  vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
    const url = String(input instanceof Request ? input.url : input);
    const method = init?.method ?? "GET";
    if (url.startsWith("https://slack.com/api/")) {
      const call = {
        method: url.slice("https://slack.com/api/".length),
        token: new Headers(init?.headers).get("authorization"),
        args: Object.fromEntries(new URLSearchParams(String(init?.body ?? ""))),
      };
      slackCalls.push(call);
      return slack(call);
    }
    discordCalls.push({ method, url });
    return json(200, { id: `d-${discordCalls.length}` });
  });
  return { slack: slackCalls, discord: discordCalls };
}

/** A workspace following a repository: the routes S3's setup records (columns as in its migration 0014). */
async function follow(
  team: string,
  repoId: number,
  channels: { activity?: string; deploys?: string },
  opts: { settings?: RepoSettings; paused?: boolean } = {},
) {
  await trackRepo(env.DB, opts.settings ?? { repoId, fullName: `o/r${repoId}` });
  if (!(await env.DB.prepare("SELECT 1 FROM slack_workspaces WHERE team_id = ?").bind(team).first()))
    await seedWorkspace(team);
  for (const [kind, channel] of Object.entries(channels))
    await env.DB.prepare(
      `INSERT INTO slack_routes (team_id, repo_id, kind, channel_id, paused, needs_repair, created_at)
       VALUES (?, ?, ?, ?, ?, 0, ?)
       ON CONFLICT (team_id, repo_id, kind) DO UPDATE SET channel_id = excluded.channel_id, paused = excluded.paused`,
    )
      .bind(team, repoId, kind, channel, opts.paused ? 1 : 0, Date.now())
      .run();
}

/** Runs every workspace's pending alarm now (production waits about a second to fold bursts together). */
async function flushWorkspaces(rounds = 3) {
  for (let i = 0; i < rounds; i++) {
    let ran = false;
    for (const id of await listDurableObjectIds(env.SLACK_WORKSPACE_DO))
      ran = (await runDurableObjectAlarm(env.SLACK_WORKSPACE_DO.get(id))) || ran;
    if (!ran) return;
  }
}

/** The consumer over `jobs`, then every Discord server's and Slack workspace's pending delivery. */
async function consumeAll(jobs: Job[], attempts = 1) {
  const r = await consume(jobs, attempts);
  await flushWorkspaces();
  return r;
}

function prJobs(repoId: number, number: number, action: string, id: string, extra = {}): Job[] {
  const fullName = `o/r${repoId}`;
  const r = route(
    { repoId, fullName },
    "pull_request",
    {
      ...pullRequestEvent(
        action,
        extra,
        pullRequest({ number, html_url: `https://github.com/${fullName}/pull/${number}` }),
      ),
      repository: { id: repoId, full_name: fullName },
    },
    id,
  );
  if (r.kind !== "work") throw new Error(`expected work: ${r.reason}`);
  return r.facts.map((f) => ({
    deliveryId: id,
    event: "pull_request",
    repo: fullName,
    type: "fact" as const,
    ...f,
  }));
}

function runJobs(settings: RepoSettings, event: string, payload: object, id: string): Job[] {
  const r = route(settings, event, withRepository(payload, settings.fullName, settings.repoId), id);
  if (r.kind !== "work") throw new Error(`expected work: ${r.reason}`);
  return r.facts.map((f) => ({
    deliveryId: id,
    event,
    repo: settings.fullName,
    type: "fact" as const,
    ...f,
  }));
}

const posts = (calls: SlackCall[], channel?: string) =>
  calls.filter((c) => c.method === "chat.postMessage" && (!channel || c.args.channel === channel));
const messageTs = (team: string, entity: string, channel: string) =>
  env.DB.prepare("SELECT ts FROM slack_messages WHERE team_id = ? AND entity = ? AND channel_id = ?")
    .bind(team, entity, channel)
    .first<{ ts: string }>();
const routeFlags = (team: string, channel: string) =>
  env.DB.prepare("SELECT paused, needs_repair FROM slack_routes WHERE team_id = ? AND channel_id = ?")
    .bind(team, channel)
    .first<{ paused: number; needs_repair: number }>();

describe("Slack PR cards", () => {
  it("posts once with the bot token, remembers the ts, then edits that message with chat.update", async () => {
    await follow(T1, 8401, { activity: "C8401A", deploys: "C8401D" });
    const calls = stub();
    await consumeAll(prJobs(8401, 1, "opened", "s4-1"));
    expect(calls.slack.map((c) => c.method)).toEqual(["chat.postMessage"]);
    const post = calls.slack[0]!;
    expect(post.token).toBe(`Bearer ${BOT_TOKEN}`);
    expect(post.args.channel).toBe("C8401A");
    expect(post.args.unfurl_links).toBe("false");
    expect(post.args.unfurl_media).toBe("false");
    // One attachment: its colour bar is the card's status, its blocks the card (no top-level blocks).
    const attachments = JSON.parse(post.args.attachments!) as {
      color: string;
      blocks: unknown[];
      fallback: string;
    }[];
    expect(attachments).toHaveLength(1);
    expect(attachments[0]!.fallback).toContain("#1");
    expect(attachments[0]!.color).toBe("#94a3b8");
    expect(attachments[0]!.blocks.length).toBeGreaterThan(0);
    expect(post.args).not.toHaveProperty("blocks");
    expect(post.args).not.toHaveProperty("token");
    const row = await messageTs(T1, "pr:8401:1", "C8401A");
    expect(row?.ts).toMatch(/^1700000000\.\d{6}$/);

    calls.slack.length = 0;
    await consumeAll(prJobs(8401, 1, "ready_for_review", "s4-2"));
    expect(calls.slack.map((c) => [c.method, c.args.channel, c.args.ts])).toEqual([
      ["chat.update", "C8401A", row!.ts],
    ]);
    expect(calls.slack[0]!.args.attachments).toContain("marked ready for review by h1n054ur");
    for (const call of [post, calls.slack[0]!]) expect(call.args).not.toHaveProperty("text");
  });

  it("one GitHub event updates Discord and Slack together, from one core state", async () => {
    await seedGuild("840200000000000001", {
      repoId: 8402,
      fullName: "o/r8402",
      channels: { activity: "d8402-a" },
    });
    await follow(T1, 8402, { activity: "C8402A" });
    const calls = stub();
    await consumeAll(prJobs(8402, 1, "opened", "s4-3"));
    expect(calls.discord.map((c) => [c.method, c.url])).toEqual([
      ["POST", `${hook("d8402-a")}?with_components=true&wait=true`],
    ]);
    expect(posts(calls.slack).map((c) => c.args.channel)).toEqual(["C8402A"]);
    expect(
      await env.DB.prepare("SELECT count(*) n FROM entities WHERE key = 'pr:8402:1'").first<{ n: number }>(),
    ).toEqual({ n: 1 });
  });

  it("two workspaces following a repository each get one card; a workspace following another gets nothing", async () => {
    await follow(T1, 8403, { activity: "C8403-T1" });
    await follow(T2, 8403, { activity: "C8403-T2" });
    await follow("T0000000003", 8499, { activity: "C8499-T3" });
    const calls = stub();
    await consumeAll(prJobs(8403, 1, "opened", "s4-4"));
    expect(
      posts(calls.slack)
        .map((c) => c.args.channel)
        .sort(),
    ).toEqual(["C8403-T1", "C8403-T2"]);
  });

  it("a burst of changes to one PR folds into one post", async () => {
    await follow(T1, 8405, { activity: "C8405A" });
    const calls = stub();
    await consumeAll([
      ...prJobs(8405, 1, "opened", "s4-5"),
      ...prJobs(8405, 1, "synchronize", "s4-6", { after: "a".repeat(40) }),
    ]);
    expect(calls.slack.map((c) => c.method)).toEqual(["chat.postMessage"]);
  });

  it("a card deleted in Slack (message_not_found) is posted again and the new ts kept", async () => {
    await follow(T1, 8406, { activity: "C8406A" });
    stub();
    await consumeAll(prJobs(8406, 1, "opened", "s4-7"));
    const first = await messageTs(T1, "pr:8406:1", "C8406A");
    const calls = stub((c) =>
      c.method === "chat.update" ? json(200, { ok: false, error: "message_not_found" }) : slackOk(c),
    );
    await consumeAll(prJobs(8406, 1, "reopened", "s4-8"));
    expect(calls.slack.map((c) => c.method)).toEqual(["chat.update", "chat.postMessage"]);
    const again = await messageTs(T1, "pr:8406:1", "C8406A");
    expect(again?.ts).toBeDefined();
    expect(again?.ts).not.toBe(first?.ts);
  });
});

describe("Slack run cards", () => {
  it("a run goes to the deploys channel only, once a job has started", async () => {
    const settings = { ...SETTINGS, repoId: 8404, fullName: "o/r8404" };
    await follow(T1, 8404, { activity: "C8404A", deploys: "C8404D" }, { settings });
    const calls = stub();
    await consumeAll([
      ...runJobs(
        settings,
        "workflow_run",
        workflowRunEvent({ id: 84040, status: "in_progress", conclusion: null }),
        "s4-9",
      ),
      ...runJobs(
        settings,
        "workflow_job",
        workflowJobEvent(
          { run_id: 84040, status: "in_progress", conclusion: null, completed_at: null },
          "in_progress",
        ),
        "s4-10",
      ),
    ]);
    expect(posts(calls.slack).map((c) => c.args.channel)).toEqual(["C8404D"]);
    expect(calls.slack[0]!.args.attachments).toContain("View run");
  });

  it("a run that ends skipped takes its card down with chat.delete", async () => {
    const settings = { ...SETTINGS, repoId: 8411, fullName: "o/r8411" };
    await follow(T1, 8411, { deploys: "C8411D" }, { settings });
    const entity = "run:8411:99101:1";
    await env.DB.prepare(
      "INSERT INTO slack_messages (team_id, entity, channel_id, ts, updated_at) VALUES (?, ?, 'C8411D', '1690000000.000001', 0)",
    )
      .bind(T1, entity)
      .run();
    const calls = stub();
    await consumeAll(
      runJobs(settings, "workflow_run", workflowRunEvent({ id: 99101, conclusion: "skipped" }), "s4-11"),
    );
    expect(calls.slack.map((c) => [c.method, c.args.channel, c.args.ts])).toEqual([
      ["chat.delete", "C8411D", "1690000000.000001"],
    ]);
    expect(await messageTs(T1, entity, "C8411D")).toBeNull();
  });
});

describe("Slack rate limits and failures", () => {
  it("a 429 doesn't bounce the queue message: that workspace waits and delivers later, others go on", async () => {
    await follow(T1, 8407, { activity: "C8407-T1" });
    await follow(T2, 8407, { activity: "C8407-T2" });
    const limited = stub((c) =>
      c.args.channel === "C8407-T1"
        ? new Response(JSON.stringify({ ok: false, error: "ratelimited" }), {
            status: 429,
            headers: { "retry-after": "7" },
          })
        : slackOk(c),
    );
    const r = await consumeAll(prJobs(8407, 1, "opened", "s4-12"));
    expect(r.retryMessages).toEqual([]);
    expect(posts(limited.slack, "C8407-T2")).toHaveLength(1);
    expect(posts(limited.slack, "C8407-T1").length).toBeGreaterThan(0);
    expect(await messageTs(T1, "pr:8407:1", "C8407-T1")).toBeNull();
    expect(await messageTs(T2, "pr:8407:1", "C8407-T2")).not.toBeNull();

    const later = stub();
    await flushWorkspaces();
    expect(posts(later.slack).map((c) => c.args.channel)).toEqual(["C8407-T1"]);
    expect(await messageTs(T1, "pr:8407:1", "C8407-T1")).not.toBeNull();
  });

  it("a 5xx from Slack is retried later, not dropped", async () => {
    await follow(T1, 8412, { activity: "C8412A" });
    stub(() => new Response("upstream", { status: 503 }));
    const r = await consumeAll(prJobs(8412, 1, "opened", "s4-13"));
    expect(r.retryMessages).toEqual([]);
    const later = stub();
    await flushWorkspaces();
    expect(posts(later.slack).map((c) => c.args.channel)).toEqual(["C8412A"]);
  });

  it.each([
    ["channel_not_found", 8408],
    ["not_in_channel", 8409],
    ["is_archived", 8410],
  ])("%s marks the route for repair and stops posting there; Discord carries on", async (error, repoId) => {
    const channel = `C${repoId}A`;
    await seedGuild(`${repoId}00000000000001`, {
      repoId,
      fullName: `o/r${repoId}`,
      channels: { activity: `d${repoId}-a` },
    });
    await follow(T1, repoId, { activity: channel });
    stub((c) => (c.method === "chat.postMessage" ? json(200, { ok: false, error }) : slackOk(c)));
    const r = await consumeAll(prJobs(repoId, 1, "opened", `s4-${error}-1`));
    expect(r.retryMessages).toEqual([]);
    expect(await routeFlags(T1, channel)).toEqual({ paused: 1, needs_repair: 1 });

    const calls = stub();
    await consumeAll(prJobs(repoId, 1, "ready_for_review", `s4-${error}-2`));
    expect(calls.slack).toEqual([]);
    expect(calls.discord.map((c) => c.method)).toEqual(["PATCH"]);
  });

  it("a removed workspace, a workspace without a token, and a paused route get nothing", async () => {
    await follow("T0000000004", 8413, { activity: "C8413-T4" });
    await seedWorkspace("T0000000004", { status: "removed", removedAt: Date.now(), token: null });
    await follow("T0000000005", 8413, { activity: "C8413-T5" });
    await seedWorkspace("T0000000005", { token: null });
    await follow("T0000000006", 8413, { activity: "C8413-T6" }, { paused: true });
    const calls = stub();
    const r = await consumeAll(prJobs(8413, 1, "opened", "s4-14"));
    expect(r.retryMessages).toEqual([]);
    expect(calls.slack).toEqual([]);
  });

  it("logs ids and outcomes only: never the card text, the blocks or the token", async () => {
    await follow(T1, 8414, { activity: "C8414A" });
    const spies = [vi.spyOn(console, "log"), vi.spyOn(console, "warn"), vi.spyOn(console, "error")];
    stub((c) =>
      c.method === "chat.postMessage" ? json(200, { ok: false, error: "channel_not_found" }) : slackOk(c),
    );
    const jobs = prJobs(8414, 1, "opened", "s4-15").map((j) =>
      j.type === "fact" && j.fact.kind === "pr" && j.fact.pr
        ? { ...j, fact: { ...j.fact, pr: { ...j.fact.pr, title: "Top secret rename 8414" } } }
        : j,
    );
    await consumeAll(jobs);
    const out = logged(spies);
    expect(out).not.toContain("Top secret rename 8414");
    expect(out).not.toContain(BOT_TOKEN);
    expect(out).not.toContain('"blocks"');
    expect(out).not.toContain('"attachments"');
    expect(out).toContain("channel_not_found");
    expect(out).toContain(T1);
  });
});

describe("retention", () => {
  it("purge forgets Slack cards untouched for 30 days; a deleted workspace takes its cards with it", async () => {
    const day = 24 * 60 * 60 * 1000;
    const now = Date.now();
    await seedWorkspace("T0000000007", { status: "removed", removedAt: now - 31 * day, token: null });
    await env.DB.batch([
      env.DB.prepare(
        "INSERT INTO slack_messages (team_id, entity, channel_id, ts, updated_at) VALUES (?, 'pr:1:1', 'Cold', '1.1', ?)",
      ).bind(T1, now - 31 * day),
      env.DB.prepare(
        "INSERT INTO slack_messages (team_id, entity, channel_id, ts, updated_at) VALUES (?, 'pr:1:2', 'Cwarm', '1.2', ?)",
      ).bind(T1, now),
      env.DB.prepare(
        "INSERT INTO slack_messages (team_id, entity, channel_id, ts, updated_at) VALUES ('T0000000007', 'pr:1:3', 'Cgone', '1.3', ?)",
      ).bind(now),
    ]);
    await purge(env, now);
    expect(await env.DB.prepare("SELECT 1 FROM slack_messages WHERE channel_id = 'Cold'").first()).toBeNull();
    expect(
      await env.DB.prepare("SELECT 1 FROM slack_messages WHERE channel_id = 'Cwarm'").first(),
    ).not.toBeNull();
    await purgeRemovedWorkspaces(env.DB, now);
    expect(
      await env.DB.prepare("SELECT 1 FROM slack_messages WHERE team_id = 'T0000000007'").first(),
    ).toBeNull();
  });
});
