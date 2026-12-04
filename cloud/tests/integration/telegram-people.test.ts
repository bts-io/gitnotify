import {
  createExecutionContext,
  env,
  listDurableObjectIds,
  runDurableObjectAlarm,
  waitOnExecutionContext,
} from "cloudflare:test";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { route } from "../../src/core/route";
import { trackRepo } from "../../src/core/store";
import type { Intent } from "../../src/core/types";
import worker from "../../src/index";
import type { IngressJob, Job } from "../../src/queue";
import { purgeRemovedGroups } from "../../src/telegram/health";
import { migrateGroup, telegramRoutesForRepo } from "../../src/telegram/store";
import {
  ciRunEvent,
  pullRequest,
  pullRequestEvent,
  REPO_ID,
  SETTINGS,
  workflowJobEvent,
} from "../fixtures/github";
import { consume, deliver, fakeQueue, json, seedGuild } from "./helpers";
import { logged, seedWorkspace } from "./slack-helpers";
import { ANONYMOUS_ADMIN_BOT, BOT_TOKEN } from "./telegram-fake";
import {
  BOT_USERNAME,
  chat,
  HANI,
  messageUpdate,
  OTHER,
  replyOf,
  seedGroup,
  tgPost,
} from "./telegram-helpers";

/**
 * Contract T4 of #7: people link themselves in a Telegram group (/link, the shared GitHub sign-in sent by private
 * message), choose how they are reached (/notify), can be forgotten (/forget_me), get the review and incident
 * intents Discord and Slack get (people.test.ts, slack-people.test.ts), and own incidents with callback buttons
 * (interactions.test.ts). Mentions in a group go through T3's per-group Durable Object.
 */

const BASE = "https://api.gitnotify.app";
const LINK = /https:\/\/api\.gitnotify\.app\/telegram\/connect\/([A-Za-z0-9_-]{43})/;
const GH_ID = 78293294;
const DAY = 24 * 60 * 60 * 1000;

type TgCall = { method: string; token: string; body: Record<string, unknown> };
type Answer = (c: TgCall) => Response | undefined;

let nextMessage = 7001;
/**
 * One fetch spy for the Bot API, Discord, Slack and GitHub. Telegram answers: sendMessage gets a fresh message id
 * (a private chat answers 403 when `blocked` lists the user), editMessageText and answerCallbackQuery succeed,
 * getChatMember says creator for HANI and member for anyone else. GitHub signs in user 78293294 (h1n054ur).
 */
function stub(o: { blocked?: number[]; telegram?: Answer } = {}) {
  const tg: TgCall[] = [];
  const discord: string[] = [];
  const github: string[] = [];
  const slack: string[] = [];
  vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
    const url = String(input instanceof Request ? input.url : input);
    const method = init?.method ?? "GET";
    const api = /^https:\/\/api\.telegram\.org\/bot([^/]+)\/([A-Za-z]+)$/.exec(url);
    if (api) {
      const call = {
        method: api[2]!,
        token: api[1]!,
        body: JSON.parse(String(init?.body ?? "{}")) as Record<string, unknown>,
      };
      tg.push(call);
      const custom = o.telegram?.(call);
      if (custom) return custom;
      if (call.method === "sendMessage") {
        if (Number(call.body.chat_id) > 0 && o.blocked?.includes(Number(call.body.chat_id)))
          return json(403, {
            ok: false,
            error_code: 403,
            description: "Forbidden: bot can't initiate conversation with a user",
          });
        return json(200, {
          ok: true,
          result: { message_id: nextMessage++, chat: { id: call.body.chat_id } },
        });
      }
      if (call.method === "editMessageText" || call.method === "editMessageReplyMarkup")
        return json(200, { ok: true, result: { message_id: call.body.message_id } });
      if (call.method === "answerCallbackQuery" || call.method === "deleteMessage")
        return json(200, { ok: true, result: true });
      if (call.method === "getChatMember")
        return json(200, {
          ok: true,
          result: {
            status: Number(call.body.user_id) === HANI ? "creator" : "member",
            user: { id: call.body.user_id },
          },
        });
      return json(404, { ok: false, error_code: 404, description: "Not Found: method not found" });
    }
    if (url.startsWith("https://slack.com/")) {
      slack.push(`${method} ${url}`);
      return json(200, { ok: true, channel: "C", ts: "1.1" });
    }
    if (url.startsWith("https://discord.com/")) {
      discord.push(`${method} ${url}`);
      return json(200, { id: `d-${discord.length}` });
    }
    github.push(`${method} ${url}`);
    if (url === "https://github.com/login/oauth/access_token") return json(200, { access_token: "gho_test" });
    if (url.endsWith("/user")) return json(200, { id: GH_ID, login: "h1n054ur" });
    if (url.includes("/applications/")) return new Response(null, { status: 204 });
    return json(404, {});
  });
  return {
    tg,
    discord,
    slack,
    github,
    methods: () => tg.map((c) => c.method),
    sends: () => tg.filter((c) => c.method === "sendMessage").map((c) => c.body),
  };
}

/** Runs a command in a group (or a private chat with `privateChat`) and returns the webhook's reply. */
async function command(
  chatId: number,
  text: string,
  o: { by?: number; thread?: number; extra?: Record<string, unknown>; privateChat?: boolean } = {},
) {
  const q = fakeQueue();
  const c = o.privateChat ? chat(o.by ?? HANI, { type: "private" }) : chat(chatId, { title: "Ops <team>" });
  const u = messageUpdate(c, text, { by: o.by ?? HANI, thread: o.thread, extra: o.extra });
  const res = await tgPost(u, { env: { ...env, NOTIFY: q.queue } });
  expect(res.status).toBe(200);
  const reply = await replyOf(res);
  return { reply, text: String(reply?.text ?? ""), sent: q.sent, messageId: u.message.message_id };
}

