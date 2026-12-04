import { env } from "cloudflare:test";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { applyPrFact } from "../../src/core/pr";
import { deliverDigest, digestCommand } from "../../src/discord/digest";
import { relayUrlProblem } from "../../src/discord/email";
import { type Call, discord, json, seedGuild } from "./helpers";

const G = "400000000000000004";
const REPO = 7002;
const NOW = Date.UTC(2026, 8, 24, 4, 0);
const hani = `${G}:h1n054ur`;
const RELAY = "https://relay.example.com";

beforeAll(async () => {
  await seedGuild(G, { repoId: REPO, fullName: "o/mail" });
  const pr = applyPrFact(undefined, {
    kind: "pr",
    id: "e1",
    at: NOW - 3600_000,
    pr: {
      repo: "o/mail",
      repoId: REPO,
      number: 3,
      title: "Mail me",
      url: "https://github.com/o/mail/pull/3",
      author: "Arsh1a",
      base: "main",
      head: "b",
      status: "open",
    },
    reviewer: { login: "h1n054ur", state: "requested" },
  });
  await env.DB.prepare(
    "INSERT INTO entities (key, repo_id, state, updated_at, version) VALUES (?, ?, ?, ?, 1)",
  )
    .bind(`pr:${REPO}:3`, REPO, JSON.stringify(pr), NOW)
    .run();
});
afterEach(() => vi.restoreAllMocks());

const cmd = (sub: string, options: Record<string, string> = {}, userId = hani, manage = true) =>
  digestCommand(
    env,
    {
      guildId: G,
      userId,
      manage,
      sub,
      options: Object.entries(options).map(([name, value]) => ({ name, value })),
    },
    NOW,
  );
const text = (m: { components: { components: { type: number; content?: string }[] }[] }) =>
  m.components[0]!.components.map((c) => c.content ?? "").join("\n");

/** A relay stub: answers with `status`, records requests. */
function relay(status = 202, extra: Record<string, unknown> = {}) {
  return discord((c: Call) =>
    c.url.startsWith(RELAY) ? json(status, status === 202 ? { sent: true } : extra) : json(200, { id: "m" }),
  );
}

async function hmac(secret: string, data: string) {
  const key = await crypto.subtle.importKey(
    "raw",
    new TextEncoder().encode(secret),
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["sign"],
  );
  const sig = new Uint8Array(await crypto.subtle.sign("HMAC", key, new TextEncoder().encode(data)));
  return `v1=${[...sig].map((b) => b.toString(16).padStart(2, "0")).join("")}`;
}

describe("relay addresses", () => {
  it("only a public https host by name", () => {
    expect(relayUrlProblem("https://gitnotify-email-relay.team.workers.dev")).toBeUndefined();
    expect(relayUrlProblem("http://relay.example.com")).toContain("https");
    expect(relayUrlProblem("https://127.0.0.1/")).toContain("IP");
    expect(relayUrlProblem("https://[::1]/")).toContain("IP");
    expect(relayUrlProblem("https://localhost")).toContain("public");
    expect(relayUrlProblem("https://relay.internal")).toContain("public");
    expect(relayUrlProblem("https://a:b@relay.example.com")).toContain("password");
    expect(relayUrlProblem("https://relay.example.com:8443")).toContain("port");
    expect(relayUrlProblem("nonsense")).toContain("URL");
  });
});

