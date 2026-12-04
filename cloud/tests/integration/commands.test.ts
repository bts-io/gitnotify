import { createExecutionContext, env, waitOnExecutionContext } from "cloudflare:test";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import worker from "../../src/index";
import { fakeQueue, G1, json, seedGuild } from "./helpers";

async function signed(path: string, body: unknown, opts: { sign?: boolean; env?: Env } = {}) {
  const raw = JSON.stringify(body);
  const ts = String(Math.floor(Date.now() / 1000));
  const headers = new Headers({ "content-type": "application/json", "x-signature-timestamp": ts });
  if (opts.sign !== false) {
    const { alg: _alg, ...jwk } = JSON.parse(env.TEST_DISCORD_PRIVATE_JWK) as JsonWebKey;
    const key = await crypto.subtle.importKey("jwk", jwk, { name: "Ed25519" }, false, ["sign"]);
    const sig = await crypto.subtle.sign("Ed25519", key, new TextEncoder().encode(ts + raw));
    headers.set(
      "x-signature-ed25519",
      [...new Uint8Array(sig)].map((b) => b.toString(16).padStart(2, "0")).join(""),
    );
  }
  const ctx = createExecutionContext();
  const res = await worker.fetch(
    new Request(`https://notify.test${path}`, { method: "POST", headers, body: raw }) as never,
    opts.env ?? env,
    ctx,
  );
  await waitOnExecutionContext(ctx);
  return res;
}
const command = (name: string, sub: string | undefined, user: string, permissions: string, guild = G1) => ({
  id: "i1",
  type: 2,
  guild_id: guild,
  app_permissions: "0",
  member: { user: { id: user }, permissions },
  data: { name, ...(sub ? { options: [{ name: sub, type: 1 }] } : {}) },
});
async function text(res: Response) {
  const body = (await res.json()) as {
    type: number;
    data: { flags: number; components: { components: { type: number; content?: string }[] }[] };
  };
  expect(body.type).toBe(4);
  expect(body.data.flags & 64).toBe(64);
  return body.data.components[0]!.components.flatMap((c) => (c.type === 10 ? [c.content] : [])).join("\n");
}

beforeAll(() => seedGuild(G1));
afterEach(() => vi.restoreAllMocks());

describe("POST /discord/events", () => {
  it("refuses unsigned events; answers PING with 204", async () => {
    expect((await signed("/discord/events", { type: 0 }, { sign: false })).status).toBe(401);
    expect((await signed("/discord/events", { version: 1, type: 0 })).status).toBe(204);
  });

  it("APPLICATION_AUTHORIZED for a server records the install; a user install or deauthorize changes nothing", async () => {
    const res = await signed("/discord/events", {
      version: 1,
      type: 1,
      event: {
        type: "APPLICATION_AUTHORIZED",
        data: {
          integration_type: 0,
          scopes: ["bot", "applications.commands"],
          user: { id: "u9" },
          guild: { id: "900" },
        },
      },
    });
    expect(res.status).toBe(204);
    const row = await env.DB.prepare(
      "SELECT status, installed_by, scopes FROM discord_guilds WHERE guild_id = '900'",
    ).first();
    expect(row).toEqual({ status: "active", installed_by: "u9", scopes: "bot applications.commands" });
    await signed("/discord/events", {
      version: 1,
      type: 1,
      event: { type: "APPLICATION_AUTHORIZED", data: { integration_type: 1, user: { id: "u9" } } },
    });
    await signed("/discord/events", {
      version: 1,
      type: 1,
      event: { type: "APPLICATION_DEAUTHORIZED", data: { user: { id: "u9" } } },
    });
    const n = await env.DB.prepare("SELECT count(*) n FROM discord_guilds WHERE guild_id = '900'").first<{
      n: number;
    }>();
    expect(n?.n).toBe(1);
  });

  it("a removed server re-adding GitNotify is repaired straight away (removal deletes the bot's webhooks)", async () => {
    await env.DB.prepare(
      "INSERT INTO discord_guilds (guild_id, status, created_at, removed_at) VALUES ('903', 'removed', 0, 1)",
    ).run();
    const q = fakeQueue();
    const authorized = (guild: string) => ({
      version: 1,
      type: 1,
      event: {
        type: "APPLICATION_AUTHORIZED",
        data: { integration_type: 0, user: { id: "u9" }, guild: { id: guild } },
      },
    });
    await signed("/discord/events", authorized("903"), { env: { ...env, NOTIFY: q.queue } });
    expect(q.sent).toEqual([expect.objectContaining({ type: "repair", guildId: "903" })]);
    expect((q.sent[0] as { token?: string }).token).toBeUndefined();
    // A first install (or a re-invite while active) has nothing to repair.
    await signed("/discord/events", authorized("904"), { env: { ...env, NOTIFY: q.queue } });
    await signed("/discord/events", authorized("903"), { env: { ...env, NOTIFY: q.queue } });
    expect(q.sent).toHaveLength(1);
  });
});

