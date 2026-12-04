import { afterEach, describe, expect, it, vi } from "vitest";
import { botUserId, telegramApi } from "../../src/telegram/api";

const TOKEN = "unit-telegram-bot-token";

function captureLogs() {
  const spies = [
    vi.spyOn(console, "log").mockImplementation(() => {}),
    vi.spyOn(console, "warn").mockImplementation(() => {}),
    vi.spyOn(console, "error").mockImplementation(() => {}),
  ];
  return () => JSON.stringify(spies.flatMap((spy) => spy.mock.calls));
}

afterEach(() => vi.restoreAllMocks());

describe("telegramApi", () => {
  it("redacts the bot token from a JSON error description", async () => {
    const logged = captureLogs();
    vi.spyOn(globalThis, "fetch").mockResolvedValue(
      Response.json({ ok: false, description: `Invalid token ${TOKEN} at /bot${TOKEN}/getWebhookInfo` }),
    );
    const result = await telegramApi(TOKEN, "getWebhookInfo");
    expect(result).toEqual({
      ok: false,
      description: "Invalid token <token> at /bot<token>/getWebhookInfo",
    });
    expect(JSON.stringify(result)).not.toContain(TOKEN);
    expect(logged()).not.toContain(TOKEN);
  });

  it("returns bad response for a non-JSON answer without leaking the token", async () => {
    const logged = captureLogs();
    vi.spyOn(globalThis, "fetch").mockResolvedValue(new Response("<html>bad gateway</html>"));
    const result = await telegramApi(TOKEN, "getWebhookInfo");
    expect(result).toEqual({ ok: false, description: "bad response" });
    expect(JSON.stringify(result)).not.toContain(TOKEN);
    expect(logged()).not.toContain(TOKEN);
  });

  it("returns network error without exposing the fetch error or its URL in a result or log", async () => {
    const logged = captureLogs();
    vi.spyOn(globalThis, "fetch").mockRejectedValue(
      new Error(`fetch failed at https://api.telegram.org/bot${TOKEN}/getWebhookInfo`),
    );
    const result = await telegramApi(TOKEN, "getWebhookInfo");
    expect(result).toEqual({ ok: false, description: "network error" });
    expect(JSON.stringify(result)).not.toContain(TOKEN);
    expect(logged()).not.toContain(TOKEN);
  });
});

describe("botUserId", () => {
  it("reads the bot's id from the part of the token before the colon", () => {
    expect(botUserId("123456789:test-telegram-bot-token")).toBe(123456789);
  });

  it("returns undefined for a token of any other shape", () => {
    for (const t of ["", "abc:def", ":secret", "123456789", "12x:secret"])
      expect(botUserId(t), t).toBeUndefined();
  });
});

describe("telegramApi refusals", () => {
  it("passes Telegram's error_code and retry_after through, so callers can tell 403 and 429 apart", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue(
      Response.json(
        {
          ok: false,
          error_code: 429,
          description: "Too Many Requests: retry after 7",
          parameters: { retry_after: 7 },
        },
        { status: 429 },
      ),
    );
    expect(await telegramApi(TOKEN, "createForumTopic")).toEqual({
      ok: false,
      error_code: 429,
      description: "Too Many Requests: retry after 7",
      parameters: { retry_after: 7 },
    });
  });
});
