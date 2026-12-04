import { vi } from "vitest";
import { json } from "./helpers";

/** Matches TELEGRAM_BOT_TOKEN in vitest.config.ts. The bot's own user id is the part before the colon. */
export const BOT_TOKEN = "123456789:test-telegram-bot-token";
export const TG_BOT_ID = 123456789;
/** The user Telegram shows as the sender of an anonymous admin's message. */
export const ANONYMOUS_ADMIN_BOT = 1087968824;

export type TgCall = { method: string; token: string; body: Record<string, unknown> };
type Role = "creator" | "administrator" | "member" | "restricted" | "left" | "kicked";

/**
 * A fake Telegram Bot API plus GitHub, behind one fetch spy. Telegram: getChatMember, sendMessage,
 * createForumTopic and editForumTopic, as JSON posts to api.telegram.org/bot<token>/<method>. GitHub: the user
 * administers repo 1 (installation 11) and only reads repo 2, as in slack-fake.ts.
 */
export function fakeTelegram(
  opts: {
    /** getChatMember answers for people. Anyone not listed is a plain member. */
    roles?: Record<number, Role>;
    /** getChatMember fails with this description for everyone but the bot. */
    memberError?: string;
    /** getChatMember for the bot itself. Default: an administrator with can_manage_topics. */
    bot?: { status: Role; canManageTopics?: boolean } | { error: string };
    /** sendMessage to a private chat answers 403, as for a user who never pressed Start. */
    dmBlocked?: boolean;
    /** sendMessage to a private chat fails with a 400 and this description. */
    dmError?: string;
    /** createForumTopic refuses with this description (400). */
    createError?: string;
    /** The Nth createForumTopic (1-based) answers 429 with this retry_after, once. */
    limitCreate?: { nth: number; after: number };
  } = {},
) {
  const calls: TgCall[] = [];
  const github: string[] = [];
  /** Topics by thread id: chat, name, colour, and whether someone deleted it. */
  const topics = new Map<number, { chat: number; name: string; color: number; gone?: boolean }>();
  let nextThread = 1001;
  let nextMessage = 9001;
  let creates = 0;
  let limited = false;
  const refuse = (code: number, description: string) =>
    json(code, { ok: false, error_code: code, description });

  vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
    const url = String(input instanceof Request ? input.url : input);
    const method = init?.method ?? "GET";
    const api = /^https:\/\/api\.telegram\.org\/bot([^/]+)\/([A-Za-z]+)$/.exec(url);
    if (api) {
      const body = JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>;
      const name = api[2]!;
      calls.push({ method: name, token: api[1]!, body });
      if (name === "getChatMember") {
        const userId = Number(body.user_id);
        if (userId === TG_BOT_ID) {
          const bot = opts.bot ?? { status: "administrator", canManageTopics: true };
          if ("error" in bot) return refuse(400, bot.error);
          return json(200, {
            ok: true,
            result: {
              status: bot.status,
              user: { id: TG_BOT_ID, is_bot: true, first_name: "GitNotify" },
              ...(bot.status === "administrator" ? { can_manage_topics: bot.canManageTopics === true } : {}),
            },
          });
        }
        if (opts.memberError) return refuse(400, opts.memberError);
        return json(200, {
          ok: true,
          result: {
            status: opts.roles?.[userId] ?? "member",
            user: { id: userId, is_bot: false, first_name: `User ${userId}` },
          },
        });
      }
      if (name === "sendMessage") {
        if (Number(body.chat_id) > 0) {
          if (opts.dmBlocked) return refuse(403, "Forbidden: bot can't initiate conversation with a user");
          if (opts.dmError) return refuse(400, opts.dmError);
        }
        return json(200, { ok: true, result: { message_id: nextMessage++, chat: { id: body.chat_id } } });
      }
      if (name === "createForumTopic") {
        creates++;
        if (opts.limitCreate && creates === opts.limitCreate.nth && !limited) {
          limited = true;
          return json(429, {
            ok: false,
            error_code: 429,
            description: `Too Many Requests: retry after ${opts.limitCreate.after}`,
            parameters: { retry_after: opts.limitCreate.after },
          });
        }
        if (opts.createError) return refuse(400, opts.createError);
        const thread = nextThread++;
        topics.set(thread, {
          chat: Number(body.chat_id),
          name: String(body.name),
          color: Number(body.icon_color),
        });
        return json(200, {
          ok: true,
          result: { message_thread_id: thread, name: body.name, icon_color: body.icon_color },
        });
      }
      if (name === "editForumTopic") {
        const topic = topics.get(Number(body.message_thread_id));
        if (!topic || topic.gone || topic.chat !== Number(body.chat_id))
          return refuse(400, "Bad Request: TOPIC_ID_INVALID");
        if (body.name === undefined && body.icon_custom_emoji_id === undefined)
          return refuse(400, "Bad Request: TOPIC_NOT_MODIFIED");
        return json(200, { ok: true, result: true });
      }
      return refuse(404, "Not Found: method not found");
    }
    github.push(`${method} ${url}`);
    if (url === "https://github.com/login/oauth/access_token") return json(200, { access_token: "gho_test" });
    if (url.endsWith("/user")) return json(200, { id: 78293294, login: "h1n054ur" });
    if (url.includes("/user/installations?")) return json(200, { installations: [{ id: 11 }] });
    if (url.includes("/user/installations/11/repositories"))
      return json(200, {
        repositories: [
          { id: 1, full_name: "h1n054ur/admin-repo", private: false, permissions: { admin: true } },
          { id: 2, full_name: "someone/read-only", private: true, permissions: { admin: false, pull: true } },
        ],
      });
    if (url.includes("/applications/")) return new Response(null, { status: 204 });
    return json(404, {});
  });

  return {
    calls,
    github,
    topics,
    /** A topic made by an earlier setup. */
    existing(thread: number, chat: number, name: string) {
      topics.set(thread, { chat, name, color: 0x6fb9f0 });
    },
    /** Someone deleted the topic. */
    remove(thread: number) {
      const t = topics.get(thread);
      if (t) t.gone = true;
    },
    methods: () => calls.map((c) => c.method),
    sent: () => calls.filter((c) => c.method === "sendMessage").map((c) => c.body),
  };
}
