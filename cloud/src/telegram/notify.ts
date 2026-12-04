import type { Intent } from "../core/types";
import { telegramApi } from "./api";
import type { TelegramMessage } from "./cards";
import type { TelegramSendResult } from "./deliver";
import { renderTelegramIntent } from "./intents";
import { isTelegramUserId, telegramPeopleIn, telegramPersonFor } from "./people";
import { markTelegramRouteForRepair, telegramRoutesForRepo } from "./store";
import { html } from "./text";

type Log = Record<string, unknown>;

/** Only the linked person's stored id becomes a mention. GitHub text stays escaped. */
export function telegramMention(message: TelegramMessage, userId: number, login: string): TelegramMessage {
  return isTelegramUserId(userId)
    ? { ...message, text: `<a href="tg://user?id=${userId}">${html(login, 64)}</a>\n${message.text}` }
    : message;
}

/** Mentions reach each following group. Private messages reach a person once across groups. */
export async function deliverTelegramIntent(env: Env, intent: Intent, log: Log): Promise<TelegramSendResult> {
  const routes = await telegramRoutesForRepo(env.DB, intent.repo.id);
  const chats = [...new Set(routes.map((r) => r.chatId))];
  const dmd = new Set<number>();
  const results: TelegramSendResult[] = [];
  for (const chat of chats) {
    const person = await telegramPersonFor(env.DB, chat, intent.to);
    if (!person || person.notify === "off") continue;
    const user = person.telegramUserId;
    const how = person.notify;
    if (how === "dm") {
      if (dmd.has(user)) continue;
      dmd.add(user);
    }
    const target = how === "dm" ? `telegram-dm:${user}` : `telegram-mention:${chat}:${user}`;
    const entry = { ...log, intent: intent.kind, chat, how };
    if (
      await env.DB.prepare("SELECT 1 FROM sends WHERE delivery_id = ? AND target = ?")
        .bind(intent.key, target)
        .first()
    ) {
      console.log({ ...entry, outcome: "already-sent" });
      continue;
    }
    let result: TelegramSendResult;
    const token = env.TELEGRAM_BOT_TOKEN;
    if (!token) result = { outcome: "drop", status: 0, reason: "no-token" };
    else {
      const people = (await telegramPeopleIn(env.DB, chat)).map((p) => p.githubLogin);
      const body = renderTelegramIntent(intent, { interactive: true, people });
      const params = (message: TelegramMessage) => ({
        text: message.text,
        parse_mode: "HTML",
        link_preview_options: { is_disabled: true },
        ...(message.reply_markup ? { reply_markup: message.reply_markup } : {}),
      });
      if (how === "dm") {
        const response = await telegramApi(token, "sendMessage", { chat_id: user, ...params(body) });
        const status = response.error_code ?? 0;
        result = response.ok
          ? { outcome: "sent", status: 200 }
          : status === 403
            ? { outcome: "drop", status, reason: "dm-blocked" }
            : status === 429
              ? { outcome: "retry", status, after: response.parameters?.retry_after ?? 30 }
              : !response.error_code || status >= 500
                ? { outcome: "retry", status, after: 30 }
                : { outcome: "drop", status, reason: "refused" };
      } else {
        const kind = intent.kind.startsWith("review") ? "activity" : "deploys";
        const route =
          routes.find((r) => r.chatId === chat && r.kind === kind) ?? routes.find((r) => r.chatId === chat);
        if (!route) result = { outcome: "drop", status: 0, reason: "no-route" };
        else {
          result = await env.TELEGRAM_GROUP_DO.get(env.TELEGRAM_GROUP_DO.idFromName(String(chat))).notify(
            chat,
            {
              chat_id: chat,
              ...params(telegramMention(body, user, person.githubLogin)),
              ...(route.threadId !== null ? { message_thread_id: route.threadId } : {}),
            },
          );
          if (result.outcome === "drop" && result.reason === "topic-gone")
            await markTelegramRouteForRepair(env.DB, chat, route.threadId, intent.repo.id, route.kind);
        }
      }
    }
    if (result.outcome === "sent")
      await env.DB.prepare(
        "INSERT INTO sends (delivery_id, target, sent_at) VALUES (?, ?, ?) ON CONFLICT DO NOTHING",
      )
        .bind(intent.key, target, Date.now())
        .run();
    console.log({
      ...entry,
      outcome: result.outcome,
      ...(result.outcome === "drop" ? { reason: result.reason } : {}),
      ...(result.outcome === "retry" ? { after: result.after } : {}),
    });
    results.push(result);
  }
  const retries = results.filter(
    (r): r is Extract<TelegramSendResult, { outcome: "retry" }> => r.outcome === "retry",
  );
  if (retries.length) {
    const after = Math.max(...retries.map((r) => r.after ?? 0));
    return { outcome: "retry", status: retries[0]!.status, ...(after > 0 ? { after } : {}) };
  }
  return results.find((r) => r.outcome === "sent") ?? results[0] ?? { outcome: "sent", status: 0 };
}
