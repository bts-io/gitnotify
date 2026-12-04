import { createExecutionContext, env, waitOnExecutionContext } from "cloudflare:test";
import { afterEach, describe, expect, it, vi } from "vitest";
import worker from "../../src/index";
import { LIVE_COMMANDS } from "../../src/telegram/text";
import { json } from "./helpers";
import { logged } from "./slack-helpers";

const API = `https://api.telegram.org/bot${env.TELEGRAM_BOT_TOKEN}/`;
type TgCall = { method: string; body: Record<string, unknown> };

/** A fake Bot API behind one fetch spy. `refuse` makes that method answer ok:false. */
function fakeTelegram(o: { refuse?: string; info?: Record<string, unknown> } = {}) {
  const calls: TgCall[] = [];
  vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
    const url = String(input instanceof Request ? input.url : input);
    if (!url.startsWith(API))
      throw new Error(`unexpected fetch ${url.replace(env.TELEGRAM_BOT_TOKEN, "<token>")}`);
    const method = url.slice(API.length);
    const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : {};
    calls.push({ method, body });
    if (o.refuse === method)
      return json(400, { ok: false, error_code: 400, description: "Bad Request: bad webhook" });
    if (method === "getWebhookInfo")
      return json(200, {
        ok: true,
        result: o.info ?? {
          url: `${env.PUBLIC_URL}/telegram/webhook`,
          has_custom_certificate: false,
          pending_update_count: 2,
          last_error_date: 1700000000,
          last_error_message: "Wrong response from the webhook: 401 Unauthorized",
          max_connections: 40,
          allowed_updates: ["message", "callback_query", "my_chat_member"],
        },
      });
    return json(200, { ok: true, result: true });
  });
  return calls;
}

async function call(method: "GET" | "POST", token = "test-admin-token", e: Env = env) {
  const ctx = createExecutionContext();
  const res = await worker.fetch(
    new Request("https://notify.test/admin/telegram/webhook", {
      method,
      headers: { authorization: `Bearer ${token}`, "content-type": "application/json" },
      ...(method === "POST" ? { body: "{}" } : {}),
    }) as never,
    e,
    ctx,
  );
  await waitOnExecutionContext(ctx);
  return res;
}

afterEach(() => vi.restoreAllMocks());

describe("/admin/telegram/webhook", () => {
  it("refuses a wrong admin token without calling Telegram", async () => {
    const calls = fakeTelegram();
    expect((await call("POST", "wrong")).status).toBe(401);
    expect((await call("GET", "wrong")).status).toBe(401);
    expect(calls).toEqual([]);
  });

  it("answers 503 without calling Telegram while the bot token or webhook secret is missing", async () => {
    const calls = fakeTelegram();
    expect((await call("POST", undefined, { ...env, TELEGRAM_BOT_TOKEN: "" })).status).toBe(503);
    expect((await call("POST", undefined, { ...env, TELEGRAM_WEBHOOK_SECRET: "" })).status).toBe(503);
    expect((await call("GET", undefined, { ...env, TELEGRAM_BOT_TOKEN: "" })).status).toBe(503);
    expect(calls).toEqual([]);
  });

  it("answers 503 without calling Telegram while PUBLIC_URL is missing", async () => {
    const calls = fakeTelegram();
    const res = await call("POST", undefined, { ...env, PUBLIC_URL: "" });
    expect(res.status).toBe(503);
    expect(await res.json()).toEqual({ error: "not configured" });
    expect(calls).toEqual([]);
  });

  it("POST sets the webhook on this Worker with the secret and three update kinds, then the commands", async () => {
    const spies = [vi.spyOn(console, "log"), vi.spyOn(console, "warn"), vi.spyOn(console, "error")];
    const calls = fakeTelegram();
    const res = await call("POST");
    expect(res.status).toBe(200);
    expect(calls.map((c) => c.method)).toEqual(["setWebhook", "setMyCommands"]);
    expect(calls[0]?.body).toEqual({
      url: `${env.PUBLIC_URL}/telegram/webhook`,
      secret_token: env.TELEGRAM_WEBHOOK_SECRET,
      allowed_updates: ["message", "callback_query", "my_chat_member"],
    });
    const commands = calls[1]?.body.commands as { command: string; description: string }[];
    expect(commands.map((c) => c.command).sort()).toEqual([...LIVE_COMMANDS].sort());
    for (const c of commands) expect(c.description.length).toBeGreaterThan(0);
    expect(commands).toEqual(
      expect.arrayContaining([
        { command: "connect", description: "Connect GitHub repositories you administer" },
        { command: "setup", description: "A topic per repository, or this group" },
        { command: "repair", description: "Recreate missing topics" },
      ]),
    );
    const body = await res.text();
    expect(JSON.parse(body)).toEqual({ webhook: true, commands: LIVE_COMMANDS.length });
    const out = `${body}\n${logged(spies)}`;
    expect(out).not.toContain(env.TELEGRAM_BOT_TOKEN);
    expect(out).not.toContain(env.TELEGRAM_WEBHOOK_SECRET);
    const audit = await env.DB.prepare(
      "SELECT count(*) n FROM audit WHERE actor = 'admin' AND action = 'telegram.webhook.set'",
    ).first<{ n: number }>();
    expect(audit?.n).toBeGreaterThanOrEqual(1);
  });

  it("POST reports Telegram refusing setWebhook as 502 with its description, and skips the commands", async () => {
    const calls = fakeTelegram({ refuse: "setWebhook" });
    const res = await call("POST");
    expect(res.status).toBe(502);
    expect(await res.json()).toEqual({ error: "setWebhook failed", description: "Bad Request: bad webhook" });
    expect(calls.map((c) => c.method)).toEqual(["setWebhook"]);
  });

  it("POST reports setMyCommands failing as 502 after the webhook was set", async () => {
    fakeTelegram({ refuse: "setMyCommands" });
    const res = await call("POST");
    expect(res.status).toBe(502);
    expect(await res.json()).toEqual({
      error: "setMyCommands failed",
      description: "Bad Request: bad webhook",
    });
  });

  it("GET shows getWebhookInfo for the live check, without the token", async () => {
    const calls = fakeTelegram();
    const res = await call("GET");
    expect(res.status).toBe(200);
    expect(calls.map((c) => c.method)).toEqual(["getWebhookInfo"]);
    const body = await res.text();
    expect(JSON.parse(body)).toEqual({
      url: `${env.PUBLIC_URL}/telegram/webhook`,
      pending_update_count: 2,
      last_error_date: 1700000000,
      last_error_message: "Wrong response from the webhook: 401 Unauthorized",
      allowed_updates: ["message", "callback_query", "my_chat_member"],
    });
    expect(body).not.toContain(env.TELEGRAM_BOT_TOKEN);
  });
});
