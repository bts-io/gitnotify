/**
 * Adds application-owned channel webhooks (OAuth2 `webhook.incoming`) to GitNotify, stored encrypted in D1 through
 * the admin API. Application-owned webhooks are what let cards carry interactive buttons; the bot keeps its own
 * permissions. Run on this machine, one label per channel you'll pick (labels are only for the printed links):
 *
 *   bun scripts/discord-webhook.ts test-activity test-deploys
 *
 * It prints an authorise link per label. Open each, pick the channel and approve; Discord redirects to localhost, the
 * code is exchanged for the webhook, and its URL is sent straight to POST /admin/discord/webhooks. The URL is never
 * printed. Needs: http://localhost:8765/callback in the portal's OAuth2 redirects, the client secret in
 * ~/.config/github-discord-notify/discord-client-secret and the admin token in ~/.config/github-discord-notify/admin-token.
 */
import { readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

const CLIENT_ID = "1552402417423745025";
const API = process.env.GITNOTIFY_URL ?? "https://api.gitnotify.app";
const PORT = 8765;
const REDIRECT = `http://localhost:${PORT}/callback`;
const dir = join(homedir(), ".config/github-discord-notify");

const labels = process.argv.slice(2);
if (labels.length === 0) {
  console.error(
    "usage: bun scripts/discord-webhook.ts <label> [<label> …]   (e.g. test-activity test-deploys)",
  );
  process.exit(1);
}
const clientSecret = readFileSync(join(dir, "discord-client-secret"), "utf8").trim();
const adminToken = readFileSync(join(dir, "admin-token"), "utf8").trim();

// One authorise link per label; the state says which one a callback is for.
const pending = new Map(labels.map((label) => [crypto.randomUUID(), label]));
let failed = false;
for (const [state, label] of pending) {
  const authorize = new URL("https://discord.com/oauth2/authorize");
  authorize.search = new URLSearchParams({
    client_id: CLIENT_ID,
    response_type: "code",
    scope: "webhook.incoming",
    redirect_uri: REDIRECT,
    state,
  }).toString();
  console.log(`\n${label}: open this link, pick the channel, and approve:\n${authorize}\n`);
}

const server = Bun.serve({
  port: PORT,
  async fetch(req) {
    const url = new URL(req.url);
    if (url.pathname !== "/callback") return new Response("not found", { status: 404 });
    const state = url.searchParams.get("state") ?? "";
    const label = pending.get(state);
    if (!label) return new Response("Unknown or already used link.", { status: 400 });
    const code = url.searchParams.get("code");
    if (!code)
      return new Response(`Discord said: ${url.searchParams.get("error") ?? "no code"}`, { status: 400 });

    const token = await fetch("https://discord.com/api/v10/oauth2/token", {
      method: "POST",
      headers: {
        "content-type": "application/x-www-form-urlencoded",
        authorization: `Basic ${btoa(`${CLIENT_ID}:${clientSecret}`)}`,
      },
      body: new URLSearchParams({ grant_type: "authorization_code", code, redirect_uri: REDIRECT }),
    });
    const data = (await token.json()) as { webhook?: { url: string } };
    if (!token.ok || !data.webhook?.url) {
      console.error(`${label}: token exchange failed, HTTP ${token.status}`);
      return new Response("Token exchange failed; see the terminal.", { status: 500 });
    }

    const stored = await fetch(`${API}/admin/discord/webhooks`, {
      method: "POST",
      headers: { authorization: `Bearer ${adminToken}`, "content-type": "application/json" },
      body: JSON.stringify({ url: data.webhook.url }),
    });
    const result = (await stored.json().catch(() => ({}))) as Record<string, unknown>;
    if (stored.ok) {
      pending.delete(state);
      console.log(
        `✅ ${label}: stored (server ${result.guildId}, channel ${result.channelId}, app-owned ${result.applicationOwned}).`,
      );
    } else {
      failed = true;
      console.error(`✘ ${label}: admin API answered ${stored.status} ${JSON.stringify(result)}`);
    }
    if (pending.size === 0 || failed)
      setTimeout(() => {
        server.stop();
        process.exit(failed ? 1 : 0);
      }, 300);
    return new Response(
      stored.ok ? `Done: ${label} is stored. You can close this tab.` : "Storing failed; see the terminal.",
      {
        headers: { "content-type": "text/plain; charset=utf-8" },
      },
    );
  },
});
