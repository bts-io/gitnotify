import { createExecutionContext, env, waitOnExecutionContext } from "cloudflare:test";
import { afterEach, describe, expect, it, vi } from "vitest";
import { purgeRemoved } from "../../src/discord/health";
import { createLinkSession as discordLinkSession, ensureGuild } from "../../src/discord/store";
import worker from "../../src/index";
import { fakeQueue } from "./helpers";
import { fakeSlack } from "./slack-fake";
import { BOT_TOKEN, commandBody, logged, seedWorkspace, slackPost } from "./slack-helpers";

const BASE = "https://api.gitnotify.app";
const LINK = /https:\/\/api\.gitnotify\.app\/slack\/connect\/([A-Za-z0-9_-]{43})/;

async function command(text: string, team: string, user: string) {
  const q = fakeQueue();
  const res = await slackPost("/slack/commands", commandBody(text, { team, user }), {
    env: { ...env, NOTIFY: q.queue },
  });
  expect(res.status).toBe(200);
  const body = (await res.json()) as { response_type?: string; text?: string };
  return { ...body, text: body.text ?? "", sent: q.sent };
}

async function get(path: string, cookie?: string, init: RequestInit = {}) {
  const ctx = createExecutionContext();
  const headers = new Headers(init.headers);
  if (cookie) headers.set("cookie", `gn_link=${cookie}`);
  const res = await worker.fetch(
    new Request(`${BASE}${path}`, { redirect: "manual", ...init, headers }) as never,
    env,
    ctx,
  );
  await waitOnExecutionContext(ctx);
  return res;
}

const post = (path: string, cookie: string, body: string) =>
  get(path, cookie, {
    method: "POST",
    headers: { "content-type": "application/x-www-form-urlencoded" },
    body,
  });

const session = (nonce: string) =>
  env.DB.prepare("SELECT platform, space_id, user_id, purpose, used_at FROM link_sessions WHERE nonce = ?")
    .bind(nonce)
    .first<{
      platform: string;
      space_id: string;
      user_id: string;
      purpose: string;
      used_at: number | null;
    }>();

const sessionsOf = async (space: string, user: string) =>
  (
    await env.DB.prepare("SELECT count(*) n FROM link_sessions WHERE space_id = ? AND user_id = ?")
      .bind(space, user)
      .first<{ n: number }>()
  )?.n ?? 0;

/** A Slack link made through the real command, by the workspace's installer. */
async function slackLink(team: string, installer: string) {
  await seedWorkspace(team, { installedBy: installer });
  const reply = await command("connect", team, installer);
  const nonce = LINK.exec(reply.text)?.[1];
  expect(nonce, reply.text).toBeTruthy();
  return nonce!;
}

afterEach(() => vi.restoreAllMocks());

