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
import { esc, page } from "../shared/page";
import { REPO_PICKER } from "../shared/picker";
import { noteSelfRevoke } from "../shared/self-revokes";
import {
  connectedRepos,
  connectRepos,
  liveLinkSession,
  personByDiscord,
  proveLinkSession,
  savePerson,
  useLinkSession,
} from "./store";

/**
 * The /github connect web flow. A one-time link from Discord → a cookie binding this browser to it → GitHub sign-in
 * (the GitHub App's user authorisation) → the repositories this person provably administers → pick → saved for the
 * server. The GitHub token is used once and revoked; only the proven repository ids are kept, on the session.
 */
export const connect = new Hono<{ Bindings: Env }>();

const COOKIE = "gn_link";
const oauth = (env: Env): GitHubOAuth => ({
  clientId: env.GITHUB_APP_CLIENT_ID,
  clientSecret: env.GITHUB_APP_CLIENT_SECRET,
  redirectUri: `${env.PUBLIC_URL}/oauth/github`,
});

connect.get("/connect/:nonce", async (c) => {
  const nonce = c.req.param("nonce");
  const session = await liveLinkSession(c.env.DB, nonce);
  if (!session) return expired(c);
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

connect.get("/oauth/github", async (c) => {
  const state = c.req.query("state") ?? "";
  const code = c.req.query("code") ?? "";
  // The state must be this browser's own link, or someone else's sign-in could be stitched onto it.
  if (!state || state !== getCookie(c, COOKIE))
    return page(c, "Link mismatch", "<p>Open the link from Discord again, in this browser.</p>", 400);
  const session = await liveLinkSession(c.env.DB, state);
  if (!session) return expired(c);
  if (!code)
    return page(
      c,
      "Sign-in cancelled",
      "<p>GitHub didn't sign you in. Run <code>/github connect</code> again to retry.</p>",
      400,
    );

  const token = await exchange(oauth(c.env), code);
  if (!token)
    return page(
      c,
      "GitHub sign-in failed",
      "<p>GitHub didn't accept the sign-in. Run <code>/github connect</code> again.</p>",
      502,
    );
  if (session.purpose === "link") {
    // /link: only who they are on GitHub. Discord already proved who they are: the link came from their own command.
    let user: GitHubUser | undefined;
    try {
      user = await githubUser(token);
    } finally {
      if (user) await noteSelfRevoke(c.env.DB, user.id);
      await revoke(oauth(c.env), token);
    }
    if (!(await useLinkSession(c.env.DB, state))) return expired(c);
    const before = await personByDiscord(c.env.DB, session.guildId, session.discordUserId);
    await savePerson(c.env.DB, {
      guildId: session.guildId,
      discordUserId: session.discordUserId,
      githubLogin: user.login,
      githubUserId: user.id,
      notify: before?.notify ?? "mention",
    });
    await audit(c.env.DB, `discord:${session.discordUserId}`, "person.link", `${session.guildId}:${user.id}`);
    console.log({ msg: "link", guild: session.guildId, outcome: "linked" });
    return page(
      c,
      "Linked",
      `<p>You're linked as <strong>${esc(user.login)}</strong> in this server. GitNotify will ${
        (before?.notify ?? "mention") === "dm"
          ? "DM you"
          : (before?.notify ?? "mention") === "off"
            ? "not notify you"
            : "mention you in the repository's channel"
      } about reviews you're asked for, reviews of your pull requests, and incidents you own.</p>
       <p class="muted">Change it in Discord with <code>/notify</code>. <code>/forget-me</code> removes the link.</p>`,
    );
  }
  let user: GitHubUser | undefined;
  try {
    user = await githubUser(token);
    const proven = await provenRepos(token);
    await proveLinkSession(c.env.DB, state, { id: user.id, login: user.login }, proven);
    console.log({ msg: "connect", guild: session.guildId, outcome: "proven", repos: proven.length });
  } finally {
    if (user) await noteSelfRevoke(c.env.DB, user.id);
    await revoke(oauth(c.env), token);
  }
  return c.redirect(`/connect/${state}/select`, 302);
});

connect.get("/connect/:nonce/select", async (c) => {
  const nonce = c.req.param("nonce");
  if (nonce !== getCookie(c, COOKIE))
    return page(c, "Link mismatch", "<p>Open the link from Discord again, in this browser.</p>", 400);
  const session = await liveLinkSession(c.env.DB, nonce);
  if (!session?.proven) return expired(c);
  const already = new Set((await connectedRepos(c.env.DB, session.guildId)).map((r) => r.repoId));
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
         ? `<form method="post" action="/connect/${esc(nonce)}">
     <div class="bar" id="bar" hidden><input type="search" id="q" placeholder="Search ${session.proven.length} repositories" autocomplete="off" aria-label="Search repositories"><span class="muted" id="count"></span></div>
     <div id="list">${rows}</div><p class="muted" id="none" hidden>No repository matches.</p>
     <div class="submit"><button type="submit">Connect selected</button></div></form>${REPO_PICKER}`
         : "<p>None yet.</p>"
     }
     <p class="muted">Missing one? <a href="${esc(install)}">Install GitNotify on another account or repository</a>, then you'll come back here.</p>`,
  );
});

connect.post("/connect/:nonce", async (c) => {
  const nonce = c.req.param("nonce");
  if (nonce !== getCookie(c, COOKIE))
    return page(c, "Link mismatch", "<p>Open the link from Discord again, in this browser.</p>", 400);
  const session = await liveLinkSession(c.env.DB, nonce);
  if (!session?.proven) return expired(c);
  const form = await c.req.parseBody({ all: true });
  const picked = new Set(([] as unknown[]).concat(form.repo ?? []).map((v) => Number(v)));
  // Only what was proven at sign-in can be connected; anything else in the form is ignored.
  const chosen = session.proven.filter((r) => picked.has(r.repoId));
  if (!(await useLinkSession(c.env.DB, nonce))) return expired(c);
  await connectRepos(c.env.DB, session, chosen);
  console.log({ msg: "connect", guild: session.guildId, outcome: "connected", repos: chosen.length });
  return page(
    c,
    chosen.length ? "Connected" : "Nothing connected",
    `${chosen.length ? `<ul>${chosen.map((r) => `<li>${esc(r.fullName)}</li>`).join("")}</ul>` : ""}
     <p>Back in Discord, <code>/gitnotify status</code> lists connected repositories. Creating their channels comes with <code>/setup</code>.</p>`,
  );
});

// biome-ignore lint/suspicious/noExplicitAny: any route's context
function expired(c: Context<{ Bindings: Env }, any>) {
  return page(
    c,
    "This link has expired",
    "<p>Links from <code>/github connect</code> last 10 minutes and work once. Run it again in Discord.</p>",
    410,
  );
}
