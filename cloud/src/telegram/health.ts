import { audit } from "../shared/audit";

const DAY = 24 * 60 * 60 * 1000;

/**
 * Groups that removed GitNotify or turned public. They stay paused for 30 days, then the daily trigger deletes
 * everything about them. Returns how many groups were deleted.
 */
export async function purgeRemovedGroups(db: D1Database, now = Date.now()): Promise<number> {
  const { results } = await db
    .prepare("SELECT chat_id FROM telegram_groups WHERE status IN ('removed', 'public') AND removed_at < ?")
    .bind(now - 30 * DAY)
    .all<{ chat_id: number }>();
  for (const { chat_id } of results) {
    await db.batch([
      db.prepare("DELETE FROM telegram_routes WHERE chat_id = ?").bind(chat_id),
      db.prepare("DELETE FROM telegram_group_repos WHERE chat_id = ?").bind(chat_id),
      db
        .prepare("DELETE FROM link_sessions WHERE platform = 'telegram' AND space_id = ?")
        .bind(String(chat_id)),
      db.prepare("DELETE FROM telegram_messages WHERE chat_id = ?").bind(chat_id),
      db.prepare("DELETE FROM telegram_people WHERE chat_id = ?").bind(chat_id),
      db.prepare("DELETE FROM telegram_digests WHERE chat_id = ?").bind(chat_id),
      db.prepare("DELETE FROM telegram_email_relays WHERE chat_id = ?").bind(chat_id),
      db.prepare("DELETE FROM telegram_groups WHERE chat_id = ?").bind(chat_id),
    ]);
    await audit(db, "purge", "group.deleted", String(chat_id), now);
  }
  return results.length;
}