describe("/gitnotify connect: who may run it (decision 3 on #6)", () => {
  const TEAM = "TCONNECT01";

  it("gives the installer a one-time link without asking Slack, ephemeral, recorded as a Slack link", async () => {
    const slack = fakeSlack();
    await seedWorkspace(TEAM, { installedBy: "UINSTALL01" });
    const reply = await command("connect", TEAM, "UINSTALL01");
    expect(reply.response_type).toBe("ephemeral");
    const nonce = LINK.exec(reply.text)?.[1];
    expect(nonce, reply.text).toBeTruthy();
    expect(reply.text).toMatch(/administer/);
    expect(reply.text).toMatch(/10 minutes/);
    expect(slack.methods()).toEqual([]);
    expect(await session(nonce!)).toEqual({
      platform: "slack",
      space_id: TEAM,
      user_id: "UINSTALL01",
      purpose: "connect",
      used_at: null,
    });
  });

  it("lets a workspace admin or owner in, checked with users.info and the bot token", async () => {
    const slack = fakeSlack({
      roles: { UADMIN0001: "admin", UOWNER0001: "owner", UPRIME0001: "primary_owner" },
    });
    await seedWorkspace(TEAM, { installedBy: "UINSTALL01" });
    for (const user of ["UADMIN0001", "UOWNER0001", "UPRIME0001"]) {
      const reply = await command("connect", TEAM, user);
      expect(reply.text, user).toMatch(LINK);
    }
    const infos = slack.calls.filter((c) => c.method === "users.info");
    expect(infos.map((c) => c.args.user)).toEqual(["UADMIN0001", "UOWNER0001", "UPRIME0001"]);
    expect(infos.every((c) => c.token === `Bearer ${BOT_TOKEN}`)).toBe(true);
  });

  it("refuses a plain member, and makes no link", async () => {
    fakeSlack({ roles: { UMEMBER001: "member" } });
    await seedWorkspace(TEAM, { installedBy: "UINSTALL01" });
    const reply = await command("connect", TEAM, "UMEMBER001");
    expect(reply.response_type).toBe("ephemeral");
    expect(reply.text).toMatch(/workspace admin or owner/);
    expect(reply.text).not.toMatch(LINK);
    expect(await sessionsOf(TEAM, "UMEMBER001")).toBe(0);
  });

  it("refuses when Slack can't say who the person is, and makes no link", async () => {
    fakeSlack({ usersInfoError: "ratelimited" });
    await seedWorkspace(TEAM, { installedBy: "UINSTALL01" });
    const reply = await command("connect", TEAM, "UUNKNOWN01");
    expect(reply.text).toMatch(/couldn't check/);
    expect(await sessionsOf(TEAM, "UUNKNOWN01")).toBe(0);
  });

  it("answers a workspace that isn't installed (or removed it) without calling Slack", async () => {
    const slack = fakeSlack({ roles: { UADMIN0001: "admin" } });
    await seedWorkspace("TREMOVED01", { status: "removed", token: null, removedAt: Date.now() });
    for (const team of ["TNOTHERE01", "TREMOVED01"]) {
      const reply = await command("connect", team, "UADMIN0001");
      expect(reply.text, team).toMatch(/isn't installed/);
    }
    expect(slack.methods()).toEqual([]);
  });
});

describe("Slack connect web flow", () => {
  it("proves admin, offers only administered repos, saves only proven ones for the workspace, revokes the token", async () => {
    const slack = fakeSlack();
    const log = vi.spyOn(console, "log");
    const warn = vi.spyOn(console, "warn");
    const nonce = await slackLink("TWEBFLOW01", "UINSTWEB01");

    const start = await get(`/slack/connect/${nonce}`);
    expect(start.status).toBe(302);
    const cookie = start.headers.get("set-cookie") ?? "";
    expect(cookie).toContain(`gn_link=${nonce}`);
    expect(cookie).toContain("HttpOnly");
    expect(cookie).toContain("Secure");
    expect(cookie).toMatch(/Path=\//);
    const to = new URL(start.headers.get("location")!);
    expect(`${to.origin}${to.pathname}`).toBe("https://github.com/login/oauth/authorize");
    expect(to.searchParams.get("state")).toBe(nonce);
    expect(to.searchParams.get("client_id")).toBe("Iv-test-client");
    // One GitHub callback for every platform: the GitHub App keeps a single redirect.
    expect(to.searchParams.get("redirect_uri")).toBe(`${BASE}/oauth/github`);

    const back = await get(`/oauth/github?code=abc&state=${nonce}`, nonce);
    expect(back.status).toBe(302);
    expect(back.headers.get("location")).toBe(`/slack/connect/${nonce}/select`);
    expect(
      slack.github.some((c) =>
        c.startsWith("DELETE https://api.github.com/applications/Iv-test-client/token"),
      ),
    ).toBe(true);

    const select = await (await get(`/slack/connect/${nonce}/select`, nonce)).text();
    expect(select).toContain("h1n054ur/admin-repo");
    expect(select).not.toContain("someone/read-only");
    expect(select).toContain(`action="/slack/connect/${nonce}"`);
    expect(select).not.toContain("Discord");

    // A forged form adds repo 2 (not administered) and 999 (not seen): both ignored.
    const save = await post(`/slack/connect/${nonce}`, nonce, "repo=1&repo=2&repo=999");
    expect(save.status).toBe(200);
    const done = await save.text();
    expect(done).toContain("h1n054ur/admin-repo");
    expect(done).toContain("/gitnotify setup");
    expect(done).not.toContain("Discord");
    const rows = await env.DB.prepare(
      "SELECT repo_id, installation_id, full_name, connected_by_slack, connected_by_github FROM slack_workspace_repos WHERE team_id = ?",
    )
      .bind("TWEBFLOW01")
      .all();
    expect(rows.results).toEqual([
      {
        repo_id: 1,
        installation_id: 11,
        full_name: "h1n054ur/admin-repo",
        connected_by_slack: "UINSTWEB01",
        connected_by_github: 78293294,
      },
    ]);
    const discordRows = await env.DB.prepare("SELECT count(*) n FROM discord_guild_repos WHERE guild_id = ?")
      .bind("TWEBFLOW01")
      .first<{ n: number }>();
    expect(discordRows?.n).toBe(0);
    const audited = await env.DB.prepare("SELECT actor, action, subject FROM audit WHERE subject = ?")
      .bind("TWEBFLOW01:1")
      .all();
    expect(audited.results).toContainEqual({
      actor: "slack:UINSTWEB01",
      action: "repo.connect",
      subject: "TWEBFLOW01:1",
    });

    // Single use.
    expect((await get(`/slack/connect/${nonce}`)).status).toBe(410);
    expect((await post(`/slack/connect/${nonce}`, nonce, "repo=1")).status).toBe(410);

    // Logs: ids and outcomes only.
    const text = logged([log, warn]);
    for (const secret of ["gho_test", "abc", nonce, "h1n054ur/admin-repo", BOT_TOKEN])
      expect(text).not.toContain(secret);
  });

  it("connecting again updates the workspace's row instead of adding one", async () => {
    fakeSlack();
    for (let round = 0; round < 2; round++) {
      const nonce = await slackLink("TAGAIN0001", "UINSTAGN01");
      await get(`/slack/connect/${nonce}`);
      await get(`/oauth/github?code=abc&state=${nonce}`, nonce);
      await post(`/slack/connect/${nonce}`, nonce, "repo=1");
    }
    const n = await env.DB.prepare("SELECT count(*) n FROM slack_workspace_repos WHERE team_id = ?")
      .bind("TAGAIN0001")
      .first<{ n: number }>();
    expect(n?.n).toBe(1);
  });

  it("refuses a callback or picker whose link isn't this browser's", async () => {
    fakeSlack();
    const nonce = await slackLink("TMISMATCH1", "UINSTMIS01");
    const other = await slackLink("TMISMATCH1", "UINSTMIS01");
    expect((await get(`/oauth/github?code=abc&state=${nonce}`, other)).status).toBe(400);
    expect((await get(`/oauth/github?code=abc&state=${nonce}`)).status).toBe(400);
    await get(`/oauth/github?code=abc&state=${nonce}`, nonce);
    expect((await get(`/slack/connect/${nonce}/select`, other)).status).toBe(400);
    expect((await post(`/slack/connect/${nonce}`, other, "repo=1")).status).toBe(400);
  });

  it("an expired or unknown link is refused", async () => {
    fakeSlack();
    await seedWorkspace("TEXPIRED01", { installedBy: "UINSTEXP01" });
    expect((await get("/slack/connect/not-a-real-link")).status).toBe(410);
    const nonce = await slackLink("TEXPIRED01", "UINSTEXP01");
    await env.DB.prepare("UPDATE link_sessions SET expires_at = ? WHERE nonce = ?")
      .bind(Date.now() - 1000, nonce)
      .run();
    expect((await get(`/slack/connect/${nonce}`)).status).toBe(410);
  });

  it("keeps Discord and Slack links apart: neither platform's pages serve the other's link", async () => {
    fakeSlack();
    const slackNonce = await slackLink("TAPART0001", "UINSTAPT01");
    const discordNonce = await discordLinkSession(env.DB, "700000000000000077", "u-admin");
    expect((await get(`/slack/connect/${discordNonce}`)).status).toBe(410);
    expect((await get(`/connect/${slackNonce}`)).status).toBe(410);
    // Proven through the shared callback, the Slack link still isn't usable on Discord's picker or form.
    await get(`/slack/connect/${slackNonce}`);
    expect(
      (await get(`/oauth/github?code=abc&state=${slackNonce}`, slackNonce)).headers.get("location"),
    ).toBe(`/slack/connect/${slackNonce}/select`);
    expect((await get(`/connect/${slackNonce}/select`, slackNonce)).status).toBe(410);
    expect((await post(`/connect/${slackNonce}`, slackNonce, "repo=1")).status).toBe(410);
    // And the Discord link is still Discord's: its callback goes to Discord's picker.
    expect(
      (await get(`/oauth/github?code=abc&state=${discordNonce}`, discordNonce)).headers.get("location"),
    ).toBe(`/connect/${discordNonce}/select`);
    expect((await get(`/slack/connect/${discordNonce}/select`, discordNonce)).status).toBe(410);
  });
});

describe("/connect/installed: the GitHub App's one Setup URL sends each platform back", () => {
  it("carries on a live Slack link in Slack's picker, and a live Discord link in Discord's", async () => {
    fakeSlack();
    const slackNonce = await slackLink("TINSTALLED", "UINSTINS01");
    const s = await get("/connect/installed", slackNonce);
    expect(s.status).toBe(302);
    expect(s.headers.get("location")).toBe(`/slack/connect/${slackNonce}`);
    const discordNonce = await discordLinkSession(env.DB, "700000000000000078", "u-admin");
    const d = await get("/connect/installed", discordNonce);
    expect(d.status).toBe(302);
    expect(d.headers.get("location")).toBe(`/connect/${discordNonce}`);
  });

  it("says Return to Slack when the browser's link was a Slack one that is used up", async () => {
    fakeSlack();
    const nonce = await slackLink("TINSTALLED", "UINSTINS01");
    await env.DB.prepare("UPDATE link_sessions SET used_at = ? WHERE nonce = ?")
      .bind(Date.now(), nonce)
      .run();
    const res = await get("/connect/installed", nonce);
    expect(res.status).toBe(200);
    const html = await res.text();
    expect(html).toContain("Return to Slack");
    expect(html).toContain("/gitnotify connect");
    expect(html).not.toContain("Discord");
  });

  it("keeps Discord's wording when there is no link at all", async () => {
    const res = await get("/connect/installed");
    expect(res.status).toBe(200);
    const html = await res.text();
    expect(html).toContain("Return to Discord");
    expect(html).toContain("/github connect");
  });
});

describe("link sessions are platform-neutral", () => {
  it("a Discord link is stored as platform discord, keyed by the server and the person", async () => {
    const nonce = await discordLinkSession(env.DB, "700000000000000079", "u-someone", Date.now(), "link");
    expect(await session(nonce)).toEqual({
      platform: "discord",
      space_id: "700000000000000079",
      user_id: "u-someone",
      purpose: "link",
      used_at: null,
    });
  });

  it("purging a removed Discord server deletes only that server's Discord links", async () => {
    const id = "700000000000000080";
    await ensureGuild(env.DB, id);
    await env.DB.prepare("UPDATE discord_guilds SET status = 'removed', removed_at = ? WHERE guild_id = ?")
      .bind(Date.now() - 31 * 24 * 60 * 60 * 1000, id)
      .run();
    const discordNonce = await discordLinkSession(env.DB, id, "u-x");
    // A Slack link whose space id happens to be the same string survives.
    const now = Date.now();
    await env.DB.prepare(
      "INSERT INTO link_sessions (nonce, platform, space_id, user_id, purpose, created_at, expires_at) VALUES (?, 'slack', ?, 'U1', 'connect', ?, ?)",
    )
      .bind("s".repeat(43), id, now, now + 600_000)
      .run();
    await purgeRemoved(env.DB);
    expect(await session(discordNonce)).toBeNull();
    expect(await session("s".repeat(43))).not.toBeNull();
  });
});
