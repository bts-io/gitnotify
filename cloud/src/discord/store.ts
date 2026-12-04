import { audit } from "../shared/audit";
import { open, seal } from "../shared/crypto";
import type { ProvenRepo } from "../shared/github";
import {
  createLinkSession as createSharedLinkSession,
  liveLinkSession as liveSharedLinkSession,
  proveLinkSession as proveSharedLinkSession,
  type LinkSession as SharedLinkSession,
  useLinkSession as useSharedLinkSession,
} from "../shared/link";

/**
 * The Discord integration's state in D1. Everything is scoped by server (`guild_id`); the only cross-server read is
 * "which servers follow this repository", the fan-out point for a changed PR or run.
 */

export type RouteKind = "activity" | "deploys";
export type Route = { guildId: string; repoId: number; kind: RouteKind; channelId: string };
/** How GitNotify reaches a linked person in a server: a DM, a mention in the repository's channel, or not at all. */
export type Notify = "dm" | "mention" | "off";
export type Person = {
  guildId: string;
  discordUserId: string;
  githubLogin: string;
  githubUserId?: number;
  notify: Notify;
};

export async function ensureGuild(db: D1Database, guildId: string, now = Date.now()): Promise<void> {
  await db
    .prepare(
      "INSERT INTO discord_guilds (guild_id, status, created_at) VALUES (?, 'active', ?) ON CONFLICT DO NOTHING",
    )
    .bind(guildId, now)
    .run();
}

/** Every active route that follows a repository, across servers (the fan-out point). Paused routes are skipped. */
export async function routesForRepo(db: D1Database, repoId: number): Promise<Route[]> {
  const { results } = await db
    .prepare(
      "SELECT guild_id, repo_id, kind, channel_id FROM discord_routes WHERE repo_id = ? AND paused = 0",
    )
    .bind(repoId)
    .all<{ guild_id: string; repo_id: number; kind: RouteKind; channel_id: string }>();
  return results.map((r) => ({
    guildId: r.guild_id,
    repoId: r.repo_id,
    kind: r.kind,
    channelId: r.channel_id,
  }));
}

export async function saveRoute(db: D1Database, r: Route, now = Date.now()): Promise<void> {
  await db
    .prepare(
      `INSERT INTO discord_routes (guild_id, repo_id, kind, channel_id, created_at) VALUES (?, ?, ?, ?, ?)
       ON CONFLICT (guild_id, repo_id, kind) DO UPDATE SET channel_id = excluded.channel_id`,
    )
    .bind(r.guildId, r.repoId, r.kind, r.channelId, now)
    .run();
}

export async function saveWebhook(
  db: D1Database,
  masterKey: string | undefined,
  w: { guildId: string; channelId: string; webhookId: string; url: string },
  now = Date.now(),
): Promise<void> {
  const sealed = await seal(masterKey, w.url);
  await db
    .prepare(
      `INSERT INTO discord_webhooks (channel_id, guild_id, webhook_id, url_ciphertext, url_iv, key_version, created_at)
       VALUES (?, ?, ?, ?, ?, ?, ?)
       ON CONFLICT (channel_id) DO UPDATE SET guild_id = excluded.guild_id, webhook_id = excluded.webhook_id,
         url_ciphertext = excluded.url_ciphertext, url_iv = excluded.url_iv, key_version = excluded.key_version`,
    )
    .bind(w.channelId, w.guildId, w.webhookId, sealed.ciphertext, sealed.iv, sealed.version, now)
    .run();
}

/** The channel's webhook URL, decrypted; scoped to its server. */
export async function webhookUrl(
  db: D1Database,
  masterKey: string | undefined,
  guildId: string,
  channelId: string,
): Promise<string | undefined> {
  const row = await db
    .prepare(
      "SELECT url_ciphertext, url_iv, key_version FROM discord_webhooks WHERE channel_id = ? AND guild_id = ?",
    )
    .bind(channelId, guildId)
    .first<{ url_ciphertext: string; url_iv: string; key_version: number }>();
  if (!row) return undefined;
  return open(masterKey, { ciphertext: row.url_ciphertext, iv: row.url_iv, version: row.key_version });
}

export async function messageFor(
  db: D1Database,
  entity: string,
  channelId: string,
): Promise<string | undefined> {
  const row = await db
    .prepare("SELECT message_id FROM discord_messages WHERE entity = ? AND channel_id = ?")
    .bind(entity, channelId)
    .first<{ message_id: string }>();
  return row?.message_id;
}