let nextCallback = 4000000000001;
/** A button press: a callback_query on a message in `chatId` (a group), or in the presser's private chat. */
async function press(
  chatId: number,
  data: string | undefined,
  o: { by?: number; messageId?: number; privateChat?: boolean; id?: string } = {},
) {
  const q = fakeQueue();
  const by = o.by ?? HANI;
  const id = o.id ?? String(nextCallback++);
  const res = await tgPost(
    {
      update_id: 900000 + (nextCallback % 1000),
      callback_query: {
        id,
        from: { id: by, is_bot: false, first_name: `User ${by}` },
        message: {
          message_id: o.messageId ?? 8001,
          date: Math.floor(Date.now() / 1000),
          chat: o.privateChat ? chat(by, { type: "private" }) : chat(chatId),
        },
        chat_instance: "-5000000000000000001",
        ...(data === undefined ? {} : { data }),
      },
    },
    { env: { ...env, NOTIFY: q.queue } },
  );
  expect(res.status).toBe(200);
  return { reply: await replyOf(res), sent: q.sent as Job[], id };
}

async function get(path: string, cookie?: string) {
  const ctx = createExecutionContext();
  const headers = new Headers();
  if (cookie) headers.set("cookie", `gn_link=${cookie}`);
  const res = await worker.fetch(
    new Request(`${BASE}${path}`, { redirect: "manual", headers }) as never,
    env,
    ctx,
  );
  await waitOnExecutionContext(ctx);
  return res;
}

/** The sign-in link GitNotify sent `to` by private message, from the inline URL button. */
function dmLink(s: ReturnType<typeof stub>, to: number) {
  const dm = s.sends().find((m) => m.chat_id === to);
  expect(dm, "a private message").toBeTruthy();
  const keyboard =
    (dm!.reply_markup as { inline_keyboard: { text: string; url?: string }[][] } | undefined)
      ?.inline_keyboard ?? [];
  const nonce = LINK.exec(keyboard[0]?.[0]?.url ?? "")?.[1];
  expect(nonce).toBeTruthy();
  return { dm: dm!, button: keyboard[0]![0]!, nonce: nonce! };
}

/** A group following a repository through T2's routes. A thread id is a forum topic, null the group itself. */
async function follow(
  chatId: number,
  repoId: number,
  threads: { activity?: number | null; deploys?: number | null },
  o: { paused?: boolean; status?: "active" | "removed"; fullName?: string } = {},
) {
  await trackRepo(env.DB, { repoId, fullName: o.fullName ?? `o/r${repoId}` });
  await seedGroup(chatId, {
    is_forum: 1,
    bot_status: "administrator",
    can_manage_topics: 1,
    status: o.status ?? "active",
    removed_at: o.status === "removed" ? Date.now() : null,
  });
  const now = Date.now();
  for (const [kind, thread] of Object.entries(threads))
    await env.DB.prepare(
      `INSERT INTO telegram_routes (chat_id, repo_id, kind, thread_id, paused, needs_repair, created_by, created_at,
         updated_at) VALUES (?, ?, ?, ?, ?, 0, ?, ?, ?)
       ON CONFLICT (chat_id, repo_id, kind) DO UPDATE SET thread_id = excluded.thread_id, paused = excluded.paused`,
    )
      .bind(chatId, repoId, kind, thread ?? null, o.paused ? 1 : 0, HANI, now, now)
      .run();
}

async function linkPerson(
  chatId: number,
  user: number,
  login: string,
  notify = "mention",
  id: number | null = null,
) {
  await env.DB.prepare(
    `INSERT INTO telegram_people (chat_id, telegram_user_id, github_login, github_user_id, notify, created_at)
     VALUES (?, ?, ?, ?, ?, ?)`,
  )
    .bind(chatId, user, login, id, notify, Date.now())
    .run();
}

const person = (chatId: number, user: number) =>
  env.DB.prepare("SELECT * FROM telegram_people WHERE chat_id = ? AND telegram_user_id = ?")
    .bind(chatId, user)
    .first<{ github_login: string; github_user_id: number | null; notify: string }>();

const sends = (key: string) =>
  env.DB.prepare("SELECT target FROM sends WHERE delivery_id = ? ORDER BY target")
    .bind(key)
    .all<{ target: string }>()
    .then((r) => r.results.map((x) => x.target));

function reviewJobs(id: string, repoId: number, reviewer = { login: "Arsh1a", id: 42667460 }): IngressJob[] {
  const r = route(
    { repoId, fullName: `o/r${repoId}` },
    "pull_request",
    {
      ...pullRequestEvent("review_requested", { requested_reviewer: reviewer }),
      repository: { id: repoId, full_name: `o/r${repoId}` },
    },
    id,
  );
  if (r.kind !== "work") throw new Error("expected work");
  return r.intents.map((intent) => ({
    deliveryId: id,
    event: "pull_request",
    repo: `o/r${repoId}`,
    type: "intent",
    intent,
  }));
}

function handedJob(key: string, repoId: number, to: string): IngressJob {
  const intent: Intent = {
    kind: "incident_handed",
    key,
    to: { login: to },
    repo: { id: repoId, fullName: `o/r${repoId}` },
    by: "dan",
    incident: {
      id: 7,
      kind: "ci",
      scope: "main",
      owner: to,
      pr: 42,
      prUrl: `https://github.com/o/r${repoId}/pull/42`,
      failures: 1,
      firstNumber: 90,
      openedAt: Date.now(),
    },
  };
  return { deliveryId: key, event: "interaction", repo: `o/r${repoId}`, type: "intent", intent };
}

const intentKey = (jobs: IngressJob[]) => (jobs[0]!.type === "intent" ? jobs[0]!.intent.key : "");
const keyboard = (body: Record<string, unknown>) =>
  (
    body.reply_markup as
      | { inline_keyboard: { text: string; url?: string; callback_data?: string }[][] }
      | undefined
  )?.inline_keyboard ?? [];

async function flushGroups(rounds = 3) {
  for (let i = 0; i < rounds; i++) {
    let ran = false;
    for (const id of await listDurableObjectIds(env.TELEGRAM_GROUP_DO))
      ran = (await runDurableObjectAlarm(env.TELEGRAM_GROUP_DO.get(id))) || ran;
    if (!ran) return;
  }
}

beforeEach(() => {
  vi.spyOn(env.RL_COMMANDS, "limit").mockResolvedValue({ success: true });
});
afterEach(() => vi.restoreAllMocks());

