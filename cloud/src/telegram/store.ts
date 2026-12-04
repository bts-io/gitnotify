import { audit } from "../shared/audit";
import type { ProvenRepo } from "../shared/github";
import type { LinkSession } from "../shared/link";
import type { TelegramRouteKind } from "./names";

export type TelegramGroup = {
  chatId: number;
  type: "group" | "supergroup";
  title: string | null;
  isForum: boolean;
  status: "active" | "public" | "removed";
  botStatus: "member" | "administrator" | "restricted" | "left" | "kicked" | "unknown";
  canManageTopics: boolean;
  memberDate: number;
  migratedFrom: number | null;
  addedAt: number | null;
  removedAt: number | null;
  createdAt: number;
  updatedAt: number;
};

type GroupRow = {
  chat_id: number;
  type: TelegramGroup["type"];
  title: string | null;
  is_forum: number;
  status: TelegramGroup["status"];
  bot_status: TelegramGroup["botStatus"];
  can_manage_topics: number;
  member_date: number;
  migrated_from: number | null;
  added_at: number | null;
  removed_at: number | null;
  created_at: number;
  updated_at: number;
};

export type GroupChat = {
  id: number;
  type: TelegramGroup["type"];
  title?: string;
  is_forum?: boolean;
};

type MemberChange = {
  chatId: number;
  type: TelegramGroup["type"];
  title: string | null;
  isForum: boolean;
  public: boolean;
  botStatus: Exclude<TelegramGroup["botStatus"], "unknown">;
  canManageTopics: boolean;
  date: number;
  by: number;
};

export async function groupByChat(db: D1Database, chatId: number): Promise<TelegramGroup | undefined> {
  const row = await db
    .prepare("SELECT * FROM telegram_groups WHERE chat_id = ?")
    .bind(chatId)
    .first<GroupRow>();
  if (!row) return undefined;
  return {
    chatId: row.chat_id,
    type: row.type,
    title: row.title,
    isForum: row.is_forum === 1,
    status: row.status,
    botStatus: row.bot_status,
    canManageTopics: row.can_manage_topics === 1,
    memberDate: row.member_date,
    migratedFrom: row.migrated_from,
    addedAt: row.added_at,
    removedAt: row.removed_at,
    createdAt: row.created_at,
    updatedAt: row.updated_at,
  };
}

export async function applyMemberChange(
  db: D1Database,
  change: MemberChange,
  now = Date.now(),
): Promise<"added" | "updated" | "removed" | "public" | "stale" | "ignored"> {
  const row = await groupByChat(db, change.chatId);
  if (row && change.date < row.memberDate) return "stale";
  const actor = `telegram:${change.by}`;
  const subject = String(change.chatId);
  if (change.botStatus === "left" || change.botStatus === "kicked") {
    if (!row) return "ignored";
    const result = await db
      .prepare(
        `UPDATE telegram_groups SET status = 'removed', removed_at = ?, bot_status = ?,
           can_manage_topics = 0, member_date = ?, updated_at = ?
         WHERE chat_id = ? AND status != 'removed' AND member_date <= ?`,
      )
      .bind(now, change.botStatus, change.date, now, change.chatId, change.date)
      .run();
    if (result.meta.changes) await audit(db, actor, "group.removed", subject, now);
    return "removed";
  }
  const canManageTopics = change.botStatus === "administrator" && change.canManageTopics ? 1 : 0;
  if (change.public) {
    if (row) {
      const result = await db
        .prepare(
          `UPDATE telegram_groups SET status = 'public', removed_at = ?, bot_status = ?,
             can_manage_topics = ?, member_date = ?, updated_at = ? WHERE chat_id = ? AND member_date <= ?`,
        )
        .bind(now, change.botStatus, canManageTopics, change.date, now, change.chatId, change.date)
        .run();
      if (result.meta.changes && row.status !== "public")
        await audit(db, actor, "group.public", subject, now);
    }
    return "public";
  }
  const added = row?.status !== "active";
  const result = await db
    .prepare(
      `INSERT INTO telegram_groups (chat_id, type, title, is_forum, status, bot_status, can_manage_topics,
         member_date, added_at, removed_at, created_at, updated_at)
       VALUES (?, ?, ?, ?, 'active', ?, ?, ?, ?, NULL, ?, ?)
       ON CONFLICT (chat_id) DO UPDATE SET type = excluded.type, title = excluded.title,
         is_forum = excluded.is_forum, status = 'active', bot_status = excluded.bot_status,
         can_manage_topics = excluded.can_manage_topics, member_date = excluded.member_date, removed_at = NULL,
         added_at = CASE WHEN telegram_groups.status != 'active' THEN excluded.added_at ELSE telegram_groups.added_at END,
         updated_at = excluded.updated_at WHERE telegram_groups.member_date <= excluded.member_date`,
    )
    .bind(
      change.chatId,
      change.type,
      change.title,
      change.isForum ? 1 : 0,
      change.botStatus,
      canManageTopics,
      change.date,
      now,
      now,
      now,
    )
    .run();
  if (!result.meta.changes) return "stale";
  if (added) await audit(db, actor, "group.added", subject, now);
  return added ? "added" : "updated";
}

