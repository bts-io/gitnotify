import { afterEach, describe, expect, it, vi } from "vitest";
import { parseCustomId } from "../../src/discord/interactions";
import { message } from "../../src/discord/message";
import {
  classify,
  deleteWebhookMessage,
  describeWebhook,
  editWebhookMessage,
  postWebhook,
  sendDm,
} from "../../src/discord/send";
import { verifyInteraction } from "../../src/discord/verify";
import { open, seal } from "../../src/shared/crypto";

const HOOK = "https://discord.com/api/webhooks/1/token";
const body = message({ accent: 0, heading: "h", lines: [], buttons: [] });
const json = (status: number, data: unknown) =>
  new Response(JSON.stringify(data), { status, headers: { "content-type": "application/json" } });
afterEach(() => vi.unstubAllGlobals());

async function keys() {
  const pair = (await crypto.subtle.generateKey({ name: "Ed25519" }, true, [
    "sign",
    "verify",
  ])) as CryptoKeyPair;
  const pub = Buffer.from((await crypto.subtle.exportKey("raw", pair.publicKey)) as ArrayBuffer).toString(
    "hex",
  );
  const sign = async (ts: string, b: string) =>
    Buffer.from(
      await crypto.subtle.sign("Ed25519", pair.privateKey, new TextEncoder().encode(ts + b)),
    ).toString("hex");
  return { pub, sign };
}

describe("interaction signatures", () => {
  it("accepts Discord's signature over timestamp + body only, and refuses replays", async () => {
    const { pub, sign } = await keys();
    const ts = String(Math.floor(Date.now() / 1000));
    const b = '{"type":1}';
    const bytes = new TextEncoder().encode(b).buffer as ArrayBuffer;
    const sig = await sign(ts, b);
    expect(await verifyInteraction(pub, sig, ts, bytes)).toBe(true);
    expect(await verifyInteraction(pub, sig, String(Number(ts) + 1), bytes)).toBe(false);
    expect(await verifyInteraction((await keys()).pub, sig, ts, bytes)).toBe(false);
    const old = String(Number(ts) - 301);
    expect(await verifyInteraction(pub, await sign(old, b), old, bytes)).toBe(false);
  });

  it("button ids: take and give by incident id, nothing else", () => {
    expect(parseCustomId("own:take:7")).toEqual({ action: "take", id: 7 });
    expect(parseCustomId("own:give:Arsh1a:7")).toEqual({ action: "give", to: "Arsh1a", id: 7 });
    for (const bad of [
      "",
      "own:take:",
      "own:take:x",
      "own:drop:7",
      "own:give::7",
      "own:take:7 ",
      "own:give:a b:7",
    ])
      expect(parseCustomId(bad)).toBeUndefined();
  });
});

describe("webhook and DM calls", () => {
  it("post returns the message id; edit and delete target /messages/{id}", async () => {
    const fetch = vi.fn(async () => json(200, { id: "m1" }));
    vi.stubGlobal("fetch", fetch);
    expect(await postWebhook(HOOK, body)).toEqual({
      result: { outcome: "sent", status: 200 },
      messageId: "m1",
    });
    await editWebhookMessage(HOOK, "m1", body);
    await deleteWebhookMessage(HOOK, "m1");
    const calls = fetch.mock.calls.map((c) => {
      const [u, init] = c as unknown as [URL | string, RequestInit | undefined];
      return [init?.method, String(u)];
    });
    expect(calls).toEqual([
      ["POST", `${HOOK}?with_components=true&wait=true`],
      ["PATCH", `${HOOK}/messages/m1?with_components=true`],
      ["DELETE", `${HOOK}/messages/m1`],
    ]);
  });

  it("identifies itself with Discord's DiscordBot user agent, pointing at GitNotify's public address", async () => {
    const fetch = vi.fn(async () => json(200, { id: "c1" }));
    vi.stubGlobal("fetch", fetch);
    await sendDm("token", "u1", body);
    const [, init] = fetch.mock.calls[0] as unknown as [string, RequestInit];
    expect(new Headers(init.headers).get("user-agent")).toMatch(
      /^DiscordBot \(https:\/\/api\.gitnotify\.app, [\d.]+\)$/,
    );
  });

  it("describe reads a webhook's server and channel", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => json(200, { id: "1", guild_id: "g", channel_id: "c", application_id: "a" })),
    );
    expect(await describeWebhook(HOOK)).toEqual({
      id: "1",
      guildId: "g",
      channelId: "c",
      applicationId: "a",
    });
  });

  it("DMs open the channel, then send as the bot; 50007 stops", async () => {
    const fetch = vi
      .fn()
      .mockResolvedValueOnce(json(200, { id: "dm" }))
      .mockResolvedValueOnce(json(200, { id: "m" }));
    vi.stubGlobal("fetch", fetch);
    expect((await sendDm("t", "u", body)).outcome).toBe("sent");
    const [, init] = fetch.mock.calls[0] as [string, RequestInit];
    expect((init.headers as Record<string, string>).authorization).toBe("Bot t");
    vi.stubGlobal("fetch", vi.fn().mockResolvedValueOnce(json(403, { code: 50007 })));
    expect(await sendDm("t", "u", body)).toEqual({
      outcome: "drop",
      status: 403,
      code: 50007,
      reason: "cannot-dm",
    });
    expect(await sendDm(undefined, "u", body)).toMatchObject({ outcome: "drop", reason: "missing-secret" });
  });

  it("classifies 429 (retry_after), 5xx, unknown message/webhook and other 4xx", async () => {
    expect(await classify(json(429, { retry_after: 1.5 }))).toEqual({
      outcome: "retry",
      status: 429,
      after: 1.5,
    });
    expect(await classify(new Response("x", { status: 502 }))).toEqual({ outcome: "retry", status: 502 });
    expect(await classify(json(404, { code: 10008 }))).toMatchObject({ reason: "unknown-message" });
    expect(await classify(json(404, { code: 10015 }))).toMatchObject({ reason: "unknown-webhook" });
    expect(await classify(json(400, { code: 50035 }))).toMatchObject({ outcome: "drop", reason: "rejected" });
  });
});

describe("encryption at rest", () => {
  const k1 = `v1:${Buffer.alloc(32, 1).toString("base64")}`;
  const k2 = `v2:${Buffer.alloc(32, 2).toString("base64")}`;

  it("round-trips, with a fresh IV each time", async () => {
    const a = await seal(k1, HOOK);
    const b = await seal(k1, HOOK);
    expect(a.ciphertext).not.toBe(b.ciphertext);
    expect(a.version).toBe(1);
    expect(await open(k1, a)).toBe(HOOK);
  });

  it("rotation: the newest version encrypts, older versions still decrypt", async () => {
    const old = await seal(k1, HOOK);
    const both = `${k1},${k2}`;
    expect((await seal(both, HOOK)).version).toBe(2);
    expect(await open(both, old)).toBe(HOOK);
    await expect(open(k2, old)).rejects.toThrow("no master key version 1");
  });

  it("refuses a missing or malformed key", async () => {
    await expect(seal(undefined, "x")).rejects.toThrow("not set");
    await expect(seal("nope", "x")).rejects.toThrow("malformed");
  });
});
