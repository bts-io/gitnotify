import { env } from "cloudflare:test";
import { afterEach, describe, expect, it, vi } from "vitest";
import { purge } from "../../src/index";
import { purgeRemovedWorkspaces } from "../../src/slack/health";
import { logged, seedWorkspace, slackPost, workspace } from "./slack-helpers";

const DAY = 24 * 60 * 60 * 1000;
const event = (team: string, inner: Record<string, unknown>) =>
  JSON.stringify({
    token: "deprecated",
    team_id: team,
    api_app_id: "A0000000001",
    event: inner,
    type: "event_callback",
    event_id: `Ev${Math.random().toString(36).slice(2)}`,
    event_time: Math.floor(Date.now() / 1000),
  });
const post = (body: string, opts: Parameters<typeof slackPost>[2] = {}) =>
  slackPost("/slack/events", body, { contentType: "application/json", ...opts });
const removedAudits = (team: string) =>
  env.DB.prepare("SELECT count(*) n FROM audit WHERE action = 'workspace.removed' AND subject = ?")
    .bind(team)
    .first<{ n: number }>();

afterEach(() => vi.restoreAllMocks());

describe("POST /slack/events", () => {
  it("refuses unsigned, wrongly signed and stale requests, even url_verification", async () => {
    const body = JSON.stringify({ type: "url_verification", challenge: "chal-123", token: "x" });
    expect((await post(body, { sign: false })).status).toBe(401);
    expect((await post(body, { secret: "nope" })).status).toBe(401);
    expect((await post(body, { ageSeconds: 301 })).status).toBe(401);
  });

  it("answers 503 while the signing secret isn't set", async () => {
    const body = JSON.stringify({ type: "url_verification", challenge: "c" });
    expect((await post(body, { env: { ...env, SLACK_SIGNING_SECRET: "" } })).status).toBe(503);
  });

  it("answers url_verification with its challenge, and never logs it", async () => {
    const spies = [vi.spyOn(console, "log"), vi.spyOn(console, "warn"), vi.spyOn(console, "error")];
    const res = await post(
      JSON.stringify({ type: "url_verification", challenge: "chal-xyz-789", token: "x" }),
    );
    expect(res.status).toBe(200);
    expect(await res.json()).toEqual({ challenge: "chal-xyz-789" });
    expect(logged(spies)).not.toContain("chal-xyz-789");
  });

  it("refuses a signed body that isn't JSON", async () => {
    expect((await post("not json")).status).toBe(400);
  });

  it("app_uninstalled pauses the workspace: removed, token wiped, audited", async () => {
    await seedWorkspace("T0000000301");
    const res = await post(event("T0000000301", { type: "app_uninstalled" }));
    expect(res.status).toBe(200);
    const row = await workspace("T0000000301");
    expect(row).toMatchObject({
      status: "removed",
      token_ciphertext: null,
      token_iv: null,
      key_version: null,
    });
    expect(row?.removed_at).toBeTypeOf("number");
    expect(await removedAudits("T0000000301")).toEqual({ n: 1 });
  });

  it("tokens_revoked for the bot does the same", async () => {
    await seedWorkspace("T0000000302", { botUserId: "UBOT302" });
    const res = await post(event("T0000000302", { type: "tokens_revoked", tokens: { bot: ["UBOT302"] } }));
    expect(res.status).toBe(200);
    expect(await workspace("T0000000302")).toMatchObject({ status: "removed", token_ciphertext: null });
  });

  it("tokens_revoked naming only user tokens changes nothing (GitNotify holds none)", async () => {
    await seedWorkspace("T0000000303", { botUserId: "UBOT303" });
    const res = await post(event("T0000000303", { type: "tokens_revoked", tokens: { oauth: ["U1", "U2"] } }));
    expect(res.status).toBe(200);
    const row = await workspace("T0000000303");
    expect(row?.status).toBe("active");
    expect(row?.token_ciphertext).toBeTruthy();
  });

  it("the two events in either order, and Slack's retries, keep the first removal time and one audit", async () => {
    for (const [team, order] of [
      ["T0000000304", ["app_uninstalled", "tokens_revoked"]],
      ["T0000000305", ["tokens_revoked", "app_uninstalled"]],
    ] as const) {
      await seedWorkspace(team, { botUserId: `UBOT${team}` });
      const bodies = order.map((type) =>
        event(team, type === "tokens_revoked" ? { type, tokens: { bot: [`UBOT${team}`] } } : { type }),
      );
      expect((await post(bodies[0]!)).status).toBe(200);
      const first = (await workspace(team))?.removed_at;
      expect(first).toBeTypeOf("number");
      expect((await post(bodies[1]!)).status).toBe(200);
      expect(
        (
          await post(bodies[0]!, {
            headers: { "x-slack-retry-num": "1", "x-slack-retry-reason": "http_timeout" },
          })
        ).status,
      ).toBe(200);
      expect((await workspace(team))?.removed_at).toBe(first);
      expect(await removedAudits(team)).toEqual({ n: 1 });
    }
  });

  it("events for an unknown workspace, and other event types, are acknowledged and change nothing", async () => {
    expect((await post(event("T0000000399", { type: "app_uninstalled" }))).status).toBe(200);
    expect(await workspace("T0000000399")).toBeNull();
    await seedWorkspace("T0000000306");
    expect((await post(event("T0000000306", { type: "app_home_opened", user: "U1" }))).status).toBe(200);
    expect((await workspace("T0000000306"))?.status).toBe("active");
  });

  it("logs ids and outcomes only", async () => {
    await seedWorkspace("T0000000307", { botUserId: "UBOT307" });
    const spies = [vi.spyOn(console, "log"), vi.spyOn(console, "warn"), vi.spyOn(console, "error")];
    await post(
      event("T0000000307", { type: "tokens_revoked", tokens: { bot: ["UBOT307"], oauth: ["USECRETUSER"] } }),
    );
    const out = logged(spies);
    expect(out).toContain("T0000000307");
    expect(out).not.toContain("USECRETUSER");
    expect(out).not.toContain("deprecated");
  });
});

