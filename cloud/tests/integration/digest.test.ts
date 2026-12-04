import { env } from "cloudflare:test";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { applyPrFact } from "../../src/core/pr";
import { deliverDigest, digestCommand, queueDueDigests, timeZones } from "../../src/discord/digest";
import { textLength } from "../../src/discord/message";
import type { Job } from "../../src/queue";
import { type Call, consume, discord, fakeQueue, json, seedGuild } from "./helpers";

const G = "300000000000000003";
const REPO = 7001;
const H = 60 * 60 * 1000;
const NOW = Date.UTC(2026, 8, 24, 4, 0);
const hani = `${G}:h1n054ur`;
const PRIVATE = "300000000000000010";
const PUBLIC = "300000000000000011";
const HIDDEN = "300000000000000012";
const MADE = "300000000000000013";

beforeAll(async () => {
  await seedGuild(G, { repoId: REPO, fullName: "o/digest" });
  const pr = applyPrFact(undefined, {
    kind: "pr",
    id: "d1",
    at: NOW - 3 * H,
    pr: {
      repo: "o/digest",
      repoId: REPO,
      number: 12,
      title: "Add *billing* <@&1>",
      url: "https://github.com/o/digest/pull/12",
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
    .bind(`pr:${REPO}:12`, REPO, JSON.stringify(pr), NOW)
    .run();
  await env.DB.prepare(
    `INSERT INTO incidents (key, repo_id, repo, kind, scope, status, owner, first_run, last_run, failures, opened_at, updated_at)
     VALUES (?, ?, 'o/digest', 'ci', 'main', 'open', 'Arsh1a', 'run:1:1:1', 'run:1:2:1', 2, ?, ?)`,
  )
    .bind(`${REPO}:ci:main`, REPO, NOW - 5 * H, NOW)
    .run();
});
afterEach(() => vi.restoreAllMocks());

/** Discord with one private and one public text channel, webhooks and DMs. */
function fakeDiscord() {
  return discord((c: Call) => {
    const ch = /\/channels\/(\d+)$/.exec(c.url);
    if (c.method === "GET" && ch?.[1] === HIDDEN) return json(403, { code: 50001 });
    if (c.method === "GET" && ch?.[1] === MADE)
      return json(200, { id: MADE, guild_id: G, type: 0, name: "gitnotify-digest" });
    if (c.method === "POST" && c.url.endsWith(`/guilds/${G}/channels`)) return json(201, { id: MADE });
    if (c.method === "GET" && ch)
      return ch[1] === PRIVATE || ch[1] === PUBLIC
        ? json(200, {
            id: ch[1],
            guild_id: G,
            type: 0,
            permission_overwrites:
              ch[1] === PRIVATE ? [{ id: G, type: 0, allow: "0", deny: String(1 << 10) }] : [],
          })
        : json(404, { code: 10003 });
    if (c.method === "POST" && /\/channels\/\d+\/webhooks$/.test(c.url))
      return json(200, { id: "90001", token: "tok" });
    if (c.method === "POST" && c.url.endsWith("/users/@me/channels")) return json(200, { id: "dm1" });
    return json(200, { id: "m1" });
  });
}

const cmd = (sub: string, options: Record<string, string>, userId = hani, manage = true) =>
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

describe("/digest", () => {
  it("the team digest only goes to a private channel, and says when it's next", async () => {
    fakeDiscord();
    const pub = await cmd("channel", { channel: PUBLIC, timezone: "Asia/Tashkent" });
    expect(text(pub)).toContain("visible to everyone");
    expect(text(await cmd("channel", { channel: PRIVATE, timezone: "Mars/Base" }))).toContain(
      "isn't a time zone",
    );
    expect(text(await cmd("channel", { channel: PRIVATE, timezone: "UTC", times: "9am" }))).toContain(
      "Times look like",
    );
    expect(text(await cmd("channel", { channel: PRIVATE, timezone: "UTC" }, "someone", false))).toContain(
      "Manage Server",
    );
    const ok = await cmd("channel", { channel: PRIVATE, timezone: "Asia/Tashkent", times: "21:00, 9:00" });
    expect(text(ok)).toContain("Team digest on");
    expect(text(ok)).toContain("09:00 and 21:00 (Asia/Tashkent)");
    const row = await env.DB.prepare(
      "SELECT channel_id, via, times, next_at FROM discord_digests WHERE guild_id = ? AND kind = 'team'",
    )
      .bind(G)
      .first();
    expect(row).toEqual({
      channel_id: PRIVATE,
      via: "channel",
      times: '["09:00","21:00"]',
      next_at: NOW + 12 * H,
    });
  });

  it("a private channel GitNotify isn't in says how to fix it; no channel → GitNotify makes a private one", async () => {
    const calls = fakeDiscord();
    const hidden = text(await cmd("channel", { channel: HIDDEN, timezone: "UTC" }));
    expect(hidden).toContain("GitNotify isn't in it");
    expect(hidden).toContain("without");
    const made = await cmd("channel", { timezone: "UTC" });
    expect(text(made)).toContain(`<#${MADE}>`);
    const create = calls.find((c) => c.method === "POST" && c.url.endsWith(`/guilds/${G}/channels`))!;
    expect(create.body).toMatchObject({ name: "gitnotify-digest", type: 0 });
    // Private: @everyone denied View Channel, GitNotify keeps its own access.
    const ow = (create.body as { permission_overwrites: { id: string; deny: string }[] })
      .permission_overwrites;
    expect(ow.find((o) => o.id === G)?.deny).toBe(String((1n << 10n) | (1n << 11n)));
    // Running it again reuses the channel it made.
    await cmd("channel", { timezone: "UTC" });
    expect(calls.filter((c) => c.method === "POST" && c.url.endsWith(`/guilds/${G}/channels`))).toHaveLength(
      1,
    );
    // Back to the private channel the next tests expect.
    await cmd("channel", { channel: PRIVATE, timezone: "Asia/Tashkent", times: "09:00, 21:00" });
  });

  it("a personal digest needs a link, and holds only what involves you", async () => {
    fakeDiscord();
    expect(text(await cmd("me", { timezone: "Asia/Tashkent" }, `${G}:stranger`))).toContain("/link");
    expect(text(await cmd("me", { timezone: "Asia/Tashkent", times: "09:00, 21:00" }))).toContain(
      "Your digest is on",
    );
    const preview = await cmd("preview", {});
    expect(text(preview)).toContain("Waiting for your review");
    // Arshia's incident is hers, not Hani's: it isn't in his digest.
    expect(text(preview)).not.toContain("Broken");
    // GitHub text is escaped: no formatting, no role ping.
    expect(text(preview)).toContain("Add \\*billing\\* \\<\\@&1\\>");
    expect(preview.allowed_mentions).toEqual({ parse: [] });
    expect(preview.flags).toBe(32768);
  });

  it("time zones autocomplete from the runtime's list", () => {
    expect(timeZones("tashk")).toEqual([{ name: "Asia/Tashkent", value: "Asia/Tashkent" }]);
    expect(timeZones("")[0]).toEqual({ name: "UTC", value: "UTC" });
    expect(timeZones("").length).toBe(25);
  });
});

describe("the digest schedule", () => {
  it("queues each due digest once, sends it once, and moves on to the next slot", async () => {
    const calls = fakeDiscord();
    await env.DB.prepare("UPDATE discord_digests SET next_at = ? WHERE guild_id = ?").bind(NOW, G).run();
    const q = fakeQueue();
    expect(await queueDueDigests({ ...env, NOTIFY: q.queue }, NOW + 60_000)).toBe(2);
    // The next cron run finds nothing due: both moved on.
    expect(await queueDueDigests({ ...env, NOTIFY: q.queue }, NOW + 120_000)).toBe(0);
    const jobs = q.sent as Job[];
    expect(jobs.map((j) => j.type)).toEqual(["digest", "digest"]);

    const res = await consume(jobs);
    expect(res.retryMessages).toEqual([]);
    const team = calls.find((c) => c.url.includes("/webhooks/"));
    const dm = calls.find((c) => c.url.endsWith("/channels/dm1/messages"));
    for (const body of [team!.body, dm!.body] as never[]) {
      expect(body).toMatchObject({ flags: 32768, allowed_mentions: { parse: [] } });
      expect(textLength(body)).toBeLessThanOrEqual(4000);
    }
    expect(text(team!.body as never)).toContain("🔴 Broken");
    expect(text(team!.body as never)).toContain("owner Arsh1a");
    expect(text(dm!.body as never)).toContain("Your GitNotify digest");

    // A redelivered job doesn't send again.
    const before = calls.length;
    await consume(jobs);
    expect(calls.length).toBe(before);
  });

  it("an empty digest is skipped; an unlinked person's digest goes with them", async () => {
    const calls = fakeDiscord();
    const { results } = await env.DB.prepare("SELECT id, kind FROM discord_digests WHERE guild_id = ?")
      .bind(G)
      .all<{ id: number; kind: string }>();
    const person = results.find((r) => r.kind === "person")!;
    // With the review request gone, nothing involves Hani: his digest is empty.
    await env.DB.prepare("DELETE FROM entities WHERE key = ?").bind(`pr:${REPO}:12`).run();
    const r = await deliverDigest(env, {
      type: "digest",
      id: person.id,
      slot: NOW + 12 * H,
      deliveryId: `digest:${person.id}:${NOW + 12 * H}`,
      event: "digest",
      repo: "-",
    });
    expect(r.outcome).toBe("sent");
    expect(calls.filter((c) => c.method === "POST")).toEqual([]);
    await env.DB.prepare("DELETE FROM discord_people WHERE guild_id = ? AND discord_user_id = ?")
      .bind(G, hani)
      .run();
    const gone = await deliverDigest(env, {
      type: "digest",
      id: person.id,
      slot: NOW + 24 * H,
      deliveryId: `digest:${person.id}:${NOW + 24 * H}`,
      event: "digest",
      repo: "-",
    });
    expect(gone).toMatchObject({ outcome: "drop", reason: "not-linked" });
    expect(
      await env.DB.prepare("SELECT 1 FROM discord_digests WHERE id = ?").bind(person.id).first(),
    ).toBeNull();
  });

  it("the admin API can send a server's digests now", async () => {
    const { default: worker } = await import("../../src/index");
    const q = fakeQueue();
    const res = await worker.fetch(
      new Request("https://notify.test/admin/discord/digests/run", {
        method: "POST",
        headers: { authorization: "Bearer test-admin-token", "content-type": "application/json" },
        body: JSON.stringify({ guildId: G }),
      }) as never,
      { ...env, NOTIFY: q.queue },
      { waitUntil() {}, passThroughOnException() {} } as never,
    );
    expect(res.status).toBe(202);
    expect(((await res.json()) as { queued: number }).queued).toBeGreaterThan(0);
    expect((q.sent as Job[]).every((j) => j.type === "digest")).toBe(true);
  });
});
