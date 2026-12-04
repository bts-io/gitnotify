import { env } from "cloudflare:test";
import { afterEach, describe, expect, it, vi } from "vitest";
import { open } from "../../src/shared/crypto";
import { json } from "./helpers";
import { BOT_TOKEN, logged, seedWorkspace, slackGet, workspace } from "./slack-helpers";

const SCOPES = ["chat:write", "commands", "im:write", "groups:read", "groups:write", "users:read"];
type SlackCall = { method: string; url: string; headers: Headers; body: string };

/** Stubs slack.com: records calls. oauth.v2.access answers with `exchange`, auth.revoke with ok. */
function slackApi(exchange: Record<string, unknown>) {
  const calls: SlackCall[] = [];
  vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
    const url = String(input instanceof Request ? input.url : input);
    calls.push({
      method: init?.method ?? "GET",
      url,
      headers: new Headers(init?.headers),
      body: init?.body ? String(init.body) : "",
    });
    if (url === "https://slack.com/api/oauth.v2.access") return json(200, exchange);
    if (url === "https://slack.com/api/auth.revoke") return json(200, { ok: true, revoked: true });
    return json(404, { ok: false, error: "unexpected" });
  });
  return calls;
}

const granted = (team: string, extra: Record<string, unknown> = {}) => ({
  ok: true,
  access_token: BOT_TOKEN,
  token_type: "bot",
  scope: SCOPES.join(","),
  bot_user_id: "UBOT00001",
  app_id: "A0000000001",
  team: { id: team, name: "Acme <b>& Co" },
  enterprise: null,
  is_enterprise_install: false,
  authed_user: { id: "UINST0001" },
  ...extra,
});

/** Starts an install: returns the state and the cookie header a browser would send back. */
async function start() {
  const res = await slackGet("/slack/install");
  expect(res.status).toBe(302);
  const to = new URL(res.headers.get("location") ?? "");
  const state = to.searchParams.get("state") ?? "";
  const cookie = res.headers.get("set-cookie") ?? "";
  return { res, to, state, cookie: `gn_slack=${state}`, setCookie: cookie };
}

const oauth = (query: string, cookie?: string) => slackGet(`/slack/oauth?${query}`, cookie ? { cookie } : {});

afterEach(() => vi.restoreAllMocks());

describe("GET /slack/install", () => {
  it("redirects to Slack's OAuth v2 page with the six bot scopes, our redirect and a fresh state", async () => {
    const { to, state, setCookie } = await start();
    expect(`${to.origin}${to.pathname}`).toBe("https://slack.com/oauth/v2/authorize");
    expect(to.searchParams.get("client_id")).toBe("test-slack-client");
    expect((to.searchParams.get("scope") ?? "").split(",").sort()).toEqual([...SCOPES].sort());
    expect(to.searchParams.get("user_scope")).toBeNull();
    expect(to.searchParams.get("redirect_uri")).toBe(`${env.PUBLIC_URL}/slack/oauth`);
    expect(state).toMatch(/^[A-Za-z0-9_-]{32,}$/);
    expect(setCookie).toContain(`gn_slack=${state}`);
    expect(setCookie).toMatch(/HttpOnly/i);
    expect(setCookie).toMatch(/Secure/i);
    expect(setCookie).toMatch(/SameSite=Lax/i);
    const row = await env.DB.prepare("SELECT * FROM slack_install_sessions WHERE state = ?")
      .bind(state)
      .first<{ created_at: number; expires_at: number; used_at: number | null }>();
    expect(row?.used_at).toBeNull();
    expect((row?.expires_at ?? 0) - (row?.created_at ?? 0)).toBe(10 * 60 * 1000);
    expect((await start()).state).not.toBe(state);
  });

  it("answers 503 while the Slack app isn't configured", async () => {
    const res = await slackGet("/slack/install", {}, { ...env, SLACK_CLIENT_ID: "" });
    expect(res.status).toBe(503);
    expect(res.headers.get("location")).toBeNull();
  });
});

