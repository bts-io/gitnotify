import { Hono } from "hono";
import { getCookie, setCookie } from "hono/cookie";
import { audit } from "../shared/audit";
import { esc, page } from "../shared/page";
import { liveInstallSession, newInstallSession, saveWorkspace, useInstallSession } from "./store";

/**
 * Adding GitNotify to a Slack workspace: /slack/install sends the browser to Slack's OAuth v2 page, /slack/oauth
 * is where Slack sends it back. The state is single use and bound to this browser by a cookie, like the Discord
 * connect flow, and the bot token is sealed before it is stored.
 */
export const slackInstall = new Hono<{ Bindings: Env }>();

const COOKIE = "gn_slack";
const API = "https://slack.com/api";
export const SLACK_BOT_SCOPES = [
  "chat:write",
  "commands",
  "im:write",
  "groups:read",
  "groups:write",
  "users:read",
];

const notConfigured = (c: Parameters<typeof page>[0]) =>
  page(c, "Not configured yet", "<p>Slack isn't configured on this GitNotify yet.</p>", 503);

slackInstall.get("/slack/install", async (c) => {
  if (!c.env.SLACK_CLIENT_ID) return notConfigured(c);
  const state = await newInstallSession(c.env.DB);
  setCookie(c, COOKIE, state, { path: "/slack", httpOnly: true, secure: true, sameSite: "Lax", maxAge: 600 });
  const url = new URL("https://slack.com/oauth/v2/authorize");
  url.search = new URLSearchParams({
    client_id: c.env.SLACK_CLIENT_ID,
    scope: SLACK_BOT_SCOPES.join(","),
    redirect_uri: `${c.env.PUBLIC_URL}/slack/oauth`,
    state,
  }).toString();
  return c.redirect(url.toString(), 302);
});

type Access = {
  ok?: boolean;
  access_token?: string;
  token_type?: string;
  scope?: string;
  bot_user_id?: string;
  app_id?: string;
  team?: { id?: string; name?: string } | null;
  is_enterprise_install?: boolean;
  authed_user?: { id?: string };
};

slackInstall.get("/slack/oauth", async (c) => {
  const env = c.env;
  if (!env.SLACK_CLIENT_ID || !env.SLACK_CLIENT_SECRET || !env.GITNOTIFY_MASTER_KEY) return notConfigured(c);
  const state = c.req.query("state") ?? "";
  // The state must be this browser's own install, or someone else's sign-in could be stitched onto it.
  if (!state || state !== getCookie(c, COOKIE))
    return page(
      c,
      "Link mismatch",
      "<p>Start the install again from the GitNotify link, in this browser.</p>",
      400,
    );
  if (!(await liveInstallSession(env.DB, state))) return expired(c);
  if (c.req.query("error")) {
    await useInstallSession(env.DB, state);
    return page(
      c,
      "Install cancelled",
      "<p>The install was cancelled. Nothing was added to your workspace.</p>",
      400,
    );
  }
  const code = c.req.query("code") ?? "";
  if (!code)
    return page(c, "Install failed", "<p>Slack didn't send a code. Start the install again.</p>", 400);
  // Used up before the exchange: a replayed callback must not exchange twice.
  if (!(await useInstallSession(env.DB, state))) return expired(c);

  let granted: Access;
  try {
    const res = await fetch(`${API}/oauth.v2.access`, {
      method: "POST",
      headers: {
        "content-type": "application/x-www-form-urlencoded",
        authorization: `Basic ${btoa(`${env.SLACK_CLIENT_ID}:${env.SLACK_CLIENT_SECRET}`)}`,
      },
      body: new URLSearchParams({ code, redirect_uri: `${env.PUBLIC_URL}/slack/oauth` }).toString(),
    });
    granted = (await res.json()) as Access;
  } catch {
    return failed(c);
  }
  const token = granted.access_token;
  if (!granted.ok || !token) return failed(c);
  if (granted.token_type !== "bot" || !token.startsWith("xoxb-")) {
    await revoke(token);
    return failed(c);
  }
  const teamId = granted.team?.id;
  if (granted.is_enterprise_install || !teamId) {
    await revoke(token);
    return page(
      c,
      "One workspace at a time",
      "<p>GitNotify installs into one workspace at a time, not a whole Enterprise Grid organisation. Pick a single workspace and try again.</p>",
      400,
    );
  }
  await saveWorkspace(env.DB, env.GITNOTIFY_MASTER_KEY, {
    teamId,
    teamName: granted.team?.name ?? null,
    appId: granted.app_id ?? "",
    botUserId: granted.bot_user_id ?? "",
    installedBy: granted.authed_user?.id ?? "",
    scopes: granted.scope ?? "",
    token,
  });
  await audit(env.DB, `slack:${granted.authed_user?.id ?? "?"}`, "workspace.installed", teamId);
  console.log({ msg: "slack-install", team: teamId, outcome: "installed" });
  return page(
    c,
    "GitNotify is installed",
    `<p>GitNotify is now in <strong>${esc(granted.team?.name ?? "your workspace")}</strong>. Run <code>/gitnotify help</code> in Slack to see what it can do.</p>`,
  );
});

const expired = (c: Parameters<typeof page>[0]) =>
  page(c, "This link has expired", "<p>Start the install again from the GitNotify link.</p>", 410);

const failed = (c: Parameters<typeof page>[0]) =>
  page(
    c,
    "Install failed",
    "<p>Slack didn't complete the install. Nothing was added. Try again in a moment.</p>",
    502,
  );

/** Hands a token back to Slack. Errors are swallowed: it is only a courtesy, and the token is never stored. */
async function revoke(token: string): Promise<void> {
  try {
    await fetch(`${API}/auth.revoke`, { method: "POST", headers: { authorization: `Bearer ${token}` } });
  } catch {
    // nothing to do
  }
}
