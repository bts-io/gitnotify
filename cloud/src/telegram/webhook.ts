import type { Context } from "hono";
import { audit } from "../shared/audit";
import { builtInEmail } from "../shared/email";
import { createLinkSession } from "../shared/link";
import { telegramApi } from "./api";
import type { InlineButton } from "./cards";
import {
  ANONYMOUS,
  connectDm,
  DM_BLOCKED,
  DM_FAILED,
  DM_SENT,
  DONE_DM,
  DONE_MENTION,
  DONE_OFF,
  FORGET_ASK,
  help,
  LINK_BLOCKED,
  linkDm,
  NOT_LINKED,
  NOTIFY_ASK,
  NOTIFY_DM_BLOCKED,
  notifyDmConfirm,
  PRIVATE_CHAT,
  REFUSAL,
  START_CONNECT,
  START_LINK,
  START_NOTIFY,
  status,
  UNKNOWN_ROLE,
  unknown,
  WELCOME,
} from "./commands";
import { telegramDigestCommand } from "./digest";
import { mayManageGroup } from "./gate";
import { handleTelegramCallback, type TelegramCallbackQuery } from "./interactions";
import { setTelegramNotify, telegramPeopleIn, telegramPersonByUser } from "./people";
import {
  applyMemberChange,
  groupByChat,
  markGroupPublic,
  migrateGroup,
  seenByCommand,
  telegramConnectedRepos,
  telegramRoutes,
} from "./store";
import { type CommandSource, type ParsedCommand, parseCommand } from "./text";
import { verifyTelegramSecret } from "./verify";

type Chat = {
  id: number;
  type: "private" | "channel" | "group" | "supergroup";
  title?: string;
  username?: string;
  is_forum?: boolean;
};

type ChatMember = {
  status: "member" | "administrator" | "creator" | "restricted" | "left" | "kicked";
  is_member?: boolean;
  can_manage_topics?: boolean;
};

type Message = CommandSource & {
  chat: Chat;
  from?: { id: number };
  sender_chat?: { id: number };
  date: number;
  message_id: number;
  is_topic_message?: boolean;
  message_thread_id?: number;
  migrate_to_chat_id?: number;
  migrate_from_chat_id?: number;
};

type Update = {
  my_chat_member?: {
    chat: Chat;
    from: { id: number };
    date: number;
    old_chat_member: ChatMember;
    new_chat_member: ChatMember;
  };
  message?: Message;
  callback_query?: TelegramCallbackQuery;
  edited_message?: unknown;
};

type ReplyMarkup = { inline_keyboard: InlineButton[][] };

function sendMessage(chatId: number, text: string, message?: Message, markup?: ReplyMarkup) {
  return {
    method: "sendMessage",
    chat_id: chatId,
    text,
    parse_mode: "HTML",
    link_preview_options: { is_disabled: true },
    ...(markup ? { reply_markup: markup } : {}),
    ...(message
      ? {
          reply_parameters: { message_id: message.message_id, allow_sending_without_reply: true },
          ...(message.is_topic_message ? { message_thread_id: message.message_thread_id } : {}),
        }
      : {}),
  };
}

