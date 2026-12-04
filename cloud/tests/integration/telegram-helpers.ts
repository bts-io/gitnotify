import { createExecutionContext, env, waitOnExecutionContext } from "cloudflare:test";
import worker from "../../src/index";

/** Matches TELEGRAM_WEBHOOK_SECRET in vitest.config.ts. */
export const SECRET = "test-telegram-webhook-secret";
/** Matches TELEGRAM_BOT_USERNAME in vitest.config.ts. */
export const BOT_USERNAME = "gitnotify_app_bot";
export const BOT_ID = 7000000001;
export const HANI = 5000000001;
export const OTHER = 5000000002;

const bot = { id: BOT_ID, is_bot: true, first_name: "GitNotify", username: BOT_USERNAME };
const user = (id: number) => ({ id, is_bot: false, first_name: `User ${id}` });
let nextUpdate = 1;
let nextMessage = 1;

export type ChatOpts = {
  type?: "group" | "supergroup" | "private" | "channel";
  title?: string;
  username?: string;
  isForum?: boolean;
};

/** A Telegram Chat object. Supergroup ids look like -100…, basic groups are small negatives. */
export function chat(id: number, o: ChatOpts = {}) {
  const type = o.type ?? "supergroup";
  return {
    id,
    type,
    ...(type === "private" ? { first_name: "Someone" } : { title: o.title ?? "Test group" }),
    ...(o.username ? { username: o.username } : {}),
    ...(o.isForum ? { is_forum: true } : {}),
  };
}

export type BotStatus = "member" | "administrator" | "left" | "kicked" | "restricted";

/** The bot's ChatMember in a given status. Administrators get the rights Telegram always sends. */
export function botMember(status: BotStatus, o: { canManageTopics?: boolean } = {}) {
  if (status === "administrator")
    return {
      status,
      user: bot,
      can_be_edited: false,
      is_anonymous: false,
      can_manage_chat: true,
      can_delete_messages: true,
      can_manage_video_chats: false,
      can_restrict_members: false,
      can_promote_members: false,
      can_change_info: false,
      can_invite_users: true,
      can_post_stories: false,
      can_edit_stories: false,
      can_delete_stories: false,
      can_pin_messages: true,
      can_manage_topics: o.canManageTopics ?? false,
    };
  if (status === "restricted")
    return { status, user: bot, is_member: true, can_send_messages: false, until_date: 0 };
  if (status === "kicked") return { status, user: bot, until_date: 0 };
  return { status, user: bot };
}

/** A my_chat_member update: the bot's status in `c` changed from `from` to `to`, done by `by` at `date`. */
export function memberUpdate(
  c: ReturnType<typeof chat>,
  from: ReturnType<typeof botMember>,
  to: ReturnType<typeof botMember>,
  o: { by?: number; date?: number } = {},
) {
  return {
    update_id: nextUpdate++,
    my_chat_member: {
      chat: c,
      from: user(o.by ?? HANI),
      date: o.date ?? Math.floor(Date.now() / 1000),
      old_chat_member: from,
      new_chat_member: to,
    },
  };
}

/** A message update. A text starting with `/` carries a bot_command entity at offset 0, as Telegram sends it. */
export function messageUpdate(
  c: ReturnType<typeof chat>,
  text: string | undefined,
  o: { by?: number; date?: number; thread?: number; extra?: Record<string, unknown> } = {},
) {
  const first = text?.split(/\s/)[0] ?? "";
  return {
    update_id: nextUpdate++,
    message: {
      message_id: nextMessage++,
      from: user(o.by ?? HANI),
      chat: c,
      date: o.date ?? Math.floor(Date.now() / 1000),
      ...(o.thread ? { message_thread_id: o.thread, is_topic_message: true } : {}),
      ...(text === undefined ? {} : { text }),
      ...(text?.startsWith("/")
        ? { entities: [{ type: "bot_command", offset: 0, length: first.length }] }
        : {}),
      ...o.extra,
    },
  };
}

/** POSTs an update to the webhook with Telegram's secret header, unless told otherwise. */
export async function tgPost(update: unknown, o: { secret?: string | null; raw?: string; env?: Env } = {}) {
  const headers = new Headers({ "content-type": "application/json" });
  const secret = o.secret === undefined ? SECRET : o.secret;
  if (secret !== null) headers.set("x-telegram-bot-api-secret-token", secret);
  const ctx = createExecutionContext();
  const res = await worker.fetch(
    new Request("https://notify.test/telegram/webhook", {
      method: "POST",
      headers,
      body: o.raw ?? JSON.stringify(update),
    }) as never,
    o.env ?? env,
    ctx,
  );
  await waitOnExecutionContext(ctx);
  return res;
}

/** The webhook's reply: a Bot API method in the response body, or null for an empty 200. */
export async function replyOf(res: Response): Promise<Record<string, unknown> | null> {
  const text = await res.text();
  return text ? (JSON.parse(text) as Record<string, unknown>) : null;
}

export type GroupRow = {
  chat_id: number;
  type: string;
  title: string | null;
  is_forum: number;
  status: string;
  bot_status: string;
  can_manage_topics: number;
  member_date: number;
  migrated_from: number | null;
  added_at: number | null;
  removed_at: number | null;
  created_at: number;
  updated_at: number;
};

export const group = (chatId: number) =>
  env.DB.prepare("SELECT * FROM telegram_groups WHERE chat_id = ?").bind(chatId).first<GroupRow>();

export const groupCount = async (chatId: number) =>
  (
    await env.DB.prepare("SELECT count(*) n FROM telegram_groups WHERE chat_id = ?")
      .bind(chatId)
      .first<{ n: number }>()
  )?.n ?? 0;

export const audits = async (action: string, subject: string) =>
  (
    await env.DB.prepare("SELECT count(*) n FROM audit WHERE action = ? AND subject = ?")
      .bind(action, subject)
      .first<{ n: number }>()
  )?.n ?? 0;

/** A recorded group, as the builder's store would leave it. */
export async function seedGroup(chatId: number, o: Partial<Omit<GroupRow, "chat_id">> = {}) {
  const now = Date.now();
  await env.DB.prepare(
    `INSERT OR REPLACE INTO telegram_groups (chat_id, type, title, is_forum, status, bot_status, can_manage_topics,
       member_date, migrated_from, added_at, removed_at, created_at, updated_at)
     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
  )
    .bind(
      chatId,
      o.type ?? "supergroup",
      o.title ?? "Test group",
      o.is_forum ?? 0,
      o.status ?? "active",
      o.bot_status ?? "member",
      o.can_manage_topics ?? 0,
      o.member_date ?? 0,
      o.migrated_from ?? null,
      o.added_at ?? now,
      o.removed_at ?? null,
      o.created_at ?? now,
      o.updated_at ?? now,
    )
    .run();
}