describe("/link", () => {
  it("anyone in the group gets a one-time sign-in button by private message, no role check, no link in the group", async () => {
    const G = -1001000004001;
    await seedGroup(G, { title: "Ops <team>" });
    const s = stub();
    const { reply, text } = await command(G, "/link", { by: OTHER });
    expect(s.methods()).not.toContain("getChatMember");
    const { dm, button, nonce } = dmLink(s, OTHER);
    expect(button.text).toBe("Sign in with GitHub");
    expect(button.url).toBe(`${BASE}/telegram/connect/${nonce}`);
    expect(dm).toMatchObject({ parse_mode: "HTML", link_preview_options: { is_disabled: true } });
    expect(String(dm.text)).toContain("<b>Link your GitHub account in Ops &lt;team&gt;</b>");
    expect(String(dm.text)).toContain("revokes the token straight away");
    expect(text).toBe("GitNotify sent you a private message with a one-time GitHub sign-in link.");
    expect(JSON.stringify(reply)).not.toContain("/telegram/connect/");
    expect(
      await env.DB.prepare("SELECT platform, space_id, user_id, purpose FROM link_sessions WHERE nonce = ?")
        .bind(nonce)
        .first(),
    ).toEqual({ platform: "telegram", space_id: String(G), user_id: String(OTHER), purpose: "link" });
  });

  it("someone who never pressed Start gets a t.me button with start=link; /start link says go back", async () => {
    const G = -1001000004002;
    await seedGroup(G);
    stub({ blocked: [OTHER] });
    const { reply, text } = await command(G, "/link", { by: OTHER });
    expect(text).toBe(
      "GitNotify can only send you the sign-in link privately. Open a chat with GitNotify and press Start, then run /link here again.",
    );
    expect(reply?.reply_markup).toEqual({
      inline_keyboard: [[{ text: "Open GitNotify", url: `https://t.me/${BOT_USERNAME}?start=link` }]],
    });
    const start = await command(0, "/start link", { by: OTHER, privateChat: true });
    expect(start.text).toBe("You're all set. Go back to your group and run /link again.");
  });

  it("an anonymous admin or a fast repeat gets no link; nothing is recorded", async () => {
    const G = -1001000004003;
    await seedGroup(G);
    const s = stub();
    const anon = await command(G, "/link", {
      by: ANONYMOUS_ADMIN_BOT,
      extra: { sender_chat: { id: G, type: "supergroup", title: "Test group" } },
    });
    expect(anon.text).toMatch(/anonymous/i);
    expect(s.tg).toEqual([]);
    // Only the per-person /link limit refuses (T2's per-chat limit still passes).
    vi.spyOn(env.RL_COMMANDS, "limit").mockImplementation(async ({ key }) => ({
      success: !key.startsWith("telegram:link:"),
    }));
    expect((await command(G, "/link", { by: OTHER })).text).toBe(
      "Slow down a little. Try again in a minute.",
    );
    expect(
      await env.DB.prepare("SELECT count(*) n FROM link_sessions WHERE space_id = ?").bind(String(G)).first(),
    ).toEqual({ n: 0 });
  });

  it("signing in links the Telegram user in that group: mention by default, marker before revoke, no repository read", async () => {
    const G = -1001000004004;
    await seedGroup(G);
    await env.DB.prepare("DELETE FROM self_revokes WHERE github_user_id = ?").bind(GH_ID).run();
    const s = stub();
    await command(G, "/link", { by: OTHER });
    const { nonce } = dmLink(s, OTHER);
    const start = await get(`/telegram/connect/${nonce}`);
    expect(start.status).toBe(302);
    expect(start.headers.get("location")).toContain("github.com/login/oauth/authorize");
    const done = await get(`/oauth/github?code=c&state=${nonce}`, nonce);
    expect(done.status).toBe(200);
    const page = await done.text();
    expect(page).toContain("linked as <strong>h1n054ur</strong> in this group");
    expect(page).toContain("mention you in the repository's topic");
    expect(page).toContain("<code>/notify</code>");
    expect(page).toContain("<code>/forget_me</code>");
    expect(page).not.toMatch(/Slack|Discord|gitnotify notify/);
    expect(await person(G, OTHER)).toMatchObject({
      github_login: "h1n054ur",
      github_user_id: GH_ID,
      notify: "mention",
    });
    expect(s.github.some((g) => g.includes("/applications/"))).toBe(true);
    expect(s.github.some((g) => g.includes("/installations"))).toBe(false);
    expect(
      await env.DB.prepare("SELECT 1 FROM self_revokes WHERE github_user_id = ?").bind(GH_ID).first(),
    ).not.toBeNull();
    expect(
      await env.DB.prepare("SELECT action, subject FROM audit WHERE actor = ? ORDER BY id DESC LIMIT 1")
        .bind(`telegram:${OTHER}`)
        .first(),
    ).toEqual({ action: "person.link", subject: `${G}:${GH_ID}` });

    // GitNotify's own revoke comes back as a webhook within the window: the new link stays.
    await deliver("github_app_authorization", {
      action: "revoked",
      sender: { id: GH_ID, login: "h1n054ur" },
    });
    expect(await person(G, OTHER)).not.toBeNull();

    // Single use, and a link session never opens the repository picker.
    expect((await get(`/oauth/github?code=c&state=${nonce}`, nonce)).status).toBe(410);
    expect((await get(`/telegram/connect/${nonce}/select`, nonce)).status).toBe(410);
    const expired = await (await get(`/telegram/connect/${nonce}`)).text();
    expect(expired).toContain("Links from <code>/link</code> last 10 minutes");
  });

  it("linking again keeps the chosen notify; the same GitHub account linked by someone else moves to them", async () => {
    const G = -1001000004005;
    await seedGroup(G);
    await linkPerson(G, HANI, "h1n054ur", "dm", GH_ID);
    await linkPerson(G, 5000000009, "someone-else", "mention", 777);
    let s = stub();
    await command(G, "/link", { by: HANI });
    let nonce = dmLink(s, HANI).nonce;
    await get(`/oauth/github?code=c&state=${nonce}`, nonce);
    expect((await person(G, HANI))?.notify).toBe("dm");

    vi.restoreAllMocks();
    vi.spyOn(env.RL_COMMANDS, "limit").mockResolvedValue({ success: true });
    s = stub();
    await command(G, "/link", { by: OTHER });
    nonce = dmLink(s, OTHER).nonce;
    expect((await get(`/oauth/github?code=c&state=${nonce}`, nonce)).status).toBe(200);
    expect(await person(G, HANI)).toBeNull();
    expect(await person(G, OTHER)).toMatchObject({ github_login: "h1n054ur", notify: "mention" });
    expect(await person(G, 5000000009)).toMatchObject({ github_login: "someone-else" });
  });

  it("a cancelled sign-in names /link, not /connect", async () => {
    const G = -1001000004006;
    await seedGroup(G);
    const s = stub();
    await command(G, "/link", { by: OTHER });
    const { nonce } = dmLink(s, OTHER);
    const res = await get(`/oauth/github?error=access_denied&state=${nonce}`, nonce);
    expect(res.status).toBe(400);
    const page = await res.text();
    expect(page).toContain("Run <code>/link</code> again to retry.");
    expect(page).not.toContain("/connect");
  });
});