export async function handleTelegramWebhook(c: Context<{ Bindings: Env }>) {
  if (!c.env.TELEGRAM_WEBHOOK_SECRET) return c.json({ error: "not configured" }, 503);
  if (
    !(await verifyTelegramSecret(
      c.env.TELEGRAM_WEBHOOK_SECRET,
      c.req.header("x-telegram-bot-api-secret-token"),
    ))
  ) {
    console.warn({ msg: "telegram", outcome: "bad-secret" });
    return c.json({ error: "invalid secret" }, 401);
  }
  let update: Update;
  try {
    const parsed = JSON.parse(await c.req.text());
    update = parsed && typeof parsed === "object" ? parsed : {};
  } catch {
    return c.json({ error: "invalid JSON" }, 400);
  }
  const kind = update.my_chat_member
    ? "my_chat_member"
    : update.message
      ? "message"
      : update.callback_query
        ? "callback_query"
        : update.edited_message
          ? "edited_message"
          : "unknown";
  let chatId: number | undefined;
  let command: ParsedCommand["name"] | undefined;
  const finish = (
    outcome: string,
    reply?: ReturnType<typeof sendMessage> | NonNullable<Awaited<ReturnType<typeof handleTelegramCallback>>>,
  ) => {
    console.log({ msg: "telegram", update: kind, chat: chatId, command, outcome });
    return reply ? c.json(reply) : c.body(null, 200);
  };

  if (update.my_chat_member) {
    const change = update.my_chat_member;
    const chat = change.chat;
    chatId = chat.id;
    if (chat.type === "private" || chat.type === "channel") return finish("ignored");
    const member = change.new_chat_member;
    const botStatus =
      member.status === "creator"
        ? "administrator"
        : member.status === "restricted" && member.is_member === false
          ? "left"
          : member.status;
    const outcome = await applyMemberChange(c.env.DB, {
      chatId: chat.id,
      type: chat.type,
      title: chat.title ?? null,
      isForum: chat.is_forum === true,
      public: !!chat.username,
      botStatus,
      canManageTopics: member.can_manage_topics === true,
      date: change.date,
      by: change.from.id,
    });
    const wasOut = change.old_chat_member.status === "left" || change.old_chat_member.status === "kicked";
    const isMember =
      botStatus === "member" ||
      botStatus === "administrator" ||
      (botStatus === "restricted" && member.is_member === true);
    if (wasOut && isMember && (outcome === "added" || outcome === "public")) {
      return finish(outcome, sendMessage(chat.id, chat.username ? REFUSAL : WELCOME));
    }
    return finish(outcome);
  }

  if (update.message) {
    const message = update.message;
    const chat = message.chat;
    chatId = chat.id;
    if (message.migrate_to_chat_id !== undefined) {
      await migrateGroup(c.env.DB, chat.id, message.migrate_to_chat_id);
      return finish("migrated");
    }
    if (message.migrate_from_chat_id !== undefined) {
      await migrateGroup(c.env.DB, message.migrate_from_chat_id, chat.id);
      return finish("migrated");
    }
    const parsed = parseCommand(message, c.env.TELEGRAM_BOT_USERNAME);
    if (!parsed || (parsed.name === "unknown" && !parsed.addressed)) return finish("dropped");
    command = parsed.name;
    if (!(await c.env.RL_COMMANDS.limit({ key: `telegram:cmd:${chat.id}` })).success) {
      return finish("rate-limited");
    }
    const answer = (text: string, outcome = "replied", markup?: ReplyMarkup) =>
      finish(outcome, sendMessage(chat.id, text, message, markup));
    if (chat.type === "private") {
      if (command === "start" && parsed.args[0] === "connect") return answer(START_CONNECT);
      if (command === "start" && parsed.args[0] === "link") return answer(START_LINK);
      if (command === "start" && parsed.args[0] === "notify") return answer(START_NOTIFY);
      if (command === "start" && parsed.args[0] === "digest")
        return answer("You're all set. Go back to your group and run /digest again.");
      return answer(command === "start" || command === "help" ? help() : PRIVATE_CHAT);
    }
    if (chat.type === "channel") return finish("dropped");
    if (chat.username) {
      await markGroupPublic(c.env.DB, chat.id, message.date);
      return answer(REFUSAL);
    }
    if ((await seenByCommand(c.env.DB, { ...chat, type: chat.type }, message.date)) === "stale") {
      return finish("stale");
    }
    if (command === "link" || command === "notify" || command === "forget_me") {
      if (message.sender_chat?.id === chat.id) return answer(ANONYMOUS, "anonymous");
      if (!message.from) return answer(UNKNOWN_ROLE, "unknown-role");
      const userId = message.from.id;
      const startButton = (purpose: string): ReplyMarkup => ({
        inline_keyboard: [
          [
            {
              text: "Open GitNotify",
              url: `https://t.me/${c.env.TELEGRAM_BOT_USERNAME}?start=${purpose}`,
            },
          ],
        ],
      });
      if (command === "link") {
        if (!(await c.env.RL_COMMANDS.limit({ key: `telegram:link:${chat.id}:${userId}` })).success)
          return answer("Slow down a little. Try again in a minute.", "rate-limited");
        if (!c.env.GITHUB_APP_CLIENT_ID || !c.env.PUBLIC_URL)
          return answer("GitHub sign-in isn't configured on this GitNotify yet.", "not-configured");
        const nonce = await createLinkSession(
          c.env.DB,
          {
            platform: "telegram",
            spaceId: String(chat.id),
            userId: String(userId),
          },
          Date.now(),
          "link",
        );
        const dm = await telegramApi(c.env.TELEGRAM_BOT_TOKEN, "sendMessage", {
          chat_id: userId,
          text: linkDm(chat.title),
          parse_mode: "HTML",
          link_preview_options: { is_disabled: true },
          reply_markup: {
            inline_keyboard: [
              [{ text: "Sign in with GitHub", url: `${c.env.PUBLIC_URL}/telegram/connect/${nonce}` }],
            ],
          },
        });
        if (dm.ok) {
          await audit(c.env.DB, `telegram:${userId}`, "link.start", String(chat.id));
          return answer(DM_SENT, "link-sent");
        }
        if (dm.error_code === 403) return answer(LINK_BLOCKED, "link-blocked", startButton("link"));
        return answer(DM_FAILED, "dm-failed");
      }
      if (command === "notify") {
        const how = parsed.args[0]?.toLowerCase();
        if (how !== "dm" && how !== "mention" && how !== "off") return answer(NOTIFY_ASK);
        if (!(await telegramPersonByUser(c.env.DB, chat.id, userId))) return answer(NOT_LINKED);
        if (how === "dm") {
          const dm = await telegramApi(c.env.TELEGRAM_BOT_TOKEN, "sendMessage", {
            chat_id: userId,
            text: notifyDmConfirm(chat.title),
            parse_mode: "HTML",
            link_preview_options: { is_disabled: true },
          });
          if (!dm.ok)
            return dm.error_code === 403
              ? answer(NOTIFY_DM_BLOCKED, "notify-blocked", startButton("notify"))
              : answer(DM_FAILED, "dm-failed");
        }
        await setTelegramNotify(c.env.DB, chat.id, userId, how);
        await audit(c.env.DB, `telegram:${userId}`, "person.notify", `${chat.id}:${how}`);
        return answer(how === "dm" ? DONE_DM : how === "off" ? DONE_OFF : DONE_MENTION, "notify-set");
      }
      return answer(FORGET_ASK, "forget-asked", {
        inline_keyboard: [
          [
            { text: "Yes, forget me", callback_data: `forget:yes:${userId}` },
            { text: "Cancel", callback_data: `forget:no:${userId}` },
          ],
        ],
      });
    }
    if (command === "connect" || command === "setup" || command === "repair" || command === "status") {
      if (message.sender_chat?.id === chat.id) return answer(ANONYMOUS, "anonymous");
      if (!message.from) return answer(UNKNOWN_ROLE, "unknown-role");
      const userId = message.from.id;
      if (command !== "status") {
        const bucket = command === "connect" ? "connect" : "setup";
        if (!(await c.env.RL_COMMANDS.limit({ key: `telegram:${bucket}:${chat.id}:${userId}` })).success)
          return answer("Slow down a little. Try again in a minute.", "rate-limited");
      }
      const gate = await mayManageGroup(c.env, chat.id, userId);
      if (gate === "not-allowed") return answer(`/${command} needs a group admin.`, "not-allowed");
      if (gate === "unknown") return answer(UNKNOWN_ROLE, "unknown-role");
      if (command === "status") {
        const group = await groupByChat(c.env.DB, chat.id);
        if (!group) return finish("stale");
        const repos = await telegramConnectedRepos(c.env.DB, chat.id);
        const routes = await telegramRoutes(c.env.DB, chat.id);
        const people = await telegramPeopleIn(c.env.DB, chat.id);
        const team = await c.env.DB.prepare(
          "SELECT thread_id, tz, times FROM telegram_digests WHERE chat_id = ? AND kind = 'team' AND via != 'off'",
        )
          .bind(chat.id)
          .first<{ thread_id: number | null; tz: string; times: string }>();
        const count = await c.env.DB.prepare(
          "SELECT count(*) n FROM telegram_digests WHERE chat_id = ? AND kind = 'person' AND via != 'off'",
        )
          .bind(chat.id)
          .first<{ n: number }>();
        const relay = await c.env.DB.prepare("SELECT status FROM telegram_email_relays WHERE chat_id = ?")
          .bind(chat.id)
          .first<{ status: "pending" | "active" | "paused" }>();
        return answer(
          status(c.env, group, repos, routes, people, userId, {
            ...(team
              ? { team: { threadId: team.thread_id, tz: team.tz, times: JSON.parse(team.times) as string[] } }
              : {}),
            personal: count?.n ?? 0,
            email: builtInEmail(c.env, String(chat.id)) ? "built in" : (relay?.status ?? "off"),
          }),
        );
      }
      if (command === "connect") {
        if (!c.env.GITHUB_APP_CLIENT_ID || !c.env.PUBLIC_URL)
          return answer("GitHub sign-in isn't configured on this GitNotify yet.", "not-configured");
        const nonce = await createLinkSession(c.env.DB, {
          platform: "telegram",
          spaceId: String(chat.id),
          userId: String(userId),
        });
        const dm = await telegramApi(c.env.TELEGRAM_BOT_TOKEN, "sendMessage", {
          chat_id: userId,
          text: connectDm(chat.title),
          parse_mode: "HTML",
          link_preview_options: { is_disabled: true },
          reply_markup: {
            inline_keyboard: [
              [
                {
                  text: "Sign in with GitHub",
                  url: `${c.env.PUBLIC_URL}/telegram/connect/${nonce}`,
                },
              ],
            ],
          },
        });
        if (dm.ok) {
          await audit(c.env.DB, `telegram:${userId}`, "connect.start", String(chat.id));
          return answer(DM_SENT, "dm-sent");
        }
        if (dm.error_code === 403)
          return answer(DM_BLOCKED, "dm-blocked", {
            inline_keyboard: [
              [{ text: "Open GitNotify", url: `https://t.me/${c.env.TELEGRAM_BOT_USERNAME}?start=connect` }],
            ],
          });
        return answer(DM_FAILED, "dm-failed");
      }
      if (command === "setup") {
        const repos = await telegramConnectedRepos(c.env.DB, chat.id);
        if (!repos.length)
          return answer("<b>Nothing to set up</b>\nConnect repositories first with /connect.");
        if (repos.every((r) => r.routed))
          return answer(
            "Every connected repository already has its place. /repair fixes anything missing. /connect adds more repositories.",
          );
        if (repos.length > 50)
          return answer("A group can follow up to 50 repositories. Disconnecting comes later.");
      }
      await c.env.NOTIFY.send({
        type: command === "setup" ? "telegram-setup" : "telegram-repair",
        chatId: chat.id,
        userId,
        messageId: message.message_id,
        threadId: message.is_topic_message ? (message.message_thread_id ?? null) : null,
        deliveryId: `telegram-${command}:${chat.id}`,
        event: `telegram-${command}`,
        repo: "-",
      });
      return answer(
        command === "setup"
          ? "Setting up… GitNotify posts the result here when it's done."
          : "Checking GitNotify's topics…",
        "queued",
      );
    }
    switch (command) {
      case "help":
      case "start":
        return answer(help());
      case "unknown":
        return answer(unknown());
      case "digest": {
        if (message.sender_chat?.id === chat.id) return answer(ANONYMOUS, "anonymous");
        if (!message.from) return answer(UNKNOWN_ROLE, "unknown-role");
        const reply = await telegramDigestCommand(c.env, {
          chatId: chat.id,
          userId: message.from.id,
          threadId: message.is_topic_message ? (message.message_thread_id ?? null) : null,
          title: chat.title ?? null,
          args: parsed.args,
        });
        return answer(
          reply.text,
          reply.reply_markup ? "digest-dm-blocked" : "digest-replied",
          reply.reply_markup,
        );
      }
    }
  }
  if (update.callback_query) {
    chatId = update.callback_query.message?.chat.id;
    const reply = await handleTelegramCallback(c.env, update.callback_query);
    return finish("callback", reply ?? undefined);
  }
  return finish("dropped");
}
