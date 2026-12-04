import { Hono } from "hono";
import { audit } from "../shared/audit";
import { telegramApi } from "./api";
import { queueDueTelegramDigests } from "./digest";
import { type Command, LIVE_COMMANDS } from "./text";

/** Mounted after the existing /admin bearer middleware. */
export const telegramAdmin = new Hono<{ Bindings: Env }>();

const DESCRIPTIONS: Partial<Record<Command, string>> = {
  connect: "Connect GitHub repositories you administer",
  setup: "A topic per repository, or this group",
  repair: "Recreate missing topics",
  link: "Link your GitHub account in this group",
  notify: "Mention, private message or off",
  digest: "Team digest here, or yours privately",
  forget_me: "Remove your link and notification records here",
  help: "What GitNotify does and its commands",
  status: "What GitNotify follows in this group",
};

telegramAdmin.post("/telegram/webhook", async (c) => {
  const { TELEGRAM_BOT_TOKEN: token, TELEGRAM_WEBHOOK_SECRET: secret, PUBLIC_URL: publicUrl } = c.env;
  if (!token || !secret || !publicUrl) return c.json({ error: "not configured" }, 503);
  const webhook = await telegramApi(token, "setWebhook", {
    url: `${publicUrl}/telegram/webhook`,
    secret_token: secret,
    allowed_updates: ["message", "callback_query", "my_chat_member"],
  });
  if (!webhook.ok) {
    return c.json({ error: "setWebhook failed", description: webhook.description }, 502);
  }
  const commands = await telegramApi(token, "setMyCommands", {
    commands: LIVE_COMMANDS.map((command) => ({ command, description: DESCRIPTIONS[command] })),
  });
  if (!commands.ok) {
    return c.json({ error: "setMyCommands failed", description: commands.description }, 502);
  }
  await audit(c.env.DB, "admin", "telegram.webhook.set", publicUrl);
  return c.json({ webhook: true, commands: LIVE_COMMANDS.length });
});

type WebhookInfo = {
  url: string;
  pending_update_count: number;
  last_error_date?: number;
  last_error_message?: string;
  allowed_updates?: string[];
};

telegramAdmin.get("/telegram/webhook", async (c) => {
  const token = c.env.TELEGRAM_BOT_TOKEN;
  if (!token) return c.json({ error: "not configured" }, 503);
  const info = await telegramApi<WebhookInfo>(token, "getWebhookInfo");
  if (!info.ok) return c.json({ error: "getWebhookInfo failed", description: info.description }, 502);
  const result = info.result;
  return c.json({
    url: result?.url,
    pending_update_count: result?.pending_update_count,
    last_error_date: result?.last_error_date,
    last_error_message: result?.last_error_message,
    allowed_updates: result?.allowed_updates,
  });
});

telegramAdmin.post("/telegram/digests/run", async (c) => {
  const body = await c.req.json<{ chatId?: unknown }>().catch(() => ({}) as { chatId?: unknown });
  const chatId = body?.chatId;
  if (typeof chatId !== "number" || !Number.isSafeInteger(chatId) || chatId >= 0)
    return c.json({ error: "chatId is required" }, 400);
  const now = Date.now();
  await c.env.DB.prepare("UPDATE telegram_digests SET next_at = ? WHERE chat_id = ? AND via != 'off'")
    .bind(now, chatId)
    .run();
  const queued = await queueDueTelegramDigests(c.env, now);
  await audit(c.env.DB, "admin", "digests.run", String(chatId));
  return c.json({ queued }, 202);
});
