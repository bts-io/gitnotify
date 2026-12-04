import { onRunCompleted, recordMerge } from "./core/incidents";
import { applyPrFact } from "./core/pr";
import { applyRunFact } from "./core/run";
import { type EntityState, loadEntity, saveEntity } from "./core/store";
import type { EntityFact, Intent } from "./core/types";
import { deliverIntent, fanOut } from "./discord/deliver";
import { type DigestJob, deliverDigest } from "./discord/digest";
import type { SendResult } from "./discord/send";
import { type RepairJob, runRepair, runSetup, type SetupJob } from "./discord/setup";
import { slackFanOut } from "./slack/deliver";
import { deliverSlackDigest, type SlackDigestJob } from "./slack/digest";
import { deliverSlackIntent } from "./slack/notify";
import { runSlackRepair, runSlackSetup, type SlackRepairJob, type SlackSetupJob } from "./slack/setup";
import { telegramFanOut } from "./telegram/deliver";
import { deliverTelegramDigest, type TelegramDigestJob } from "./telegram/digest";
import { deliverTelegramIntent } from "./telegram/notify";
import {
  runTelegramRepair,
  runTelegramSetup,
  type TelegramRepairJob,
  type TelegramSetupJob,
} from "./telegram/setup";

type WorkJob = SetupJob | RepairJob | SlackSetupJob | SlackRepairJob | TelegramSetupJob | TelegramRepairJob;
type Tag = { deliveryId: string; event: string; repo: string };

/**
 * Queue messages. Never a GitHub payload: a fact is what changed on one core entity (a PR or a run attempt), an
 * intent is "tell this GitHub user about this". Core applies facts; the Discord integration delivers the results.
 */
export type FactJob = Tag & { type: "fact" } & EntityFact;
export type IntentJob = Tag & { type: "intent"; intent: Intent };
/** What the webhook ingress enqueues. */
export type IngressJob = FactJob | IntentJob;
export type Job = IngressJob | WorkJob | DigestJob | SlackDigestJob | TelegramDigestJob;

/** Must match `max_retries` in wrangler.jsonc: past it, a retried message goes to the dead-letter queue. */
export const MAX_RETRIES = 8;

export async function handleQueue(batch: MessageBatch<Job>, env: Env): Promise<void> {
  // Facts for the same entity are applied together and delivered once: a burst of job events becomes one edit.
  const entities = new Map<string, Message<FactJob>[]>();
  for (const msg of batch.messages) {
    const job = msg.body as Partial<Job>;
    if (job.type === "fact") {
      const list = entities.get(job.entity!) ?? [];
      list.push(msg as Message<FactJob>);
      entities.set(job.entity!, list);
    } else if (job.type === "intent") {
      await handleIntent(msg as Message<IntentJob>, env);
    } else if (job.type === "digest") {
      await handleDigest(msg as Message<DigestJob>, env);
    } else if (job.type === "slack-digest") {
      await handleSlackDigest(msg as Message<SlackDigestJob>, env);
    } else if (job.type === "telegram-digest") {
      await handleTelegramDigest(msg as Message<TelegramDigestJob>, env);
    } else if (
      job.type === "setup" ||
      job.type === "repair" ||
      job.type === "slack-setup" ||
      job.type === "slack-repair" ||
      job.type === "telegram-setup" ||
      job.type === "telegram-repair"
    ) {
      await handleWork(msg as Message<WorkJob>, env);
    } else {
      // Pre-P1 message shapes: nothing can deliver them any more.
      console.warn({ msg: "queue", outcome: "dropped", reason: "legacy-message" });
      msg.ack();
    }
  }
  for (const [key, msgs] of entities) await handleEntity(key, msgs, env);
}

