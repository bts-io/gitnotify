import { audit } from "../shared/audit";
import { bot } from "./rest";

/**
 * Servers that removed GitNotify. Discord doesn't say so (APPLICATION_DEAUTHORIZED names only a user), so a daily
 * check asks: `GET /guilds/{id}` answering 404 or 403 means the bot is gone. The server is marked removed and its
 * routes paused at once (no more calls, which protects Discord's invalid-request budget); re-adding it within 30 days
 * reactivates it; after 30 days its data is deleted.
 */

const DAY = 24 * 60 * 60 * 1000;

export async function checkGuilds(env: Env, opts: { limit?: number; guildId?: string } = {}) {
  const { results } = await env.DB.prepare(
    `SELECT guild_id FROM discord_guilds WHERE status = 'active' ${opts.guildId ? "AND guild_id = ?" : ""}
     ORDER BY COALESCE(checked_at, 0) LIMIT ?`,
  )
    .bind(...(opts.guildId ? [opts.guildId] : []), opts.limit ?? 40)
    .all<{ guild_id: string }>();
  const removed: string[] = [];
  let checked = 0;
  for (const { guild_id } of results) {
    let r: Awaited<ReturnType<typeof bot>>;
    try {
      r = await bot(env, "GET", `/guilds/${guild_id}`);
    } catch {
      break; // Discord asked us to slow down: the rest wait for the next run.
    }
    checked++;
    if (r.status === 404 || r.status === 403) {
      await markRemoved(env.DB, guild_id);
      removed.push(guild_id);
    } else if (r.ok) {
      await env.DB.prepare("UPDATE discord_guilds SET checked_at = ? WHERE guild_id = ?")
        .bind(Date.now(), guild_id)
        .run();
    }
  }
  console.log({ msg: "health", checked, removed: removed.length });
  return { checked, removed };
}

export async function markRemoved(db: D1Database, guildId: string, now = Date.now()) {
  await db.batch([
    db
      .prepare(
        "UPDATE discord_guilds SET status = 'removed', removed_at = ?, checked_at = ? WHERE guild_id = ?",
      )
      .bind(now, now, guildId),
    db.prepare("UPDATE discord_routes SET paused = 1 WHERE guild_id = ?").bind(guildId),
  ]);
  await audit(db, "health", "guild.removed", guildId);
}

/** Re-added (APPLICATION_AUTHORIZED): routes resume, except those waiting for /gitnotify repair. */
export async function reactivate(db: D1Database, guildId: string): Promise<boolean> {
  const r = await db
    .prepare(
      "UPDATE discord_guilds SET status = 'active', removed_at = NULL WHERE guild_id = ? AND status = 'removed'",
    )
    .bind(guildId)
    .run();
  if (r.meta.changes) {
    await db
      .prepare("UPDATE discord_routes SET paused = 0 WHERE guild_id = ? AND needs_repair = 0")
      .bind(guildId)
      .run();
    await audit(db, "discord", "guild.reactivated", guildId);
  }
  return r.meta.changes > 0;
}

/** Deletes everything about servers removed for more than 30 days. */
export async function purgeRemoved(db: D1Database, now = Date.now()) {
  const { results } = await db
    .prepare("SELECT guild_id FROM discord_guilds WHERE status = 'removed' AND removed_at < ?")
    .bind(now - 30 * DAY)
    .all<{ guild_id: string }>();
  for (const { guild_id } of results) {
    await db.batch([
      ...[
        "discord_routes",
        "discord_webhooks",
        "discord_messages",
        "discord_people",
        "discord_layouts",
        "discord_guild_repos",
        "setup_sessions",
        "discord_digests",
        "discord_email_relays",
        "discord_guilds",
      ].map((t) => db.prepare(`DELETE FROM ${t} WHERE guild_id = ?`).bind(guild_id)),
      db.prepare("DELETE FROM link_sessions WHERE platform = 'discord' AND space_id = ?").bind(guild_id),
    ]);
    await audit(db, "purge", "guild.deleted", guild_id);
  }
  return results.length;
}
