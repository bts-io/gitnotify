import { Hono } from "hono";
import { trackRepo } from "../core/store";
import { digest, notices } from "../ops";
import { audit } from "../shared/audit";
import { sameSecret } from "../shared/secret";
import { registerCommands } from "./commands";
import { queueDueDigests } from "./digest";
import { checkGuilds } from "./health";
import { bot, botAvatar, VIEW_CHANNEL } from "./rest";
import { deleteWebhookMessage, describeWebhook } from "./send";
import type { RepairJob } from "./setup";
import {
  ensureGuild,
  peopleIn,
  type RouteKind,
  savePerson,
  saveRoute,
  saveWebhook,
  webhookUrl,
} from "./store";

/**
 * Operator tooling until servers set themselves up from Discord (P4): add an application-owned webhook, route a
 * repository into a channel, link a person, remove a card. Bearer ADMIN_TOKEN, compared in constant time. Returns ids
 * only, never webhook URLs.
 */
export const admin = new Hono<{ Bindings: Env }>();

admin.use("*", async (c, next) => {
  const token = c.env.ADMIN_TOKEN;
  const given = c.req.header("authorization")?.replace(/^Bearer /, "") ?? "";
  if (!token || !(await sameSecret(token, given))) return c.json({ error: "unauthorized" }, 401);
  await next();
});

/** The daily removed-server check, on demand (optionally one server). */
admin.post("/discord/health", async (c) => {
  const b = (await c.req.json().catch(() => ({}))) as { guildId?: string };
  return c.json(await checkGuilds(c.env, b.guildId ? { guildId: b.guildId } : {}));
});

/** Repairs a server without anyone running a command (missing webhooks, pictures, channels out of place). */
admin.post("/discord/repair", async (c) => {
  const { guildId } = await c.req.json<{ guildId?: string }>().catch(() => ({ guildId: undefined }));
  if (!guildId || !/^\d{5,20}$/.test(guildId)) return c.json({ error: "guildId is required" }, 400);
  await c.env.NOTIFY.send(
    {
      type: "repair",
      guildId,
      userId: "",
      deliveryId: `repair:${guildId}:${Date.now()}`,
      event: "repair",
      repo: "-",
    } satisfies RepairJob,
    { contentType: "json" },
  );
  await audit(c.env.DB, "admin", "repair.queued", guildId);
  return c.json({ queued: true }, 202);
});

/** Sends a server's digests now (for testing): each active schedule becomes due, then goes out like the cron's. */
admin.post("/discord/digests/run", async (c) => {
  const { guildId } = await c.req.json<{ guildId?: string }>().catch(() => ({ guildId: undefined }));
  if (!guildId || !/^\d{5,20}$/.test(guildId)) return c.json({ error: "guildId is required" }, 400);
  const now = Date.now();
  await c.env.DB.prepare("UPDATE discord_digests SET next_at = ? WHERE guild_id = ? AND via != 'off'")
    .bind(now, guildId)
    .run();
  const queued = await queueDueDigests(c.env, now);
  await audit(c.env.DB, "admin", "digests.run", guildId);
  return c.json({ queued }, 202);
});

admin.post("/discord/commands", async (c) => {
  const result = await registerCommands(c.env);
  await audit(c.env.DB, "admin", "commands.register", String(result.names ?? result.status));
  return c.json(result, result.names ? 200 : 502);
});

admin.post("/discord/webhooks", async (c) => {
  const { url } = await c.req.json<{ url?: string }>();
  if (!url || !/^https:\/\/(discord|discordapp)\.com\/api\/webhooks\/\d+\/[\w-]+$/.test(url))
    return c.json({ error: "a Discord webhook URL is required" }, 400);
  const w = await describeWebhook(url);
  if (!w) return c.json({ error: "Discord does not know that webhook" }, 400);
  await ensureGuild(c.env.DB, w.guildId);
  await saveWebhook(c.env.DB, c.env.GITNOTIFY_MASTER_KEY, {
    guildId: w.guildId,
    channelId: w.channelId,
    webhookId: w.id,
    url,
  });
  await audit(c.env.DB, "admin", "webhook.add", `${w.guildId}:${w.channelId}`);
  return c.json({
    guildId: w.guildId,
    channelId: w.channelId,
    webhookId: w.id,
    applicationOwned: Boolean(w.applicationId),
  });
});

admin.post("/discord/routes", async (c) => {
  const b = await c.req.json<{
    guildId?: string;
    channelId?: string;
    kind?: RouteKind;
    repoId?: number;
    fullName?: string;
    ciPath?: string;
    deployPath?: string;
    sites?: Record<string, string>;
    branches?: Record<string, string>;
  }>();
  if (
    !b.guildId ||
    !b.channelId ||
    !b.repoId ||
    !b.fullName ||
    (b.kind !== "activity" && b.kind !== "deploys")
  )
    return c.json(
      { error: "guildId, channelId, kind (activity|deploys), repoId and fullName are required" },
      400,
    );
  if (!(await webhookUrl(c.env.DB, c.env.GITNOTIFY_MASTER_KEY, b.guildId, b.channelId)))
    return c.json({ error: "add that channel's webhook first" }, 400);
  await trackRepo(c.env.DB, {
    repoId: b.repoId,
    fullName: b.fullName,
    ...(b.ciPath ? { ciPath: b.ciPath } : {}),
    ...(b.deployPath ? { deployPath: b.deployPath } : {}),
    ...(b.sites ? { sites: b.sites } : {}),
    ...(b.branches ? { branches: b.branches } : {}),
  });
  await saveRoute(c.env.DB, { guildId: b.guildId, repoId: b.repoId, kind: b.kind, channelId: b.channelId });
  await audit(c.env.DB, "admin", "route.add", `${b.guildId}:${b.repoId}:${b.kind}`);
  return c.json({ ok: true });
});