async function handleEntity(key: string, msgs: Message<FactJob>[], env: Env): Promise<void> {
  const first = msgs[0]!.body;
  const attempts = Math.max(...msgs.map((m) => m.attempts));
  const log = {
    msg: "card",
    entity: key,
    repo: first.repo,
    deliveries: msgs.map((m) => m.body.deliveryId),
    attempt: attempts,
  };
  try {
    // Several consumers may touch one entity at once: read, apply, save only if nobody saved in between, else again.
    for (let round = 0; round < 5; round++) {
      const loaded = await loadEntity(env.DB, key);
      if (!loaded && msgs.every((m) => m.body.fact.kind === "pr" && m.body.fact.onlyIfExists)) {
        console.log({ ...log, outcome: "no-entity" });
        for (const m of msgs) m.ack();
        return;
      }
      let state: EntityState | undefined = loaded?.state;
      for (const { body } of msgs) {
        if (body.fact.kind === "pr") state = applyPrFact(state?.kind === "pr" ? state : undefined, body.fact);
        else if ("runId" in body)
          state = applyRunFact(state?.kind === "run" ? state : undefined, body.fact, {
            runId: body.runId,
            attempt: body.attempt,
          });
      }
      if (!state) {
        for (const m of msgs) m.ack();
        return;
      }
      if (state.kind === "pr") await recordMerge(env.DB, state);
      if (state.kind === "run" && state.run?.status === "completed" && !state.incidentDone) {
        // Enqueued before the state is saved: a retry or a conflict produces the same (idempotent) follow-ups again.
        const out = await onRunCompleted(env.DB, state, key);
        if (out.view) state = { ...state, incident: out.view };
        const tag = { deliveryId: `incident:${key}`, event: "incident", repo: first.repo };
        const follow: Job[] = [
          ...out.facts.map((f): FactJob => ({ ...tag, type: "fact", ...f })),
          ...out.intents.map((intent): IntentJob => ({ ...tag, type: "intent", intent })),
        ];
        if (follow.length)
          await env.NOTIFY.sendBatch(follow.map((body) => ({ body, contentType: "json" as const })));
        state = { ...state, incidentDone: true };
      }
      if (await saveEntity(env.DB, key, first.repoId, state, loaded?.version)) {
        // Each following server's GuildDO draws the latest state and posts or edits, paced per server.
        const servers = await fanOut(env, key, first.repoId);
        const workspaces = await slackFanOut(env, key, first.repoId);
        const groups = await telegramFanOut(env, key, first.repoId);
        console.log({ ...log, outcome: "saved", servers, workspaces, groups, round });
        for (const m of msgs) m.ack();
        return;
      }
    }
    throw new Error("entity kept changing underneath (5 conflicts)");
  } catch (e) {
    const delaySeconds = backoff(attempts);
    console.error({ ...log, outcome: "error", error: String(e), delaySeconds });
    for (const m of msgs) m.retry({ delaySeconds });
  }
}

async function handleIntent(msg: Message<IntentJob>, env: Env): Promise<void> {
  const job = msg.body;
  const log = {
    msg: "intent",
    delivery: job.deliveryId,
    event: job.event,
    repo: job.repo,
    attempt: msg.attempts,
  };
  try {
    const discord = await deliverIntent(env, job.intent, log);
    const slack = await deliverSlackIntent(env, job.intent, log);
    const telegram = await deliverTelegramIntent(env, job.intent, log);
    settle([msg], combine(discord, slack, telegram), log, msg.attempts);
  } catch (e) {
    const delaySeconds = backoff(msg.attempts);
    console.error({ ...log, outcome: "error", error: String(e), delaySeconds });
    msg.retry({ delaySeconds });
  }
}

/** One scheduled digest send: retried when Discord says to wait, never sent twice (claimed per slot). */
async function handleDigest(msg: Message<DigestJob>, env: Env): Promise<void> {
  const log = { msg: "digest", digest: msg.body.id, slot: msg.body.slot, attempt: msg.attempts };
  try {
    settle([msg], await deliverDigest(env, msg.body), log, msg.attempts);
  } catch (e) {
    const delaySeconds =
      e instanceof Error && e.name === "RetryLater"
        ? Math.ceil((e as unknown as { after: number }).after)
        : backoff(msg.attempts);
    console.error({ ...log, outcome: "error", error: String(e), delaySeconds });
    msg.retry({ delaySeconds });
  }
}