export async function seenByCommand(
  db: D1Database,
  chat: GroupChat,
  date: number,
  now = Date.now(),
): Promise<"active" | "stale"> {
  const row = await groupByChat(db, chat.id);
  if (row && (row.status === "active" ? date < row.memberDate : date <= row.memberDate)) return "stale";
  const result = await db
    .prepare(
      `INSERT INTO telegram_groups (chat_id, type, title, is_forum, status, bot_status, can_manage_topics,
         member_date, added_at, created_at, updated_at)
       VALUES (?, ?, ?, ?, 'active', 'unknown', 0, ?, NULL, ?, ?)
       ON CONFLICT (chat_id) DO UPDATE SET title = excluded.title, is_forum = excluded.is_forum,
         status = 'active', removed_at = NULL, member_date = excluded.member_date, updated_at = excluded.updated_at,
         bot_status = CASE WHEN telegram_groups.bot_status IN ('left', 'kicked') THEN 'unknown' ELSE telegram_groups.bot_status END
       WHERE (telegram_groups.status = 'active' AND telegram_groups.member_date <= excluded.member_date)
          OR (telegram_groups.status != 'active' AND telegram_groups.member_date < excluded.member_date)`,
    )
    .bind(chat.id, chat.type, chat.title ?? null, chat.is_forum ? 1 : 0, date, now, now)
    .run();
  return result.meta.changes ? "active" : "stale";
}

export async function markGroupPublic(db: D1Database, chatId: number, date: number, now = Date.now()) {
  await db
    .prepare(
      `UPDATE telegram_groups SET status = 'public', removed_at = ?, member_date = ?, updated_at = ?
       WHERE chat_id = ? AND status = 'active' AND member_date <= ?`,
    )
    .bind(now, date, now, chatId, date)
    .run();
}

export async function migrateGroup(db: D1Database, fromId: number, toId: number, now = Date.now()) {
  // T2 moves its telegram_* rows in the same batch. Keep the group delete last.
  const results = await db.batch([
    db
      .prepare(
        `INSERT INTO telegram_groups (chat_id, type, title, is_forum, status, bot_status, can_manage_topics,
           member_date, migrated_from, added_at, removed_at, created_at, updated_at)
         SELECT ?, 'supergroup', title, is_forum, status, bot_status, can_manage_topics, member_date,
           ?, added_at, removed_at, created_at, updated_at FROM telegram_groups WHERE chat_id = ?
         ON CONFLICT (chat_id) DO UPDATE SET migrated_from = excluded.migrated_from`,
      )
      .bind(toId, fromId, fromId),
    db.prepare("UPDATE OR IGNORE telegram_group_repos SET chat_id = ? WHERE chat_id = ?").bind(toId, fromId),
    db.prepare("DELETE FROM telegram_group_repos WHERE chat_id = ?").bind(fromId),
    db.prepare("UPDATE OR IGNORE telegram_routes SET chat_id = ? WHERE chat_id = ?").bind(toId, fromId),
    db.prepare("DELETE FROM telegram_routes WHERE chat_id = ?").bind(fromId),
    db.prepare("DELETE FROM telegram_messages WHERE chat_id = ?").bind(fromId),
    db.prepare("UPDATE OR IGNORE telegram_people SET chat_id = ? WHERE chat_id = ?").bind(toId, fromId),
    db.prepare("DELETE FROM telegram_people WHERE chat_id = ?").bind(fromId),
    db.prepare("UPDATE OR IGNORE telegram_digests SET chat_id = ? WHERE chat_id = ?").bind(toId, fromId),
    db.prepare("DELETE FROM telegram_digests WHERE chat_id = ?").bind(fromId),
    db.prepare("UPDATE OR IGNORE telegram_email_relays SET chat_id = ? WHERE chat_id = ?").bind(toId, fromId),
    db.prepare("DELETE FROM telegram_email_relays WHERE chat_id = ?").bind(fromId),
    db.prepare("DELETE FROM telegram_groups WHERE chat_id = ?").bind(fromId),
  ]);
  const deleted = results.at(-1);
  if (deleted?.meta.changes) await audit(db, "telegram", "group.migrated", `${fromId}->${toId}`, now);
}

