import { createExecutionContext, env, waitOnExecutionContext } from "cloudflare:test";
import { createHmac } from "node:crypto";
import worker from "../../src/index";
import { seal } from "../../src/shared/crypto";

/** Matches SLACK_SIGNING_SECRET in vitest.config.ts. */
export const SIGNING = "test-slack-signing-secret";
export const T1 = "T0000000001";
export const T2 = "T0000000002";
export const BOT_TOKEN = "xoxb-1111-2222-test-bot-token";

/** Signs like Slack: `v0=` HMAC-SHA256 of `v0:{ts}:{raw body}`. */
export function slackSignature(body: string, ts: string, secret = SIGNING) {
  return `v0=${createHmac("sha256", secret).update(`v0:${ts}:${body}`).digest("hex")}`;
}

/** POSTs a raw body to a Slack endpoint, signed unless told otherwise. */
export async function slackPost(
  path: string,
  body: string,
  opts: {
    contentType?: string;
    secret?: string;
    sign?: boolean;
    ageSeconds?: number;
    headers?: Record<string, string>;
    env?: Env;
  } = {},
) {
  const ts = String(Math.floor(Date.now() / 1000) - (opts.ageSeconds ?? 0));
  const headers = new Headers({
    "content-type": opts.contentType ?? "application/x-www-form-urlencoded",
    "x-slack-request-timestamp": ts,
    ...opts.headers,
  });
  if (opts.sign !== false) headers.set("x-slack-signature", slackSignature(body, ts, opts.secret));
  const ctx = createExecutionContext();
  const res = await worker.fetch(
    new Request(`https://notify.test${path}`, { method: "POST", headers, body }) as never,
    opts.env ?? env,
    ctx,
  );
  await waitOnExecutionContext(ctx);
  return res;
}

export async function slackGet(path: string, headers: Record<string, string> = {}, e: Env = env) {
  const ctx = createExecutionContext();
  const res = await worker.fetch(
    new Request(`https://notify.test${path}`, { method: "GET", headers, redirect: "manual" }) as never,
    e,
    ctx,
  );
  await waitOnExecutionContext(ctx);
  return res;
}

/** A slash command as Slack sends it (form-encoded). */
export function commandBody(text: string, opts: { team?: string; user?: string } = {}) {
  return new URLSearchParams({
    token: "deprecated-verification-token",
    team_id: opts.team ?? T1,
    team_domain: "acme",
    channel_id: "C0000000001",
    channel_name: "general",
    user_id: opts.user ?? "U0000000001",
    user_name: "someone",
    command: "/gitnotify",
    text,
    api_app_id: "A0000000001",
    response_url: "https://hooks.slack.com/commands/T0000000001/1/abc",
    trigger_id: "1.2.abc",
  }).toString();
}

/** An installed (or removed) workspace, its bot token sealed with the test master key. */
export async function seedWorkspace(
  teamId: string,
  opts: {
    name?: string;
    installedBy?: string;
    botUserId?: string;
    status?: "active" | "removed";
    removedAt?: number | null;
    token?: string | null;
  } = {},
) {
  const now = Date.now();
  const token = opts.token === undefined ? BOT_TOKEN : opts.token;
  const sealed = token ? await seal(env.GITNOTIFY_MASTER_KEY, token) : null;
  await env.DB.prepare(
    `INSERT OR REPLACE INTO slack_workspaces (team_id, team_name, app_id, bot_user_id, installed_by, installed_at,
       scopes, token_ciphertext, token_iv, key_version, status, removed_at, created_at)
     VALUES (?, ?, 'A0000000001', ?, ?, ?, 'chat:write,commands,im:write,groups:read,groups:write,users:read', ?, ?, ?, ?, ?, ?)`,
  )
    .bind(
      teamId,
      opts.name ?? "Acme",
      opts.botUserId ?? `B${teamId}`,
      opts.installedBy ?? "U0000000001",
      now,
      sealed?.ciphertext ?? null,
      sealed?.iv ?? null,
      sealed?.version ?? null,
      opts.status ?? "active",
      opts.removedAt ?? null,
      now,
    )
    .run();
}

export type WorkspaceRow = {
  team_id: string;
  team_name: string | null;
  app_id: string;
  bot_user_id: string;
  installed_by: string;
  installed_at: number;
  scopes: string;
  token_ciphertext: string | null;
  token_iv: string | null;
  key_version: number | null;
  status: string;
  removed_at: number | null;
  created_at: number;
};

export const workspace = (teamId: string) =>
  env.DB.prepare("SELECT * FROM slack_workspaces WHERE team_id = ?").bind(teamId).first<WorkspaceRow>();

/** Everything written to the console during a test, as one string (to prove payload content is never logged). */
export function logged(spies: { mock: { calls: unknown[][] } }[]) {
  return spies.map((s) => JSON.stringify(s.mock.calls)).join("\n");
}