describe("slash commands", () => {
  it("/gitnotify status: this server's routes and people, for Manage Server only", async () => {
    const out = await text(
      await signed("/discord/interactions", command("gitnotify", "status", `${G1}:h1n054ur`, "32")),
    );
    expect(out).toContain("Follows 1 repository");
    expect(out).toContain("Northwind\\-Co\\-Software/shipyard: activity <#");
    expect(out).toContain("People linked:** 2 (including you, as h1n054ur, notified by DM)");
    expect(out).toContain("none (it only posts through webhooks and DMs)");
    const refused = await text(
      await signed("/discord/interactions", command("gitnotify", "status", `${G1}:h1n054ur`, "2048")),
    );
    expect(refused).toContain("needs the **Manage Server** permission");
  });

  it("/gitnotify status in a server that follows nothing says so (no other server's data)", async () => {
    const out = await text(
      await signed("/discord/interactions", command("gitnotify", "status", "u1", "8", "901")),
    );
    expect(out).toContain("Follows nothing yet");
    expect(out).toContain("People linked:** 0");
  });

  it("/gitnotify help works for anyone", async () => {
    expect(
      await text(await signed("/discord/interactions", command("gitnotify", "help", "u1", "0"))),
    ).toContain("Live cards for pull requests");
  });

  it("/forget-me asks first; only the caller can answer; Yes removes only their link here; Cancel removes nothing", async () => {
    await env.DB.prepare("INSERT INTO sends (delivery_id, target, sent_at) VALUES ('x', ?, 1)")
      .bind(`dm:${G1}:Arsh1a`)
      .run();
    const ask = await text(
      await signed("/discord/interactions", command("forget-me", undefined, `${G1}:Arsh1a`, "0")),
    );
    expect(ask).toContain("Forget you in this server?");
    const click = (id: string, user: string) =>
      signed("/discord/interactions", {
        id: "c",
        type: 3,
        guild_id: G1,
        member: { user: { id: user } },
        data: { custom_id: id, component_type: 2 },
      });
    expect(JSON.stringify(await (await click(`forget:yes:${G1}:Arsh1a`, "intruder")).json())).toContain(
      "Only the person",
    );
    expect(JSON.stringify(await (await click(`forget:no:${G1}:Arsh1a`, `${G1}:Arsh1a`)).json())).toContain(
      "Nothing removed",
    );
    expect(
      await env.DB.prepare("SELECT count(*) n FROM discord_people WHERE guild_id = ?").bind(G1).first(),
    ).toEqual({ n: 2 });
    const yes = (await (await click(`forget:yes:${G1}:Arsh1a`, `${G1}:Arsh1a`)).json()) as { type: number };
    expect(yes.type).toBe(7);
    expect(JSON.stringify(yes)).toContain("Done");
    const left = await env.DB.prepare("SELECT github_login FROM discord_people WHERE guild_id = ?")
      .bind(G1)
      .all();
    expect(left.results).toEqual([{ github_login: "h1n054ur" }]);
  });

  it("an unknown command is refused", async () => {
    expect(
      await text(await signed("/discord/interactions", command("nope", undefined, "u1", "0"))),
    ).toContain("isn't recognised");
  });
});

describe("POST /admin/discord/commands", () => {
  it("overwrites the global command set with the bot token held by the Worker", async () => {
    const fetch = vi
      .spyOn(globalThis, "fetch")
      .mockImplementation(async () => json(200, [{ name: "gitnotify" }, { name: "forget-me" }]));
    const ctx = createExecutionContext();
    const res = await worker.fetch(
      new Request("https://notify.test/admin/discord/commands", {
        method: "POST",
        headers: { authorization: "Bearer test-admin-token" },
      }) as never,
      env,
      ctx,
    );
    await waitOnExecutionContext(ctx);
    expect(await res.json()).toEqual({ status: 200, names: ["gitnotify", "forget-me"] });
    const [url, init] = fetch.mock.calls[0] as [string, RequestInit];
    expect(url).toBe("https://discord.com/api/v10/applications/1552402417423745025/commands");
    expect(init.method).toBe("PUT");
    expect((init.headers as Record<string, string>).authorization).toBe(`Bot ${env.DISCORD_BOT_TOKEN}`);
  });
});
