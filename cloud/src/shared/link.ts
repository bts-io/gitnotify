import type { ProvenRepo } from "./github";

/**
 * One-time links for GitHub sign-in, shared by every chat platform: bound to a platform, a space (Discord server or
 * Slack workspace or Telegram group) and the person who asked, 10 minutes, single use. After sign-in they hold the proven repositories
 * (the GitHub token itself is never stored).
 */
export type Platform = "discord" | "slack" | "telegram";

/** The cookie that binds a browser to its link. One name for every platform: /oauth/github is shared. */
export const LINK_COOKIE = "gn_link";

export type LinkSession = {
  nonce: string;
  platform: Platform;
  /** The Discord guild id, Slack team id or Telegram chat id. */
  spaceId: string;
  /** The Discord, Slack or Telegram user id of the person who ran the command. */
  userId: string;
  expiresAt: number;
  purpose: "connect" | "link";
  githubUserId?: number;
  githubLogin?: string;
  proven?: ProvenRepo[];
};

export async function createLinkSession(
  db: D1Database,
  who: { platform: Platform; spaceId: string; userId: string },
  now = Date.now(),
  purpose: "connect" | "link" = "connect",
): Promise<string> {
  const bytes = crypto.getRandomValues(new Uint8Array(32));
  const nonce = btoa(String.fromCharCode(...bytes))
    .replace(/\+/g, "-")
    .replace(/\//g, "_")
    .replace(/=+$/, "");
  await db
    .prepare(
      "INSERT INTO link_sessions (nonce, platform, space_id, user_id, created_at, expires_at, purpose) VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(nonce, who.platform, who.spaceId, who.userId, now, now + 10 * 60 * 1000, purpose)
    .run();
  return nonce;
}

/** A link session that is still usable (unexpired, unused). */
export async function liveLinkSession(
  db: D1Database,
  nonce: string,
  now = Date.now(),
): Promise<LinkSession | undefined> {
  if (!/^[A-Za-z0-9_-]{43}$/.test(nonce)) return undefined;
  const row = await db
    .prepare("SELECT * FROM link_sessions WHERE nonce = ? AND expires_at > ? AND used_at IS NULL")
    .bind(nonce, now)
    .first<{
      nonce: string;
      platform: Platform;
      space_id: string;
      user_id: string;
      expires_at: number;
      github_user_id: number | null;
      github_login: string | null;
      proven: string | null;
      purpose: string;
    }>();
  if (!row) return undefined;
  return {
    nonce: row.nonce,
    platform: row.platform,
    spaceId: row.space_id,
    userId: row.user_id,
    expiresAt: row.expires_at,
    purpose: row.purpose === "link" ? "link" : "connect",
    ...(row.github_user_id ? { githubUserId: row.github_user_id } : {}),
    ...(row.github_login ? { githubLogin: row.github_login } : {}),
    ...(row.proven ? { proven: JSON.parse(row.proven) as ProvenRepo[] } : {}),
  };
}

export async function proveLinkSession(
  db: D1Database,
  nonce: string,
  gh: { id: number; login: string },
  proven: ProvenRepo[],
) {
  await db
    .prepare(
      "UPDATE link_sessions SET github_user_id = ?, github_login = ?, proven = ? WHERE nonce = ? AND used_at IS NULL",
    )
    .bind(gh.id, gh.login, JSON.stringify(proven), nonce)
    .run();
}

export async function useLinkSession(db: D1Database, nonce: string, now = Date.now()): Promise<boolean> {
  const r = await db
    .prepare("UPDATE link_sessions SET used_at = ? WHERE nonce = ? AND used_at IS NULL")
    .bind(now, nonce)
    .run();
  return r.meta.changes === 1;
}

/** The platform is used only to choose wording, never to grant access. */
export async function linkPlatform(db: D1Database, nonce: string): Promise<Platform | undefined> {
  if (!/^[A-Za-z0-9_-]{43}$/.test(nonce)) return undefined;
  const row = await db
    .prepare("SELECT platform FROM link_sessions WHERE nonce = ?")
    .bind(nonce)
    .first<{ platform: Platform }>();
  return row?.platform;
}
