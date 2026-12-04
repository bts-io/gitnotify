import { DurableObject } from "cloudflare:workers";
import { telegramApi } from "./api";
import { deliverToGroup, type TelegramSendResult } from "./deliver";
import { TOPIC_GONE } from "./names";

/** One group's burst folding and retries never hold up another group. */
export const DEBOUNCE_MS = 3000;

export class TelegramGroupDO extends DurableObject<Env> {
  async sync(chatId: number, entity: string, repoId: number): Promise<void> {
    const seq = ((await this.ctx.storage.get<number>("seq")) ?? 0) + 1;
    await this.ctx.storage.put({ chat: chatId, seq, [`p:${entity}`]: { repoId, seq } });
    if ((await this.ctx.storage.getAlarm()) === null)
      await this.ctx.storage.setAlarm(Date.now() + DEBOUNCE_MS);
  }

  async notify(chatId: number, params: Record<string, unknown>): Promise<TelegramSendResult> {
    const now = Date.now();
    const hold = (await this.ctx.storage.get<number>("hold")) ?? 0;
    if (hold > now) return { outcome: "retry", status: 429, after: Math.ceil((hold - now) / 1000) };
    if (!this.env.TELEGRAM_BOT_TOKEN) return { outcome: "drop", status: 0, reason: "no-token" };
    const response = await telegramApi(this.env.TELEGRAM_BOT_TOKEN, "sendMessage", {
      ...params,
      chat_id: chatId,
    });
    if (response.ok) return { outcome: "sent", status: 200 };
    const status = response.error_code ?? 0;
    if (status === 429) {
      const after = response.parameters?.retry_after ?? 30;
      await this.ctx.storage.put("hold", now + after * 1000);
      return { outcome: "retry", status, after };
    }
    if (!response.error_code || status >= 500) return { outcome: "retry", status, after: 30 };
    const reason = TOPIC_GONE.test(response.description ?? "")
      ? "topic-gone"
      : /can't parse entities/i.test(response.description ?? "")
        ? "bad-html"
        : "refused";
    return { outcome: "drop", status, reason };
  }

  override async alarm(): Promise<void> {
    const hold = (await this.ctx.storage.get<number>("hold")) ?? 0;
    if (hold > Date.now()) {
      await this.ctx.storage.setAlarm(hold);
      return;
    }
    const chatId = await this.ctx.storage.get<number>("chat");
    if (!chatId) return;
    const pending = await this.ctx.storage.list<{ repoId: number; seq: number }>({ prefix: "p:" });
    let waitMs = 0;
    for (const [key, mark] of pending) {
      const entity = key.slice(2);
      const log = { msg: "card", entity, chat: chatId };
      try {
        const result = await deliverToGroup(this.env, chatId, entity, mark.repoId, log);
        if (result.outcome === "retry") {
          // The rest of this group would hit the same limit. Resume it after Telegram's wait.
          waitMs = Math.max(1000, Math.ceil((result.after ?? 30) * 1000));
          await this.ctx.storage.put("hold", Date.now() + waitMs);
          break;
        }
      } catch {
        // Exception messages can contain remote content. Keep logs to ids and a fixed outcome.
        console.error({ ...log, outcome: "error" });
        waitMs = 30_000;
        break;
      }
      // Keep a newer mark if another sync arrived while the card was being sent.
      const now = await this.ctx.storage.get<{ seq: number }>(key);
      if (now?.seq === mark.seq) await this.ctx.storage.delete(key);
    }
    const left = await this.ctx.storage.list({ prefix: "p:", limit: 1 });
    if (left.size) await this.ctx.storage.setAlarm(Date.now() + (waitMs || DEBOUNCE_MS));
  }
}
