import { env, listDurableObjectIds, runDurableObjectAlarm, runInDurableObject } from "cloudflare:test";
import { afterEach, describe, expect, it, vi } from "vitest";
import { route } from "../../src/core/route";
import { trackRepo } from "../../src/core/store";
import type { RepoSettings } from "../../src/core/types";
import { purge } from "../../src/index";
import type { IngressJob as Job } from "../../src/queue";
import { DEBOUNCE_MS } from "../../src/telegram/group-do";
import { purgeRemovedGroups } from "../../src/telegram/health";
import { migrateGroup } from "../../src/telegram/store";
import {
  pullRequest,
  pullRequestEvent,
  SETTINGS,
  withRepository,
  workflowJobEvent,
  workflowRunEvent,
} from "../fixtures/github";
import { consume, hook, json, seedGuild } from "./helpers";
import { seedWorkspace, T1 } from "./slack-helpers";
import { BOT_TOKEN } from "./telegram-fake";
import { seedGroup } from "./telegram-helpers";

/**
 * Contract T3 of #7: Telegram cards posted with sendMessage (into the route's topic, or the group itself), edited
 * with editMessageText, through one Durable Object per group, fanned out from the same core state as Discord's and
 * Slack's cards (delivery.test.ts, slack-cards.test.ts).
 */

afterEach(() => vi.restoreAllMocks());

const G1 = -1001000000301;
const G2 = -1001000000302;
const DAY = 24 * 60 * 60 * 1000;

type TgCall = { method: string; token: string; body: Record<string, unknown> };
type OtherCall = { host: string; method: string; url: string };

let nextMessage = 5001;
/** Default Telegram answers: a post gets a fresh message id, an edit and a delete succeed. */
function tgOk(c: TgCall): Response {
  if (c.method === "sendMessage")
    return json(200, { ok: true, result: { message_id: nextMessage++, chat: { id: c.body.chat_id } } });
  if (c.method === "editMessageText")
    return json(200, { ok: true, result: { message_id: c.body.message_id, chat: { id: c.body.chat_id } } });
  if (c.method === "deleteMessage") return json(200, { ok: true, result: true });
  return json(404, { ok: false, error_code: 404, description: "Not Found: method not found" });
}

const refuse = (code: number, description: string, parameters?: Record<string, unknown>) =>
  json(code, { ok: false, error_code: code, description, ...(parameters ? { parameters } : {}) });

/** One fetch spy for the Bot API (JSON posts), Slack's Web API and Discord's webhooks. */
function stub(telegram: (c: TgCall) => Response = tgOk) {
  const tg: TgCall[] = [];
  const other: OtherCall[] = [];
  vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
    const url = String(input instanceof Request ? input.url : input);
    const method = init?.method ?? "GET";
    const api = /^https:\/\/api\.telegram\.org\/bot([^/]+)\/([A-Za-z]+)$/.exec(url);
    if (api) {
      const call = {
        method: api[2]!,
        token: api[1]!,
        body: JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>,
      };
      tg.push(call);
      return telegram(call);
    }
    if (url.startsWith("https://slack.com/api/")) {
      other.push({ host: "slack", method: url.slice("https://slack.com/api/".length), url });
      return json(200, { ok: true, channel: "C", ts: "1700000000.000001" });
    }
    other.push({ host: "discord", method, url });
    return json(200, { id: `d-${other.length}` });
  });
  return {
    tg,
    other,
    sends: () => tg.filter((c) => c.method === "sendMessage"),
  };
}

/**
 * A group following a repository: T2's routes (migration 0020). A thread id is a forum topic, null the group itself.
 */
