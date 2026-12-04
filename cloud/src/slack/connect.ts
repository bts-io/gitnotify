import { type Context, Hono } from "hono";
import { getCookie, setCookie } from "hono/cookie";
import { audit } from "../shared/audit";
import {
  authorizeUrl,
  exchange,
  type GitHubOAuth,
  type GitHubUser,
  githubUser,
  provenRepos,
  revoke,
} from "../shared/github";
import { LINK_COOKIE, liveLinkSession, proveLinkSession, useLinkSession } from "../shared/link";
import { esc, page } from "../shared/page";
import { REPO_PICKER } from "../shared/picker";
import { noteSelfRevoke } from "../shared/self-revokes";
import { saveSlackPerson, slackPersonByUser } from "./people";
import { connectSlackRepos, slackConnectedRepos } from "./store";

/** GitHub admin proof for repositories connected from Slack. */
export const slackConnect = new Hono<{ Bindings: Env }>();
const COOKIE = LINK_COOKIE;
const oauth = (env: Env): GitHubOAuth => ({
  clientId: env.GITHUB_APP_CLIENT_ID,
  clientSecret: env.GITHUB_APP_CLIENT_SECRET,
  redirectUri: `${env.PUBLIC_URL}/oauth/github`,
});

slackConnect.get("/slack/connect/:nonce", async (c) => {
  const nonce = c.req.param("nonce");
  const session = await slackSession(c.env.DB, nonce, true);
  if (!session) return expired(c, nonce);
  if (!c.env.GITHUB_APP_CLIENT_ID)
    return page(
      c,
      "Not configured yet",
      "<p>GitHub sign-in isn't configured on this GitNotify yet.</p>",
      503,
    );
  setCookie(c, COOKIE, nonce, { path: "/", httpOnly: true, secure: true, sameSite: "Lax", maxAge: 600 });
  return c.redirect(authorizeUrl(oauth(c.env), nonce), 302);
});

export async function slackGithubCallback(c: Context<{ Bindings: Env }>) {
  const state = c.req.query("state") ?? "";
  const code = c.req.query("code") ?? "";
  // The state must be this browser's own link, or someone else's sign-in could be stitched onto it.
  if (!state || state !== getCookie(c, COOKIE))
    return page(c, "Link mismatch", "<p>Open the link from Slack again, in this browser.</p>", 400);
  const session = await slackSession(c.env.DB, state, true);
  if (!session) return expired(c, state);
  const command = session.purpose === "link" ? "link" : "connect";
  if (!code)
    return page(
      c,
      "Sign-in cancelled",
      `<p>GitHub didn't sign you in. Run <code>/gitnotify ${command}</code> again to retry.</p>`,
      400,
    );

  const token = await exchange(oauth(c.env), code);
  if (!token)
    return page(
      c,
      "GitHub sign-in failed",
      `<p>GitHub didn't accept the sign-in. Run <code>/gitnotify ${command}</code> again.</p>`,
      502,
    );
  let user: GitHubUser | undefined;
  try {
    user = await githubUser(token);
    if (session.purpose === "link") {
      if (!(await useLinkSession(c.env.DB, state))) return expired(c, state);
      const before = await slackPersonByUser(c.env.DB, session.spaceId, session.userId);
      const notify = before?.notify ?? "mention";
      await saveSlackPerson(c.env.DB, {
        teamId: session.spaceId,
        slackUserId: session.userId,
        githubLogin: user.login,
        githubUserId: user.id,
        notify,
      });
      await audit(c.env.DB, `slack:${session.userId}`, "person.link", `${session.spaceId}:${user.id}`);
      console.log({ msg: "slack-link", team: session.spaceId, outcome: "linked" });
      const how =
        notify === "dm"
          ? "DM you"
          : notify === "off"
            ? "not notify you"
            : "mention you in the repository's channel";
      return page(
        c,
        "Linked",
        `<p>You're linked as <strong>${esc(user.login)}</strong> in this workspace. GitNotify will ${how} about reviews you're asked for, reviews of your pull requests, and incidents you own.</p>
        <p class="muted">Change it in Slack with <code>/gitnotify notify</code>. <code>/gitnotify forget-me</code> removes the link.</p>`,
      );
    }
    const proven = await provenRepos(token);
    await proveLinkSession(c.env.DB, state, { id: user.id, login: user.login }, proven);
    console.log({ msg: "slack-connect", team: session.spaceId, outcome: "proven", repos: proven.length });
  } finally {
    if (user) await noteSelfRevoke(c.env.DB, user.id);
    await revoke(oauth(c.env), token);
  }
  return c.redirect(`/slack/connect/${state}/select`, 302);
}