describe("/digest email", () => {
  let secret = "";

  it("gives the admin a secret once, stored sealed; admins only", async () => {
    expect(text(await cmd("email", {}, `${G}:someone`, false))).toContain("Manage Server");
    const reply = text(await cmd("email"));
    secret = /```\n([\w-]{40,})\n```/.exec(reply)?.[1] ?? "";
    expect(secret).toHaveLength(43);
    const row = await env.DB.prepare(
      "SELECT secret_ciphertext, status FROM discord_email_relays WHERE guild_id = ?",
    )
      .bind(G)
      .first<{ secret_ciphertext: string; status: string }>();
    expect(row?.status).toBe("pending");
    expect(row?.secret_ciphertext).not.toContain(secret);
  });

  it("tests the relay with a signed request; a failure explains itself and leaves email off", async () => {
    relay(401, { error: "bad signature" });
    expect(text(await cmd("email", { url: "http://relay.example.com" }))).toContain("https");
    const failed = text(await cmd("email", { url: RELAY }));
    expect(failed).toContain("GITNOTIFY\\_SECRET");
    expect(text(await cmd("me", { timezone: "Asia/Tashkent", via: "email" }))).toContain(
      "no working email relay",
    );

    vi.restoreAllMocks();
    const calls = relay(202);
    expect(text(await cmd("email", { url: RELAY }))).toContain("Email digests on");
    const req = calls.find((c) => c.url === `${RELAY}/digest`)!;
    expect(req.body).toMatchObject({ version: 1, platform: "discord", kind: "test", reader: "h1n054ur" });
    // The relay can check the signature with the secret the admin was given.
    const fetched = vi.mocked(fetch).mock.calls.find(([u]) => String(u).startsWith(RELAY))!;
    const headers = new Headers((fetched[1] as RequestInit).headers);
    const expected = await hmac(
      secret,
      `${headers.get("x-gitnotify-timestamp")}.${headers.get("x-gitnotify-id")}.${(fetched[1] as RequestInit).body}`,
    );
    expect(headers.get("x-gitnotify-signature")).toBe(expected);
    expect((fetched[1] as RequestInit).redirect).toBe("manual");
  });

  it("a personal email digest goes through the relay; repeated failures pause email", async () => {
    expect(text(await cmd("me", { timezone: "Asia/Tashkent", via: "email" }))).toContain("By email");
    const { id } = (await env.DB.prepare(
      "SELECT id FROM discord_digests WHERE guild_id = ? AND kind = 'person'",
    )
      .bind(G)
      .first<{ id: number }>())!;
    const job = (slot: number) => ({
      type: "digest" as const,
      id,
      slot,
      deliveryId: `digest:${id}:${slot}`,
      event: "digest",
      repo: "-",
    });
    const calls = relay(202);
    expect((await deliverDigest(env, job(NOW))).outcome).toBe("sent");
    const sent = calls.find((c) => c.url === `${RELAY}/digest`)!;
    expect(sent.body).toMatchObject({
      platform: "discord",
      kind: "digest",
      reader: "h1n054ur",
      tz: "Asia/Tashkent",
    });
    expect((sent.body as { digest: { reviews: { number: number }[] } }).digest.reviews[0]?.number).toBe(3);
    // No DM for an email digest.
    expect(calls.some((c) => c.url.includes("/users/@me/channels"))).toBe(false);

    vi.restoreAllMocks();
    relay(502, { error: "send failed" });
    expect((await deliverDigest(env, job(NOW + 1))).outcome).toBe("retry");
    expect((await deliverDigest(env, job(NOW + 1))).outcome).toBe("retry");
    expect(await deliverDigest(env, job(NOW + 1))).toMatchObject({ outcome: "drop", reason: "relay-paused" });
    expect(
      await env.DB.prepare("SELECT status FROM discord_email_relays WHERE guild_id = ?").bind(G).first(),
    ).toEqual({ status: "paused" });
  });

  it("turning email off forgets the secret and moves people back to DM", async () => {
    const off = text(await cmd("off", { which: "email" }));
    expect(off).toContain("moved to DM");
    expect(
      await env.DB.prepare("SELECT 1 FROM discord_email_relays WHERE guild_id = ?").bind(G).first(),
    ).toBeNull();
    expect(
      await env.DB.prepare("SELECT via FROM discord_digests WHERE guild_id = ? AND kind = 'person'")
        .bind(G)
        .first(),
    ).toEqual({ via: "dm" });
  });

  describe("built-in email (the operator's own servers)", () => {
    const sent: Record<string, string>[] = [];
    const own = {
      ...env,
      EMAIL: { send: async (m: Record<string, string>) => void sent.push(m) },
      EMAIL_FROM: "gitnotify@example.com",
      EMAIL_GUILDS: `123, ${G}`,
      EMAIL_RECIPIENTS: JSON.stringify({ H1N054UR: "hani@example.com" }),
    } as unknown as Env;
    const run = (sub: string, options: Record<string, string> = {}, userId = hani) =>
      digestCommand(
        own,
        {
          guildId: G,
          userId,
          manage: true,
          sub,
          options: Object.entries(options).map(([name, value]) => ({ name, value })),
        },
        NOW,
      );

    it("needs no relay; email is only for people with an address, and starts with a test", async () => {
      expect(text(await run("email"))).toContain("GitNotify's own email");
      expect(text(await run("me", { timezone: "Asia/Tashkent", via: "email" }, `${G}:Arsh1a`))).toContain(
        "no email address for Arsh1a",
      );
      expect(text(await run("me", { timezone: "Asia/Tashkent", via: "email" }))).toContain("By email");
      expect(sent.at(-1)).toMatchObject({
        from: "gitnotify@example.com",
        to: "hani@example.com",
        subject: "GitNotify: email digests work",
      });
      expect(sent.at(-1)!.html).toContain("Change or stop it in Discord with <strong>/digest me</strong>.");
      expect(sent.at(-1)!.text).toContain("Change or stop it in Discord with /digest me.");
    });

    it("scheduled digests go out through the binding, in the Ember design; other servers can't use it", async () => {
      const { id } = (await env.DB.prepare(
        "SELECT id FROM discord_digests WHERE guild_id = ? AND kind = 'person'",
      )
        .bind(G)
        .first<{ id: number }>())!;
      const r = await deliverDigest(own, {
        type: "digest",
        id,
        slot: NOW + 7,
        deliveryId: `digest:${id}:${NOW + 7}`,
        event: "digest",
        repo: "-",
      });
      expect(r.outcome).toBe("sent");
      const m = sent.at(-1)!;
      expect(m.to).toBe("hani@example.com");
      expect(m.subject).toContain("awaiting review");
      expect(m.html).toContain("GITNOTIFY  /  DIGEST");
      expect(m.html).toContain("Change or stop it in Discord with <strong>/digest me</strong>.");
      expect(m.text).toContain("Change or stop it in Discord with /digest me.");
      const { builtInEmail } = await import("../../src/discord/email");
      expect(builtInEmail(own, "999")).toBe(false);
    });
  });
});