async function follow(
  chatId: number,
  repoId: number,
  threads: { activity?: number | null; deploys?: number | null },
  o: { settings?: RepoSettings; paused?: boolean; needsRepair?: boolean } = {},
) {
  await trackRepo(env.DB, o.settings ?? { repoId, fullName: `o/r${repoId}` });
  if (!(await env.DB.prepare("SELECT 1 FROM telegram_groups WHERE chat_id = ?").bind(chatId).first()))
    await seedGroup(chatId, { is_forum: 1, bot_status: "administrator", can_manage_topics: 1 });
  const now = Date.now();
  for (const [kind, thread] of Object.entries(threads))
    await env.DB.prepare(
      `INSERT INTO telegram_routes (chat_id, repo_id, kind, thread_id, paused, needs_repair, created_by, created_at,
         updated_at) VALUES (?, ?, ?, ?, ?, ?, 5000000001, ?, ?)
       ON CONFLICT (chat_id, repo_id, kind) DO UPDATE SET thread_id = excluded.thread_id, paused = excluded.paused,
         needs_repair = excluded.needs_repair`,
    )
      .bind(chatId, repoId, kind, thread ?? null, o.paused ? 1 : 0, o.needsRepair ? 1 : 0, now, now)
      .run();
}

const groupStubs = async () =>
  (await listDurableObjectIds(env.TELEGRAM_GROUP_DO)).map((id) => env.TELEGRAM_GROUP_DO.get(id));

/** Runs every group's pending alarm now (production waits DEBOUNCE_MS to fold bursts together). */
async function flushGroups(rounds = 3) {
  for (let i = 0; i < rounds; i++) {
    let ran = false;
    for (const s of await groupStubs()) ran = (await runDurableObjectAlarm(s)) || ran;
    if (!ran) return;
  }
}

async function flushWorkspaces() {
  for (const id of await listDurableObjectIds(env.SLACK_WORKSPACE_DO))
    await runDurableObjectAlarm(env.SLACK_WORKSPACE_DO.get(id));
}

/** The consumer over `jobs`, then every server's, workspace's and group's pending delivery. */
async function consumeAll(jobs: Job[]) {
  const r = await consume(jobs);
  await flushWorkspaces();
  await flushGroups();
  return r;
}