export async function connectTelegramRepos(
  db: D1Database,
  s: LinkSession,
  repos: ProvenRepo[],
  now = Date.now(),
): Promise<void> {
  const stmts = repos.map((r) =>
    db
      .prepare(`INSERT INTO telegram_group_repos
    (chat_id, repo_id, installation_id, full_name, connected_by_telegram, connected_by_github, created_at)
    VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT (chat_id, repo_id) DO UPDATE SET
      installation_id = excluded.installation_id, full_name = excluded.full_name,
      connected_by_telegram = excluded.connected_by_telegram, connected_by_github = excluded.connected_by_github`)
      .bind(
        Number(s.spaceId),
        r.repoId,
        r.installationId,
        r.fullName,
        Number(s.userId),
        s.githubUserId ?? 0,
        now,
      ),
  );
  if (stmts.length) await db.batch(stmts);
  for (const r of repos) await audit(db, `telegram:${s.userId}`, "repo.connect", `${s.spaceId}:${r.repoId}`);
}

export async function telegramConnectedRepos(
  db: D1Database,
  chatId: number,
): Promise<{ repoId: number; fullName: string; routed: boolean }[]> {
  const { results } = await db
    .prepare(`SELECT g.repo_id, g.full_name,
    (SELECT count(*) FROM telegram_routes r WHERE r.chat_id = g.chat_id AND r.repo_id = g.repo_id AND r.kind IN ('activity', 'deploys')) = 2 AS routed
    FROM telegram_group_repos g WHERE g.chat_id = ? ORDER BY g.full_name`)
    .bind(chatId)
    .all<{ repo_id: number; full_name: string; routed: number }>();
  return results.map((r) => ({ repoId: r.repo_id, fullName: r.full_name, routed: r.routed === 1 }));
}

export type TelegramRoute = {
  chatId: number;
  repoId: number;
  fullName: string;
  kind: TelegramRouteKind;
  threadId: number | null;
  paused: boolean;
  needsRepair: boolean;
};

export async function telegramRoutes(db: D1Database, chatId: number): Promise<TelegramRoute[]> {
  const { results } = await db
    .prepare(`SELECT r.repo_id, g.full_name, r.kind, r.thread_id, r.paused, r.needs_repair
      FROM telegram_routes r JOIN telegram_group_repos g ON g.chat_id = r.chat_id AND g.repo_id = r.repo_id
      WHERE r.chat_id = ? ORDER BY g.full_name, r.kind`)
    .bind(chatId)
    .all<{
      repo_id: number;
      full_name: string;
      kind: TelegramRouteKind;
      thread_id: number | null;
      paused: number;
      needs_repair: number;
    }>();
  return results.map((r) => ({
    chatId,
    repoId: r.repo_id,
    fullName: r.full_name,
    kind: r.kind,
    threadId: r.thread_id,
    paused: r.paused === 1,
    needsRepair: r.needs_repair === 1,
  }));
}

export async function saveTelegramRoute(
  db: D1Database,
  route: {
    chatId: number;
    repoId: number;
    kind: TelegramRouteKind;
    threadId: number | null;
    createdBy: number;
  },
  now = Date.now(),
) {
  await db
    .prepare(`INSERT INTO telegram_routes (chat_id, repo_id, kind, thread_id, created_by, created_at, updated_at)
    VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT (chat_id, repo_id, kind) DO UPDATE SET
      thread_id = excluded.thread_id, updated_at = excluded.updated_at`)
    .bind(route.chatId, route.repoId, route.kind, route.threadId, route.createdBy, now, now)
    .run();
}

export async function refreshBotRights(
  db: D1Database,
  chatId: number,
  botStatus: TelegramGroup["botStatus"],
  canManageTopics: boolean,
  now = Date.now(),
) {
  await db
    .prepare(`UPDATE telegram_groups SET bot_status = ?, can_manage_topics = ?, updated_at = ?
    WHERE chat_id = ? AND status = 'active'`)
    .bind(botStatus, botStatus === "administrator" && canManageTopics ? 1 : 0, now, chatId)
    .run();
}