describe("/notify", () => {
  it("mention and off change only this group; unlinked people are told to link; anything else asks again", async () => {
    const [A, B] = [-1001000004011, -1001000004012];
    await seedGroup(A);
    await seedGroup(B);
    await linkPerson(A, OTHER, "Arsh1a");
    await linkPerson(B, OTHER, "Arsh1a");
    const s = stub();
    await env.DB.prepare("UPDATE telegram_people SET notify = 'dm' WHERE chat_id = ?").bind(A).run();
    expect((await command(A, "/notify mention", { by: OTHER })).text).toBe(
      "Done: GitNotify will <b>mention you</b> in the repository's topic about your reviews and incidents.",
    );
    expect((await person(A, OTHER))?.notify).toBe("mention");
    expect((await command(A, "/notify OFF", { by: OTHER })).text).toBe(
      "Done: GitNotify <b>won't notify you</b> in this group. The cards still update.",
    );
    expect((await person(A, OTHER))?.notify).toBe("off");
    expect((await person(B, OTHER))?.notify).toBe("mention");
    for (const bad of ["/notify", "/notify loud", "/notify <b>x</b>"]) {
      const t = (await command(A, bad, { by: OTHER })).text;
      expect(t).toBe(
        "Pick how GitNotify reaches you in this group: /notify mention, /notify dm or /notify off.",
      );
    }
    expect((await command(A, "/notify mention", { by: 5000000077 })).text).toBe(
      "You aren't linked in this group yet. Run /link first.",
    );
    expect(s.sends()).toEqual([]);
    expect(
      await env.DB.prepare(
        "SELECT subject FROM audit WHERE actor = ? AND action = 'person.notify' ORDER BY id",
      )
        .bind(`telegram:${OTHER}`)
        .all<{ subject: string }>()
        .then((r) => r.results.map((x) => x.subject)),
    ).toEqual([`${A}:mention`, `${A}:off`]);
  });

  it("dm: a private confirmation first, saved only when it arrives; without Start, a t.me button and no change", async () => {
    const G = -1001000004013;
    await seedGroup(G);
    await linkPerson(G, OTHER, "Arsh1a");
    let s = stub({ blocked: [OTHER] });
    const blocked = await command(G, "/notify dm", { by: OTHER });
    expect(blocked.text).toBe(
      "GitNotify can't message you privately yet. Open a chat with GitNotify and press Start, then run /notify dm here again.",
    );
    expect(blocked.reply?.reply_markup).toEqual({
      inline_keyboard: [[{ text: "Open GitNotify", url: `https://t.me/${BOT_USERNAME}?start=notify` }]],
    });
    expect((await person(G, OTHER))?.notify).toBe("mention");
    expect(s.sends().map((m) => m.chat_id)).toEqual([OTHER]);
    expect((await command(0, "/start notify", { by: OTHER, privateChat: true })).text).toBe(
      "You're all set. Go back to your group and run /notify dm again.",
    );

    vi.restoreAllMocks();
    vi.spyOn(env.RL_COMMANDS, "limit").mockResolvedValue({ success: true });
    s = stub();
    const ok = await command(G, "/notify dm", { by: OTHER });
    expect(ok.text).toBe(
      "Done: GitNotify will <b>message you privately</b> about your reviews and incidents in this group.",
    );
    expect((await person(G, OTHER))?.notify).toBe("dm");
    const confirm = s.sends().find((m) => m.chat_id === OTHER)!;
    expect(String(confirm.text)).toContain("Ops &lt;team&gt;");
    expect(confirm).not.toHaveProperty("message_thread_id");
  });

  it("help lists link, notify and forget_me as working; /status shows who is linked", async () => {
    const G = -1001000004014;
    await seedGroup(G);
    await linkPerson(G, HANI, "h1n054ur", "dm");
    await linkPerson(G, OTHER, "Arsh1a");
    stub();
    const help = (await command(G, "/help")).text;
    for (const c of ["link", "notify", "forget_me"]) {
      const line = help.split("\n").find((l) => l.startsWith(`/${c}:`));
      expect(line).toBeDefined();
      expect(line).not.toContain("coming soon");
    }
    expect((await command(G, "/status", { by: HANI })).text).toContain(
      "<b>People linked:</b> 2 (including you, as h1n054ur, notified by DM)",
    );
    await env.DB.prepare("DELETE FROM telegram_people WHERE chat_id = ? AND telegram_user_id = ?")
      .bind(G, HANI)
      .run();
    expect((await command(G, "/status", { by: HANI })).text).toContain(
      "<b>People linked:</b> 1 (you aren't linked: /link)",
    );
  });
});