export async function saveMessage(
  db: D1Database,
  m: { entity: string; channelId: string; guildId: string; messageId: string },
  now = Date.now(),
): Promise<void> {
  await db
    .prepare(
      `INSERT INTO discord_messages (entity, channel_id, guild_id, message_id, updated_at) VALUES (?, ?, ?, ?, ?)
       ON CONFLICT (entity, channel_id) DO UPDATE SET message_id = excluded.message_id, updated_at = excluded.updated_at`,
    )
    .bind(m.entity, m.channelId, m.guildId, m.messageId, now)
    .run();
}

export async function forgetMessage(db: D1Database, entity: string, channelId: string): Promise<void> {
  await db
    .prepare("DELETE FROM discord_messages WHERE entity = ? AND channel_id = ?")
    .bind(entity, channelId)
    .run();
}

type PersonRow = {
  guild_id: string;
  discord_user_id: string;
  github_login: string;
  github_user_id: number | null;
  notify: string;
};
const toPerson = (r: PersonRow): Person => ({
  guildId: r.guild_id,
  discordUserId: r.discord_user_id,
  githubLogin: r.github_login,
  ...(r.github_user_id ? { githubUserId: r.github_user_id } : {}),
  notify: r.notify === "dm" || r.notify === "off" ? r.notify : "mention",
});

export async function peopleIn(db: D1Database, guildId: string): Promise<Person[]> {
  const { results } = await db
    .prepare("SELECT * FROM discord_people WHERE guild_id = ?")
    .bind(guildId)
    .all<PersonRow>();
  return results.map(toPerson);
}

/** A GitHub user linked in this server: by id when known, else by login (case-insensitive). */
export async function personInGuild(
  db: D1Database,
  guildId: string,
  gh: { login: string; id?: number },
): Promise<Person | undefined> {
  const row = await db
    .prepare(
      `SELECT * FROM discord_people WHERE guild_id = ? AND ((? IS NOT NULL AND github_user_id = ?) OR lower(github_login) = lower(?))
       ORDER BY github_user_id IS NULL LIMIT 1`,
    )
    .bind(guildId, gh.id ?? null, gh.id ?? null, gh.login)
    .first<PersonRow>();
  return row ? toPerson(row) : undefined;
}

/** A Discord user linked in this server. */
export async function personByDiscord(
  db: D1Database,
  guildId: string,
  discordUserId: string,
): Promise<Person | undefined> {
  const row = await db
    .prepare("SELECT * FROM discord_people WHERE guild_id = ? AND discord_user_id = ?")
    .bind(guildId, discordUserId)
    .first<PersonRow>();
  return row ? toPerson(row) : undefined;
}

export async function savePerson(db: D1Database, p: Person, now = Date.now()): Promise<void> {
  await db.batch([
    db
      .prepare(`DELETE FROM discord_people WHERE guild_id = ? AND discord_user_id != ?
      AND (lower(github_login) = lower(?) OR (? IS NOT NULL AND github_user_id = ?))`)
      .bind(p.guildId, p.discordUserId, p.githubLogin, p.githubUserId ?? null, p.githubUserId ?? null),
    db
      .prepare(
        `INSERT INTO discord_people (guild_id, discord_user_id, github_login, github_user_id, dm_opt_in, notify, created_at)
       VALUES (?, ?, ?, ?, ?, ?, ?)
       ON CONFLICT (guild_id, discord_user_id) DO UPDATE SET github_login = excluded.github_login,
         github_user_id = excluded.github_user_id, dm_opt_in = excluded.dm_opt_in, notify = excluded.notify`,
      )
      .bind(
        p.guildId,
        p.discordUserId,
        p.githubLogin,
        p.githubUserId ?? null,
        p.notify === "dm" ? 1 : 0,
        p.notify,
        now,
      ),
  ]);
}

/**
 * GitHub access changed (core's AccessChange): removed access deletes the server connections and routes for those
 * repositories; a suspended installation pauses them until it is unsuspended.
 */
export async function applyAccessChange(
  db: D1Database,
  change: { kind: string; installationId?: number; repoIds?: number[] },
): Promise<number> {
  const ids = [...new Set([...(change.repoIds ?? [])])];
  if (change.kind === "removed" && change.installationId) {
    const connected = await db
      .prepare("SELECT repo_id FROM discord_guild_repos WHERE installation_id = ?")
      .bind(change.installationId)
      .all<{ repo_id: number }>();
    // A whole installation removed: everything connected through it goes. Some repositories only: just those.
    if (!change.repoIds?.length) for (const r of connected.results) ids.push(r.repo_id);
  }
  if (!ids.length) return 0;
  const marks = ids.map(() => "?").join(",");
  if (change.kind === "removed") {
    await db.batch([
      db.prepare(`DELETE FROM discord_routes WHERE repo_id IN (${marks})`).bind(...ids),
      db.prepare(`DELETE FROM discord_guild_repos WHERE repo_id IN (${marks})`).bind(...ids),
    ]);
  } else if (change.kind === "suspended" || change.kind === "unsuspended") {
    await db
      .prepare(`UPDATE discord_routes SET paused = ? WHERE repo_id IN (${marks})`)
      .bind(change.kind === "suspended" ? 1 : 0, ...ids)
      .run();
  }
  await audit(db, "github", `access.${change.kind}`, `${change.installationId ?? "?"}:${ids.join(",")}`);
  return ids.length;
}