describe("GET /slack/oauth", () => {
  it("exchanges the code once, stores the workspace with its bot token sealed, and audits the install", async () => {
    const calls = slackApi(granted("T0000000101"));
    const spies = [vi.spyOn(console, "log"), vi.spyOn(console, "warn"), vi.spyOn(console, "error")];
    const { state, cookie } = await start();
    const res = await oauth(`code=the-code-123&state=${state}`, cookie);
    expect(res.status).toBe(200);
    const html = await res.text();
    expect(html).toContain("Acme &lt;b&gt;&amp; Co");
    expect(html).toContain("/gitnotify help");

    // oauth.v2.access: POST, form-encoded, client credentials by HTTP Basic auth, the same redirect_uri.
    const exchange = calls.filter((c) => c.url === "https://slack.com/api/oauth.v2.access");
    expect(exchange).toHaveLength(1);
    expect(exchange[0]!.method).toBe("POST");
    expect(exchange[0]!.headers.get("content-type")).toContain("application/x-www-form-urlencoded");
    expect(exchange[0]!.headers.get("authorization")).toBe(
      `Basic ${btoa("test-slack-client:test-slack-client-secret")}`,
    );
    const form = new URLSearchParams(exchange[0]!.body);
    expect(form.get("code")).toBe("the-code-123");
    expect(form.get("redirect_uri")).toBe(`${env.PUBLIC_URL}/slack/oauth`);
    expect(exchange[0]!.body).not.toContain("test-slack-client-secret");

    const row = await workspace("T0000000101");
    expect(row).toMatchObject({
      team_name: "Acme <b>& Co",
      app_id: "A0000000001",
      bot_user_id: "UBOT00001",
      installed_by: "UINST0001",
      scopes: SCOPES.join(","),
      status: "active",
      removed_at: null,
    });
    expect(row?.token_ciphertext).toBeTruthy();
    expect(row?.token_ciphertext).not.toContain("xoxb");
    expect(JSON.stringify(row)).not.toContain(BOT_TOKEN);
    const token = await open(env.GITNOTIFY_MASTER_KEY, {
      ciphertext: row!.token_ciphertext!,
      iv: row!.token_iv!,
      version: row!.key_version!,
    });
    expect(token).toBe(BOT_TOKEN);

    const audit = await env.DB.prepare(
      "SELECT actor, action, subject FROM audit WHERE action = 'workspace.installed' AND subject = ?",
    )
      .bind("T0000000101")
      .first();
    expect(audit).toEqual({
      actor: "slack:UINST0001",
      action: "workspace.installed",
      subject: "T0000000101",
    });

    const session = await env.DB.prepare("SELECT used_at FROM slack_install_sessions WHERE state = ?")
      .bind(state)
      .first<{ used_at: number | null }>();
    expect(session?.used_at).toBeTypeOf("number");

    // Never in the logs: the token, the code, the client secret, the team name.
    const out = logged(spies);
    for (const secret of [BOT_TOKEN, "the-code-123", "test-slack-client-secret", "Acme <b>"])
      expect(out).not.toContain(secret);
  });

  it("a state works once: the second callback is refused without calling Slack", async () => {
    const calls = slackApi(granted("T0000000102"));
    const { state, cookie } = await start();
    expect((await oauth(`code=c1&state=${state}`, cookie)).status).toBe(200);
    expect((await oauth(`code=c2&state=${state}`, cookie)).status).toBe(410);
    expect(calls.filter((c) => c.url.endsWith("oauth.v2.access"))).toHaveLength(1);
  });

  it("refuses a state that isn't this browser's (no cookie, or another one) without calling Slack", async () => {
    const calls = slackApi(granted("T0000000103"));
    const { state } = await start();
    const other = await start();
    expect((await oauth(`code=c&state=${state}`)).status).toBe(400);
    expect((await oauth(`code=c&state=${state}`, other.cookie)).status).toBe(400);
    expect((await oauth(`code=c&state=`, "gn_slack=")).status).toBe(400);
    expect(calls).toHaveLength(0);
    expect(await workspace("T0000000103")).toBeNull();
  });

  it("refuses an unknown or expired state (410) without calling Slack", async () => {
    const calls = slackApi(granted("T0000000104"));
    const old = "e".repeat(43);
    await env.DB.prepare(
      "INSERT INTO slack_install_sessions (state, created_at, expires_at, used_at) VALUES (?, ?, ?, NULL)",
    )
      .bind(old, Date.now() - 20 * 60 * 1000, Date.now() - 10 * 60 * 1000)
      .run();
    expect((await oauth(`code=c&state=${old}`, `gn_slack=${old}`)).status).toBe(410);
    const ghost = "n".repeat(43);
    expect((await oauth(`code=c&state=${ghost}`, `gn_slack=${ghost}`)).status).toBe(410);
    expect(calls).toHaveLength(0);
  });

  it("a cancelled install (error=access_denied) says so and calls nothing", async () => {
    const calls = slackApi(granted("T0000000105"));
    const { state, cookie } = await start();
    const res = await oauth(`error=access_denied&state=${state}`, cookie);
    expect(res.status).toBe(400);
    expect(await res.text()).toMatch(/cancel/i);
    expect(calls).toHaveLength(0);
  });

  it("Slack refusing the code (ok: false) stores nothing", async () => {
    slackApi({ ok: false, error: "invalid_code" });
    const count = () => env.DB.prepare("SELECT count(*) n FROM slack_workspaces").first<{ n: number }>();
    const before = await count();
    const { state, cookie } = await start();
    expect((await oauth(`code=bad&state=${state}`, cookie)).status).toBe(502);
    expect(await count()).toEqual(before);
  });

  it("refuses a grant that isn't a bot token, and revokes whatever token came with it", async () => {
    const calls = slackApi(granted("T0000000106", { token_type: "user", access_token: "xoxp-user-token" }));
    const { state, cookie } = await start();
    expect((await oauth(`code=c&state=${state}`, cookie)).status).toBe(502);
    expect(await workspace("T0000000106")).toBeNull();
    const revoke = calls.find((c) => c.url === "https://slack.com/api/auth.revoke");
    expect(revoke?.headers.get("authorization")).toBe("Bearer xoxp-user-token");
  });

  it("refuses an Enterprise Grid org-wide install (workspace installs only) and revokes its token", async () => {
    const calls = slackApi(
      granted("T0000000107", {
        team: null,
        is_enterprise_install: true,
        enterprise: { id: "E1", name: "Org" },
      }),
    );
    const { state, cookie } = await start();
    const res = await oauth(`code=c&state=${state}`, cookie);
    expect(res.status).toBe(400);
    expect(await res.text()).toMatch(/workspace/i);
    expect(
      await env.DB.prepare("SELECT count(*) n FROM slack_workspaces WHERE team_id = 'E1'").first(),
    ).toEqual({
      n: 0,
    });
    const revoke = calls.find((c) => c.url === "https://slack.com/api/auth.revoke");
    expect(revoke?.method).toBe("POST");
    expect(revoke?.headers.get("authorization")).toBe(`Bearer ${BOT_TOKEN}`);
  });

  it("reinstalling a removed workspace within 30 days makes it active again with the new token", async () => {
    await seedWorkspace("T0000000108", {
      status: "removed",
      removedAt: Date.now() - 5 * 24 * 60 * 60 * 1000,
      token: null,
      installedBy: "UOLD00001",
    });
    slackApi(granted("T0000000108", { access_token: "xoxb-new-token" }));
    const { state, cookie } = await start();
    expect((await oauth(`code=c&state=${state}`, cookie)).status).toBe(200);
    const row = await workspace("T0000000108");
    expect(row).toMatchObject({ status: "active", removed_at: null, installed_by: "UINST0001" });
    const token = await open(env.GITNOTIFY_MASTER_KEY, {
      ciphertext: row!.token_ciphertext!,
      iv: row!.token_iv!,
      version: row!.key_version!,
    });
    expect(token).toBe("xoxb-new-token");
  });

  it("is not configured without the client secret", async () => {
    slackApi(granted("T0000000109"));
    const { state, cookie } = await start();
    const res = await slackGet(
      `/slack/oauth?code=c&state=${state}`,
      { cookie },
      {
        ...env,
        SLACK_CLIENT_SECRET: "",
      },
    );
    expect(res.status).toBe(503);
  });
});
