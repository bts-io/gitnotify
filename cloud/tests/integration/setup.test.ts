import { createExecutionContext, env, waitOnExecutionContext } from "cloudflare:test";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { resetAvatar } from "../../src/discord/rest";
import { webhookUrl } from "../../src/discord/store";
import worker from "../../src/index";
import type { Job } from "../../src/queue";
import { consume, fakeQueue, json } from "./helpers";

const GUILD = "800000000000000008";
const ADMIN = "u-admin";
const APP = env.DISCORD_APPLICATION_ID;
const ALL = "805391376";

/** A fake Discord server: channels and webhooks the bot creates, deletable by the test. */
function fakeDiscord(opts: { avatar?: boolean } = {}) {
  let next = 5000;
  const channels = new Map<string, Record<string, unknown>>();
  const webhooks = new Map<string, { channel: string; avatar?: string }>();
  const emojis: { id: string; name: string }[] = [];
  const hidden = new Set<string>();
  const edits: unknown[] = [];
  const calls: string[] = [];
  vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
    const url = String(input instanceof Request ? input.url : input);
    const method = init?.method ?? "GET";
    const body = init?.body ? JSON.parse(String(init.body)) : undefined;
    calls.push(`${method} ${url.replace("https://discord.com/api/v10", "")}`);
    const channelCreate = /\/guilds\/(\d+)\/channels$/.exec(url);
    const channelGet = /\/channels\/(\d+)$/.exec(url);
    const webhookCreate = /\/channels\/(\d+)\/webhooks$/.exec(url);
    const webhookGet = /\/webhooks\/(\d+)\/[\w-]+$/.exec(url);
    if (method === "POST" && channelCreate) {
      const id = String(next++);
      channels.set(id, { id, ...body });
      return json(201, { id });
    }
    if (method === "GET" && channelGet && hidden.has(channelGet[1]!)) return json(403, { code: 50001 });
    if (method === "GET" && channelGet)
      return channels.has(channelGet[1]!)
        ? json(200, channels.get(channelGet[1]!))
        : json(404, { code: 10003 });
    if (url.endsWith("/users/@me")) return json(200, { id: APP, avatar: opts.avatar ? "abc123" : null });
    if (url.endsWith("/applications/@me")) return json(200, { id: APP, icon: null });
    if (url.startsWith("https://cdn.discordapp.com/avatars/"))
      return new Response(new Uint8Array([137, 80, 78, 71]));
    if (url.endsWith(`/applications/${APP}/emojis`)) {
      if (method === "GET") return json(200, { items: emojis });
      const id = String(next++);
      emojis.push({ id, name: body.name });
      return json(201, { id, name: body.name, animated: true });
    }
    const webhookPatch = /\/webhooks\/(\d+)$/.exec(url);
    if (method === "PATCH" && webhookPatch) {
      Object.assign(webhooks.get(webhookPatch[1]!) ?? {}, { avatar: "set" });
      return json(200, {});
    }
    if (method === "POST" && webhookCreate) {
      const id = String(next++);
      webhooks.set(id, { channel: webhookCreate[1]!, ...(body.avatar ? { avatar: body.avatar } : {}) });
      return json(200, { id, token: `tok${id}`, channel_id: webhookCreate[1] });
    }
    if (method === "GET" && webhookGet) {
      const w = webhooks.get(webhookGet[1]!);
      return w
        ? json(200, {
            id: webhookGet[1],
            guild_id: GUILD,
            channel_id: w.channel,
            application_id: APP,
            avatar: w.avatar ? "hash" : null,
          })
        : json(404, { code: 10015 });
    }
    const permission = /\/channels\/(\d+)\/permissions\/(\d+)$/.exec(url);
    if (permission) {
      const ch = channels.get(permission[1]!);
      if (!ch) return json(404, { code: 10003 });
      const list = ((ch.permission_overwrites ?? []) as { id: string }[]).filter(
        (o) => o.id !== permission[2],
      );
      if (method === "PUT") list.push({ id: permission[2]!, ...body });
      ch.permission_overwrites = list;
      return new Response(null, { status: 204 });
    }
    if (method === "PATCH" && channelGet) {
      const ch = channels.get(channelGet[1]!);
      if (!ch) return json(404, { code: 10003 });
      Object.assign(ch, body);
      return json(200, ch);
    }
    if (method === "PATCH" && url.includes("/messages/@original")) {
      edits.push(body);
      return new Response(null, { status: 200 });
    }
    return json(404, {});
  });
  return { channels, webhooks, edits, calls, emojis, hidden };
}

