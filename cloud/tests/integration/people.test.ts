import { createExecutionContext, env, waitOnExecutionContext } from "cloudflare:test";
import { afterEach, describe, expect, it, vi } from "vitest";
import { route } from "../../src/core/route";
import { createLinkSession, personByDiscord } from "../../src/discord/store";
import worker from "../../src/index";
import type { IngressJob } from "../../src/queue";
import { pullRequestEvent } from "../fixtures/github";
import { type Call, consume, discord, hook, json, seedGuild } from "./helpers";

const BASE = "https://api.gitnotify.app";
afterEach(() => vi.restoreAllMocks());

async function http(path: string, cookie?: string) {
  const ctx = createExecutionContext();
  const res = await worker.fetch(
    new Request(`${BASE}${path}`, {
      redirect: "manual",
      headers: cookie ? { cookie: `gn_link=${cookie}` } : {},
    }) as never,
    env,
    ctx,
  );
  await waitOnExecutionContext(ctx);
  return res;
}

async function command(guild: string, user: string, name: string, options?: unknown[], permissions = "0") {
  const raw = JSON.stringify({
    id: "i",
    type: 2,
    token: "t",
    guild_id: guild,
    member: { user: { id: user }, permissions },
    data: { name, ...(options ? { options } : {}) },
  });
  const ts = String(Math.floor(Date.now() / 1000));
  const { alg: _alg, ...jwk } = JSON.parse(env.TEST_DISCORD_PRIVATE_JWK) as JsonWebKey;
  const key = await crypto.subtle.importKey("jwk", jwk, { name: "Ed25519" }, false, ["sign"]);
  const sig = await crypto.subtle.sign("Ed25519", key, new TextEncoder().encode(ts + raw));
  const ctx = createExecutionContext();
  const res = await worker.fetch(
    new Request(`${BASE}/discord/interactions`, {
      method: "POST",
      headers: {
        "x-signature-timestamp": ts,
        "x-signature-ed25519": [...new Uint8Array(sig)].map((b) => b.toString(16).padStart(2, "0")).join(""),
      },
      body: raw,
    }) as never,
    env,
    ctx,
  );
  await waitOnExecutionContext(ctx);
  return JSON.stringify(await res.json());
}

describe("/link", () => {
  it("links the person who ran it to the GitHub account they sign in with; mentions by default", async () => {
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
      const url = String(input instanceof Request ? input.url : input);
      if (url.endsWith("/login/oauth/access_token")) return json(200, { access_token: "gho_x" });
      if (url.endsWith("/user")) return json(200, { id: 555, login: "octo" });
      return new Response(null, { status: 204 });
    });
    const out = await command("900", "u-link", "link");
    const nonce = /\/connect\/([A-Za-z0-9_-]{43})/.exec(out)?.[1];
    expect(nonce).toBeDefined();
    expect((await http(`/connect/${nonce}`)).status).toBe(302);
    const done = await http(`/oauth/github?code=c&state=${nonce}`, nonce);
    expect(await done.text()).toContain("linked as <strong>octo</strong>");
    expect(await personByDiscord(env.DB, "900", "u-link")).toMatchObject({
      githubLogin: "octo",
      githubUserId: 555,
      notify: "mention",
    });
    // Single use; and a session opened by someone else can't be completed from a browser without its cookie.
    expect((await http(`/oauth/github?code=c&state=${nonce}`, nonce)).status).toBe(410);
    const other = await createLinkSession(env.DB, "900", "u-other", Date.now(), "link");
    expect((await http(`/oauth/github?code=c&state=${other}`, nonce)).status).toBe(400);
  });

  it("a newer proof replaces the older link by login or GitHub id in only that server", async () => {
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
      const url = String(input instanceof Request ? input.url : input);
      if (url.endsWith("/login/oauth/access_token")) return json(200, { access_token: "gho_x" });
      if (url.endsWith("/user")) return json(200, { id: 555, login: "octo" });
      return new Response(null, { status: 204 });
    });
    for (const [guild, user, login, id, notify] of [
      ["902", "old-login", "Octo", null, "dm"],
      ["902", "old-id", "previous-name", 555, "mention"],
      ["902", "new-link", "different-account", 999, "off"],
      ["903", "other-server", "octo", 555, "dm"],
    ]) {
      await env.DB.prepare(`INSERT INTO discord_people
        (guild_id, discord_user_id, github_login, github_user_id, dm_opt_in, notify, created_at)
        VALUES (?, ?, ?, ?, 0, ?, 0)`)
        .bind(guild, user, login, id, notify)
        .run();
    }
    const nonce = await createLinkSession(env.DB, "902", "new-link", Date.now(), "link");
    const done = await http(`/oauth/github?code=c&state=${nonce}`, nonce);
    expect(done.status).toBe(200);
    expect(await personByDiscord(env.DB, "902", "old-login")).toBeUndefined();
    expect(await personByDiscord(env.DB, "902", "old-id")).toBeUndefined();
    expect(await personByDiscord(env.DB, "902", "new-link")).toMatchObject({
      githubLogin: "octo",
      githubUserId: 555,
      notify: "off",
    });
    expect(await personByDiscord(env.DB, "903", "other-server")).toMatchObject({
      githubLogin: "octo",
      notify: "dm",
    });
  });

  it("/notify changes how, per server; unlinked people are told to /link", async () => {
    await seedGuild("901", {
      repoId: 9901,
      fullName: "o/n",
      channels: { activity: "n-a" },
      people: ["h1n054ur"],
    });
    expect(
      await command("901", "901:h1n054ur", "notify", [{ name: "how", type: 3, value: "mention" }]),
    ).toContain("mention you");
    expect((await personByDiscord(env.DB, "901", "901:h1n054ur"))?.notify).toBe("mention");
    expect(await command("901", "nobody", "notify", [{ name: "how", type: 3, value: "dm" }])).toContain(
      "Run `/link` first",
    );
    expect(await command("901", "u", "gitnotify", [{ name: "people", type: 1 }], "32")).toContain(
      "h1n054ur · mention",
    );
  });
});

