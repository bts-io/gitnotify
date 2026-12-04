import { loadEntity } from "../core/store";
import type { Intent } from "../core/types";
import type { DiscordMessage } from "./message";
import { type RenderOptions, renderIntent, renderPr, renderRun } from "./render";
import { deleteWebhookMessage, editWebhookMessage, postWebhook, type SendResult, sendDm } from "./send";
import {
  forgetMessage,
  messageFor,
  peopleIn,
  personInGuild,
  type RouteKind,
  routesForRepo,
  saveMessage,
  webhookUrl,
} from "./store";

/**
 * Delivery of core changes to Discord. A changed PR or run is drawn and posted (first time) or edited in every
 * channel of every server that follows its repository; an intent becomes a DM for the person it names, in each
 * following server where they are linked. Results fold into one: any retry wins, then any send.
 */

type Log = Record<string, unknown>;

export function renderOptions(env: Env, people: string[]): RenderOptions {
  return { interactive: env.DISCORD_INTERACTIVE === "1", people };
}

/**
 * Draws one entity's card in one server, from the latest state in D1 (so order and bursts don't matter), and posts
 * it the first time or edits it after. Called by that server's GuildDO, which serialises and paces the server's calls.
 */
export async function deliverToGuild(
  env: Env,
  guildId: string,
  entity: string,
  repoId: number,
  log: Log,
): Promise<SendResult> {
  const loaded = await loadEntity(env.DB, entity);
  if (!loaded) return { outcome: "sent", status: 0 };
  const state = loaded.state;
  const kind: RouteKind = state.kind === "pr" ? "activity" : "deploys";
  const routes = (await routesForRepo(env.DB, repoId)).filter(
    (r) => r.kind === kind && r.guildId === guildId,
  );
  const results: SendResult[] = [];
  for (const route of routes) {
    const people = (await peopleIn(env.DB, route.guildId)).map((p) => p.githubLogin);
    const body: DiscordMessage | undefined =
      state.kind === "pr" ? renderPr(state) : renderRun(state, renderOptions(env, people));
    if (!body) {
      // Posted while it looked like it would run, then it didn't (everything skipped): take the card down.
      const shown = await messageFor(env.DB, entity, route.channelId);
      const url = shown
        ? await webhookUrl(env.DB, env.GITNOTIFY_MASTER_KEY, route.guildId, route.channelId)
        : undefined;
      if (shown && url) {
        await deleteWebhookMessage(url, shown);
        await forgetMessage(env.DB, entity, route.channelId);
      }
      console.log({ ...log, guild: route.guildId, outcome: shown ? "hidden-removed" : "hidden" });
      continue;
    }
    const url = await webhookUrl(env.DB, env.GITNOTIFY_MASTER_KEY, route.guildId, route.channelId);
    if (!url) {
      console.warn({ ...log, guild: route.guildId, outcome: "dropped", reason: "no-webhook" });
      results.push({ outcome: "drop", status: 0, reason: "no-webhook" });
      continue;
    }
    let result: SendResult | undefined;
    let action = "post";
    const existing = await messageFor(env.DB, entity, route.channelId);
    if (existing) {
      action = "edit";
      result = await editWebhookMessage(url, existing, body);
      // Keep retention tied to the last successful card update, just as it is for a new post.
      if (result.outcome === "sent")
        await saveMessage(env.DB, {
          entity,
          channelId: route.channelId,
          guildId: route.guildId,
          messageId: existing,
        });
      // Deleted in Discord, or posted by a webhook since replaced: post it again.
      if (result.outcome === "drop" && result.reason === "unknown-message") {
        await forgetMessage(env.DB, entity, route.channelId);
        result = undefined;
        action = "post";
      }
    }
    if (!result) {
      const posted = await postWebhook(url, body);
      result = posted.result;
      if (posted.messageId)
        await saveMessage(env.DB, {
          entity,
          channelId: route.channelId,
          guildId: route.guildId,
          messageId: posted.messageId,
        });
    }
    if (result.outcome === "drop" && result.reason === "unknown-webhook") {
      // The webhook (or its channel) was deleted: stop calling it (Discord counts failed calls against us) and let
      // /gitnotify status point at /gitnotify repair.
      await env.DB.prepare(
        "UPDATE discord_routes SET paused = 1, needs_repair = 1 WHERE guild_id = ? AND channel_id = ?",
      )
        .bind(route.guildId, route.channelId)
        .run();
    }
    console.log({ ...log, guild: route.guildId, action, outcome: result.outcome, status: result.status });
    results.push(result);
  }
  return fold(results);
}

