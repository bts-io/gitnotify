import { audit } from "../shared/audit";

export type TelegramNotify = "dm" | "mention" | "off";
export type TelegramPerson = {
  chatId: number;
  telegramUserId: number;
  githubLogin: string;
  githubUserId?: number;
  notify: TelegramNotify;
};
/** Only stored positive safe integer ids may become Telegram mention links. */
export function isTelegramUserId(id: unknown): id is number {
  return typeof id === "number" && Number.isSafeInteger(id) && id > 0;
}

type PersonRow = {
  chat_id: number;
  telegram_user_id: number;
  github_login: string;
  github_user_id: number | null;
  notify: string;
};
const toPerson = (r: PersonRow): TelegramPerson => ({
  chatId: r.chat_id,
  telegramUserId: r.telegram_user_id,
  githubLogin: r.github_login,
  ...(r.github_user_id ? { githubUserId: r.github_user_id } : {}),
  notify: r.notify === "dm" || r.notify === "off" ? r.notify : "mention",
});

export async function saveTelegramPerson(db: D1Database, p: TelegramPerson, now = Date.now()): Promise<void> {
  await db.batch([
    db
      .prepare(`DELETE FROM telegram_people WHERE chat_id = ? AND telegram_user_id != ?
      AND (lower(github_login) = lower(?) OR (? IS NOT NULL AND github_user_id = ?))`)
      .bind(p.chatId, p.telegramUserId, p.githubLogin, p.githubUserId ?? null, p.githubUserId ?? null),
    db
      .prepare(`INSERT INTO telegram_people (chat_id, telegram_user_id, github_login, github_user_id, notify, created_at)
      VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (chat_id, telegram_user_id) DO UPDATE SET
      github_login = excluded.github_login, github_user_id = excluded.github_user_id, notify = excluded.notify`)
      .bind(p.chatId, p.telegramUserId, p.githubLogin, p.githubUserId ?? null, p.notify, now),
  ]);
}

export async function telegramPersonByUser(
  db: D1Database,
  chatId: number,
  telegramUserId: number,
): Promise<TelegramPerson | undefined> {
  const row = await db
    .prepare("SELECT * FROM telegram_people WHERE chat_id = ? AND telegram_user_id = ?")
    .bind(chatId, telegramUserId)
    .first<PersonRow>();
  return row ? toPerson(row) : undefined;
}

export async function telegramPersonFor(
  db: D1Database,
  chatId: number,
  gh: { login: string; id?: number },
): Promise<TelegramPerson | undefined> {
  const row = await db
    .prepare(`SELECT * FROM telegram_people WHERE chat_id = ? AND
    ((? IS NOT NULL AND github_user_id = ?) OR lower(github_login) = lower(?))
    ORDER BY github_user_id IS NULL LIMIT 1`)
    .bind(chatId, gh.id ?? null, gh.id ?? null, gh.login)
    .first<PersonRow>();
  return row ? toPerson(row) : undefined;
}

export async function telegramPeopleIn(db: D1Database, chatId: number): Promise<TelegramPerson[]> {
  const { results } = await db
    .prepare("SELECT * FROM telegram_people WHERE chat_id = ?")
    .bind(chatId)
    .all<PersonRow>();
  return results.map(toPerson);
}

export async function setTelegramNotify(
  db: D1Database,
  chatId: number,
  telegramUserId: number,
  notify: TelegramNotify,
): Promise<boolean> {
  const r = await db
    .prepare("UPDATE telegram_people SET notify = ? WHERE chat_id = ? AND telegram_user_id = ?")
    .bind(notify, chatId, telegramUserId)
    .run();
  return r.meta.changes === 1;
}

export async function forgetTelegramPerson(
  db: D1Database,
  chatId: number,
  telegramUserId: number,
): Promise<{ linked: number; records: number }> {
  const [linked, ...records] = await db.batch([
    db
      .prepare("DELETE FROM telegram_people WHERE chat_id = ? AND telegram_user_id = ?")
      .bind(chatId, telegramUserId),
    db
      .prepare("DELETE FROM sends WHERE target IN (?, ?, ?, ?)")
      .bind(
        `telegram-dm:${telegramUserId}`,
        `telegram-mention:${chatId}:${telegramUserId}`,
        `telegram-dm:${chatId}:${telegramUserId}`,
        `telegram-email:${chatId}:${telegramUserId}`,
      ),
    db
      .prepare("DELETE FROM telegram_digests WHERE chat_id = ? AND kind = 'person' AND telegram_user_id = ?")
      .bind(chatId, telegramUserId),
  ]);
  await audit(db, `telegram:${telegramUserId}`, "person.forget", String(chatId));
  return { linked: linked!.meta.changes, records: records.reduce((n, r) => n + r.meta.changes, 0) };
}

export async function removeTelegramGithubUser(
  db: D1Database,
  githubUserId: number,
  login: string,
): Promise<number> {
  const match = "github_user_id = ? OR (github_user_id IS NULL AND lower(github_login) = lower(?))";
  const results = await db.batch([
    db
      .prepare(`DELETE FROM telegram_digests WHERE kind = 'person' AND (chat_id, telegram_user_id) IN
      (SELECT chat_id, telegram_user_id FROM telegram_people WHERE ${match})`)
      .bind(githubUserId, login),
    db.prepare(`DELETE FROM telegram_people WHERE ${match}`).bind(githubUserId, login),
  ]);
  return results.at(-1)!.meta.changes;
}