describe("POST /slack/interactions (nothing interactive until S5)", () => {
  it("refuses unsigned requests and acknowledges signed ones", async () => {
    const body = new URLSearchParams({
      payload: JSON.stringify({ type: "block_actions", team: { id: "T1" } }),
    }).toString();
    expect((await slackPost("/slack/interactions", body, { sign: false })).status).toBe(401);
    expect((await slackPost("/slack/interactions", body)).status).toBe(200);
  });
});

describe("removed workspaces after 30 days", () => {
  it("purgeRemovedWorkspaces deletes workspaces removed more than 30 days ago, and only those", async () => {
    const now = Date.now();
    await seedWorkspace("T0000000401", { status: "removed", removedAt: now - 31 * DAY, token: null });
    await seedWorkspace("T0000000402", { status: "removed", removedAt: now - 29 * DAY, token: null });
    await seedWorkspace("T0000000403");
    const deleted = await purgeRemovedWorkspaces(env.DB, now);
    expect(deleted).toBeGreaterThanOrEqual(1);
    expect(await workspace("T0000000401")).toBeNull();
    expect((await workspace("T0000000402"))?.status).toBe("removed");
    expect((await workspace("T0000000403"))?.status).toBe("active");
    const audit = await env.DB.prepare(
      "SELECT actor FROM audit WHERE action = 'workspace.deleted' AND subject = 'T0000000401'",
    ).first();
    expect(audit).toEqual({ actor: "purge" });
  });

  it("the daily purge forgets install states a day after they expired", async () => {
    const now = Date.now();
    await env.DB.batch([
      env.DB.prepare(
        "INSERT INTO slack_install_sessions (state, created_at, expires_at) VALUES (?, ?, ?)",
      ).bind("old-state", now - 3 * DAY, now - 2 * DAY),
      env.DB.prepare(
        "INSERT INTO slack_install_sessions (state, created_at, expires_at) VALUES (?, ?, ?)",
      ).bind("fresh-state", now, now + 10 * 60 * 1000),
    ]);
    await purge(env, now);
    const left = await env.DB.prepare(
      "SELECT state FROM slack_install_sessions WHERE state IN ('old-state', 'fresh-state')",
    ).all<{ state: string }>();
    expect(left.results.map((r) => r.state)).toEqual(["fresh-state"]);
  });
});
