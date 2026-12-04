import { env } from "cloudflare:test";
import { beforeEach, describe, expect, it } from "vitest";
import worker from "../src/index";
import type { Payload } from "../src/types";

const SECRET = "test-relay-secret";
let n = 0;

function outbox() {
  const sent: { from: string; to: string; subject: string; html: string; text: string }[] = [];
  return { sent, EMAIL: { send: async (m: (typeof sent)[number]) => void sent.push(m) } };
}

async function post(
  payload: unknown,
  opts: { secret?: string; ts?: number; id?: string; box?: ReturnType<typeof outbox>; cap?: string } = {},
) {
  const body = JSON.stringify(payload);
  const ts = String(opts.ts ?? Math.floor(Date.now() / 1000));
  const id = opts.id ?? `d-${n++}`;
  const key = await crypto.subtle.importKey(
    "raw",
    new TextEncoder().encode(opts.secret ?? SECRET),
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["sign"],
  );
  const sig = new Uint8Array(
    await crypto.subtle.sign("HMAC", key, new TextEncoder().encode(`${ts}.${id}.${body}`)),
  );
  const box = opts.box ?? outbox();
  const res = await worker.fetch(
    new Request("https://relay.test/digest", {
      method: "POST",
      headers: {
        "x-gitnotify-timestamp": ts,
        "x-gitnotify-id": id,
        "x-gitnotify-signature": `v1=${[...sig].map((b) => b.toString(16).padStart(2, "0")).join("")}`,
      },
      body,
    }),
    { ...env, EMAIL: box.EMAIL, ...(opts.cap ? { DAILY_CAP: opts.cap } : {}) } as never,
  );
  return { status: res.status, body: (await res.json()) as Record<string, unknown>, sent: box.sent };
}

const NOW = Date.now();
const digest: Payload = {
  version: 1,
  kind: "digest",
  reader: "H1N054UR",
  tz: "Asia/Tashkent",
  slot: NOW,
  server: "BTS",
  digest: {
    at: NOW,
    since: NOW - 12 * 3600_000,
    reader: "h1n054ur",
    open: [
      {
        repo: "o/app",
        kind: "deploy",
        scope: "production",
        label: "Deploy <b>prod</b>",
        owner: "h1n054ur",
        pr: 43,
        prUrl: "https://github.com/o/app/pull/43",
        failures: 2,
        openedAt: NOW - 3 * 3600_000,
      },
    ],
    resolved: [],
    reviews: [
      {
        repo: "o/app",
        number: 12,
        title: 'Add "billing" <script>',
        url: "javascript:alert(1)",
        author: "Arsh1a",
        people: ["h1n054ur"],
        since: NOW - 3600_000,
      },
    ],
    changes: [],
  },
};

beforeEach(async () => {
  for (const k of (await env.SEEN.list()).keys) await env.SEEN.delete(k.name);
});

describe("the relay", () => {
  it("sends a signed digest to the reader's address from its own config, escaped, with a text part", async () => {
    const r = await post(digest);
    expect(r.status).toBe(202);
    expect(r.sent).toHaveLength(1);
    const m = r.sent[0]!;
    expect(m).toMatchObject({ from: "gitnotify@example.com", to: "hani@example.com" });
    expect(m.subject).toBe("GitNotify: 1 yours, broken · 1 awaiting review");
    expect(m.html).toContain("Deploy &lt;b&gt;prod&lt;/b&gt;");
    expect(m.html).toContain("Add &quot;billing&quot; &lt;script&gt;");
    expect(m.html).not.toContain("<script>");
    // Only https://github.com/ links are made.
    expect(m.html).toContain('href="https://github.com/o/app/pull/43"');
    expect(m.html).not.toContain("javascript:");
    expect(m.text).toContain("WAITING FOR REVIEW");
    expect(m.html).toContain("(Asia/Tashkent)");
    expect(m.html).toContain("Change or stop it in Discord with <strong>/digest me</strong>.");
    expect(m.text).toContain("Change or stop it in Discord with /digest me.");
  });

  it.each([
    ["discord", "Discord", "/digest me"],
    ["slack", "Slack", "/gitnotify digest me"],
    ["telegram", "Telegram", "/digest me"],
    [undefined, "Discord", "/digest me"],
  ] as const)("renders the %s footer in both parts", async (platform, name, command) => {
    const r = await post({ ...digest, ...(platform ? { platform } : {}) });
    const m = r.sent[0]!;
    expect(m.html).toContain(`Change or stop it in ${name} with <strong>${command}</strong>.`);
    expect(m.text).toContain(`Change or stop it in ${name} with ${command}.`);
  });

  it("refuses a bad signature, a stale timestamp, a replay, and anyone not in its recipients", async () => {
    expect((await post(digest, { secret: "wrong" })).status).toBe(401);
    expect((await post(digest, { ts: Math.floor(Date.now() / 1000) - 600 })).status).toBe(401);
    expect((await post(digest, { id: "same" })).status).toBe(202);
    const again = await post(digest, { id: "same" });
    expect(again.status).toBe(409);
    expect(again.sent).toEqual([]);
    const stranger = await post({ ...digest, reader: "someone-else" });
    expect(stranger.status).toBe(404);
    expect(stranger.sent).toEqual([]);
  });

  it("caps emails per recipient per day", async () => {
    expect((await post(digest, { cap: "2" })).status).toBe(202);
    expect((await post(digest, { cap: "2" })).status).toBe(202);
    const third = await post(digest, { cap: "2" });
    expect(third.status).toBe(429);
    expect(third.sent).toEqual([]);
  });

  it("a test says the relay works; a failed send says why without leaking the address", async () => {
    const t = await post({
      version: 1,
      platform: "slack",
      kind: "test",
      reader: "Arsh1a",
      tz: "Asia/Kolkata",
      slot: NOW,
    });
    expect(t.status).toBe(202);
    expect(t.sent[0]).toMatchObject({
      to: "arshia@example.com",
      subject: "GitNotify: email digests work",
    });
    expect(t.sent[0]!.html).toContain(
      "Change or stop it in Slack with <strong>/gitnotify digest me</strong>.",
    );
    expect(t.sent[0]!.text).toContain("Change or stop it in Slack with /gitnotify digest me.");
    const failing = {
      sent: [],
      EMAIL: { send: async () => Promise.reject(new Error("E_SENDER_NOT_VERIFIED")) },
    };
    const f = await post(digest, { box: failing as never });
    expect(f.status).toBe(502);
    expect(JSON.stringify(f.body)).toContain("E_SENDER_NOT_VERIFIED");
    expect(JSON.stringify(f.body)).not.toContain("hani@example.com");
  });

  it("answers GET / for a health check and 404 elsewhere", async () => {
    expect((await worker.fetch(new Request("https://relay.test/"), env as never)).status).toBe(200);
    expect(
      (await worker.fetch(new Request("https://relay.test/other", { method: "POST" }), env as never)).status,
    ).toBe(404);
  });
});
