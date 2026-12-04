import {
  createExecutionContext,
  createMessageBatch,
  env,
  getQueueResult,
  listDurableObjectIds,
  runDurableObjectAlarm,
  waitOnExecutionContext,
} from "cloudflare:test";
import { createHmac } from "node:crypto";
import { vi } from "vitest";
import { trackRepo } from "../../src/core/store";
import { ensureGuild, type RouteKind, savePerson, saveRoute, saveWebhook } from "../../src/discord/store";
import worker from "../../src/index";
import type { Job } from "../../src/queue";
import { IDS, SETTINGS } from "../fixtures/github";

export const SECRET = "test-webhook-secret";
export const G1 = "100000000000000001";
export const G2 = "100000000000000002";
export const hook = (channel: string) => `https://discord.com/api/webhooks/${channel}/token-${channel}`;

/** A fake queue producer that records what was enqueued, or fails when told to. */
export function fakeQueue(fail = false) {
  const sent: Job[] = [];
  const queue = {
    send: async (body: Job) => {
      if (fail) throw new Error("queue unavailable");
      sent.push(body);
    },
    sendBatch: async (messages: Iterable<MessageSendRequest<Job>>) => {
      if (fail) throw new Error("queue unavailable");
      for (const m of messages) sent.push(m.body);
    },
  } as unknown as Queue;
  return { queue, sent };
}

/** A server following a repository: a webhook per channel, routes, and linked people. */
export async function seedGuild(
  guildId: string,
  opts: {
    repoId?: number;
    fullName?: string;
    channels?: Partial<Record<RouteKind, string>>;
    people?: string[];
  } = {},
) {
  const repoId = opts.repoId ?? SETTINGS.repoId;
  await trackRepo(
    env.DB,
    repoId === SETTINGS.repoId ? SETTINGS : { repoId, fullName: opts.fullName ?? `o/r${repoId}` },
  );
  await ensureGuild(env.DB, guildId);
  const channels = opts.channels ?? { activity: `${guildId}-a`, deploys: `${guildId}-d` };
  for (const [kind, channelId] of Object.entries(channels) as [RouteKind, string][]) {
    await saveWebhook(env.DB, env.GITNOTIFY_MASTER_KEY, {
      guildId,
      channelId,
      webhookId: channelId,
      url: hook(channelId),
    });
    await saveRoute(env.DB, { guildId, repoId, kind, channelId });
  }
  for (const login of opts.people ?? ["h1n054ur", "Arsh1a"])
    await savePerson(env.DB, {
      guildId,
      discordUserId: `${guildId}:${login}`,
      githubLogin: login,
      ...(IDS[login] ? { githubUserId: IDS[login] } : {}),
      notify: "dm",
    });
}

export async function deliver(
  event: string,
  payload: unknown,
  opts: { delivery?: string; secret?: string; signature?: string | null; queue?: Queue; raw?: string } = {},
) {
  const body = opts.raw ?? JSON.stringify(payload);
  const headers = new Headers({ "content-type": "application/json", "x-github-event": event });
  if (opts.delivery !== "") headers.set("x-github-delivery", opts.delivery ?? crypto.randomUUID());
  const signature =
    opts.signature === undefined
      ? `sha256=${createHmac("sha256", opts.secret ?? SECRET)
          .update(body)
          .digest("hex")}`
      : opts.signature;
  if (signature !== null) headers.set("x-hub-signature-256", signature);
  const ctx = createExecutionContext();
  const res = await worker.fetch(
    new Request("https://notify.test/github", { method: "POST", headers, body }) as never,
    { ...env, NOTIFY: opts.queue ?? fakeQueue().queue },
    ctx,
  );
  await waitOnExecutionContext(ctx);
  return res;
}

let seq = 0;
/** Runs the consumer over jobs; returns the queue result, retry delays, and what it enqueued as follow-ups. */
export async function consume(jobs: Job[], attempts = 1) {
  const q = fakeQueue();
  const batch = createMessageBatch<Job>(
    "gitnotify",
    jobs.map((body) => ({ id: `m${seq++}`, timestamp: new Date(), attempts, body })),
  );
  const delays: Record<string, number | undefined> = {};
  for (const m of batch.messages) {
    const retry = m.retry.bind(m);
    m.retry = (options) => {
      delays[m.id] = options?.delaySeconds;
      retry(options);
    };
  }
  const ctx = createExecutionContext();
  await worker.queue(batch, { ...env, NOTIFY: q.queue }, ctx);
  const result = await getQueueResult(batch, ctx);
  await flushGuilds();
  return {
    ...result,
    delays,
    ids: batch.messages.map((m) => m.id),
    followUps: q.sent,
  };
}

export type Call = { method: string; url: string; body: unknown };
/** Stubs Discord: records calls, answers with `respond` (default: 200 with a message id). */
export function discord(
  respond: (call: Call) => Response = (c) => json(200, { id: `msg-${c.url.split("/")[5] ?? "x"}` }),
) {
  const calls: Call[] = [];
  vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
    const call = {
      method: init?.method ?? "GET",
      url: String(input instanceof Request ? input.url : input),
      body: init?.body ? JSON.parse(String(init.body)) : undefined,
    };
    calls.push(call);
    return respond(call);
  });
  return calls;
}

export const json = (status: number, data: unknown) =>
  new Response(JSON.stringify(data), { status, headers: { "content-type": "application/json" } });

/** Runs every server's pending GuildDO alarm now (production waits about a second to fold bursts together). */
export async function flushGuilds(rounds = 3) {
  for (let i = 0; i < rounds; i++) {
    let ran = false;
    for (const id of await listDurableObjectIds(env.GUILD_DO))
      ran = (await runDurableObjectAlarm(env.GUILD_DO.get(id))) || ran;
    if (!ran) return;
  }
}
