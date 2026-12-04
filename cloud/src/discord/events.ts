import type { Context } from "hono";
import { audit } from "../shared/audit";
import { reactivate } from "./health";
import type { RepairJob } from "./setup";
import { verifyInteraction } from "./verify";

/**
 * Discord's Webhook Events (application events over HTTP, signed like interactions). GitNotify listens for
 * APPLICATION_AUTHORIZED to learn that a server installed it. APPLICATION_DEAUTHORIZED names only a user, not a
 * server, so a removed bot is still noticed lazily from Discord's errors. Discord expects 204 within 3 seconds.
 */

const PING = 0;
const EVENT = 1;
const GUILD_INSTALL = 0;

type WebhookEvent = {
  type: number;
  event?: {
    type?: string;
    data?: {
      integration_type?: number;
      scopes?: string[];
      user?: { id?: string };
      guild?: { id?: string };
    };
  };
};

export async function handleEvents(c: Context<{ Bindings: Env }>) {
  const publicKey = c.env.DISCORD_PUBLIC_KEY;
  if (!publicKey) return c.json({ error: "not configured" }, 503);
  const raw = await c.req.arrayBuffer();
  const ok = await verifyInteraction(
    publicKey,
    c.req.header("x-signature-ed25519"),
    c.req.header("x-signature-timestamp"),
    raw,
  );
  if (!ok) {
    console.warn({ msg: "discord-event", outcome: "bad-signature" });
    return c.json({ error: "invalid request signature" }, 401);
  }
  let body: WebhookEvent;
  try {
    body = JSON.parse(new TextDecoder().decode(raw)) as WebhookEvent;
  } catch {
    return c.json({ error: "invalid JSON" }, 400);
  }
  if (body.type === PING) return c.body(null, 204);
  if (body.type !== EVENT) return c.body(null, 204);

  const kind = body.event?.type;
  const data = body.event?.data;
  if (kind === "APPLICATION_AUTHORIZED" && data?.integration_type === GUILD_INSTALL && data.guild?.id) {
    // Before the upsert below marks it active: a server re-adding GitNotify gets its paused routes back.
    const back = await reactivate(c.env.DB, data.guild.id);
    const now = Date.now();
    await c.env.DB.prepare(
      `INSERT INTO discord_guilds (guild_id, status, created_at, installed_by, installed_at, scopes, removed_at)
       VALUES (?, 'active', ?, ?, ?, ?, NULL)
       ON CONFLICT (guild_id) DO UPDATE SET status = 'active', installed_by = excluded.installed_by,
         installed_at = excluded.installed_at, scopes = excluded.scopes, removed_at = NULL`,
    )
      .bind(data.guild.id, now, data.user?.id ?? null, now, (data.scopes ?? []).join(" "))
      .run();
    await audit(c.env.DB, `discord:${data.user?.id ?? "?"}`, "guild.installed", data.guild.id);
    // Removing the bot deletes the webhooks it made, so a returning server is repaired straight away.
    if (back)
      await c.env.NOTIFY.send(
        {
          type: "repair",
          guildId: data.guild.id,
          userId: data.user?.id ?? "",
          deliveryId: `repair:${data.guild.id}:${now}`,
          event: "repair",
          repo: "-",
        } satisfies RepairJob,
        { contentType: "json" },
      );
    console.log({ msg: "discord-event", event: kind, guild: data.guild.id, outcome: "installed" });
  } else {
    console.log({ msg: "discord-event", event: kind ?? "?", outcome: "noted" });
  }
  return c.body(null, 204);
}