/** One Slack digest slot, using the same queue retry policy. */
async function handleSlackDigest(msg: Message<SlackDigestJob>, env: Env): Promise<void> {
  const log = { msg: "slack-digest", digest: msg.body.id, slot: msg.body.slot, attempt: msg.attempts };
  try {
    settle([msg], await deliverSlackDigest(env, msg.body), log, msg.attempts);
  } catch (e) {
    const delaySeconds =
      e instanceof Error && e.name === "RetryLater"
        ? Math.ceil((e as unknown as { after: number }).after)
        : backoff(msg.attempts);
    console.error({ ...log, outcome: "error", error: String(e), delaySeconds });
    msg.retry({ delaySeconds });
  }
}

async function handleTelegramDigest(msg: Message<TelegramDigestJob>, env: Env): Promise<void> {
  const log = { msg: "telegram-digest", digest: msg.body.id, slot: msg.body.slot, attempt: msg.attempts };
  try {
    settle([msg], await deliverTelegramDigest(env, msg.body), log, msg.attempts);
  } catch (e) {
    const delaySeconds =
      e instanceof Error && e.name === "RetryLater"
        ? Math.ceil((e as unknown as { after: number }).after)
        : backoff(msg.attempts);
    console.error({ ...log, outcome: "error", delaySeconds });
    msg.retry({ delaySeconds });
  }
}

/** Setup and repair: Discord REST work for a server, resumable, retried when Discord says to wait. */
async function handleWork(msg: Message<WorkJob>, env: Env): Promise<void> {
  const log = { msg: msg.body.type, attempt: msg.attempts };
  try {
    if (msg.body.type === "setup") await runSetup(env, msg.body);
    if (msg.body.type === "repair") await runRepair(env, msg.body);
    if (msg.body.type === "slack-setup") await runSlackSetup(env, msg.body);
    if (msg.body.type === "slack-repair") await runSlackRepair(env, msg.body);
    if (msg.body.type === "telegram-setup") await runTelegramSetup(env, msg.body);
    if (msg.body.type === "telegram-repair") await runTelegramRepair(env, msg.body);
    console.log({ ...log, outcome: "done" });
    msg.ack();
  } catch (e) {
    const delaySeconds =
      e instanceof Error && e.name === "RetryLater"
        ? Math.ceil((e as unknown as { after: number }).after)
        : backoff(msg.attempts);
    console.error({ ...log, outcome: "retry", error: String(e), delaySeconds });
    msg.retry({ delaySeconds });
  }
}

/** Ack on success or a permanent refusal; retry on 429 (Discord's delay) and 5xx (backoff). */
function settle(
  msgs: Message<unknown>[],
  result: SendResult,
  log: Record<string, unknown>,
  attempts: number,
) {
  if (result.outcome === "retry") {
    const delaySeconds =
      result.after !== undefined ? Math.max(1, Math.ceil(result.after)) : backoff(attempts);
    console.warn({
      ...log,
      outcome: attempts > MAX_RETRIES ? "dead-letter" : "retry",
      status: result.status,
      delaySeconds,
    });
    for (const m of msgs) m.retry({ delaySeconds });
    return;
  }
  for (const m of msgs) m.ack();
}

/** 30 s, 60 s, 2 min … capped at an hour. `attempts` starts at 1. */
export function backoff(attempts: number): number {
  return Math.min(3600, 30 * 2 ** Math.max(0, attempts - 1));
}

function combine(...results: SendResult[]): SendResult {
  const retries = results.filter(
    (r): r is Extract<SendResult, { outcome: "retry" }> => r.outcome === "retry",
  );
  if (retries.length) {
    const after = Math.max(...retries.map((r) => r.after ?? 0));
    return { outcome: "retry", status: retries[0]!.status, ...(after > 0 ? { after } : {}) };
  }
  return results.find((r) => r.outcome === "sent") ?? results[0]!;
}
