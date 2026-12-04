import { loadEntity } from "../core/store";
import { type TelegramResult, telegramApi } from "./api";
import { TOPIC_GONE } from "./names";
import { telegramPeopleIn } from "./people";
import { renderTelegramPr, renderTelegramRun } from "./render";
import {
  forgetTelegramMessage,
  markTelegramRouteForRepair,
  saveTelegramMessage,
  telegramMessageFor,
  telegramRoutesForRepo,
} from "./store";

/** Latest-state delivery of PR and run cards, scoped to one Telegram group and paced by its Durable Object. */
type Log = Record<string, unknown>;
type Action = "post" | "edit" | "delete";

export type TelegramSendResult =
  | { outcome: "sent"; status: number }
  | { outcome: "retry"; status: number; after?: number }
  | { outcome: "drop"; status: number; reason: string };

export async function deliverToGroup(
  env: Env,
  chatId: number,
  entity: string,
  repoId: number,
  log: Log,
): Promise<TelegramSendResult> {
  const loaded = await loadEntity(env.DB, entity);
  if (!loaded) return { outcome: "sent", status: 0 };
  const state = loaded.state;
  const kind = state.kind === "pr" ? "activity" : "deploys";
  const routes = (await telegramRoutesForRepo(env.DB, repoId)).filter(
    (r) => r.chatId === chatId && r.kind === kind,
  );
  if (!routes.length) return { outcome: "sent", status: 0 };
  const token = env.TELEGRAM_BOT_TOKEN;
  if (!token) {
    console.warn({ ...log, chat: chatId, action: "post", outcome: "drop", reason: "no-token" });
    return { outcome: "drop", status: 0, reason: "no-token" };
  }
  const body =
    state.kind === "pr"
      ? renderTelegramPr(state)
      : renderTelegramRun(state, {
          interactive: true,
          people: (await telegramPeopleIn(env.DB, chatId)).map((p) => p.githubLogin),
        });
  const results: TelegramSendResult[] = [];
  for (const route of routes) {
    const thread = route.threadId ?? 0;
    const finish = (
      result: TelegramSendResult,
      action: Action,
      response?: TelegramResult,
      detail: { reason?: string; outcome?: string } = {},
    ): TelegramSendResult => {
      console.log({
        ...log,
        chat: chatId,
        action,
        outcome: detail.outcome ?? result.outcome,
        ...(response?.error_code !== undefined ? { error: response.error_code } : {}),
        ...(result.outcome === "drop" ? { reason: result.reason } : {}),
        ...(result.outcome === "retry" ? { after: result.after } : {}),
        ...(detail.reason ? { reason: detail.reason } : {}),
      });
      return result;
    };
    const refusal = async (response: TelegramResult, action: Action): Promise<TelegramSendResult> => {
      const description = response.description ?? "";
      const reason =
        action !== "delete" && TOPIC_GONE.test(description)
          ? "topic-gone"
          : /can't parse entities/i.test(description)
            ? "bad-html"
            : "refused";
      if (reason === "topic-gone")
        await markTelegramRouteForRepair(env.DB, chatId, route.threadId, repoId, kind);
      return finish({ outcome: "drop", status: response.error_code ?? 0, reason }, action, response);
    };
    const deliver = async (): Promise<TelegramSendResult> => {
      const existing = await telegramMessageFor(env.DB, chatId, entity, thread);
      if (!body) {
        if (existing === undefined)
          return finish({ outcome: "sent", status: 0 }, "delete", undefined, { outcome: "hidden" });
        const deleted = await telegramApi(token, "deleteMessage", { chat_id: chatId, message_id: existing });
        const retry = retryResult(deleted);
        if (retry) return finish(retry, "delete", deleted);
        if (deleted.ok || /message to delete not found/i.test(deleted.description ?? "")) {
          await forgetTelegramMessage(env.DB, chatId, entity, thread);
          return finish({ outcome: "sent", status: 0 }, "delete", deleted, { outcome: "hidden-removed" });
        }
        return refusal(deleted, "delete");
      }

      const args = {
        chat_id: chatId,
        text: body.text,
        parse_mode: "HTML",
        link_preview_options: { is_disabled: true },
        ...(body.reply_markup ? { reply_markup: body.reply_markup } : {}),
      };
      let reason: string | undefined;
      if (existing !== undefined) {
        const edited = await telegramApi(token, "editMessageText", { ...args, message_id: existing });
        const retry = retryResult(edited);
        if (retry) return finish(retry, "edit", edited);
        if (edited.ok || /message is not modified/i.test(edited.description ?? "")) {
          await saveTelegramMessage(env.DB, { chatId, entity, threadId: thread, messageId: existing });
          return finish({ outcome: "sent", status: 0 }, "edit", edited, {
            ...(!edited.ok ? { reason: "not-modified" } : {}),
          });
        }
        if (!/message to edit not found/i.test(edited.description ?? "")) return refusal(edited, "edit");
        await forgetTelegramMessage(env.DB, chatId, entity, thread);
        reason = "message-gone";
      }

      const posted = await telegramApi<{ message_id: number }>(token, "sendMessage", {
        ...args,
        ...(route.threadId !== null ? { message_thread_id: route.threadId } : {}),
      });
      const retry = retryResult(posted);
      if (retry) return finish(retry, "post", posted);
      if (!posted.ok) return refusal(posted, "post");
      if (typeof posted.result?.message_id !== "number")
        return finish({ outcome: "drop", status: 0, reason: "refused" }, "post", posted);
      await saveTelegramMessage(env.DB, {
        chatId,
        entity,
        threadId: thread,
        messageId: posted.result.message_id,
      });
      return finish({ outcome: "sent", status: 0 }, "post", posted, { reason });
    };
    const result = await deliver();
    results.push(result);
    if (result.outcome === "retry") return fold(results);
  }
  return fold(results);
}

/** A changed entity schedules one latest-state delivery per following group. Returns how many groups. */
export async function telegramFanOut(env: Env, entity: string, repoId: number): Promise<number> {
  const chats = [...new Set((await telegramRoutesForRepo(env.DB, repoId)).map((r) => r.chatId))];
  for (const chat of chats)
    await env.TELEGRAM_GROUP_DO.get(env.TELEGRAM_GROUP_DO.idFromName(String(chat))).sync(
      chat,
      entity,
      repoId,
    );
  return chats.length;
}

/** Retry classification comes before special refusal descriptions for every API call. */
function retryResult(response: TelegramResult): TelegramSendResult | undefined {
  if (response.ok) return undefined;
  const status = response.error_code ?? 0;
  if (status === 429) return { outcome: "retry", status, after: response.parameters?.retry_after ?? 30 };
  if (!response.error_code || status >= 500) return { outcome: "retry", status, after: 30 };
  return undefined;
}

/** Any retry wins, with the longest wait. Otherwise a send wins, then the first drop. */
function fold(results: TelegramSendResult[]): TelegramSendResult {
  const retries = results.filter(
    (r): r is Extract<TelegramSendResult, { outcome: "retry" }> => r.outcome === "retry",
  );
  if (retries.length) {
    const after = Math.max(...retries.map((r) => r.after ?? 0));
    return { outcome: "retry", status: retries[0]!.status, ...(after > 0 ? { after } : {}) };
  }
  return results.find((r) => r.outcome === "sent") ?? results[0] ?? { outcome: "sent", status: 0 };
}