describe("/forget_me", () => {
  it("asks with buttons only the asker can answer; yes removes the link and that person's records here", async () => {
    const G = -1001000004021;
    await seedGroup(G);
    await linkPerson(G, OTHER, "Arsh1a", "dm");
    const now = Date.now();
    for (const target of [
      `telegram-dm:${OTHER}`,
      `telegram-mention:${G}:${OTHER}`,
      `telegram-mention:${G}:${HANI}`,
      `telegram-mention:-1001000004099:${OTHER}`,
      `dm:${OTHER}`,
    ])
      await env.DB.prepare("INSERT INTO sends (delivery_id, target, sent_at) VALUES ('tfm-1', ?, ?)")
        .bind(target, now)
        .run();
    const s = stub();
    const ask = await command(G, "/forget_me", { by: OTHER });
    expect(ask.text).toContain("<b>Forget you in this group?</b>");
    expect(ask.reply?.reply_markup).toEqual({
      inline_keyboard: [
        [
          { text: "Yes, forget me", callback_data: `forget:yes:${OTHER}` },
          { text: "Cancel", callback_data: `forget:no:${OTHER}` },
        ],
      ],
    });

    const stranger = await press(G, `forget:yes:${OTHER}`, { by: HANI, messageId: 8101 });
    expect(stranger.reply).toEqual({
      method: "answerCallbackQuery",
      callback_query_id: stranger.id,
      text: "Only the person who ran /forget_me can answer this.",
    });
    expect(await person(G, OTHER)).not.toBeNull();

    await press(G, `forget:no:${OTHER}`, { by: OTHER, messageId: 8101 });
    expect(s.tg.filter((c) => c.method === "editMessageText").at(-1)?.body).toMatchObject({
      chat_id: G,
      message_id: 8101,
      text: "Nothing removed.",
    });
    expect(await person(G, OTHER)).not.toBeNull();

    const yes = await press(G, `forget:yes:${OTHER}`, { by: OTHER, messageId: 8101 });
    expect(yes.reply).toEqual({ method: "answerCallbackQuery", callback_query_id: yes.id });
    const edit = s.tg.filter((c) => c.method === "editMessageText").at(-1)!.body;
    expect(edit).toMatchObject({ chat_id: G, message_id: 8101, parse_mode: "HTML" });
    expect(edit).not.toHaveProperty("reply_markup");
    expect(String(edit.text)).toContain("2 notification record(s) are gone");
    expect(await person(G, OTHER)).toBeNull();
    expect(await sends("tfm-1")).toEqual([
      `dm:${OTHER}`,
      `telegram-mention:${G}:${HANI}`,
      `telegram-mention:-1001000004099:${OTHER}`,
    ]);
    expect(
      await env.DB.prepare("SELECT subject FROM audit WHERE actor = ? AND action = 'person.forget'")
        .bind(`telegram:${OTHER}`)
        .first(),
    ).toEqual({ subject: String(G) });
    await press(G, `forget:yes:${OTHER}`, { by: OTHER, messageId: 8101 });
    expect(String(s.tg.filter((c) => c.method === "editMessageText").at(-1)?.body.text)).toContain(
      "Nothing to forget",
    );
  });
});