describe("intents by preference", () => {
  const review = (id: string, repoId: number) => {
    const r = route(
      { repoId, fullName: "o/r" },
      "pull_request",
      {
        ...pullRequestEvent("review_requested", { requested_reviewer: { login: "Arsh1a", id: 42667460 } }),
        repository: { id: repoId, full_name: "o/r" },
      },
      id,
    );
    if (r.kind !== "work") throw new Error("expected work");
    return r.intents.map(
      (intent): IngressJob => ({
        deliveryId: id,
        event: "pull_request",
        repo: "o/r",
        type: "intent",
        intent,
      }),
    );
  };

  it("mention: a message in the repository's channel pinging only that person; dm: a DM; off: nothing", async () => {
    await seedGuild("910", {
      repoId: 9910,
      fullName: "o/r",
      channels: { activity: "m-a", deploys: "m-d" },
      people: ["Arsh1a"],
    });
    await env.DB.prepare("UPDATE discord_people SET notify = 'mention' WHERE guild_id = '910'").run();
    const calls: Call[] = discord();
    await consume(review("pref-1", 9910));
    const post = calls.find((c) => c.url.startsWith(hook("m-a")))!;
    expect(post).toBeDefined();
    expect(post.body).toMatchObject({ allowed_mentions: { parse: [], users: ["910:Arsh1a"] } });
    expect(JSON.stringify(post.body)).toContain("<@910:Arsh1a>");
    expect(calls.some((c) => c.url.endsWith("/users/@me/channels"))).toBe(false);

    await env.DB.prepare("UPDATE discord_people SET notify = 'dm' WHERE guild_id = '910'").run();
    const dms = discord((c) =>
      c.url.endsWith("/users/@me/channels") ? json(200, { id: "dmc" }) : json(200, { id: "m" }),
    );
    await consume(review("pref-2", 9910));
    expect(dms.map((c) => c.url).filter((u) => u.endsWith("/users/@me/channels"))).toHaveLength(1);
    expect(dms.some((c) => c.url.startsWith(hook("m-a")))).toBe(false);

    await env.DB.prepare("UPDATE discord_people SET notify = 'off' WHERE guild_id = '910'").run();
    const none = discord();
    await consume(review("pref-3", 9910));
    expect(none).toEqual([]);
  });

  it("the same mention is never sent twice", async () => {
    await seedGuild("920", {
      repoId: 9920,
      fullName: "o/r",
      channels: { activity: "d-a" },
      people: ["Arsh1a"],
    });
    await env.DB.prepare("UPDATE discord_people SET notify = 'mention' WHERE guild_id = '920'").run();
    discord();
    const jobs = review("pref-dup", 9920);
    await consume(jobs);
    const again = discord();
    await consume(jobs, 2);
    expect(again).toEqual([]);
  });
});