function prJobs(
  repoId: number,
  number: number,
  action: string,
  id: string,
  extra = {},
  title?: string,
): Job[] {
  const fullName = `o/r${repoId}`;
  const r = route(
    { repoId, fullName },
    "pull_request",
    {
      ...pullRequestEvent(
        action,
        extra,
        pullRequest({
          number,
          html_url: `https://github.com/${fullName}/pull/${number}`,
          ...(title ? { title } : {}),
        }),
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

const stored = (chatId: number, entity: string, thread = 0) =>
  env.DB.prepare(
    "SELECT message_id, updated_at FROM telegram_messages WHERE chat_id = ? AND entity = ? AND thread_id = ?",
  )
    .bind(chatId, entity, thread)
    .first<{ message_id: number; updated_at: number }>();

const routeFlags = (chatId: number, repoId: number, kind: string) =>
  env.DB.prepare(
    "SELECT paused, needs_repair FROM telegram_routes WHERE chat_id = ? AND repo_id = ? AND kind = ?",
  )
    .bind(chatId, repoId, kind)
    .first<{ paused: number; needs_repair: number }>();

const keyboard = (body: Record<string, unknown>) =>
  (
    body.reply_markup as { inline_keyboard: Record<string, unknown>[][] } | undefined
  )?.inline_keyboard.flat() ?? [];

describe("Telegram PR cards", () => {
  it("posts once into the route's topic as HTML with link buttons, remembers the message, then edits it", async () => {
    await follow(G1, 8601, { activity: 1001, deploys: 1002 });
    const calls = stub();
    await consumeAll(prJobs(8601, 1, "opened", "t3-1"));
    expect(calls.tg.map((c) => c.method)).toEqual(["sendMessage"]);
    const post = calls.tg[0]!;
    expect(post.token).toBe(BOT_TOKEN);
    expect(Object.keys(post.body).sort()).toEqual([
      "chat_id",
      "link_preview_options",
      "message_thread_id",
      "parse_mode",
      "reply_markup",
      "text",
    ]);
    expect(post.body.chat_id).toBe(G1);
    expect(post.body.message_thread_id).toBe(1001);
    expect(post.body.parse_mode).toBe("HTML");
    expect(post.body.link_preview_options).toEqual({ is_disabled: true });
    expect(String(post.body.text)).toContain("#1");
    expect(keyboard(post.body).map((b) => b.text)).toEqual(["Review changes", "Open PR"]);
    const row = await stored(G1, "pr:8601:1", 1001);
    expect(row?.message_id).toBe(nextMessage - 1);

    calls.tg.length = 0;
    await consumeAll(prJobs(8601, 1, "ready_for_review", "t3-2"));
    expect(calls.tg.map((c) => c.method)).toEqual(["editMessageText"]);
    const edit = calls.tg[0]!;
    expect(Object.keys(edit.body).sort()).toEqual([
      "chat_id",
      "link_preview_options",
      "message_id",
      "parse_mode",
      "reply_markup",
      "text",
    ]);
    expect(edit.body.chat_id).toBe(G1);
    expect(edit.body.message_id).toBe(row!.message_id);
    expect(String(edit.body.text)).toContain("marked ready for review by h1n054ur");
  });

  it("a route without a topic posts into the group itself, without message_thread_id", async () => {
    await follow(G1, 8602, { activity: null });
    const calls = stub();
    await consumeAll(prJobs(8602, 1, "opened", "t3-3"));
    expect(calls.sends()).toHaveLength(1);
    expect(calls.sends()[0]!.body).not.toHaveProperty("message_thread_id");
    expect(await stored(G1, "pr:8602:1", 0)).not.toBeNull();
  });

  it("one GitHub event updates Discord, Slack and Telegram together, from one core state", async () => {
    await seedGuild("860300000000000001", {
      repoId: 8603,
      fullName: "o/r8603",
      channels: { activity: "d8603-a" },
    });
    await seedWorkspace(T1);
    await env.DB.prepare(
      `INSERT INTO slack_routes (team_id, repo_id, kind, channel_id, paused, needs_repair, created_at)
       VALUES (?, 8603, 'activity', 'C8603A', 0, 0, ?)`,
    )
      .bind(T1, Date.now())
      .run();
    await follow(G1, 8603, { activity: 1003 });
    const calls = stub();
    await consumeAll(prJobs(8603, 1, "opened", "t3-4"));
    expect(calls.other.filter((c) => c.host === "discord").map((c) => [c.method, c.url])).toEqual([
      ["POST", `${hook("d8603-a")}?with_components=true&wait=true`],
    ]);
    expect(calls.other.filter((c) => c.host === "slack").map((c) => c.method)).toEqual(["chat.postMessage"]);
    expect(calls.sends().map((c) => [c.body.chat_id, c.body.message_thread_id])).toEqual([[G1, 1003]]);
    expect(
      await env.DB.prepare("SELECT count(*) n FROM entities WHERE key = 'pr:8603:1'").first<{ n: number }>(),
    ).toEqual({ n: 1 });
  });

  it("two groups following a repository each get one card; removed groups and paused routes get nothing", async () => {
    await follow(G1, 8604, { activity: 1004 });
    await follow(G2, 8604, { activity: null });
    await follow(-1001000000303, 8604, { activity: 1005 }, { paused: true });
    await follow(-1001000000304, 8604, { activity: 1006 });
    await seedGroup(-1001000000304, { status: "removed", removed_at: Date.now() });
    await follow(-1001000000305, 8699, { activity: 1007 });
    const calls = stub();
    await consumeAll(prJobs(8604, 1, "opened", "t3-5"));
    expect(
      calls
        .sends()
        .map((c) => c.body.chat_id)
        .sort(),
    ).toEqual([G1, G2].sort());
  });
});

describe("Telegram pacing: burst folding and 429s", () => {
  it("changes wait DEBOUNCE_MS (3 s) in the group's Durable Object, and a burst folds into one post", async () => {
    await follow(G1, 8605, { activity: 1008 });
    const calls = stub();
    const before = Date.now();
    await consume([
      ...prJobs(8605, 1, "opened", "t3-6"),
      ...prJobs(8605, 1, "synchronize", "t3-7", { after: "a".repeat(40) }),
    ]);
    expect(DEBOUNCE_MS).toBe(3000);
    expect(calls.tg).toEqual([]);
    const alarms = await Promise.all(
      (await groupStubs()).map((s) => runInDurableObject(s, (_, state) => state.storage.getAlarm())),
    );
    const pending = alarms.filter((a): a is number => a !== null);
    expect(pending.length).toBeGreaterThan(0);
    for (const at of pending) {
      expect(at).toBeGreaterThanOrEqual(before + DEBOUNCE_MS - 50);
      expect(at).toBeLessThanOrEqual(Date.now() + DEBOUNCE_MS + 50);
    }
    await flushGroups();
    expect(calls.tg.map((c) => c.method)).toEqual(["sendMessage"]);
  });

  it("a 429 holds only that group for retry_after; the queue message is not bounced; others go on", async () => {
    await follow(G1, 8606, { activity: 1009 });
    await follow(G2, 8606, { activity: 1010 });
    const limited = stub((c) =>
      c.body.chat_id === G1 ? refuse(429, "Too Many Requests: retry after 7", { retry_after: 7 }) : tgOk(c),
    );
    const before = Date.now();
    const r = await consumeAll(prJobs(8606, 1, "opened", "t3-8"));
    expect(r.retryMessages).toEqual([]);
    expect(limited.sends().filter((c) => c.body.chat_id === G2)).toHaveLength(1);
    expect(await stored(G1, "pr:8606:1", 1009)).toBeNull();
    expect(await stored(G2, "pr:8606:1", 1010)).not.toBeNull();
    const g1 = env.TELEGRAM_GROUP_DO.get(env.TELEGRAM_GROUP_DO.idFromName(String(G1)));
    const alarm = await runInDurableObject(g1, (_, state) => state.storage.getAlarm());
    expect(alarm).toBeGreaterThanOrEqual(before + 7000);

    const later = stub();
    await runInDurableObject(g1, (_, state) => state.storage.delete("hold"));
    await flushGroups();
    expect(later.sends().map((c) => c.body.chat_id)).toEqual([G1]);
    expect(await stored(G1, "pr:8606:1", 1009)).not.toBeNull();
  });

  it("a 5xx or an unreadable answer from Telegram is retried later, not dropped", async () => {
    await follow(G1, 8607, { activity: 1011 });
    stub(() => new Response("bad gateway", { status: 502 }));
    const r = await consumeAll(prJobs(8607, 1, "opened", "t3-9"));
    expect(r.retryMessages).toEqual([]);
    const later = stub();
    const g1 = env.TELEGRAM_GROUP_DO.get(env.TELEGRAM_GROUP_DO.idFromName(String(G1)));
    await runInDurableObject(g1, (_, state) => state.storage.delete("hold"));
    await flushGroups();
    expect(later.sends()).toHaveLength(1);
  });
});

describe("Telegram edits and failures", () => {
  it("'message is not modified' counts as delivered: no new post, and the row's retention is refreshed", async () => {
    await follow(G1, 8608, { activity: 1012 });
    stub();
    await consumeAll(prJobs(8608, 1, "opened", "t3-10"));
    await env.DB.prepare(
      "UPDATE telegram_messages SET updated_at = 1 WHERE chat_id = ? AND entity = 'pr:8608:1'",
    )
      .bind(G1)
      .run();
    const calls = stub((c) =>
      c.method === "editMessageText"
        ? refuse(
            400,
            "Bad Request: message is not modified: specified new message content and reply markup are exactly the same as a current content and reply markup of the message",
          )
        : tgOk(c),
    );
    const r = await consumeAll(prJobs(8608, 1, "synchronize", "t3-11", { after: "b".repeat(40) }));
    expect(r.retryMessages).toEqual([]);
    expect(calls.tg.map((c) => c.method)).toEqual(["editMessageText"]);
    expect((await stored(G1, "pr:8608:1", 1012))!.updated_at).toBeGreaterThan(1);
  });

  it("a card deleted in Telegram ('message to edit not found') is posted again and the new id kept", async () => {
    await follow(G1, 8609, { activity: 1013 });
    stub();
    await consumeAll(prJobs(8609, 1, "opened", "t3-12"));
    const first = await stored(G1, "pr:8609:1", 1013);
    const calls = stub((c) =>
      c.method === "editMessageText" ? refuse(400, "Bad Request: message to edit not found") : tgOk(c),
    );
    await consumeAll(prJobs(8609, 1, "reopened", "t3-13"));
    expect(calls.tg.map((c) => c.method)).toEqual(["editMessageText", "sendMessage"]);
    expect(calls.tg[1]!.body.message_thread_id).toBe(1013);
    const again = await stored(G1, "pr:8609:1", 1013);
    expect(again?.message_id).toBeDefined();
    expect(again?.message_id).not.toBe(first?.message_id);
  });

  it("a deleted topic pauses that route and marks it for /repair; Discord and the other route carry on", async () => {
    await seedGuild("861000000000000001", {
      repoId: 8610,
      fullName: "o/r8610",
      channels: { activity: "d8610-a" },
    });
    await follow(G1, 8610, { activity: 1014, deploys: 1015 });
    stub((c) =>
      c.method === "sendMessage" && c.body.message_thread_id === 1014
        ? refuse(400, "Bad Request: message thread not found")
        : tgOk(c),
    );
    const r = await consumeAll(prJobs(8610, 1, "opened", "t3-14"));
    expect(r.retryMessages).toEqual([]);
    expect(await routeFlags(G1, 8610, "activity")).toEqual({ paused: 1, needs_repair: 1 });
    expect(await routeFlags(G1, 8610, "deploys")).toEqual({ paused: 0, needs_repair: 0 });

    const calls = stub();
    await consumeAll(prJobs(8610, 1, "ready_for_review", "t3-15"));
    expect(calls.tg).toEqual([]);
    expect(calls.other.filter((c) => c.host === "discord").map((c) => c.method)).toEqual(["PATCH"]);
  });

  it("a gone target pauses a route without a topic and marks it for /repair", async () => {
    await follow(G1, 8618, { activity: null });
    const calls = stub(() => refuse(400, "Bad Request: message thread not found"));
    const r = await consumeAll(prJobs(8618, 1, "opened", "t3-no-topic-repair"));
    expect(r.retryMessages).toEqual([]);
    expect(calls.tg).toHaveLength(1);
    expect(calls.tg[0]!.body).not.toHaveProperty("message_thread_id");
    expect(await routeFlags(G1, 8618, "activity")).toEqual({ paused: 1, needs_repair: 1 });
  });

  it("an edit into a deleted topic pauses only that route and marks it for /repair", async () => {
    await follow(G1, 8616, { activity: 1021, deploys: 1021 });
    await follow(G1, 8617, { activity: 1021 });
    await follow(G2, 8616, { activity: 1021 });
    stub();
    await consumeAll(prJobs(8616, 1, "opened", "t3-edit-topic-1"));
    const calls = stub((c) =>
      c.method === "editMessageText" && c.body.chat_id === G1
        ? refuse(400, "Bad Request: message thread not found")
        : tgOk(c),
    );
    const r = await consumeAll(prJobs(8616, 1, "ready_for_review", "t3-edit-topic-2"));
    expect(r.retryMessages).toEqual([]);
    expect(calls.tg.map((c) => c.method)).toEqual(["editMessageText", "editMessageText"]);
    expect(await routeFlags(G1, 8616, "activity")).toEqual({ paused: 1, needs_repair: 1 });
    expect(await routeFlags(G1, 8616, "deploys")).toEqual({ paused: 0, needs_repair: 0 });
    expect(await routeFlags(G1, 8617, "activity")).toEqual({ paused: 0, needs_repair: 0 });
    expect(await routeFlags(G2, 8616, "activity")).toEqual({ paused: 0, needs_repair: 0 });

    const later = stub();
    await consumeAll(prJobs(8616, 1, "reopened", "t3-edit-topic-3"));
    expect(later.tg.map((c) => c.body.chat_id)).toEqual([G2]);
  });

  it("any other refusal (bot removed, no rights) is dropped without retry and leaves the route alone", async () => {
    await follow(G1, 8611, { activity: 1016 });
    const first = stub(() => refuse(403, "Forbidden: bot was kicked from the supergroup chat"));
    const r = await consumeAll(prJobs(8611, 1, "opened", "t3-16"));
    expect(r.retryMessages).toEqual([]);
    expect(first.sends()).toHaveLength(1);
    expect(await routeFlags(G1, 8611, "activity")).toEqual({ paused: 0, needs_repair: 0 });
    const later = stub();
    await flushGroups();
    expect(later.tg).toEqual([]);
  });
});

describe("Telegram run cards", () => {
  it("a run goes to the deploys topic only, with link buttons and no ownership buttons before T4", async () => {
    const settings = { ...SETTINGS, repoId: 8612, fullName: "o/r8612" };
    await follow(G1, 8612, { activity: 1017, deploys: 1018 }, { settings });
    const calls = stub();
    await consumeAll([
      ...runJobs(
        settings,
        "workflow_run",
        workflowRunEvent({ id: 86120, status: "in_progress", conclusion: null }),
        "t3-17",
      ),
      ...runJobs(
        settings,
        "workflow_job",
        workflowJobEvent(
          { run_id: 86120, status: "in_progress", conclusion: null, completed_at: null },
          "in_progress",
        ),
        "t3-18",
      ),
    ]);
    expect(calls.sends().map((c) => c.body.message_thread_id)).toEqual([1018]);
    const buttons = keyboard(calls.sends()[0]!.body);
    expect(buttons.map((b) => b.text)).toContain("View run");
    for (const b of buttons) expect(b).not.toHaveProperty("callback_data");
  });

  it("a run that ends skipped takes its card down with deleteMessage", async () => {
    const settings = { ...SETTINGS, repoId: 8613, fullName: "o/r8613" };
    await follow(G1, 8613, { deploys: 1019 }, { settings });
    const entity = "run:8613:99201:1";
    await env.DB.prepare(
      "INSERT INTO telegram_messages (chat_id, entity, thread_id, message_id, updated_at) VALUES (?, ?, 1019, 4242, 0)",
    )
      .bind(G1, entity)
      .run();
    const calls = stub();
    await consumeAll(
      runJobs(settings, "workflow_run", workflowRunEvent({ id: 99201, conclusion: "skipped" }), "t3-19"),
    );
    expect(calls.tg.map((c) => [c.method, c.body])).toEqual([
      ["deleteMessage", { chat_id: G1, message_id: 4242 }],
    ]);
    expect(await stored(G1, entity, 1019)).toBeNull();
  });
});

describe("logs and retention", () => {
  it("logs ids and outcomes only: never the card text, the keyboard, Telegram's description or the token", async () => {
    await follow(G1, 8614, { activity: 1020 });
    const spies = [vi.spyOn(console, "log"), vi.spyOn(console, "warn"), vi.spyOn(console, "error")];
    stub(() => refuse(400, "Bad Request: message thread not found"));
    await consumeAll(prJobs(8614, 1, "opened", "t3-20", {}, "Top secret rename 8614"));
    const out = spies.map((s) => JSON.stringify(s.mock.calls)).join("\n");
    expect(out).not.toContain("Top secret rename 8614");
    expect(out).not.toContain(BOT_TOKEN);
    expect(out).not.toContain("inline_keyboard");
    expect(out).not.toContain("thread not found");
    expect(out).toContain(String(G1));
    expect(out).toContain("topic-gone");
  });

  it("purge forgets cards untouched for 30 days; a deleted or upgraded group takes its cards with it", async () => {
    const now = Date.now();
    await seedGroup(-1001000000306, { status: "removed", removed_at: now - 31 * DAY });
    const insert = (chat: number, entity: string, at: number) =>
      env.DB.prepare(
        "INSERT INTO telegram_messages (chat_id, entity, thread_id, message_id, updated_at) VALUES (?, ?, 0, 1, ?)",
      ).bind(chat, entity, at);
    await env.DB.batch([
      insert(G1, "pr:1:1", now - 31 * DAY),
      insert(G1, "pr:1:2", now),
      insert(-1001000000306, "pr:1:3", now),
      insert(-4000000307, "pr:1:4", now),
    ]);
    await purge(env, now);
    const has = async (entity: string) =>
      (await env.DB.prepare("SELECT 1 FROM telegram_messages WHERE entity = ?").bind(entity).first()) !==
      null;
    expect(await has("pr:1:1")).toBe(false);
    expect(await has("pr:1:2")).toBe(true);
    await purgeRemovedGroups(env.DB, now);
    expect(await has("pr:1:3")).toBe(false);
    // Message ids belong to the old chat: after an upgrade the next change posts fresh cards in the supergroup.
    await seedGroup(-4000000307, { type: "group" });
    await migrateGroup(env.DB, -4000000307, -1001000000307);
    expect(await has("pr:1:4")).toBe(false);
  });
});