async function interact(body: Record<string, unknown>, queue = fakeQueue()) {
  const raw = JSON.stringify({
    id: "i",
    token: "itoken",
    guild_id: GUILD,
    app_permissions: ALL,
    member: { user: { id: ADMIN }, permissions: "32" },
    ...body,
  });
  const ts = String(Math.floor(Date.now() / 1000));
  const { alg: _alg, ...jwk } = JSON.parse(env.TEST_DISCORD_PRIVATE_JWK) as JsonWebKey;
  const key = await crypto.subtle.importKey("jwk", jwk, { name: "Ed25519" }, false, ["sign"]);
  const sig = await crypto.subtle.sign("Ed25519", key, new TextEncoder().encode(ts + raw));
  const ctx = createExecutionContext();
  const res = await worker.fetch(
    new Request("https://notify.test/discord/interactions", {
      method: "POST",
      headers: {
        "x-signature-timestamp": ts,
        "x-signature-ed25519": [...new Uint8Array(sig)].map((b) => b.toString(16).padStart(2, "0")).join(""),
      },
      body: raw,
    }) as never,
    // Off here: these tests run the wizard many times a minute for the same person.
    { ...env, NOTIFY: queue.queue, RL_COMMANDS: undefined },
    ctx,
  );
  await waitOnExecutionContext(ctx);
  return {
    body: (await res.json()) as { type: number; data: Record<string, unknown> },
    sent: queue.sent as Job[],
  };
}
const setup = (perms = ALL) => interact({ type: 2, app_permissions: perms, data: { name: "setup" } });
const click = (custom_id: string, values?: string[], user = ADMIN) =>
  interact({
    type: 3,
    member: { user: { id: user }, permissions: "32" },
    data: { custom_id, component_type: values ? 3 : 2, ...(values ? { values } : {}) },
  });
const repair = async () =>
  consume(
    (await interact({ type: 2, data: { name: "gitnotify", options: [{ name: "repair", type: 1 }] } })).sent,
  );
/** Runs the whole wizard for PingFlare with the given roles; returns what Discord now holds. */
async function setUp(roles: string[]) {
  const sid = idOf((await setup()).body.data);
  await click(`setup:${sid}:roles`, roles);
  await consume((await click(`setup:${sid}:create`)).sent);
}
const idOf = (data: Record<string, unknown>) =>
  /setup:([A-Za-z0-9_-]{16}):/.exec(JSON.stringify(data))?.[1] ?? "";

beforeEach(async () => {
  await env.DB.prepare(
    `INSERT INTO discord_guild_repos (guild_id, repo_id, installation_id, full_name, connected_by_discord, connected_by_github, created_at)
     VALUES (?, 4001, 11, 'h1n054ur/PingFlare', ?, 1, 0) ON CONFLICT DO NOTHING`,
  )
    .bind(GUILD, ADMIN)
    .run();
});
beforeEach(async () => {
  for (const table of ["discord_layouts", "discord_routes", "discord_webhooks"])
    await env.DB.prepare(`DELETE FROM ${table} WHERE guild_id = ?`).bind(GUILD).run();
});
afterEach(() => {
  vi.restoreAllMocks();
  resetAvatar();
});