// ── /github connect ────────────────────────────────────────────────────────────────────────────────────────

export type LinkSession = {
  nonce: string;
  guildId: string;
  discordUserId: string;
  expiresAt: number;
  usedAt?: number;
  purpose: "connect" | "link";
  githubUserId?: number;
  githubLogin?: string;
  proven?: ProvenRepo[];
};

export async function createLinkSession(
  db: D1Database,
  guildId: string,
  discordUserId: string,
  now = Date.now(),
  purpose: "connect" | "link" = "connect",
): Promise<string> {
  return createSharedLinkSession(
    db,
    { platform: "discord", spaceId: guildId, userId: discordUserId },
    now,
    purpose,
  );
}

export async function liveLinkSession(
  db: D1Database,
  nonce: string,
  now = Date.now(),
): Promise<LinkSession | undefined> {
  const session: SharedLinkSession | undefined = await liveSharedLinkSession(db, nonce, now);
  if (session?.platform !== "discord") return undefined;
  const { platform: _platform, spaceId, userId, ...rest } = session;
  return { ...rest, guildId: spaceId, discordUserId: userId };
}

export async function proveLinkSession(
  db: D1Database,
  nonce: string,
  gh: { id: number; login: string },
  proven: ProvenRepo[],
) {
  return proveSharedLinkSession(db, nonce, gh, proven);
}

export async function useLinkSession(db: D1Database, nonce: string, now = Date.now()): Promise<boolean> {
  return useSharedLinkSession(db, nonce, now);
}

export async function connectRepos(
  db: D1Database,
  s: LinkSession,
  repos: ProvenRepo[],
  now = Date.now(),
): Promise<void> {
  const stmts = repos.map((r) =>
    db
      .prepare(
        `INSERT INTO discord_guild_repos (guild_id, repo_id, installation_id, full_name, connected_by_discord, connected_by_github, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT (guild_id, repo_id) DO UPDATE SET installation_id = excluded.installation_id, full_name = excluded.full_name,
           connected_by_discord = excluded.connected_by_discord, connected_by_github = excluded.connected_by_github`,
      )
      .bind(s.guildId, r.repoId, r.installationId, r.fullName, s.discordUserId, s.githubUserId ?? 0, now),
  );
  if (stmts.length) await db.batch(stmts);
  for (const r of repos)
    await audit(db, `discord:${s.discordUserId}`, "repo.connect", `${s.guildId}:${r.repoId}`);
}

export async function connectedRepos(
  db: D1Database,
  guildId: string,
): Promise<{ repoId: number; fullName: string; routed: boolean }[]> {
  const { results } = await db
    .prepare(
      `SELECT g.repo_id, g.full_name, EXISTS (SELECT 1 FROM discord_routes r WHERE r.guild_id = g.guild_id AND r.repo_id = g.repo_id) AS routed
       FROM discord_guild_repos g WHERE g.guild_id = ? ORDER BY g.full_name`,
    )
    .bind(guildId)
    .all<{ repo_id: number; full_name: string; routed: number }>();
  return results.map((r) => ({ repoId: r.repo_id, fullName: r.full_name, routed: r.routed === 1 }));
}

export async function setNotify(
  db: D1Database,
  guildId: string,
  discordUserId: string,
  notify: Notify,
): Promise<boolean> {
  const r = await db
    .prepare("UPDATE discord_people SET notify = ?, dm_opt_in = ? WHERE guild_id = ? AND discord_user_id = ?")
    .bind(notify, notify === "dm" ? 1 : 0, guildId, discordUserId)
    .run();
  return r.meta.changes === 1;
}

/** Removes a GitHub user's links in every server (they revoked GitNotify on GitHub). */
export async function removeGithubUser(db: D1Database, githubUserId: number, login: string): Promise<number> {
  const r = await db
    .prepare(
      "DELETE FROM discord_people WHERE github_user_id = ? OR (github_user_id IS NULL AND lower(github_login) = lower(?))",
    )
    .bind(githubUserId, login)
    .run();
  await audit(db, "github", "person.revoked", String(githubUserId));
  return r.meta.changes;
}