/** GitHub access changes affect Telegram independently of other platforms. */
export async function applyTelegramAccessChange(
  db: D1Database,
  change: { kind: string; installationId?: number; repoIds?: number[] },
): Promise<number> {
  const ids = [...new Set(change.repoIds ?? [])];
  if (change.kind === "removed" && change.installationId) {
    const connected = await db
      .prepare("SELECT repo_id FROM telegram_group_repos WHERE installation_id = ?")
      .bind(change.installationId)
      .all<{ repo_id: number }>();
    if (!change.repoIds?.length) for (const r of connected.results) ids.push(r.repo_id);
  }
  if (!ids.length) return 0;
  const marks = ids.map(() => "?").join(",");
  if (change.kind === "removed") {
    await db.batch([
      db.prepare(`DELETE FROM telegram_routes WHERE repo_id IN (${marks})`).bind(...ids),
      db.prepare(`DELETE FROM telegram_group_repos WHERE repo_id IN (${marks})`).bind(...ids),
    ]);
  } else if (change.kind === "suspended" || change.kind === "unsuspended") {
    await db
      .prepare(
        `UPDATE telegram_routes SET paused = ? WHERE repo_id IN (${marks})${change.kind === "unsuspended" ? " AND needs_repair = 0" : ""}`,
      )
      .bind(change.kind === "suspended" ? 1 : 0, ...ids)
      .run();
  }
  await audit(db, "github", `access.${change.kind}`, `${change.installationId ?? "?"}:${ids.join(",")}`);
  return ids.length;
}

/** Removed groups and paused routes receive no cards. */
export async function telegramRoutesForRepo(
  db: D1Database,
  repoId: number,
): Promise<Pick<TelegramRoute, "chatId" | "repoId" | "kind" | "threadId">[]> {
  const { results } = await db
    .prepare(`SELECT r.chat_id, r.repo_id, r.kind, r.thread_id FROM telegram_routes r
      JOIN telegram_groups g ON g.chat_id = r.chat_id
      WHERE r.repo_id = ? AND r.paused = 0 AND g.status = 'active'`)
    .bind(repoId)
    .all<{ chat_id: number; repo_id: number; kind: TelegramRouteKind; thread_id: number | null }>();
  return results.map((r) => ({
    chatId: r.chat_id,
    repoId: r.repo_id,
    kind: r.kind,
    threadId: r.thread_id,
  }));
}

export async function telegramMessageFor(
  db: D1Database,
  chatId: number,
  entity: string,
  threadId: number | null,
): Promise<number | undefined> {
  const row = await db
    .prepare("SELECT message_id FROM telegram_messages WHERE chat_id = ? AND entity = ? AND thread_id = ?")
    .bind(chatId, entity, threadId ?? 0)
    .first<{ message_id: number }>();
  return row?.message_id;
}

/** Both a post and a successful edit keep a live card's retention clock current. */
export async function saveTelegramMessage(
  db: D1Database,
  m: { chatId: number; entity: string; threadId: number | null; messageId: number },
  now = Date.now(),
): Promise<void> {
  await db
    .prepare(`INSERT INTO telegram_messages (chat_id, entity, thread_id, message_id, updated_at)
      VALUES (?, ?, ?, ?, ?) ON CONFLICT (chat_id, entity, thread_id) DO UPDATE SET
      message_id = excluded.message_id, updated_at = excluded.updated_at`)
    .bind(m.chatId, m.entity, m.threadId ?? 0, m.messageId, now)
    .run();
}

export async function forgetTelegramMessage(
  db: D1Database,
  chatId: number,
  entity: string,
  threadId: number | null,
): Promise<void> {
  await db
    .prepare("DELETE FROM telegram_messages WHERE chat_id = ? AND entity = ? AND thread_id = ?")
    .bind(chatId, entity, threadId ?? 0)
    .run();
}

export async function markTelegramRouteForRepair(
  db: D1Database,
  chatId: number,
  threadId: number | null,
  repoId: number,
  kind: TelegramRouteKind,
): Promise<void> {
  await db
    .prepare(`UPDATE telegram_routes SET paused = 1, needs_repair = 1, updated_at = ?
      WHERE chat_id = ? AND thread_id IS ? AND repo_id = ? AND kind = ?`)
    .bind(Date.now(), chatId, threadId, repoId, kind)
    .run();
}
