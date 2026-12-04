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
import { saveTelegramPerson, telegramPersonByUser } from "./people";
import { connectTelegramRepos, telegramConnectedRepos } from "./store";

/** GitHub admin proof for repositories connected from Telegram. */
export const telegramConnect = new Hono<{ Bindings: Env }>();
const COOKIE = LINK_COOKIE;
const oauth = (env: Env): GitHubOAuth => ({
  clientId: env.GITHUB_APP_CLIENT_ID,
  clientSecret: env.GITHUB_APP_CLIENT_SECRET,
  redirectUri: `${env.PUBLIC_URL}/oauth/github`,
});

telegramConnect.get("/telegram/connect/:nonce", async (c) => {
  const nonce = c.req.param("nonce");
  const session = await telegramSession(c.env.DB, nonce, true);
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

export async function telegramGithubCallback(c: Context<{ Bindings: Env }>) {
  const state = c.req.query("state") ?? "";
  const code = c.req.query("code") ?? "";
  // The state must be this browser's own link, or someone else's sign-in could be stitched onto it.
  if (!state || state !== getCookie(c, COOKIE))
    return page(c, "Link mismatch", "<p>Open the link from Telegram again, in this browser.</p>", 400);
  const session = await telegramSession(c.env.DB, state, true);
  if (!session) return expired(c, state);
  const command = session.purpose === "link" ? "link" : "connect";
  if (!code)
    return page(
      c,
      "Sign-in cancelled",
      `<p>GitHub didn't sign you in. Run <code>/${command}</code> again to retry.</p>`,
      400,
    );

  const token = await exchange(oauth(c.env), code);
  if (!token)
    return page(
      c,
      "GitHub sign-in failed",
      `<p>GitHub didn't accept the sign-in. Run <code>/${command}</code> again.</p>`,
      502,
    );
  let user: GitHubUser | undefined;
  try {
    user = await githubUser(token);
    if (session.purpose === "link") {
      if (!(await useLinkSession(c.env.DB, state))) return expired(c, state);
      const before = await telegramPersonByUser(c.env.DB, Number(session.spaceId), Number(session.userId));
      const notify = before?.notify ?? "mention";
      await saveTelegramPerson(c.env.DB, {
        chatId: Number(session.spaceId),
        telegramUserId: Number(session.userId),
        githubLogin: user.login,
        githubUserId: user.id,
        notify,
      });
      await audit(c.env.DB, `telegram:${session.userId}`, "person.link", `${session.spaceId}:${user.id}`);
      console.log({ msg: "telegram-link", chat: Number(session.spaceId), outcome: "linked" });
      const how =
        notify === "dm"
          ? "message you privately"
          : notify === "off"
            ? "not notify you"
            : "mention you in the repository's topic";
      return page(
        c,
        "Linked",
        `<p>You're linked as <strong>${esc(user.login)}</strong> in this group. GitNotify will ${how} about reviews you're asked for, reviews of your pull requests, and incidents you own.</p><p class="muted">Change it in Telegram with <code>/notify</code>. <code>/forget_me</code> removes the link.</p>`,
      );
    }
    const proven = await provenRepos(token);
    await proveLinkSession(c.env.DB, state, { id: user.id, login: user.login }, proven);
    console.log({
      msg: "telegram-connect",
      chat: Number(session.spaceId),
      outcome: "proven",
      repos: proven.length,
    });
  } finally {
    if (user) await noteSelfRevoke(c.env.DB, user.id);
    await revoke(oauth(c.env), token);
  }
  return c.redirect(`/telegram/connect/${state}/select`, 302);
}

telegramConnect.get("/telegram/connect/:nonce/select", async (c) => {
  const nonce = c.req.param("nonce");
  if (nonce !== getCookie(c, COOKIE))
    return page(c, "Link mismatch", "<p>Open the link from Telegram again, in this browser.</p>", 400);
  const session = await telegramSession(c.env.DB, nonce);
  if (!session?.proven) return expired(c, nonce);
  const already = new Set(
    (await telegramConnectedRepos(c.env.DB, Number(session.spaceId))).map((r) => r.repoId),
  );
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
         ? `<form method="post" action="/telegram/connect/${esc(nonce)}">
     <div class="bar" id="bar" hidden><input type="search" id="q" placeholder="Search ${session.proven.length} repositories" autocomplete="off" aria-label="Search repositories"><span class="muted" id="count"></span></div>
     <div id="list">${rows}</div><p class="muted" id="none" hidden>No repository matches.</p>
     <div class="submit"><button type="submit">Connect selected</button></div></form>${REPO_PICKER}`
         : "<p>None yet.</p>"
     }
     <p class="muted">Missing one? <a href="${esc(install)}">Install GitNotify on another account or repository</a>, then you'll come back here.</p>`,
  );
});

telegramConnect.post("/telegram/connect/:nonce", async (c) => {
  const nonce = c.req.param("nonce");
  if (nonce !== getCookie(c, COOKIE))
    return page(c, "Link mismatch", "<p>Open the link from Telegram again, in this browser.</p>", 400);
  const session = await telegramSession(c.env.DB, nonce);
  if (!session?.proven) return expired(c, nonce);
  const form = await c.req.parseBody({ all: true });
  const picked = new Set(([] as unknown[]).concat(form.repo ?? []).map((v) => Number(v)));
  // Only what was proven at sign-in can be connected; anything else in the form is ignored.
  const chosen = session.proven.filter((r) => picked.has(r.repoId));
  if (!(await useLinkSession(c.env.DB, nonce))) return expired(c, nonce);
  await connectTelegramRepos(c.env.DB, session, chosen);
  console.log({
    msg: "telegram-connect",
    chat: Number(session.spaceId),
    outcome: "connected",
    repos: chosen.length,
  });
  return page(
    c,
    chosen.length ? "Connected" : "Nothing connected",
    `${chosen.length ? `<ul>${chosen.map((r) => `<li>${esc(r.fullName)}</li>`).join("")}</ul>` : ""}
     <p>Back in Telegram, <code>/status</code> lists connected repositories. <code>/setup</code> creates their topics.</p>`,
  );
});

// biome-ignore lint/suspicious/noExplicitAny: any route's context
async function expired(c: Context<{ Bindings: Env }, any>, nonce: string) {
  const session = /^[A-Za-z0-9_-]{43}$/.test(nonce)
    ? await c.env.DB.prepare("SELECT purpose FROM link_sessions WHERE nonce = ? AND platform = 'telegram'")
        .bind(nonce)
        .first<{ purpose: string }>()
    : null;
  const command = session?.purpose === "link" ? "link" : "connect";
  return page(
    c,
    "This link has expired",
    `<p>Links from <code>/${command}</code> last 10 minutes and work once. Run it again in your Telegram group.</p>`,
    410,
  );
}

async function telegramSession(db: D1Database, nonce: string, allowLink = false) {
  const session = await liveLinkSession(db, nonce);
  return session?.platform === "telegram" && (allowLink || session.purpose === "connect")
    ? session
    : undefined;
}
