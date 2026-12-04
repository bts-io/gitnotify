import { createExecutionContext, env, waitOnExecutionContext } from "cloudflare:test";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import worker from "../../src/index";
import { fakeQueue } from "./helpers";
import { logged } from "./slack-helpers";
import { ANONYMOUS_ADMIN_BOT, BOT_TOKEN, fakeTelegram } from "./telegram-fake";
import {
  audits,
  BOT_USERNAME,
  chat,
  HANI,
  messageUpdate,
  OTHER,
  replyOf,
  seedGroup,
  tgPost,
} from "./telegram-helpers";

const BASE = "https://api.gitnotify.app";
const LINK = /https:\/\/api\.gitnotify\.app\/telegram\/connect\/([A-Za-z0-9_-]{43})/;

/** Runs a command in a group as `by` and returns the webhook's reply plus what was queued. */
async function command(
  chatId: number,
  text: string,
  o: {
    by?: number;
    title?: string;
    isForum?: boolean;
    thread?: number;
    extra?: Record<string, unknown>;
  } = {},
) {
  const q = fakeQueue();
  const u = messageUpdate(chat(chatId, { title: o.title, isForum: o.isForum }), text, {
    by: o.by ?? HANI,
    thread: o.thread,
    extra: o.extra,
  });
  const res = await tgPost(u, { env: { ...env, NOTIFY: q.queue } });
  expect(res.status).toBe(200);
  const reply = await replyOf(res);
  return { reply, text: String(reply?.text ?? ""), sent: q.sent, messageId: u.message.message_id };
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

const sessionsIn = async (chatId: number) =>
  (
    await env.DB.prepare("SELECT count(*) n FROM link_sessions WHERE platform = 'telegram' AND space_id = ?")
      .bind(String(chatId))
      .first<{ n: number }>()
  )?.n ?? 0;

const connected = async (chatId: number) =>
  (
    await env.DB.prepare(
      "SELECT repo_id, installation_id, full_name, connected_by_telegram, connected_by_github FROM telegram_group_repos WHERE chat_id = ? ORDER BY repo_id",
    )
      .bind(chatId)
      .all()
  ).results;

/** The sign-in link GitNotify sent to `to` by private message, from the inline URL button. */
function dmLink(tg: ReturnType<typeof fakeTelegram>, to: number) {
  const dm = tg.sent().find((m) => m.chat_id === to);
  expect(dm, "a private message to the admin").toBeTruthy();
  const keyboard =
    (dm!.reply_markup as { inline_keyboard: { text: string; url?: string }[][] } | undefined)
      ?.inline_keyboard ?? [];
  const url = keyboard[0]?.[0]?.url ?? "";
  const nonce = LINK.exec(url)?.[1];
  expect(nonce, url).toBeTruthy();
  return { dm: dm!, button: keyboard[0]![0]!, nonce: nonce! };
}

/** A group admin's live link, through the real command. */
async function telegramLink(chatId: number) {
  const tg = fakeTelegram({ roles: { [HANI]: "creator" } });
  await seedGroup(chatId, { is_forum: 1, bot_status: "administrator", can_manage_topics: 1 });
  await command(chatId, "/connect");
  return { tg, nonce: dmLink(tg, HANI).nonce };
}

beforeEach(() => {
  vi.spyOn(env.RL_COMMANDS, "limit").mockResolvedValue({ success: true });
});
afterEach(() => vi.restoreAllMocks());

describe("/connect: only a group admin, checked with getChatMember", () => {
  it("rate limits /connect per user before checking their role or creating a session", async () => {
    const id = -1001000002090;
    const tg = fakeTelegram({ roles: { [HANI]: "creator", [OTHER]: "creator" } });
    await seedGroup(id);
    const key = `telegram:connect:${id}:${HANI}`;
    const limit = vi.mocked(env.RL_COMMANDS.limit).mockImplementation(async (input) => ({
      success: input.key !== key,
    }));
    const denied = await command(id, "/connect");
    expect(denied.text).toBe("Slow down a little. Try again in a minute.");
    expect(denied.sent).toEqual([]);
    expect(tg.calls).toEqual([]);
    expect(await sessionsIn(id)).toBe(0);
    expect(limit).toHaveBeenCalledWith({ key });
    expect((await command(id, "/connect", { by: OTHER })).text).toContain("private message");
    expect(await sessionsIn(id)).toBe(1);
  });

  it.each(["connect", "setup", "repair", "status"])(
    "answers UNKNOWN_ROLE for /%s without from",
    async (cmd) => {
      const id = -1001000002091;
      const tg = fakeTelegram();
      const r = await command(id, `/${cmd}`, { extra: { from: undefined } });
      expect(r.text).toBe(
        "GitNotify couldn't check your role in this group just now. Make GitNotify an admin here, then try again.",
      );
      expect(r.sent).toEqual([]);
      expect(tg.calls).toEqual([]);
      expect(await sessionsIn(id)).toBe(0);
    },
  );

  it("sends the admin a one-time GitHub sign-in button by private message, and says so in the group", async () => {
    const id = -1001000002001;
    const tg = fakeTelegram({ roles: { [HANI]: "creator" } });
    await seedGroup(id, {
      title: "Ops <team>",
      is_forum: 1,
      bot_status: "administrator",
      can_manage_topics: 1,
    });
    const { reply, text, messageId } = await command(id, "/connect", { title: "Ops <team>", isForum: true });

    const member = tg.calls.find((c) => c.method === "getChatMember");
    expect(member?.body).toEqual({ chat_id: id, user_id: HANI });
    expect(tg.calls.every((c) => c.token === BOT_TOKEN)).toBe(true);

    const { dm, button, nonce } = dmLink(tg, HANI);
    expect(button.text).toBe("Sign in with GitHub");
    expect(dm.parse_mode).toBe("HTML");
    expect(String(dm.text)).toMatch(/administer/);
    expect(String(dm.text)).toMatch(/10 minutes/);
    expect(String(dm.text)).toContain("Ops &lt;team&gt;");
    expect(await session(nonce)).toEqual({
      platform: "telegram",
      space_id: String(id),
      user_id: String(HANI),
      purpose: "connect",
      used_at: null,
    });
    expect(await audits("connect.start", String(id))).toBe(1);

    // The group sees that a message was sent, never the link itself.
    expect(reply).toMatchObject({
      method: "sendMessage",
      chat_id: id,
      reply_parameters: { message_id: messageId, allow_sending_without_reply: true },
    });
    expect(text).toMatch(/private message/);
    expect(JSON.stringify(reply)).not.toContain("/telegram/connect/");
  });

  it("lets an administrator in too", async () => {
    const id = -1001000002002;
    const tg = fakeTelegram({ roles: { [OTHER]: "administrator" } });
    await seedGroup(id);
    await command(id, "/connect", { by: OTHER });
    expect(dmLink(tg, OTHER).nonce).toBeTruthy();
  });

  it("refuses a plain member and makes no link", async () => {
    const id = -1001000002003;
    const tg = fakeTelegram({ roles: { [OTHER]: "member" } });
    await seedGroup(id);
    const { text } = await command(id, "/connect", { by: OTHER });
    expect(text).toContain("/connect needs a group admin.");
    expect(tg.sent()).toEqual([]);
    expect(await sessionsIn(id)).toBe(0);
  });

  it("refuses when Telegram can't say who the person is, and makes no link", async () => {
    const id = -1001000002004;
    fakeTelegram({ memberError: "Bad Request: member list is inaccessible" });
    await seedGroup(id);
    const { text } = await command(id, "/connect");
    expect(text).toMatch(/couldn't check your role/);
    expect(text).toMatch(/Make GitNotify an admin/);
    expect(await sessionsIn(id)).toBe(0);
  });

  it("can't tell which admin an anonymous admin is: says so, without calling Telegram", async () => {
    const id = -1001000002005;
    const tg = fakeTelegram();
    await seedGroup(id);
    const { text } = await command(id, "/connect", {
      by: ANONYMOUS_ADMIN_BOT,
      extra: { sender_chat: { id, type: "supergroup", title: "Test group" } },
    });
    expect(text).toMatch(/anonymous/i);
    expect(tg.calls).toEqual([]);
    expect(await sessionsIn(id)).toBe(0);
  });

  it("asks an admin who never started the bot to press Start, with a t.me button and no link in the group", async () => {
    const id = -1001000002006;
    fakeTelegram({ roles: { [HANI]: "creator" }, dmBlocked: true });
    await seedGroup(id);
    const { reply, text } = await command(id, "/connect");
    expect(text).toMatch(/press Start/);
    expect(text).toContain("/connect");
    expect(reply?.reply_markup).toEqual({
      inline_keyboard: [[{ text: "Open GitNotify", url: `https://t.me/${BOT_USERNAME}?start=connect` }]],
    });
    expect(JSON.stringify(reply)).not.toMatch(LINK);
  });

  it("answers a private message that fails another way with a try-again line", async () => {
    const id = -1001000002007;
    fakeTelegram({ roles: { [HANI]: "creator" }, dmError: "Bad Request: chat not found" });
    await seedGroup(id);
    const { text, reply } = await command(id, "/connect");
    expect(text).toMatch(/couldn't send you a private message/);
    expect(JSON.stringify(reply)).not.toMatch(LINK);
  });

  it("says GitHub sign-in isn't configured, without asking Telegram to send anything", async () => {
    const id = -1001000002008;
    const tg = fakeTelegram({ roles: { [HANI]: "creator" } });
    await seedGroup(id);
    const u = messageUpdate(chat(id), "/connect");
    const reply = await replyOf(await tgPost(u, { env: { ...env, GITHUB_APP_CLIENT_ID: "" } }));
    expect(String(reply?.text)).toContain("GitHub sign-in isn't configured");
    expect(tg.sent()).toEqual([]);
    expect(await sessionsIn(id)).toBe(0);
  });

  it("/start connect in a private chat tells the admin to run /connect again, and records nothing", async () => {
    fakeTelegram();
    const reply = await replyOf(
      await tgPost(messageUpdate(chat(HANI, { type: "private" }), "/start connect")),
    );
    expect(reply).toMatchObject({ method: "sendMessage", chat_id: HANI });
    expect(String(reply?.text)).toMatch(/run \/connect/);
  });
});

describe("the GitHub sign-in for a Telegram link", () => {
  it("binds the browser with a cookie and sends it to GitHub with the shared callback", async () => {
    const { nonce } = await telegramLink(-1001000002101);
    const res = await get(`/telegram/connect/${nonce}`);
    expect(res.status).toBe(302);
    const to = new URL(res.headers.get("location") ?? "");
    expect(to.origin + to.pathname).toBe("https://github.com/login/oauth/authorize");
    expect(to.searchParams.get("state")).toBe(nonce);
    expect(to.searchParams.get("redirect_uri")).toBe(`${BASE}/oauth/github`);
    const cookie = res.headers.get("set-cookie") ?? "";
    expect(cookie).toContain(`gn_link=${nonce}`);
    expect(cookie).toMatch(/HttpOnly/i);
    expect(cookie).toMatch(/Secure/i);
  });

  it("proves admin repositories on /oauth/github, revokes the token, and offers only those", async () => {
    const id = -1001000002102;
    const { tg, nonce } = await telegramLink(id);
    const back = await get(`/oauth/github?state=${nonce}&code=abc`, nonce);
    expect(back.status).toBe(302);
    expect(back.headers.get("location")).toBe(`/telegram/connect/${nonce}/select`);
    expect(tg.github.some((g) => g.startsWith("DELETE ") && g.includes("/applications/"))).toBe(true);
    const marker = await env.DB.prepare(
      "SELECT count(*) n FROM self_revokes WHERE github_user_id = 78293294",
    ).first<{
      n: number;
    }>();
    expect(marker?.n).toBe(1);

    const page = await get(`/telegram/connect/${nonce}/select`, nonce);
    expect(page.status).toBe(200);
    const html = await page.text();
    expect(html).toContain("h1n054ur/admin-repo");
    expect(html).not.toContain("someone/read-only");
    expect(html).toContain(`action="/telegram/connect/${nonce}"`);
    expect(html).not.toMatch(/Slack|Discord/);
  });

  it("connects only proven repositories (a forged id is ignored), once, recorded for the group and the admin", async () => {
    const id = -1001000002103;
    const { nonce } = await telegramLink(id);
    await get(`/oauth/github?state=${nonce}&code=abc`, nonce);
    const saved = await post(`/telegram/connect/${nonce}`, nonce, "repo=1&repo=2");
    expect(saved.status).toBe(200);
    const html = await saved.text();
    expect(html).toContain("h1n054ur/admin-repo");
    expect(html).toContain("/setup");
    expect(html).toContain("/status");
    expect(html).not.toMatch(/Slack|Discord/);
    expect(await connected(id)).toEqual([
      {
        repo_id: 1,
        installation_id: 11,
        full_name: "h1n054ur/admin-repo",
        connected_by_telegram: HANI,
        connected_by_github: 78293294,
      },
    ]);
    expect(await audits("repo.connect", `${id}:1`)).toBe(1);
    expect((await session(nonce))?.used_at).not.toBeNull();

    const again = await post(`/telegram/connect/${nonce}`, nonce, "repo=1");
    expect(again.status).toBe(410);
    expect(await again.text()).toMatch(/Run it again in your Telegram group/);
  });

  it("refuses another browser (no or wrong cookie) with Telegram wording", async () => {
    const { nonce } = await telegramLink(-1001000002104);
    for (const cookie of [undefined, "x".repeat(43)]) {
      const res = await get(`/oauth/github?state=${nonce}&code=abc`, cookie);
      expect(res.status).toBe(400);
      expect(await res.text()).toContain("Open the link from Telegram again, in this browser.");
    }
  });

  it("keeps each platform's links on its own pages", async () => {
    const { nonce } = await telegramLink(-1001000002105);
    expect((await get(`/slack/connect/${nonce}`)).status).toBe(410);
    const discord = await get(`/connect/${nonce}`);
    expect(discord.status).toBe(410);

    const slack = await env.DB.prepare(
      "INSERT INTO link_sessions (nonce, platform, space_id, user_id, purpose, created_at, expires_at) VALUES (?, 'slack', 'T1', 'U1', 'connect', ?, ?)",
    )
      .bind("s".repeat(43), Date.now(), Date.now() + 600_000)
      .run();
    expect(slack.meta.changes).toBe(1);
    expect((await get(`/telegram/connect/${"s".repeat(43)}`)).status).toBe(410);
  });

  it("answers an expired or unknown link with 410 and Telegram wording", async () => {
    const res = await get(`/telegram/connect/${"z".repeat(43)}`);
    expect(res.status).toBe(410);
    const html = await res.text();
    expect(html).toContain("<code>/connect</code>");
    expect(html).toMatch(/10 minutes/);
    expect(html).not.toMatch(/Slack|Discord/);
  });

  it("/connect/installed sends a live Telegram link back to its flow, and a used one back to Telegram", async () => {
    const { nonce } = await telegramLink(-1001000002106);
    const live = await get("/connect/installed", nonce);
    expect(live.status).toBe(302);
    expect(live.headers.get("location")).toBe(`/telegram/connect/${nonce}`);
    await env.DB.prepare("UPDATE link_sessions SET used_at = ? WHERE nonce = ?")
      .bind(Date.now(), nonce)
      .run();
    const used = await get("/connect/installed", nonce);
    expect(used.status).toBe(200);
    expect(await used.text()).toContain("Return to Telegram and run <code>/connect</code> in your group");
  });

  it("logs ids and outcomes only: no title, link, login or token", async () => {
    const log = vi.spyOn(console, "log");
    const warn = vi.spyOn(console, "warn");
    const id = -1001000002107;
    const tg = fakeTelegram({ roles: { [HANI]: "creator" } });
    await seedGroup(id, { title: "Secret Title 55" });
    await command(id, "/connect", { title: "Secret Title 55" });
    const { nonce } = dmLink(tg, HANI);
    await get(`/telegram/connect/${nonce}`);
    await get(`/oauth/github?state=${nonce}&code=abc`, nonce);
    await post(`/telegram/connect/${nonce}`, nonce, "repo=1");
    const logs = logged([log, warn]);
    for (const s of ["Secret Title 55", nonce, "admin-repo", "h1n054ur", BOT_TOKEN, "gho_test"])
      expect(logs).not.toContain(s);
  });
});
