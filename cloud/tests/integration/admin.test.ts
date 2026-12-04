import { createExecutionContext, env, waitOnExecutionContext } from "cloudflare:test";
import { afterEach, describe, expect, it, vi } from "vitest";
import { webhookUrl } from "../../src/discord/store";
import worker from "../../src/index";
import { json } from "./helpers";

async function call(method: string, path: string, body?: unknown, token = "test-admin-token") {
  const ctx = createExecutionContext();
  const res = await worker.fetch(
    new Request(`https://notify.test/admin${path}`, {
      method,
      headers: { authorization: `Bearer ${token}`, "content-type": "application/json" },
      ...(body ? { body: JSON.stringify(body) } : {}),
    }) as never,
    env,
    ctx,
  );
  await waitOnExecutionContext(ctx);
  return { status: res.status, body: (await res.json()) as Record<string, unknown> };
}
/** Discord answers GET on a webhook URL with its server and channel. */
function webhooks(map: Record<string, { guild: string; channel: string }>) {
  vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
    const url = String(input instanceof Request ? input.url : input);
    const id = /webhooks\/(\d+)\//.exec(url)?.[1] ?? "";
    const hit = map[id];
    return hit
      ? json(200, { id, guild_id: hit.guild, channel_id: hit.channel, application_id: "1552402417423745025" })
      : json(404, { code: 10015 });
  });
}
afterEach(() => vi.restoreAllMocks());

describe("/admin", () => {
  it("refuses a missing or wrong token", async () => {
    expect((await call("GET", "/discord/guilds/1", undefined, "nope")).status).toBe(401);
  });

  it("adds an encrypted webhook (reporting only ids), then a route, then a person", async () => {
    webhooks({ "600": { guild: "6000", channel: "6001" } });
    const add = await call("POST", "/discord/webhooks", {
      url: "https://discord.com/api/webhooks/600/tok-en",
    });
    expect(add.body).toEqual({
      guildId: "6000",
      channelId: "6001",
      webhookId: "600",
      applicationOwned: true,
    });
    expect(JSON.stringify(add.body)).not.toContain("tok-en");
    const stored = await env.DB.prepare(
      "SELECT url_ciphertext FROM discord_webhooks WHERE channel_id = '6001'",
    ).first<{ url_ciphertext: string }>();
    expect(stored?.url_ciphertext).not.toContain("tok-en");
    expect(await webhookUrl(env.DB, env.GITNOTIFY_MASTER_KEY, "6000", "6001")).toBe(
      "https://discord.com/api/webhooks/600/tok-en",
    );
    expect(await webhookUrl(env.DB, env.GITNOTIFY_MASTER_KEY, "other", "6001")).toBeUndefined();

    expect(
      (
        await call("POST", "/discord/routes", {
          guildId: "6000",
          channelId: "9999",
          kind: "activity",
          repoId: 1,
          fullName: "o/r",
        })
      ).status,
    ).toBe(400);
    expect(
      (
        await call("POST", "/discord/routes", {
          guildId: "6000",
          channelId: "6001",
          kind: "activity",
          repoId: 1,
          fullName: "o/r",
        })
      ).body,
    ).toEqual({ ok: true });
    expect(
      (
        await call("POST", "/discord/people", {
          guildId: "6000",
          discordUserId: "u1",
          githubLogin: "someone",
        })
      ).body,
    ).toEqual({ ok: true });
    const g = await call("GET", "/discord/guilds/6000");
    expect(g.body).toMatchObject({
      routes: [{ repo_id: 1, full_name: "o/r", kind: "activity", channel_id: "6001" }],
      people: [{ github: "someone", discord: "u1", notify: "dm" }],
    });
  });

  it("rejects anything that isn't a Discord webhook URL", async () => {
    expect((await call("POST", "/discord/webhooks", { url: "https://evil.example/hook" })).status).toBe(400);
  });
});