describe("intents in Telegram", () => {
  it("mention: the card in the repository's activity topic, with one tg://user link for that linked person", async () => {
    const G = -1001000004041;
    await follow(G, 9741, { activity: 1041, deploys: 1042 });
    await linkPerson(G, OTHER, "Arsh1a", "mention", 42667460);
    await linkPerson(G, HANI, "h1n054ur", "mention");
    const s = stub();
    const jobs = reviewJobs("tp-mention", 9741);
    const r = await consume(jobs);
    expect(r.retryMessages).toEqual([]);
    expect(s.sends()).toHaveLength(1);
    const p = s.sends()[0]!;
    expect(s.tg[0]!.token).toBe(BOT_TOKEN);
    expect(p).toMatchObject({
      chat_id: G,
      message_thread_id: 1041,
      parse_mode: "HTML",
      link_preview_options: { is_disabled: true },
    });
    expect(String(p.text).split("\n")[0]).toBe(`<a href="tg://user?id=${OTHER}">Arsh1a</a>`);
    expect(String(p.text)).toContain("<b>🟡 Review requested: #");
    expect(JSON.stringify(p).match(/tg:\/\/user/g)).toHaveLength(1);
    expect(await sends(intentKey(jobs))).toEqual([`telegram-mention:${G}:${OTHER}`]);

    // Retried for any reason: never sent twice.
    const again = stub();
    await consume(jobs, 2);
    expect(again.tg).toEqual([]);
  });

  it("a mention refused because its topic was deleted marks that route for repair", async () => {
    const G = -1001000004053;
    await follow(G, 9753, { activity: 1053, deploys: 1054 });
    await linkPerson(G, OTHER, "Arsh1a");
    stub({
      telegram: () =>
        json(400, { ok: false, error_code: 400, description: "Bad Request: message thread not found" }),
    });
    const jobs = reviewJobs("tp-topic-gone", 9753);
    expect((await consume(jobs)).retryMessages).toEqual([]);
    expect(await sends(intentKey(jobs))).toEqual([]);
    expect(
      await env.DB.prepare(
        "SELECT kind, paused, needs_repair FROM telegram_routes WHERE chat_id = ? ORDER BY kind",
      )
        .bind(G)
        .all(),
    ).toMatchObject({
      results: [
        { kind: "activity", paused: 1, needs_repair: 1 },
        { kind: "deploys", paused: 0, needs_repair: 0 },
      ],
    });
  });

  it("dm: one private message even when linked in two groups; off and unlinked: nothing", async () => {
    const [A, B] = [-1001000004042, -1001000004043];
    await follow(A, 9742, { activity: 1043 });
    await follow(B, 9742, { activity: 1044 });
    await linkPerson(A, OTHER, "Arsh1a", "dm");
    await linkPerson(B, OTHER, "Arsh1a", "dm");
    const s = stub();
    const jobs = reviewJobs("tp-dm", 9742);
    await consume(jobs);
    expect(s.sends()).toHaveLength(1);
    expect(s.sends()[0]).toMatchObject({ chat_id: OTHER, parse_mode: "HTML" });
    expect(s.sends()[0]).not.toHaveProperty("message_thread_id");
    expect(String(s.sends()[0]!.text)).not.toContain("tg://");
    expect(await sends(intentKey(jobs))).toEqual([`telegram-dm:${OTHER}`]);

    await env.DB.prepare("UPDATE telegram_people SET notify = 'off' WHERE telegram_user_id = ?")
      .bind(OTHER)
      .run();
    const off = stub();
    await consume(reviewJobs("tp-off", 9742));
    expect(off.tg).toEqual([]);
    const nobody = stub();
    await consume(reviewJobs("tp-nobody", 9742, { login: "stranger", id: 1 }));
    expect(nobody.tg).toEqual([]);
  });

  it("incidents go to the deploys topic; a route without a topic posts into the group itself", async () => {
    const [A, B] = [-1001000004044, -1001000004045];
    await follow(A, 9743, { activity: 1045, deploys: 1046 });
    await follow(B, 9744, { activity: null, deploys: null });
    await linkPerson(A, HANI, "h1n054ur");
    await linkPerson(B, HANI, "h1n054ur");
    const s = stub();
    await consume([handedJob("tp-inc-a", 9743, "h1n054ur")]);
    await consume([handedJob("tp-inc-b", 9744, "h1n054ur")]);
    const [a, b] = s.sends();
    expect(a).toMatchObject({ chat_id: A, message_thread_id: 1046 });
    expect(String(a!.text)).toContain("handed you");
    expect(b).toMatchObject({ chat_id: B });
    expect(b).not.toHaveProperty("message_thread_id");
    // The owner's card carries the ownership buttons (Discord and Slack do too).
    expect(
      keyboard(a!)
        .flat()
        .some((x) => x.callback_data === "own:take:7"),
    ).toBe(true);
  });

  it("paused routes, removed groups and a private message refused (403): nothing retried or recorded", async () => {
    const [P, R, X] = [-1001000004046, -1001000004047, -1001000004048];
    await follow(P, 9745, { activity: 1047 }, { paused: true });
    await linkPerson(P, OTHER, "Arsh1a");
    await follow(R, 9746, { activity: 1048 }, { status: "removed" });
    await linkPerson(R, OTHER, "Arsh1a");
    const none = stub();
    await consume(reviewJobs("tp-paused", 9745));
    await consume(reviewJobs("tp-removed", 9746));
    expect(none.tg).toEqual([]);

    await follow(X, 9747, { activity: 1049 });
    await linkPerson(X, OTHER, "Arsh1a", "dm");
    stub({ blocked: [OTHER] });
    const log = vi.spyOn(console, "log");
    const warn = vi.spyOn(console, "warn");
    const refused = await consume(reviewJobs("tp-refused", 9747));
    expect(refused.retryMessages).toEqual([]);
    expect(await sends("tp-refused")).toEqual([]);
    const out = logged([log, warn]);
    expect(out).toContain('"msg":"intent"');
    expect(out).toContain("dm-blocked");
    expect(out).not.toContain(pullRequestEvent("review_requested").pull_request.title);
    expect(out).not.toContain(BOT_TOKEN);
    expect(out).not.toContain("Arsh1a");
  });

  it("a mention waits while the group's Durable Object is held by a 429", async () => {
    const G = -1001000004049;
    await follow(G, 9748, { activity: 1050 });
    await linkPerson(G, OTHER, "Arsh1a");
    // A card for the same group hits Telegram's limit first: the group is held for 20 s.
    const limited = stub({
      telegram: (c) =>
        c.method === "sendMessage" && c.body.chat_id === G
          ? json(429, {
              ok: false,
              error_code: 429,
              description: "Too Many Requests: retry after 20",
              parameters: { retry_after: 20 },
            })
          : undefined,
    });
    const cardJobs = route(
      { repoId: 9748, fullName: "o/r9748" },
      "pull_request",
      {
        ...pullRequestEvent(
          "opened",
          {},
          pullRequest({ number: 48, html_url: "https://github.com/o/r9748/pull/48" }),
        ),
        repository: { id: 9748, full_name: "o/r9748" },
      },
      "tp-card",
    );
    if (cardJobs.kind !== "work") throw new Error("expected work");
    await consume(
      cardJobs.facts.map((f) => ({
        deliveryId: "tp-card",
        event: "pull_request",
        repo: "o/r9748",
        type: "fact" as const,
        ...f,
      })),
    );
    await flushGroups(1);
    expect(limited.sends()).toHaveLength(1);

    await seedGuild("100000000000004049", { repoId: 9748 });
    await seedWorkspace("T000004049");
    await env.DB.prepare(
      "INSERT INTO slack_routes (team_id, repo_id, kind, channel_id, created_at) VALUES (?, ?, 'activity', ?, ?)",
    )
      .bind("T000004049", 9748, "C000004049", Date.now())
      .run();
    await env.DB.prepare(
      "INSERT INTO slack_people (team_id, slack_user_id, github_login, github_user_id, notify, created_at) VALUES (?, ?, ?, ?, 'mention', ?)",
    )
      .bind("T000004049", "U000004049", "Arsh1a", 42667460, Date.now())
      .run();
    const held = stub();
    const jobs = reviewJobs("tp-held", 9748);
    const r = await consume(jobs);
    expect(held.sends()).toEqual([]);
    expect(r.retryMessages).toHaveLength(1);
    const delay = Object.values(r.delays)[0]!;
    expect(delay).toBeGreaterThanOrEqual(1);
    expect(delay).toBeLessThanOrEqual(20);
    expect(await sends(intentKey(jobs))).toEqual([
      "dm:100000000000004049:Arsh1a",
      "slack-mention:T000004049:U000004049",
    ]);
    expect(held.discord.length).toBeGreaterThan(0);
    expect(held.slack).toHaveLength(1);
    const retry = stub();
    expect((await consume(jobs, 2)).retryMessages).toHaveLength(1);
    expect([...retry.discord, ...retry.slack]).toEqual([]);
  });

  it("a 429 on a mention holds that group's cards too, until Telegram's retry_after", async () => {
    const G = -1001000004050;
    await follow(G, 9749, { activity: 1051 });
    await linkPerson(G, OTHER, "Arsh1a");
    stub({
      telegram: (c) =>
        c.method === "sendMessage"
          ? json(429, {
              ok: false,
              error_code: 429,
              description: "Too Many Requests: retry after 30",
              parameters: { retry_after: 30 },
            })
          : undefined,
    });
    const r = await consume(reviewJobs("tp-mention-429", 9749));
    expect(Object.values(r.delays)).toEqual([30]);

    const cards = stub();
    const pr = route(
      { repoId: 9749, fullName: "o/r9749" },
      "pull_request",
      {
        ...pullRequestEvent(
          "opened",
          {},
          pullRequest({ number: 49, html_url: "https://github.com/o/r9749/pull/49" }),
        ),
        repository: { id: 9749, full_name: "o/r9749" },
      },
      "tp-card-2",
    );
    if (pr.kind !== "work") throw new Error("expected work");
    await consume(
      pr.facts.map((f) => ({
        deliveryId: "tp-card-2",
        event: "pull_request",
        repo: "o/r9749",
        type: "fact" as const,
        ...f,
      })),
    );
    await flushGroups(1);
    expect(cards.tg).toEqual([]);
  });
});