slackConnect.get("/slack/connect/:nonce/select", async (c) => {
  const nonce = c.req.param("nonce");
  if (nonce !== getCookie(c, COOKIE))
    return page(c, "Link mismatch", "<p>Open the link from Slack again, in this browser.</p>", 400);
  const session = await slackSession(c.env.DB, nonce);
  if (!session?.proven) return expired(c, nonce);
  const already = new Set((await slackConnectedRepos(c.env.DB, session.spaceId)).map((r) => r.repoId));
  const install = `https://github.com/apps/${encodeURIComponent(c.env.GITHUB_APP_SLUG ?? "")}/installations/new`;
  const rows = session.proven
    .map(
      (
        r,
      ) => `<label class="repo" data-name="${esc(r.fullName.toLowerCase())}"><input type="checkbox" name="repo" value="${r.repoId}" ${already.has(r.repoId) ? "checked" : ""}>
        <span>${esc(r.fullName)}</span>${r.private ? "<small>private</small>" : ""}${already.has(r.repoId) ? "<small>connected</small>" : ""}</label>`,
    )
    .join("");
  return page(
    c,
    "Choose repositories",
    `<p>Signed in as <strong>${esc(session.githubLogin ?? "?")}</strong>. These are the repositories GitNotify is installed on <em>and</em> you administer.</p>
     ${
       session.proven.length
         ? `<form method="post" action="/slack/connect/${esc(nonce)}">
     <div class="bar" id="bar" hidden><input type="search" id="q" placeholder="Search ${session.proven.length} repositories" autocomplete="off" aria-label="Search repositories"><span class="muted" id="count"></span></div>
     <div id="list">${rows}</div><p class="muted" id="none" hidden>No repository matches.</p>
     <div class="submit"><button type="submit">Connect selected</button></div></form>${REPO_PICKER}`
         : "<p>None yet.</p>"
     }
     <p class="muted">Missing one? <a href="${esc(install)}">Install GitNotify on another account or repository</a>, then you'll come back here.</p>`,
  );
});

slackConnect.post("/slack/connect/:nonce", async (c) => {
  const nonce = c.req.param("nonce");
  if (nonce !== getCookie(c, COOKIE))
    return page(c, "Link mismatch", "<p>Open the link from Slack again, in this browser.</p>", 400);
  const session = await slackSession(c.env.DB, nonce);
  if (!session?.proven) return expired(c, nonce);
  const form = await c.req.parseBody({ all: true });
  const picked = new Set(([] as unknown[]).concat(form.repo ?? []).map((v) => Number(v)));
  // Only what was proven at sign-in can be connected; anything else in the form is ignored.
  const chosen = session.proven.filter((r) => picked.has(r.repoId));
  if (!(await useLinkSession(c.env.DB, nonce))) return expired(c, nonce);
  await connectSlackRepos(c.env.DB, session, chosen);
  console.log({ msg: "slack-connect", team: session.spaceId, outcome: "connected", repos: chosen.length });
  return page(
    c,
    chosen.length ? "Connected" : "Nothing connected",
    `${chosen.length ? `<ul>${chosen.map((r) => `<li>${esc(r.fullName)}</li>`).join("")}</ul>` : ""}
     <p>Back in Slack, <code>/gitnotify status</code> lists connected repositories. Creating their channels comes with <code>/gitnotify setup</code>.</p>`,
  );
});

// biome-ignore lint/suspicious/noExplicitAny: any route's context
async function expired(c: Context<{ Bindings: Env }, any>, nonce: string) {
  const session = /^[A-Za-z0-9_-]{43}$/.test(nonce)
    ? await c.env.DB.prepare("SELECT purpose FROM link_sessions WHERE nonce = ? AND platform = 'slack'")
        .bind(nonce)
        .first<{ purpose: string }>()
    : null;
  const command = session?.purpose === "link" ? "link" : "connect";
  return page(
    c,
    "This link has expired",
    `<p>Links from <code>/gitnotify ${command}</code> last 10 minutes and work once. Run it again in Slack.</p>`,
    410,
  );
}

async function slackSession(db: D1Database, nonce: string, allowLink = false) {
  const session = await liveLinkSession(db, nonce);
  return session?.platform === "slack" && (allowLink || session.purpose === "connect") ? session : undefined;
}