/** A changed entity: tell every server that follows its repository (each server's GuildDO delivers it). */
export async function fanOut(env: Env, entity: string, repoId: number): Promise<number> {
  const guilds = [...new Set((await routesForRepo(env.DB, repoId)).map((r) => r.guildId))];
  for (const guildId of guilds)
    await env.GUILD_DO.get(env.GUILD_DO.idFromName(guildId)).sync(guildId, entity, repoId);
  return guilds.length;
}

/**
 * An intent reaches the person it names in each server that follows the repository and where they linked themselves,
 * the way they chose there: a DM (once, even if linked in several servers), a mention in that server's channel for
 * the repository (reviews → activity, incidents → deploys), or nothing. Nobody else is ever pinged.
 */
export async function deliverIntent(env: Env, intent: Intent, log: Log): Promise<SendResult> {
  const routes = await routesForRepo(env.DB, intent.repo.id);
  const guilds = [...new Set(routes.map((r) => r.guildId))];
  const results: SendResult[] = [];
  const dmd = new Set<string>();
  for (const guildId of guilds) {
    const person = await personInGuild(env.DB, guildId, intent.to);
    if (!person || person.notify === "off") continue;
    const target =
      person.notify === "dm" ? `dm:${person.discordUserId}` : `mention:${guildId}:${person.discordUserId}`;
    if (person.notify === "dm") {
      if (dmd.has(person.discordUserId)) continue;
      dmd.add(person.discordUserId);
    }
    const sent = await env.DB.prepare("SELECT 1 FROM sends WHERE delivery_id = ? AND target = ?")
      .bind(intent.key, target)
      .first();
    if (sent) {
      console.log({
        ...log,
        intent: intent.kind,
        guild: guildId,
        how: person.notify,
        outcome: "already-sent",
      });
      continue;
    }
    const people = (await peopleIn(env.DB, guildId)).map((p) => p.githubLogin);
    const body = renderIntent(intent, renderOptions(env, people));
    let result: SendResult;
    if (person.notify === "dm") {
      result = await sendDm(env.DISCORD_BOT_TOKEN, person.discordUserId, body);
    } else {
      const kind: RouteKind = intent.kind.startsWith("review") ? "activity" : "deploys";
      const route =
        routes.find((r) => r.guildId === guildId && r.kind === kind) ??
        routes.find((r) => r.guildId === guildId);
      const url = route
        ? await webhookUrl(env.DB, env.GITNOTIFY_MASTER_KEY, guildId, route.channelId)
        : undefined;
      result = url
        ? (await postWebhook(url, mention(body, person.discordUserId))).result
        : { outcome: "drop", status: 0, reason: "no-webhook" };
    }
    if (result.outcome === "sent")
      await env.DB.prepare(
        "INSERT INTO sends (delivery_id, target, sent_at) VALUES (?, ?, ?) ON CONFLICT DO NOTHING",
      )
        .bind(intent.key, target, Date.now())
        .run();
    console.log({
      ...log,
      intent: intent.kind,
      guild: guildId,
      how: person.notify,
      outcome: result.outcome,
      status: result.status,
    });
    results.push(result);
  }
  return fold(results);
}

/** The intent's card with the person's mention on top; `allowed_mentions` lets exactly that one user be pinged. */
export function mention(body: DiscordMessage, discordUserId: string): DiscordMessage {
  const [container] = body.components;
  return {
    ...body,
    allowed_mentions: { parse: [], users: [discordUserId] },
    components: [
      { ...container, components: [{ type: 10, content: `<@${discordUserId}>` }, ...container.components] },
    ],
  };
}

/** Any retry → retry (with the longest wait asked for); else any send → sent; else the first drop; else nothing to do. */
function fold(results: SendResult[]): SendResult {
  const retries = results.filter(
    (r): r is Extract<SendResult, { outcome: "retry" }> => r.outcome === "retry",
  );
  if (retries.length) {
    const after = Math.max(...retries.map((r) => r.after ?? 0));
    return { outcome: "retry", status: retries[0]!.status, ...(after > 0 ? { after } : {}) };
  }
  return results.find((r) => r.outcome === "sent") ?? results[0] ?? { outcome: "sent", status: 0 };
}