describe("ownership buttons (callback_query)", () => {
  const seedIncident = async (repoId: number, status = "open") => {
    await env.DB.prepare(
      `INSERT INTO incidents (key, repo_id, repo, kind, scope, status, owner, merger, author, pr, pr_url, first_run, first_number, last_run, failures, opened_at, updated_at)
       VALUES (?, ?, ?, 'ci', 'main', ?, 'Arsh1a', 'Arsh1a', 'h1n054ur', 42, ?, ?, 7, ?, 2, 0, 0)
       ON CONFLICT (key) DO UPDATE SET status = excluded.status, owner = 'Arsh1a'`,
    )
      .bind(
        `tk-${repoId}`,
        repoId,
        `o/r${repoId}`,
        status,
        `https://github.com/o/r${repoId}/pull/42`,
        `run:${repoId}:1:1`,
        `run:${repoId}:2:1`,
      )
      .run();
    return (await env.DB.prepare("SELECT id FROM incidents WHERE key = ?")
      .bind(`tk-${repoId}`)
      .first<{ id: number }>())!.id;
  };
  const owner = (id: number) =>
    env.DB.prepare("SELECT owner FROM incidents WHERE id = ?")
      .bind(id)
      .first<{ owner: string }>()
      .then((r) => r?.owner);

  it("I'll take it: any linked member becomes the owner; cards updated; answered with answerCallbackQuery", async () => {
    const G = -1001000004031;
    await follow(G, 9731, { activity: 1031, deploys: 1032 });
    await linkPerson(G, OTHER, "h1n054ur");
    const id = await seedIncident(9731);
    const s = stub();
    const { reply, sent, id: cb } = await press(G, `own:take:${id}`, { by: OTHER });
    expect(await owner(id)).toBe("h1n054ur");
    expect(reply).toEqual({
      method: "answerCallbackQuery",
      callback_query_id: cb,
      text: "🔧 You own CI on main now. The cards will update in a moment.",
    });
    expect(s.methods()).not.toContain("getChatMember");
    expect(
      sent.map((j) => (j.type === "fact" ? j.entity : j.type === "intent" ? j.intent.kind : j.type)),
    ).toEqual(["run:9731:1:1", "run:9731:2:1", "pr:9731:42"]);
    expect(sent.every((j) => "deliveryId" in j && j.deliveryId === `own:telegram:${cb}`)).toBe(true);
    expect(
      await env.DB.prepare("SELECT subject FROM audit WHERE actor = ? AND action = 'incident.owner'")
        .bind(`telegram:${OTHER}`)
        .first(),
    ).toEqual({ subject: `${id}:h1n054ur` });
  });

  it("Hand to: only someone linked in this group (any case), who gets an intent", async () => {
    const G = -1001000004032;
    await follow(G, 9732, { deploys: 1033 });
    await linkPerson(G, OTHER, "Arsh1a");
    await linkPerson(G, HANI, "h1n054ur");
    const id = await seedIncident(9732);
    stub();
    const given = await press(G, `own:give:H1N054UR:${id}`, { by: OTHER });
    expect(await owner(id)).toBe("h1n054ur");
    expect(given.sent.find((j) => j.type === "intent")).toMatchObject({
      intent: { kind: "incident_handed", to: { login: "h1n054ur" }, by: "Arsh1a" },
    });
    expect(given.reply?.text).toBe(
      "👉 Handed CI on main to h1n054ur. They'll hear about it if they're linked here.",
    );
    const stranger = await press(G, `own:give:stranger:${id}`, { by: OTHER });
    expect(stranger.reply?.text).toBe("That person isn't linked in this group.");
    expect(await owner(id)).toBe("h1n054ur");
  });

  it("a press on a private-message card counts in a following group where the presser is linked", async () => {
    const [G, ELSE] = [-1001000004033, -1001000004034];
    await follow(ELSE, 9999, { deploys: 1034 });
    await linkPerson(ELSE, OTHER, "other-login");
    await follow(G, 9733, { deploys: 1035 });
    await linkPerson(G, OTHER, "Arsh1a");
    const id = await seedIncident(9733);
    stub();
    await env.DB.prepare("UPDATE incidents SET owner = 'dan' WHERE id = ?").bind(id).run();
    const { reply } = await press(0, `own:take:${id}`, { by: OTHER, privateChat: true });
    expect(reply?.text).toContain("You own CI on main now");
    expect(await owner(id)).toBe("Arsh1a");
  });

  it("a private hand-over uses the later following group where both people are linked", async () => {
    const [EARLIER, LATER] = [-1001000004091, -1001000004092];
    await follow(EARLIER, 9791, { deploys: 1091 });
    await linkPerson(EARLIER, OTHER, "earlier-login");
    await follow(LATER, 9791, { deploys: 1092 });
    await linkPerson(LATER, OTHER, "Arsh1a");
    await linkPerson(LATER, HANI, "h1n054ur");
    expect((await telegramRoutesForRepo(env.DB, 9791)).map((r) => r.chatId)).toEqual([EARLIER, LATER]);
    const id = await seedIncident(9791);
    stub();
    const given = await press(0, `own:give:H1N054UR:${id}`, { by: OTHER, privateChat: true });
    expect(await owner(id)).toBe("h1n054ur");
    expect(given.reply?.text).toBe(
      "👉 Handed CI on main to h1n054ur. They'll hear about it if they're linked here.",
    );
    expect(given.sent.find((j) => j.type === "intent")).toMatchObject({
      intent: { kind: "incident_handed", to: { login: "h1n054ur" }, by: "Arsh1a" },
    });
  });

  it("unlinked people, groups not following, paused routes, resolved incidents and unknown buttons: refused privately", async () => {
    const [G, ELSE] = [-1001000004035, -1001000004036];
    await follow(G, 9735, { deploys: 1036 });
    await follow(ELSE, 9998, { deploys: 1037 });
    await linkPerson(G, OTHER, "h1n054ur");
    await linkPerson(ELSE, OTHER, "h1n054ur");
    const id = await seedIncident(9735);
    const s = stub();
    const text = async (chatId: number, data: string | undefined, by = OTHER) =>
      (await press(chatId, data, { by })).reply?.text;
    expect(await text(G, `own:take:${id}`, 5000000077)).toBe(
      "Only people linked to GitNotify in this group can change who owns an incident.",
    );
    expect(await text(ELSE, `own:take:${id}`)).toBe("This group doesn't follow that repository.");
    await env.DB.prepare("UPDATE telegram_routes SET paused = 1 WHERE chat_id = ?").bind(G).run();
    expect(await text(G, `own:take:${id}`)).toBe("This group doesn't follow that repository.");
    expect(await owner(id)).toBe("Arsh1a");
    await env.DB.prepare("UPDATE telegram_routes SET paused = 0 WHERE chat_id = ?").bind(G).run();
    await env.DB.prepare("UPDATE incidents SET status = 'resolved' WHERE id = ?").bind(id).run();
    expect(await text(G, `own:take:${id}`)).toBe(
      "This incident is already resolved, so there's nothing to own.",
    );
    expect(await text(G, "delete:everything")).toBe("This button isn't recognised.");
    expect(await text(G, undefined)).toBe("This button isn't recognised.");
    // Every refusal is a private answer only: nothing posted, edited or queued.
    expect(s.methods().filter((m) => m !== "answerCallbackQuery")).toEqual([]);
  });

  it("a malformed callback id is acknowledged and ignored; logs carry ids, never logins or titles", async () => {
    const G = -1001000004037;
    await follow(G, 9737, { deploys: 1038 });
    await linkPerson(G, OTHER, "secret-login-zz");
    const id = await seedIncident(9737);
    stub();
    const log = vi.spyOn(console, "log");
    const warn = vi.spyOn(console, "warn");
    const bad = await press(G, `own:take:${id}`, { by: OTHER, id: "not a valid id <x>" });
    expect(bad.reply).toBeNull();
    expect(await owner(id)).toBe("Arsh1a");
    await press(G, `own:take:${id}`, { by: OTHER });
    const out = logged([log, warn]);
    expect(out).toContain('"msg":"telegram-callback"');
    expect(out).not.toContain("secret-login-zz");
    expect(out).not.toContain("not a valid id");
  });

  it("run cards for an open incident now carry I'll take it and Hand to buttons for people linked in the group", async () => {
    const G = -1001000004038;
    await follow(G, REPO_ID, { activity: 1039, deploys: 1040 }, { fullName: SETTINGS.fullName });
    await trackRepo(env.DB, SETTINGS);
    await linkPerson(G, OTHER, "dan");
    stub();
    const settings = SETTINGS;
    const jobsOf = (event: string, payload: unknown, deliveryId: string): IngressJob[] => {
      const r = route(settings, event, payload, deliveryId);
      if (r.kind !== "work") throw new Error(`expected work: ${r.reason}`);
      const tag = { deliveryId, event, repo: r.repo.fullName };
      return [
        ...r.facts.map((f) => ({ ...tag, type: "fact" as const, ...f })),
        ...r.intents.map((intent) => ({ ...tag, type: "intent" as const, intent })),
      ];
    };
    const MERGE = "8".repeat(40);
    await consume(
      jobsOf(
        "pull_request",
        pullRequestEvent(
          "closed",
          {},
          pullRequest({
            number: 301,
            state: "closed",
            merged: true,
            merged_by: { login: "Arsh1a" },
            merge_commit_sha: MERGE,
          }),
        ),
        "tp-merge",
      ),
    );
    const failed = await consume([
      ...jobsOf(
        "workflow_job",
        workflowJobEvent({ run_id: 4001, name: "Worker tests", conclusion: "failure" }),
        "tp-job",
      ),
      ...jobsOf(
        "workflow_run",
        ciRunEvent({ id: 4001, run_number: 95, head_sha: MERGE, conclusion: "failure" }),
        "tp-run",
      ),
    ]);
    await consume(failed.followUps.filter((j): j is IngressJob => j.type === "fact"));
    const s = stub();
    await flushGroups();
    const id = (await env.DB.prepare("SELECT id FROM incidents WHERE repo_id = ? AND status = 'open'")
      .bind(REPO_ID)
      .first<{ id: number }>())!.id;
    const runCard = s.tg
      .filter((c) => c.method === "sendMessage" && c.body.message_thread_id === 1040)
      .at(-1);
    expect(runCard).toBeDefined();
    const data = keyboard(runCard!.body)
      .flat()
      .map((b) => b.callback_data)
      .filter(Boolean);
    expect(data).toEqual([`own:take:${id}`, `own:give:dan:${id}`]);
  });
});