admin.post("/discord/people", async (c) => {
  const b = await c.req.json<{
    guildId?: string;
    discordUserId?: string;
    githubLogin?: string;
    githubUserId?: number;
  }>();
  if (!b.guildId || !b.discordUserId || !b.githubLogin)
    return c.json({ error: "guildId, discordUserId and githubLogin are required" }, 400);
  await savePerson(c.env.DB, {
    guildId: b.guildId,
    discordUserId: b.discordUserId,
    githubLogin: b.githubLogin,
    ...(b.githubUserId ? { githubUserId: b.githubUserId } : {}),
    notify: "dm",
  });
  await audit(c.env.DB, "admin", "person.add", `${b.guildId}:${b.githubLogin}`);
  return c.json({ ok: true });
});

admin.delete("/discord/messages", async (c) => {
  const b = await c.req.json<{ guildId?: string; channelId?: string; messageId?: string }>();
  if (!b.guildId || !b.channelId || !b.messageId)
    return c.json({ error: "guildId, channelId and messageId are required" }, 400);
  const url = await webhookUrl(c.env.DB, c.env.GITNOTIFY_MASTER_KEY, b.guildId, b.channelId);
  if (!url) return c.json({ error: "no webhook for that channel" }, 400);
  const result = await deleteWebhookMessage(url, b.messageId);
  await c.env.DB.prepare("DELETE FROM discord_messages WHERE channel_id = ? AND message_id = ?")
    .bind(b.channelId, b.messageId)
    .run();
  await audit(c.env.DB, "admin", "message.delete", `${b.guildId}:${b.channelId}:${b.messageId}`);
  return c.json(result);
});

admin.get("/discord/guilds/:guildId", async (c) => {
  const guildId = c.req.param("guildId");
  const { results: routes } = await c.env.DB.prepare(
    "SELECT r.repo_id, s.full_name, r.kind, r.channel_id FROM discord_routes r LEFT JOIN repo_settings s USING (repo_id) WHERE r.guild_id = ?",
  )
    .bind(guildId)
    .all();
  const people = (await peopleIn(c.env.DB, guildId)).map((p) => ({
    github: p.githubLogin,
    discord: p.discordUserId,
    notify: p.notify,
  }));
  return c.json({ guildId, routes, people });
});

/** What /setup built in a server, as Discord sees it now: does @everyone see it, which roles can. Read-only. */
admin.get("/discord/guilds/:guildId/layouts", async (c) => {
  const guildId = c.req.param("guildId");
  const { results } = await c.env.DB.prepare(
    "SELECT repo_id, category_id, activity_channel_id, deploys_channel_id FROM discord_layouts WHERE guild_id = ?",
  )
    .bind(guildId)
    .all<{
      repo_id: number;
      category_id: string;
      activity_channel_id: string | null;
      deploys_channel_id: string | null;
    }>();
  const out = [];
  for (const l of results) {
    const channels = [];
    for (const id of [l.category_id, l.activity_channel_id, l.deploys_channel_id].filter((x): x is string =>
      Boolean(x),
    )) {
      const r = await bot(c.env, "GET", `/channels/${id}`);
      const ow = (r.data?.permission_overwrites ?? []) as {
        id: string;
        type: number;
        allow: string;
        deny: string;
      }[];
      const everyone = ow.find((o) => o.id === guildId);
      channels.push({
        id,
        name: r.data?.name,
        exists: r.ok,
        everyoneCanView: !everyone || (BigInt(everyone.deny) & VIEW_CHANNEL) === 0n,
        rolesThatCanView: ow
          .filter((o) => o.type === 0 && o.id !== guildId && (BigInt(o.allow) & VIEW_CHANNEL) !== 0n)
          .map((o) => o.id),
        botMember: ow.some((o) => o.type === 1 && o.id === c.env.DISCORD_APPLICATION_ID),
      });
    }
    out.push({ repoId: l.repo_id, channels });
  }
  return c.json(out);
});

/**
 * Makes the operator channel's webhook through the bot and returns its URL, for the OPS_WEBHOOK_URL secret. The
 * channel is named in the request, so its id never lands in the repository.
 */
admin.post("/ops/webhook", async (c) => {
  const { channelId } = await c.req.json<{ channelId?: string }>().catch(() => ({ channelId: undefined }));
  if (!channelId || !/^\d{17,20}$/.test(channelId)) return c.json({ error: "channelId required" }, 400);
  const avatar = await botAvatar(c.env);
  const r = await bot(c.env, "POST", `/channels/${channelId}/webhooks`, {
    name: "GitNotify ops",
    ...(avatar ? { avatar } : {}),
  });
  if (!r.ok || typeof r.data?.id !== "string" || typeof r.data?.token !== "string")
    return c.json({ error: "Discord refused the webhook", status: r.status }, 502);
  return c.json({ url: `https://discord.com/api/webhooks/${r.data.id}/${r.data.token}` });
});

/** Sends the operator cards now: pending install notices, then the daily digest (nothing changes). */
admin.post("/ops/preview", async (c) => {
  if (!c.env.OPS_WEBHOOK_URL) return c.json({ error: "OPS_WEBHOOK_URL is not set" }, 400);
  const sent = await notices(c.env);
  await digest(c.env);
  return c.json({ ok: true, notices: sent });
});
