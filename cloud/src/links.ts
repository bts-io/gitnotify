import { Hono } from "hono";
import { getCookie } from "hono/cookie";
import { LINK_COOKIE, linkPlatform, liveLinkSession } from "./shared/link";
import { page } from "./shared/page";
import { slackGithubCallback } from "./slack/connect";
import { telegramGithubCallback } from "./telegram/connect";

/** The GitHub App has one Setup URL for every chat platform. */
export const links = new Hono<{ Bindings: Env }>();

links.get("/connect/installed", async (c) => {
  const nonce = getCookie(c, LINK_COOKIE);
  const session = nonce ? await liveLinkSession(c.env.DB, nonce) : undefined;
  if (session) {
    const prefix = session.platform === "discord" ? "" : `/${session.platform}`;
    return c.redirect(`${prefix}/connect/${nonce}`, 302);
  }
  const platform = nonce ? await linkPlatform(c.env.DB, nonce) : undefined;
  if (platform === "telegram")
    return page(
      c,
      "GitNotify is installed",
      "<p>Return to Telegram and run <code>/connect</code> in your group to choose repositories.</p>",
    );
  if (platform === "slack")
    return page(
      c,
      "GitNotify is installed",
      "<p>Return to Slack and run <code>/gitnotify connect</code> in your workspace to choose repositories.</p>",
    );
  return page(
    c,
    "GitNotify is installed",
    "<p>Return to Discord and run <code>/github connect</code> in your server to choose repositories.</p>",
  );
});

links.use("/oauth/github", async (c, next) => {
  const platform = await linkPlatform(c.env.DB, c.req.query("state") ?? "");
  if (platform === "slack") return slackGithubCallback(c);
  if (platform === "telegram") return telegramGithubCallback(c);
  await next();
});
