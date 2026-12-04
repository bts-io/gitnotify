export const SELF_REVOKE_WINDOW_MS = 120_000;

/** Best effort: a failed marker must never prevent one-use token cleanup. */
export async function noteSelfRevoke(db: D1Database, githubUserId: number, now = Date.now()): Promise<void> {
  try {
    await db.batch([
      db.prepare("DELETE FROM self_revokes WHERE at < ?").bind(now - SELF_REVOKE_WINDOW_MS),
      db
        .prepare(
          "INSERT INTO self_revokes (github_user_id, at) VALUES (?, ?) ON CONFLICT (github_user_id) DO UPDATE SET at = excluded.at",
        )
        .bind(githubUserId, now),
    ]);
  } catch {
    console.warn({ msg: "self-revoke", outcome: "note-failed" });
  }
}

export async function isSelfRevoke(db: D1Database, githubUserId: number, now = Date.now()): Promise<boolean> {
  const row = await db
    .prepare("SELECT at FROM self_revokes WHERE github_user_id = ?")
    .bind(githubUserId)
    .first<{ at: number }>();
  return row !== null && now - row.at <= SELF_REVOKE_WINDOW_MS;
}