describe("GitHub revocation, upgrades and purge", () => {
  it("revoking GitNotify on GitHub (outside the self-revoke window) removes the person's Telegram links everywhere", async () => {
    const [A, B] = [-1001000004051, -1001000004052];
    await seedGroup(A);
    await seedGroup(B);
    await linkPerson(A, OTHER, "octo", "dm", 555);
    await linkPerson(B, HANI, "octo", "mention", null);
    await linkPerson(B, 5000000009, "other", "mention", 556);
    await env.DB.prepare("DELETE FROM self_revokes WHERE github_user_id = ?").bind(555).run();
    stub();
    const res = await deliver("github_app_authorization", {
      action: "revoked",
      sender: { id: 555, login: "octo" },
    });
    expect(res.status).toBe(202);
    expect(await person(A, OTHER)).toBeNull();
    expect(await person(B, HANI)).toBeNull();
    expect(await person(B, 5000000009)).not.toBeNull();
  });

  it("a group upgraded to a supergroup keeps its people; a group removed for 30 days loses them", async () => {
    const [FROM, TO, GONE] = [-4004061, -1001000004061, -1001000004062];
    await seedGroup(FROM, { type: "group" });
    await linkPerson(FROM, OTHER, "Arsh1a", "dm");
    await migrateGroup(env.DB, FROM, TO);
    expect(await person(TO, OTHER)).toMatchObject({ github_login: "Arsh1a", notify: "dm" });
    expect(await person(FROM, OTHER)).toBeNull();

    await seedGroup(GONE, { status: "removed", removed_at: Date.now() - 31 * DAY });
    await linkPerson(GONE, OTHER, "Arsh1a");
    await purgeRemovedGroups(env.DB);
    expect(await person(GONE, OTHER)).toBeNull();
  });
});