describe("/setup", () => {
  it("without the setup permissions, says which are missing and how to fix it", async () => {
    fakeDiscord();
    const text = JSON.stringify((await setup("2048")).body);
    expect(text).toContain("Manage Channels, Manage Roles, Manage Webhooks");
    expect(text).toContain(`permissions=805391376`);
  });

  it("wizard → private category, channels, overwrites and app-owned webhooks; routes live; result posted", async () => {
    const d = fakeDiscord();
    const start = await setup();
    expect(start.body.type).toBe(4);
    expect(start.body.data.flags).toBe(64 | 32768);
    const sid = idOf(start.body.data);
    expect(sid).toHaveLength(16);

    expect((await click(`setup:${sid}:roles`, ["123456789012345678"])).body.type).toBe(7);
    expect((await click(`setup:${sid}:layout:repo`)).body.type).toBe(7);
    // Someone else can't drive this wizard.
    expect(JSON.stringify((await click(`setup:${sid}:create`, undefined, "intruder")).body)).toContain(
      "Only the person who ran",
    );

    const created = await click(`setup:${sid}:create`);
    expect(JSON.stringify(created.body)).toContain("Creating channels");
    expect(created.sent).toEqual([
      expect.objectContaining({ type: "setup", sessionId: sid, token: "itoken" }),
    ]);

    await consume(created.sent);
    const [category, activity, deploys] = [...d.channels.values()];
    expect(category).toMatchObject({ name: "PingFlare", type: 4 });
    const ow = category!.permission_overwrites as { id: string; type: number; allow: string; deny: string }[];
    expect(ow).toEqual([
      { id: GUILD, type: 0, allow: "0", deny: String((1n << 10n) | (1n << 11n)) },
      {
        id: APP,
        type: 1,
        allow: String((1n << 10n) | (1n << 11n) | (1n << 14n) | (1n << 16n) | (1n << 29n)),
        deny: "0",
      },
      { id: "123456789012345678", type: 0, allow: String((1n << 10n) | (1n << 16n)), deny: "0" },
    ]);
    expect(activity).toMatchObject({
      name: "activity",
      type: 0,
      parent_id: category!.id,
      permission_overwrites: ow,
    });
    expect(deploys).toMatchObject({ name: "deploys", parent_id: category!.id });
    expect(d.webhooks.size).toBe(2);
    expect(await webhookUrl(env.DB, env.GITNOTIFY_MASTER_KEY, GUILD, String(activity!.id))).toMatch(
      /^https:\/\/discord\.com\/api\/webhooks\/\d+\/tok\d+$/,
    );
    const routes = await env.DB.prepare(
      "SELECT kind, channel_id FROM discord_routes WHERE guild_id = ? ORDER BY kind",
    )
      .bind(GUILD)
      .all();
    expect(routes.results).toEqual([
      { kind: "activity", channel_id: activity!.id },
      { kind: "deploys", channel_id: deploys!.id },
    ]);
    expect(await env.DB.prepare("SELECT 1 FROM repo_settings WHERE repo_id = 4001").first()).not.toBeNull();
    expect(JSON.stringify(d.edits.at(-1))).toContain("GitNotify is set up");

    // Repair: someone deletes #deploys and its webhook goes with it; repair restores it with the same access.
    d.channels.delete(String(deploys!.id));
    const repair = await interact({
      type: 2,
      data: { name: "gitnotify", options: [{ name: "repair", type: 1 }] },
    });
    expect(repair.body.type).toBe(5);
    await consume(repair.sent);
    const restored = [...d.channels.values()].at(-1)!;
    expect(restored).toMatchObject({ name: "deploys", parent_id: category!.id, permission_overwrites: ow });
    const after = await env.DB.prepare(
      "SELECT channel_id, needs_repair, paused FROM discord_routes WHERE guild_id = ? AND kind = 'deploys'",
    )
      .bind(GUILD)
      .first();
    expect(after).toEqual({ channel_id: restored.id, needs_repair: 0, paused: 0 });
    expect(JSON.stringify(d.edits.at(-1))).toContain("restored #deploys");
    // A deferred reply starts plain: the edit must carry the Components V2 flag, or Discord keeps "thinking" forever.
    expect(d.edits.at(-1)).toMatchObject({ flags: 32768 });

    // Nothing missing: repair changes nothing and says so.
    const before = d.channels.size;
    await consume(
      (await interact({ type: 2, data: { name: "gitnotify", options: [{ name: "repair", type: 1 }] } })).sent,
    );
    expect(d.channels.size).toBe(before);
    expect(JSON.stringify(d.edits.at(-1))).toContain(": fine");
  });

  it("nothing connected (or everything already set up) → nothing to set up", async () => {
    fakeDiscord();
    const text = JSON.stringify(
      (await interact({ type: 2, guild_id: "800000000000000009", data: { name: "setup" } })).body,
    );
    expect(text).toContain("Nothing to set up");
  });

  it("a deleted webhook pauses the route and marks it for repair instead of retrying", async () => {
    await env.DB.prepare(
      "INSERT INTO discord_routes (guild_id, repo_id, kind, channel_id, created_at) VALUES ('810', 4002, 'activity', 'c810', 0) ON CONFLICT DO NOTHING",
    ).run();
    const { saveWebhook } = await import("../../src/discord/store");
    await saveWebhook(env.DB, env.GITNOTIFY_MASTER_KEY, {
      guildId: "810",
      channelId: "c810",
      webhookId: "9",
      url: "https://discord.com/api/webhooks/9/gone",
    });
    vi.spyOn(globalThis, "fetch").mockImplementation(async () => json(404, { code: 10015 }));
    const { route } = await import("../../src/core/route");
    const { pullRequestEvent, withRepository } = await import("../fixtures/github");
    const r = route(
      { repoId: 4002, fullName: "o/r" },
      "pull_request",
      withRepository(pullRequestEvent("opened"), "o/r", 4002),
      "d-gone",
    );
    if (r.kind !== "work") throw new Error("expected work");
    const res = await consume(
      r.facts.map((f) => ({
        deliveryId: "d-gone",
        event: "pull_request",
        repo: "o/r",
        type: "fact" as const,
        ...f,
      })),
    );
    expect(res.retryMessages).toEqual([]);
    expect(
      await env.DB.prepare("SELECT paused, needs_repair FROM discord_routes WHERE guild_id = '810'").first(),
    ).toEqual({ paused: 1, needs_repair: 1 });
  });

  it("a deleted category: repair recreates it, puts the channels Discord left behind back in, and restores privacy", async () => {
    const d = fakeDiscord();
    await setUp(["123456789012345678"]);
    const [category, activity, deploys] = [...d.channels.values()];
    // Discord deletes only the category; its channels stay, uncategorised. Someone also made #activity public.
    d.channels.delete(String(category!.id));
    activity!.parent_id = null;
    deploys!.parent_id = null;
    activity!.permission_overwrites = [];
    await repair();
    const fresh = [...d.channels.values()].find((c) => c.type === 4)!;
    expect(fresh).toMatchObject({ name: "PingFlare" });
    expect(activity!.parent_id).toBe(fresh.id);
    expect(deploys!.parent_id).toBe(fresh.id);
    expect(activity!.permission_overwrites).toEqual(deploys!.permission_overwrites);
    const text = JSON.stringify(d.edits.at(-1));
    expect(text).toContain("#activity's place in its category");
    expect(text).toContain("#activity's privacy");
    // Everything is where it was recorded: a second repair has nothing to do.
    await repair();
    expect(JSON.stringify(d.edits.at(-1))).toContain(": fine");
  });

  it("/gitnotify access: changes which roles can read, never @everyone, only for the admin who ran it", async () => {
    const d = fakeDiscord();
    await setUp(["123456789012345678"]);
    const start = await interact({
      type: 2,
      data: { name: "gitnotify", options: [{ name: "access", type: 1 }] },
    });
    expect(start.body.data.flags).toBe(64 | 32768);
    const sid = idOf(start.body.data);
    // Today's roles are shown and preselected.
    expect(JSON.stringify(start.body.data)).toContain("<@&123456789012345678> can read");
    expect(JSON.stringify((await click(`setup:${sid}:create`, undefined, "intruder")).body)).toContain(
      "Only the person who ran",
    );
    // @everyone (the server's own id) is dropped: it would make the channels public.
    await click(`setup:${sid}:roles`, ["223456789012345678", GUILD]);
    const apply = await click(`setup:${sid}:create`);
    expect(JSON.stringify(apply.body)).toContain("Updating access");
    await consume(apply.sent);
    for (const ch of d.channels.values()) {
      const ids = (ch.permission_overwrites as { id: string }[]).map((o) => o.id);
      expect(ids).toContain("223456789012345678");
      expect(ids).not.toContain("123456789012345678");
      expect(ids.filter((id) => id === GUILD)).toHaveLength(1);
    }
    expect(d.calls.filter((c) => c.startsWith("DELETE")).length).toBe(3);
    expect(
      await env.DB.prepare("SELECT roles FROM discord_layouts WHERE guild_id = ?").bind(GUILD).first(),
    ).toEqual({ roles: '["223456789012345678"]' });
    expect(JSON.stringify(d.edits.at(-1))).toContain("Access updated");
    // And repair now restores the new access, not the old.
    const [, activity] = [...d.channels.values()];
    activity!.permission_overwrites = [];
    await repair();
    expect((activity!.permission_overwrites as { id: string }[]).map((o) => o.id)).toContain(
      "223456789012345678",
    );
  });

  it("everything set up: /setup points to access, repair and connect", async () => {
    fakeDiscord();
    await setUp([]);
    const text = JSON.stringify((await setup()).body);
    expect(text).toContain("Nothing to set up");
    expect(text).toContain("/gitnotify access");
    expect(text).toContain("/gitnotify repair");
  });

  it("webhooks carry the bot's picture; repair gives it to older ones; working messages show the app's spinner", async () => {
    const d = fakeDiscord({ avatar: true });
    const sid = idOf((await setup()).body.data);
    const created = await click(`setup:${sid}:create`);
    // The spinner emoji is uploaded once, then found by name.
    expect(d.emojis).toEqual([{ id: expect.any(String), name: "gitnotify_loading" }]);
    expect(JSON.stringify(created.body)).toContain(
      `<a:gitnotify_loading:${d.emojis[0]!.id}> Creating channels`,
    );
    await consume(created.sent);
    const hooks = [...d.webhooks.values()];
    expect(hooks.map((h) => h.avatar)).toEqual([
      "data:image/png;base64,iVBORw==",
      "data:image/png;base64,iVBORw==",
    ]);
    // A webhook made before pictures: repair adds it, and says so once.
    delete hooks[0]!.avatar;
    await repair();
    expect(hooks[0]!.avatar).toBe("set");
    expect(JSON.stringify(d.edits.at(-1))).toContain("GitNotify's picture on #activity");
    await repair();
    expect(JSON.stringify(d.edits.at(-1))).toContain(": fine");
  });

  it("kicked and re-added: repairing by itself makes no duplicates; an admin's repair rebuilds and says why", async () => {
    const d = fakeDiscord();
    await setUp([]);
    // Removing the bot drops its access: the channels are still there, but it gets 403 for them.
    for (const id of d.channels.keys()) d.hidden.add(id);
    const before = d.channels.size;
    await consume([
      { type: "repair", guildId: GUILD, userId: "", deliveryId: "r-auto", event: "repair", repo: "-" },
    ]);
    expect(d.channels.size).toBe(before);
    const routes = await env.DB.prepare("SELECT paused, needs_repair FROM discord_routes WHERE guild_id = ?")
      .bind(GUILD)
      .all();
    expect(routes.results).toEqual([
      { paused: 1, needs_repair: 1 },
      { paused: 1, needs_repair: 1 },
    ]);
    await repair();
    expect(d.channels.size).toBe(before + 3);
    const text = JSON.stringify(d.edits.at(-1));
    expect(text).toContain("could no longer see the old category, #activity, #deploys");
    expect(
      (
        await env.DB.prepare("SELECT paused, needs_repair FROM discord_routes WHERE guild_id = ?")
          .bind(GUILD)
          .all()
      ).results,
    ).toEqual([
      { paused: 0, needs_repair: 0 },
      { paused: 0, needs_repair: 0 },
    ]);
  });
});
