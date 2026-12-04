import {
  createExecutionContext,
  createScheduledController,
  env,
  waitOnExecutionContext,
} from "cloudflare:test";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { applyPrFact } from "../../src/core/pr";
import { nextOccurrence } from "../../src/core/schedule";
import { trackRepo } from "../../src/core/store";
import worker from "../../src/index";
import type { Job } from "../../src/queue";
import { seal } from "../../src/shared/crypto";
import { RELAY_REPO } from "../../src/shared/email";
import {
  deliverTelegramDigest,
  queueDueTelegramDigests,
  type TelegramDigestJob,
} from "../../src/telegram/digest";
import { purgeRemovedGroups } from "../../src/telegram/health";
import { forgetTelegramPerson, removeTelegramGithubUser } from "../../src/telegram/people";
import { migrateGroup } from "../../src/telegram/store";
import { consume, fakeQueue, json } from "./helpers";
import { logged } from "./slack-helpers";
import { BOT_TOKEN } from "./telegram-fake";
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
 * Contract T5 of #7: digests in Telegram, as Slack's (tests/integration/slack-digest.test.ts) and Discord's: the
 * `/digest` command, the 15-minute schedule (compare-and-swap, one send per slot), the team digest in the group or
 * the topic it was turned on in (through the group's Durable Object), personal digests by private message or email
 * (built in or the group's relay), the admin trigger for the live test, and the people and group lifecycle.
 */

const G1 = -1001000005001; // follows REPO (topics 501, 502) and REPO3 (paused)
const G2 = -1001000005002; // follows REPO2 only
const G5 = -1001000005005; // email
const ADMIN2 = 5000000003; // a group administrator, not linked
const NOBODY = 5000000004; // a member, not linked
const REPO = 7201;
const REPO2 = 7202;
const REPO3 = 7203;
const H = 60 * 60 * 1000;
const DAY = 24 * H;
const NOW = Date.UTC(2026, 8, 24, 4, 0);
const RELAY = "https://relay.example.com";
const TITLE = "Add <b>billing</b> & @alice";
const START = `https://t.me/${BOT_USERNAME}?start=digest`;

type TgCall = { method: string; token: string; body: Record<string, unknown> };
type RelayCall = { url: string; headers: Headers; body: Record<string, unknown> };

/**
 * The Bot API, a relay, Discord and Slack behind one fetch spy. getChatMember: HANI is the creator, ADMIN2 an
 * administrator, anyone else a member. A private sendMessage to someone in `blocked` answers 403.
 */
function stub(
  o: { blocked?: number[]; telegram?: (c: TgCall) => Response | undefined; relay?: number } = {},
) {
  const tg: TgCall[] = [];
  const relay: RelayCall[] = [];
  const discord: string[] = [];
  let next = 9001;
  vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
    const url = String(input instanceof Request ? input.url : input);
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
        return json(200, { ok: true, result: { message_id: next++, chat: { id: call.body.chat_id } } });
      }
      if (call.method === "getChatMember") {
        const id = Number(call.body.user_id);
        return json(200, {
          ok: true,
          result: {
            status: id === HANI ? "creator" : id === ADMIN2 ? "administrator" : "member",
            user: { id },
          },
        });
      }
      if (call.method === "setWebhook" || call.method === "setMyCommands")
        return json(200, { ok: true, result: true });
      return json(404, { ok: false, error_code: 404, description: "Not Found: method not found" });
    }
    if (url.startsWith(RELAY)) {
      const raw = String(init?.body ?? "");
      relay.push({ url, headers: new Headers(init?.headers), body: JSON.parse(raw) });
      const status = o.relay ?? 202;
      return json(status, status === 202 ? { sent: true } : { error: "nope" });
    }
    if (url.startsWith("https://discord.com/")) {
      discord.push(url);
      return json(200, { id: "m1" });
    }
    if (url.startsWith("https://slack.com/")) return json(200, { ok: true });
    return json(404, {});
  });
  const sends = () => tg.filter((c) => c.method === "sendMessage").map((c) => c.body);
  return { tg, relay, discord, sends, methods: () => tg.map((c) => c.method) };
}

/** Runs a command as a message in a forum group (in a topic with `thread`) or a private chat. */
async function command(
  chatId: number,
  text: string,
  o: { by?: number; thread?: number; anonymous?: boolean; privateChat?: boolean; env?: Partial<Env> } = {},
) {
  const q = fakeQueue();
  const by = o.by ?? HANI;
  const c = o.privateChat
    ? chat(by, { type: "private" })
    : chat(chatId, { title: "Ops <team>", isForum: true });
  const u = messageUpdate(c, text, {
    by,
    thread: o.thread,
    extra: o.anonymous ? { sender_chat: { id: chatId, type: "supergroup", title: "Ops" } } : undefined,
  });
  const res = await tgPost(u, { env: { ...env, NOTIFY: q.queue, ...o.env } as Env });
  expect(res.status).toBe(200);
  const reply = await replyOf(res);
  return { reply, text: String(reply?.text ?? ""), raw: JSON.stringify(reply), sent: q.sent };
}

async function follow(
  chatId: number,
  repoId: number,
  o: { paused?: boolean; threads?: [number, number] } = {},
) {
  const [a, d] = o.threads ?? [null, null];
  for (const [kind, thread] of [
    ["activity", a],
    ["deploys", d],
  ] as const)
    await env.DB.prepare(
      `INSERT INTO telegram_routes (chat_id, repo_id, kind, thread_id, paused, needs_repair, created_by, created_at,
         updated_at) VALUES (?, ?, ?, ?, ?, 0, ?, ?, ?) ON CONFLICT (chat_id, repo_id, kind) DO NOTHING`,
    )
      .bind(chatId, repoId, kind, thread, o.paused ? 1 : 0, HANI, NOW, NOW)
      .run();
}

async function group(
  chatId: number,
  o: { status?: "active" | "removed"; removedAt?: number; type?: string } = {},
) {
  await seedGroup(chatId, {
    type: o.type ?? "supergroup",
    title: "Ops <team>",
    is_forum: 1,
    bot_status: "administrator",
    can_manage_topics: 1,
    status: o.status ?? "active",
    removed_at: o.removedAt ?? null,
  });
}

async function person(chatId: number, user: number, login: string, githubId: number | null = null) {
  await env.DB.prepare(
    `INSERT INTO telegram_people (chat_id, telegram_user_id, github_login, github_user_id, notify, created_at)
     VALUES (?, ?, ?, ?, 'mention', ?) ON CONFLICT (chat_id, telegram_user_id) DO NOTHING`,
  )
    .bind(chatId, user, login, githubId, NOW)
    .run();
}

async function pr(repoId: number, fullName: string, number: number, title: string) {
  const state = applyPrFact(undefined, {
    kind: "pr",
    id: `td${repoId}-${number}`,
    at: NOW - 3 * H,
    pr: {
      repo: fullName,
      repoId,
      number,
      title,
      url: `https://github.com/${fullName}/pull/${number}`,
      author: "Arsh1a",
      base: "main",
      head: "b",
      status: "open",
    },
    reviewer: { login: "h1n054ur", state: "requested" },
  });
  await env.DB.prepare(
    "INSERT INTO entities (key, repo_id, state, updated_at, version) VALUES (?, ?, ?, ?, 1)",
  )
    .bind(`pr:${repoId}:${number}`, repoId, JSON.stringify(state), NOW)
    .run();
}

/** A digest schedule written straight to D1, as the command saves it. */
async function schedule(
  chatId: number,
  row: {
    kind: "team" | "person";
    user?: number;
    thread?: number | null;
    via: string;
    tz?: string;
    times?: string[];
    nextAt: number | null;
  },
): Promise<number> {
  const r = await env.DB.prepare(
    `INSERT INTO telegram_digests (chat_id, kind, telegram_user_id, thread_id, via, tz, times, next_at, created_at,
       updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
     ON CONFLICT (chat_id, kind, telegram_user_id) DO UPDATE SET thread_id = excluded.thread_id, via = excluded.via,
       tz = excluded.tz, times = excluded.times, next_at = excluded.next_at, last_sent_at = NULL
     RETURNING id`,
  )
    .bind(
      chatId,
      row.kind,
      row.user ?? 0,
      row.thread ?? null,
      row.via,
      row.tz ?? "UTC",
      JSON.stringify(row.times ?? ["09:00"]),
      row.nextAt,
      NOW,
      NOW,
    )
    .first<{ id: number }>();
  return r!.id;
}

type DigestRow = {
  id: number;
  chat_id: number;
  kind: string;
  telegram_user_id: number;
  thread_id: number | null;
  next_at: number | null;
  last_sent_at: number | null;
  via: string;
  tz: string;
  times: string;
};
const digestRow = (id: number) =>
  env.DB.prepare("SELECT * FROM telegram_digests WHERE id = ?").bind(id).first<DigestRow>();
const digestOf = (chatId: number, kind: string, user = 0) =>
  env.DB.prepare("SELECT * FROM telegram_digests WHERE chat_id = ? AND kind = ? AND telegram_user_id = ?")
    .bind(chatId, kind, user)
    .first<DigestRow>();
const relayRow = (chatId: number) =>
  env.DB.prepare("SELECT * FROM telegram_email_relays WHERE chat_id = ?")
    .bind(chatId)
    .first<{ url: string | null; status: string; secret_ciphertext: string }>();
const claims = (target: string) =>
  env.DB.prepare("SELECT delivery_id FROM sends WHERE target = ?")
    .bind(target)
    .all<{ delivery_id: string }>()
    .then((r) => r.results);
const job = (id: number, slot = NOW): TelegramDigestJob => ({
  type: "telegram-digest",
  id,
  slot,
  deliveryId: `telegram-digest:${id}:${slot}`,
  event: "digest",
  repo: "-",
});
const keyboard = (body: Record<string, unknown> | null) =>
  (body?.reply_markup as { inline_keyboard: { text: string; url?: string }[][] } | undefined)
    ?.inline_keyboard;

async function admin(path: string, body: unknown, token = "test-admin-token", e: Partial<Env> = {}) {
  const ctx = createExecutionContext();
  const res = await worker.fetch(
    new Request(`https://notify.test${path}`, {
      method: "POST",
      headers: { authorization: `Bearer ${token}`, "content-type": "application/json" },
      body: JSON.stringify(body),
    }) as never,
    { ...env, ...e } as Env,
    ctx,
  );
  await waitOnExecutionContext(ctx);
  return res;
}

async function activeRelay(chatId: number, secret = "relay-secret-for-the-test-0123456789abcdef") {
  const sealed = await seal(env.GITNOTIFY_MASTER_KEY, secret);
  await env.DB.prepare(
    `INSERT INTO telegram_email_relays (chat_id, url, secret_ciphertext, secret_iv, key_version, status, failures,
       verified_at, created_at, updated_at) VALUES (?, ?, ?, ?, ?, 'active', 0, ?, ?, ?)
     ON CONFLICT (chat_id) DO UPDATE SET url = excluded.url, status = 'active'`,
  )
    .bind(chatId, RELAY, sealed.ciphertext, sealed.iv, sealed.version, NOW, NOW, NOW)
    .run();
}

beforeAll(async () => {
  await trackRepo(env.DB, { repoId: REPO, fullName: "o/tdigest" });
  await trackRepo(env.DB, { repoId: REPO2, fullName: "o/tother" });
  await trackRepo(env.DB, { repoId: REPO3, fullName: "o/tpaused" });
  for (const g of [G1, G2, G5]) await group(g);
  await follow(G1, REPO, { threads: [501, 502] });
  await follow(G1, REPO3, { paused: true });
  await follow(G2, REPO2);
  await follow(G5, REPO);
  await pr(REPO, "o/tdigest", 12, TITLE);
  await pr(REPO2, "o/tother", 5, "Other team PR");
  await pr(REPO3, "o/tpaused", 6, "Paused PR");
  await env.DB.prepare(
    `INSERT INTO incidents (key, repo_id, repo, kind, scope, status, owner, first_run, last_run, failures, opened_at, updated_at)
     VALUES (?, ?, 'o/tdigest', 'ci', 'main', 'open', 'Arsh1a', 'run:1:1:1', 'run:1:2:1', 2, ?, ?)`,
  )
    .bind(`${REPO}:ci:main`, REPO, NOW - 5 * H, NOW)
    .run();
  for (const g of [G1, G2, G5]) {
    await person(g, HANI, "h1n054ur");
    await person(g, OTHER, "Arsh1a");
  }
});
beforeEach(() => {
  vi.spyOn(env.RL_COMMANDS, "limit").mockResolvedValue({ success: true });
});
afterEach(() => vi.restoreAllMocks());

describe("/digest", () => {
  it("is live: help marks nothing coming soon, /digest alone explains it, and setMyCommands lists it", async () => {
    const s = stub();
    const help = (await command(G1, "/help")).text;
    expect(help).not.toContain("coming soon");
    expect(help.split("\n").some((l) => l.startsWith("/digest:"))).toBe(true);
    const usage = (await command(G1, "/digest", { by: NOBODY })).text;
    expect(usage.split("\n")).toEqual([
      "<b>Digests</b>",
      "/digest team &lt;time zone&gt; [times]: the team digest, in this group or the topic you run it in (group admin)",
      "/digest me &lt;time zone&gt; [times] [email]: yours, by private message or email, only what involves you",
      "/digest email [relay address]: email through your own relay (group admin)",
      "/digest off me|team|email · /digest preview",
      "Times look like <code>09:00</code> or <code>09:00 21:00</code> (up to 4, 24-hour clock). Time zones look like <code>Europe/Berlin</code> or <code>UTC</code>.",
    ]);
    expect((await command(G1, "/digest nonsense <b>x</b>", { by: NOBODY })).text).not.toContain("nonsense");
    const res = await admin("/admin/telegram/webhook", {});
    expect(res.status).toBe(200);
    const commands = s.tg.find((c) => c.method === "setMyCommands")!.body.commands as {
      command: string;
      description: string;
    }[];
    expect(commands).toContainEqual({
      command: "digest",
      description: "Team digest here, or yours privately",
    });
    expect(commands).toHaveLength(9);
  });

  it("team needs a group admin (not anonymous), a real time zone and real times, before anything is saved", async () => {
    const G = -1001000005010;
    await group(G);
    const s = stub();
    expect((await command(G, "/digest team UTC", { by: NOBODY })).text).toBe(
      "/digest team needs a group admin.",
    );
    expect((await command(G, "/digest team UTC", { anonymous: true })).text).toContain("sent anonymously");
    expect((await command(G, "/digest team Nowhere/Zone")).text).toBe(
      "<code>Nowhere/Zone</code> isn't a time zone. Use one like <code>Europe/Berlin</code> or <code>UTC</code>.",
    );
    expect((await command(G, "/digest team <b>x</b>")).text).toContain("<code>&lt;b&gt;x&lt;/b&gt;</code>");
    expect((await command(G, "/digest team UTC 25:00")).text).toBe(
      "Times look like <code>09:00</code> or <code>09:00 21:00</code> (up to 4, 24-hour clock).",
    );
    expect(await digestOf(G, "team")).toBeNull();
    expect(new Set(s.methods())).toEqual(new Set(["getChatMember"]));
  });

  it("team and email are limited per person with the key telegram:digest:<chat>:<user>", async () => {
    const G = -1001000005011;
    await group(G);
    stub();
    const keys: string[] = [];
    vi.spyOn(env.RL_COMMANDS, "limit").mockImplementation(async ({ key }) => {
      keys.push(key);
      return { success: !key.startsWith("telegram:digest:") };
    });
    for (const sub of ["team UTC", "email"])
      expect((await command(G, `/digest ${sub}`)).text).toBe("Slow down a little. Try again in a minute.");
    expect(keys).toContain(`telegram:digest:${G}:${HANI}`);
    expect(await digestOf(G, "team")).toBeNull();
    expect(await relayRow(G)).toBeNull();
  });

  it("team in a topic posts there, run in the group itself it posts in the group; says when it's next", async () => {
    const G = -1001000005012;
    await group(G);
    stub();
    const inTopic = await command(G, "/digest team asia/tashkent 09:00 21:00", { thread: 42 });
    const row = await digestOf(G, "team");
    expect(row).toMatchObject({
      thread_id: 42,
      via: "group",
      tz: "Asia/Tashkent",
      times: JSON.stringify(["09:00", "21:00"]),
      telegram_user_id: 0,
    });
    expect(row!.next_at).toBe(nextOccurrence(row!.next_at! - 1, "Asia/Tashkent", ["09:00", "21:00"]));
    expect(
      inTopic.text.startsWith(
        "<b>Team digest on</b>\nIn this topic, at 09:00 and 21:00 (Asia/Tashkent). Next: ",
      ),
    ).toBe(true);
    expect(inTopic.text).toContain(`<tg-time unix="${Math.floor(row!.next_at! / 1000)}"`);
    expect(inTopic.text.endsWith("Skipped when there's nothing to say.")).toBe(true);
    expect(inTopic.reply).toMatchObject({ message_thread_id: 42 });
    expect(
      await env.DB.prepare("SELECT 1 FROM audit WHERE action = 'digest.team' AND subject = ?")
        .bind(`${G}:42`)
        .first(),
    ).not.toBeNull();
    const inGroup = await command(G, "/digest team UTC");
    expect(inGroup.text).toContain("In this group, at 09:00 (UTC).");
    expect(await digestOf(G, "team")).toMatchObject({ thread_id: null, tz: "UTC" });
  });

  it("me: link first; a private confirmation first, saved only when it arrives; without Start, a t.me button", async () => {
    const G = -1001000005013;
    await group(G);
    await person(G, HANI, "h1n054ur");
    await person(G, OTHER, "Arsh1a");
    const s = stub({ blocked: [OTHER] });
    expect((await command(G, "/digest me UTC", { by: NOBODY })).text).toBe(
      "You aren't linked in this group yet. Run /link first.",
    );
    const blocked = await command(G, "/digest me UTC", { by: OTHER });
    expect(blocked.text).toBe(
      "GitNotify can only send your digest privately. Open a chat with GitNotify and press Start, then try again here.",
    );
    expect(keyboard(blocked.reply)).toEqual([[{ text: "Open GitNotify", url: START }]]);
    expect(await digestOf(G, "person", OTHER)).toBeNull();
    const mine = await command(G, "/digest me UTC 08:00");
    const dm = s.sends().find((m) => m.chat_id === HANI)!;
    expect(dm).toMatchObject({ parse_mode: "HTML", link_preview_options: { is_disabled: true } });
    expect(dm.text).toBe(
      "GitNotify will send your digest from <b>Ops &lt;team&gt;</b> here. Run /digest off me in that group to stop it.",
    );
    expect(mine.text.startsWith("<b>Your digest is on</b>\nBy private message, at 08:00 (UTC). Next: ")).toBe(
      true,
    );
    expect(mine.text).toContain(
      "<i>It holds only what involves you: incidents you own, reviews asked of you, your PRs with changes requested.</i>",
    );
    expect(await digestOf(G, "person", HANI)).toMatchObject({ via: "dm", times: '["08:00"]' });
    expect((await command(0, "/start digest", { by: OTHER, privateChat: true })).text).toBe(
      "You're all set. Go back to your group and run /digest again.",
    );
  });

  it("me by email: only with a working relay; built in for the operator's groups, with a test email", async () => {
    const G = -1001000005014;
    await group(G);
    await person(G, HANI, "h1n054ur");
    stub();
    expect((await command(G, "/digest me UTC email")).text).toBe(
      "This group has no working email relay yet. An admin sets one up with /digest email. Until then, choose DM.",
    );
    expect(await digestOf(G, "person", HANI)).toBeNull();
    const mails: Record<string, string>[] = [];
    const builtIn = {
      EMAIL: { send: async (m: Record<string, string>) => void mails.push(m) },
      EMAIL_FROM: "gitnotify@example.com",
      EMAIL_GUILDS: String(G),
      EMAIL_RECIPIENTS: JSON.stringify({ h1n054ur: "hani@example.com" }),
    } as unknown as Partial<Env>;
    const on = await command(G, "/digest me UTC email", { env: builtIn });
    expect(on.text.startsWith("<b>Your digest is on</b>\nBy email, at 09:00 (UTC).")).toBe(true);
    expect(mails).toHaveLength(1);
    expect(mails[0]!.html).toContain("Change or stop it in Telegram with <strong>/digest me</strong>.");
    expect(mails[0]!.text).toContain("Change or stop it in Telegram with /digest me.");
    expect(await digestOf(G, "person", HANI)).toMatchObject({ via: "email" });
    const none = { ...builtIn, EMAIL_RECIPIENTS: "{}" } as Partial<Env>;
    expect((await command(G, "/digest me UTC email", { env: none })).text).toBe(
      "GitNotify has no email address for h1n054ur. Ask whoever runs this GitNotify to add you. Until then, choose DM.",
    );
    expect((await command(G, "/digest email", { env: builtIn })).text).toBe(
      "This group uses GitNotify's own email: no relay needed. People turn it on with /digest me &lt;time zone&gt; email.",
    );
  });

  it("relay: admins only, the secret by private message (kept only when it arrives), then a signed test; off email", async () => {
    const G = -1001000005015;
    await group(G);
    await person(G, HANI, "h1n054ur");
    let s = stub({ blocked: [ADMIN2] });
    expect((await command(G, "/digest email", { by: NOBODY })).text).toBe(
      "/digest email needs a group admin.",
    );
    const secretAsk = await command(G, "/digest email");
    const dm = s.sends().find((m) => m.chat_id === HANI)!;
    const secret = /<pre>([A-Za-z0-9_-]{40,})<\/pre>/.exec(String(dm.text))?.[1];
    expect(secret).toBeTruthy();
    expect(String(dm.text)).toContain("<b>Email digests for Ops &lt;team&gt;: your own relay</b>");
    expect(keyboard(dm)).toEqual([[{ text: "The relay and its README", url: RELAY_REPO }]]);
    expect(secretAsk.text).toBe("GitNotify sent you the relay's secret in a private message.");
    expect(secretAsk.raw).not.toContain(secret!);
    const before = await relayRow(G);
    expect(before).toMatchObject({ status: "pending", url: null });
    // An admin who never pressed Start gets the button, and the secret already handed out stays valid.
    const blocked = await command(G, "/digest email", { by: ADMIN2 });
    expect(blocked.text).toBe(
      "GitNotify can only send you the relay's secret privately. Open a chat with GitNotify and press Start, then run /digest email here again.",
    );
    expect(keyboard(blocked.reply)).toEqual([[{ text: "Open GitNotify", url: START }]]);
    expect((await relayRow(G))!.secret_ciphertext).toBe(before!.secret_ciphertext);

    expect((await command(G, "/digest email http://10.0.0.1")).text).not.toContain("Email digests on");
    s = stub();
    const ok = await command(G, `/digest email ${RELAY}`);
    expect(ok.text).toBe(
      "<b>Email digests on</b>\nThe relay answered and sent you a test email. People can now choose email with /digest me &lt;time zone&gt; email.",
    );
    expect(s.relay).toHaveLength(1);
    expect(s.relay[0]!.headers.get("x-gitnotify-id")).toMatch(new RegExp(`^test:${G}:\\d+$`));
    expect(s.relay[0]!.body).toMatchObject({
      version: 1,
      platform: "telegram",
      kind: "test",
      reader: "h1n054ur",
    });
    expect(await relayRow(G)).toMatchObject({ status: "active", url: RELAY });
    expect((await command(G, "/digest me UTC email")).text).toContain("By email, through this group's relay");
    expect((await command(G, "/digest off email", { by: NOBODY })).text).toBe(
      "/digest off email needs a group admin.",
    );
    expect((await command(G, "/digest off email")).text).toBe(
      "Email digests are off. Turned off for 1 person, who can turn theirs back on with /digest me.",
    );
    expect(await relayRow(G)).toBeNull();
    expect(await digestOf(G, "person", HANI)).toMatchObject({ via: "off" });
  });

  it("off: your own for anyone, the team's for admins, and it says when there was nothing", async () => {
    const G = -1001000005016;
    await group(G);
    await person(G, OTHER, "Arsh1a");
    await schedule(G, { kind: "team", via: "group", nextAt: NOW + DAY });
    await schedule(G, { kind: "person", user: OTHER, via: "dm", nextAt: NOW + DAY });
    const s = stub();
    expect((await command(G, "/digest off")).text).toBe(
      "Say which: /digest off me, /digest off team or /digest off email.",
    );
    expect((await command(G, "/digest off team", { by: OTHER })).text).toBe(
      "/digest off team needs a group admin.",
    );
    expect((await command(G, "/digest off me", { by: OTHER })).text).toBe("Off. Turn it on again any time.");
    expect((await command(G, "/digest off me", { by: NOBODY })).text).toBe(
      "There was no digest to turn off.",
    );
    expect((await command(G, "/digest off team")).text).toBe("Off. Turn it on again any time.");
    expect((await digestOf(G, "team"))!.via).toBe("off");
    expect((await digestOf(G, "person", OTHER))!.via).toBe("off");
    expect(s.sends()).toEqual([]);
  });

  it("preview: yours by private message when linked, the team's in the group for an unlinked admin, else link first", async () => {
    const s = stub();
    const mine = await command(G1, "/digest preview");
    expect(mine.text).toBe("GitNotify sent you a preview of your digest in a private message.");
    const dm = s.sends().find((m) => m.chat_id === HANI)!;
    expect(String(dm.text)).toContain("Your GitNotify digest");
    expect(String(dm.text)).toContain("Add &lt;b&gt;billing&lt;/b&gt; &amp; @⁠alice");
    expect(dm).not.toHaveProperty("reply_markup");
    const team = await command(G1, "/digest preview", { by: ADMIN2 });
    expect(team.text).toContain("GitNotify digest");
    expect(team.text).toContain("CI on <code>main</code> in o/tdigest");
    expect(team.text).not.toContain("Other team PR");
    expect(team.text).not.toContain("Paused PR");
    expect(team.text.length).toBeLessThanOrEqual(4096);
    expect((await command(G1, "/digest preview", { by: NOBODY })).text).toBe(
      "You aren't linked in this group yet. Run /link first.",
    );
  });

  it("status shows the team digest and where it goes, how many personal ones, and email", async () => {
    const G = -1001000005017;
    await group(G);
    await person(G, OTHER, "Arsh1a");
    stub();
    expect((await command(G, "/status")).text).toContain(
      "<b>Digests:</b> no team digest (/digest team) · 0 personal · email off (/digest email)",
    );
    await schedule(G, {
      kind: "team",
      thread: 77,
      via: "group",
      tz: "Asia/Tashkent",
      times: ["09:00", "21:00"],
      nextAt: NOW + DAY,
    });
    await schedule(G, { kind: "person", user: OTHER, via: "dm", nextAt: NOW + DAY });
    expect((await command(G, "/status")).text).toContain(
      "<b>Digests:</b> team digest in a topic at 09:00, 21:00 (Asia/Tashkent) · 1 personal · email off (/digest email)",
    );
    await schedule(G, { kind: "team", thread: null, via: "group", nextAt: NOW + DAY });
    expect((await command(G, "/status")).text).toContain(
      "<b>Digests:</b> team digest in this group at 09:00 (UTC)",
    );
  });
});

describe("the schedule", () => {
  it("queues each due schedule once and moves it on, even when two crons overlap; other platforms untouched", async () => {
    const G = -1001000005020;
    await group(G);
    const team = await schedule(G, {
      kind: "team",
      via: "group",
      tz: "Asia/Tashkent",
      times: ["09:00", "21:00"],
      nextAt: NOW - 60_000,
    });
    const mine = await schedule(G, { kind: "person", user: HANI, via: "dm", nextAt: NOW - 120_000 });
    const off = await schedule(G, { kind: "person", user: OTHER, via: "off", nextAt: NOW - 60_000 });
    const later = await schedule(G, { kind: "person", user: NOBODY, via: "dm", nextAt: NOW + H });
    await env.DB.prepare(
      `INSERT INTO slack_digests (team_id, kind, slack_user_id, via, tz, times, next_at, created_at, updated_at)
       VALUES ('TTGDIG001', 'person', 'U1', 'dm', 'UTC', '["09:00"]', ?, ?, ?)`,
    )
      .bind(NOW - 60_000, NOW, NOW)
      .run();
    const q = fakeQueue();
    const e = { ...env, NOTIFY: q.queue } as Env;
    const [a, b] = await Promise.all([queueDueTelegramDigests(e, NOW), queueDueTelegramDigests(e, NOW)]);
    expect(a + b).toBe(2);
    expect(q.sent).toHaveLength(2);
    expect(q.sent).toContainEqual(job(team, NOW - 60_000));
    expect(q.sent).toContainEqual(job(mine, NOW - 120_000));
    expect((await digestRow(team))!.next_at).toBe(nextOccurrence(NOW, "Asia/Tashkent", ["09:00", "21:00"]));
    expect((await digestRow(off))!.next_at).toBe(NOW - 60_000);
    expect((await digestRow(later))!.next_at).toBe(NOW + H);
    expect(
      (await env.DB.prepare("SELECT next_at FROM slack_digests WHERE team_id = 'TTGDIG001'").first<{
        next_at: number;
      }>())!.next_at,
    ).toBe(NOW - 60_000);
    expect(await queueDueTelegramDigests(e, NOW)).toBe(0);
  });

  it("missed slots send once, for the oldest, and the schedule jumps to the next future slot", async () => {
    const G = -1001000005021;
    await group(G);
    const id = await schedule(G, { kind: "person", user: HANI, via: "dm", nextAt: NOW - 3 * DAY });
    const q = fakeQueue();
    expect(await queueDueTelegramDigests({ ...env, NOTIFY: q.queue } as Env, NOW)).toBe(1);
    expect(q.sent).toEqual([job(id, NOW - 3 * DAY)]);
    const row = await digestRow(id);
    expect(row!.next_at).toBe(nextOccurrence(NOW, "UTC", ["09:00"]));
    expect(row!.next_at!).toBeGreaterThan(NOW);
  });

  it("the 15-minute cron runs Telegram's schedules beside Discord's and Slack's", async () => {
    const G = -1001000005022;
    await group(G);
    const id = await schedule(G, { kind: "person", user: HANI, via: "dm", nextAt: Date.now() - 60_000 });
    const q = fakeQueue();
    const ctx = createExecutionContext();
    await worker.scheduled!(
      createScheduledController({ scheduledTime: Date.now(), cron: "*/15 * * * *" }),
      { ...env, NOTIFY: q.queue } as Env,
      ctx,
    );
    await waitOnExecutionContext(ctx);
    expect(
      q.sent.some(
        (j) => (j as TelegramDigestJob).type === "telegram-digest" && (j as TelegramDigestJob).id === id,
      ),
    ).toBe(true);
  });

  it("POST /admin/telegram/digests/run makes a group's schedules due now, for the live test", async () => {
    const G = -1001000005023;
    await group(G);
    const id = await schedule(G, { kind: "team", via: "group", nextAt: Date.now() + 5 * H });
    await schedule(G, { kind: "person", user: OTHER, via: "off", nextAt: Date.now() + 5 * H });
    const q = fakeQueue();
    const e = { NOTIFY: q.queue } as unknown as Partial<Env>;
    expect((await admin("/admin/telegram/digests/run", { chatId: G }, "wrong", e)).status).toBe(401);
    for (const bad of [{}, { chatId: "nope" }, { chatId: 5 }, { chatId: 1.5 }]) {
      const res = await admin("/admin/telegram/digests/run", bad, undefined, e);
      expect(res.status).toBe(400);
      expect(await res.json()).toEqual({ error: "chatId is required" });
    }
    expect(q.sent).toEqual([]);
    const res = await admin("/admin/telegram/digests/run", { chatId: G }, undefined, e);
    expect(res.status).toBe(202);
    expect(await res.json()).toEqual({ queued: 1 });
    expect(q.sent).toHaveLength(1);
    expect((q.sent[0] as TelegramDigestJob).id).toBe(id);
    expect(
      await env.DB.prepare(
        "SELECT 1 FROM audit WHERE actor = 'admin' AND action = 'digests.run' AND subject = ?",
      )
        .bind(String(G))
        .first(),
    ).not.toBeNull();
  });
});

describe("sending", () => {
  it("the team digest goes once into its topic through the group's Durable Object, from its own unpaused repositories", async () => {
    const s = stub();
    const id = await schedule(G1, { kind: "team", thread: 777, via: "group", nextAt: NOW + DAY });
    expect(await deliverTelegramDigest(env, job(id), NOW)).toEqual({ outcome: "sent", status: 200 });
    expect(s.tg).toHaveLength(1);
    expect(s.tg[0]!.token).toBe(BOT_TOKEN);
    const body = s.tg[0]!.body;
    expect(s.tg[0]!.method).toBe("sendMessage");
    expect(body).toEqual({
      chat_id: G1,
      text: expect.any(String),
      parse_mode: "HTML",
      link_preview_options: { is_disabled: true },
      message_thread_id: 777,
    });
    const text = String(body.text);
    expect(text).toContain("GitNotify digest");
    expect(text).toContain("o/tdigest #12 Add &lt;b&gt;billing&lt;/b&gt; &amp; @⁠alice");
    expect(text).toContain("CI on <code>main</code> in o/tdigest");
    expect(text).not.toContain("Other team PR");
    expect(text).not.toContain("Paused PR");
    expect(text).not.toContain("tg://");
    expect(await claims(`telegram-group:${G1}:777`)).toEqual([
      { delivery_id: `telegram-digest:${id}:${NOW}` },
    ]);
    expect((await digestRow(id))!.last_sent_at).toBe(NOW);
    expect((await deliverTelegramDigest(env, job(id), NOW)).outcome).toBe("sent");
    expect(s.tg).toHaveLength(1);
    expect(s.discord).toEqual([]);
  });

  it("a team digest without a topic posts into the group itself, with no message_thread_id", async () => {
    const s = stub();
    const G = -1001000005030;
    await group(G);
    await follow(G, REPO);
    const id = await schedule(G, { kind: "team", thread: null, via: "group", nextAt: NOW + DAY });
    expect((await deliverTelegramDigest(env, job(id), NOW)).outcome).toBe("sent");
    expect(s.sends()).toHaveLength(1);
    expect(s.sends()[0]).not.toHaveProperty("message_thread_id");
    expect(await claims(`telegram-group:${G}:0`)).toHaveLength(1);
  });

  it("a long team digest is still one message within 4096 characters, cut with a marker", async () => {
    const s = stub();
    const G = -1001000005031;
    const R = 7231;
    await trackRepo(env.DB, { repoId: R, fullName: "o/tmany" });
    await group(G);
    await follow(G, R);
    for (let n = 1; n <= 30; n++) await pr(R, "o/tmany", n, `${"long title ".repeat(12)}${n}`);
    const id = await schedule(G, { kind: "team", via: "group", nextAt: NOW + DAY });
    expect((await deliverTelegramDigest(env, job(id), NOW)).outcome).toBe("sent");
    expect(s.sends()).toHaveLength(1);
    const text = String(s.sends()[0]!.text);
    expect(text.length).toBeLessThanOrEqual(4096);
    expect(text).toContain("<i>… and 22 more</i>");
    expect(text.endsWith("<i>UTC · /digest team changes it</i>")).toBe(true);
  });

  it("a personal digest goes by private message and holds only what involves the reader", async () => {
    const s = stub();
    const id = await schedule(G1, { kind: "person", user: HANI, via: "dm", nextAt: NOW + DAY });
    expect((await deliverTelegramDigest(env, job(id), NOW)).outcome).toBe("sent");
    expect(s.sends()).toHaveLength(1);
    const body = s.sends()[0]!;
    expect(body).toEqual({
      chat_id: HANI,
      text: expect.any(String),
      parse_mode: "HTML",
      link_preview_options: { is_disabled: true },
    });
    expect(String(body.text)).toContain("Your GitNotify digest");
    expect(String(body.text)).toContain("o/tdigest #12");
    expect(String(body.text)).not.toContain("CI on"); // Arsh1a owns it
    expect(await claims(`telegram-dm:${G1}:${HANI}`)).toContainEqual({
      delivery_id: `telegram-digest:${id}:${NOW}`,
    });
  });

  it("a DM digest with a 429 retries without claiming the slot", async () => {
    const G = -1001000005035;
    await group(G);
    await follow(G, REPO);
    await person(G, HANI, "h1n054ur");
    const s = stub({
      telegram: (c) =>
        c.method === "sendMessage" && c.body.chat_id === HANI
          ? json(429, { ok: false, error_code: 429, parameters: { retry_after: 11 } })
          : undefined,
    });
    const id = await schedule(G, { kind: "person", user: HANI, via: "dm", nextAt: NOW + DAY });
    expect(await deliverTelegramDigest(env, job(id), NOW)).toMatchObject({ outcome: "retry", after: 11 });
    expect(s.sends()).toHaveLength(1);
    expect(await claims(`telegram-dm:${G}:${HANI}`)).toEqual([]);
    expect((await digestRow(id))!.last_sent_at).toBeNull();
  });

  it("an empty digest is skipped but counts as sent", async () => {
    const s = stub();
    const QUIET = 5000000009;
    await person(G1, QUIET, "quiet-person");
    const id = await schedule(G1, { kind: "person", user: QUIET, via: "dm", nextAt: NOW + DAY });
    expect(await deliverTelegramDigest(env, job(id), NOW)).toEqual({ outcome: "sent", status: 0 });
    expect(s.tg).toEqual([]);
    expect(await claims(`telegram-dm:${G1}:${QUIET}`)).toHaveLength(1);
    expect((await digestRow(id))!.last_sent_at).toBe(NOW);
  });

  it("someone no longer linked loses their digest; a removed group and a digest turned off get nothing", async () => {
    const s = stub();
    const gone = await schedule(G1, { kind: "person", user: 5000000010, via: "dm", nextAt: NOW + DAY });
    expect(await deliverTelegramDigest(env, job(gone), NOW)).toMatchObject({
      outcome: "drop",
      reason: "not-linked",
    });
    expect(await digestRow(gone)).toBeNull();
    const G = -1001000005032;
    await group(G, { status: "removed", removedAt: NOW - DAY });
    await follow(G, REPO);
    const removed = await schedule(G, { kind: "team", via: "group", nextAt: NOW + DAY });
    expect(await deliverTelegramDigest(env, job(removed), NOW)).toMatchObject({
      outcome: "drop",
      reason: "group-removed",
    });
    const off = await schedule(G1, { kind: "person", user: OTHER, via: "off", nextAt: NOW + DAY });
    expect(await deliverTelegramDigest(env, job(off), NOW)).toMatchObject({
      outcome: "drop",
      reason: "no-digest",
    });
    expect(s.tg).toEqual([]);
  });

  it("Telegram says wait: retried with retry_after, not claimed, and the group stays held; a blocked DM and a gone topic are dropped and claimed", async () => {
    const G = -1001000005033;
    await group(G);
    await follow(G, REPO);
    await person(G, OTHER, "Arsh1a");
    await person(G, HANI, "h1n054ur");
    const s = stub({
      blocked: [HANI],
      telegram: (c) => {
        if (c.method !== "sendMessage") return undefined;
        if (c.body.chat_id === G)
          return json(429, {
            ok: false,
            error_code: 429,
            description: "Too Many Requests: retry after 7",
            parameters: { retry_after: 7 },
          });
        return undefined;
      },
    });
    const team = await schedule(G, { kind: "team", via: "group", nextAt: NOW + DAY });
    expect(await deliverTelegramDigest(env, job(team), NOW)).toMatchObject({ outcome: "retry", after: 7 });
    expect(await claims(`telegram-group:${G}:0`)).toEqual([]);
    expect((await digestRow(team))!.last_sent_at).toBeNull();
    const calls = s.tg.length;
    // The group's Durable Object holds every post until retry_after has passed: no second call to Telegram.
    expect((await deliverTelegramDigest(env, job(team), NOW)).outcome).toBe("retry");
    expect(s.tg).toHaveLength(calls);

    const mine = await schedule(G, { kind: "person", user: HANI, via: "dm", nextAt: NOW + DAY });
    expect(await deliverTelegramDigest(env, job(mine), NOW)).toMatchObject({
      outcome: "drop",
      reason: "dm-blocked",
    });
    expect(await claims(`telegram-dm:${G}:${HANI}`)).toHaveLength(1);

    const G7 = -1001000005034;
    await group(G7);
    await follow(G7, REPO);
    stub({
      telegram: (c) =>
        c.method === "sendMessage" && c.body.message_thread_id === 999
          ? json(400, { ok: false, error_code: 400, description: "Bad Request: message thread not found" })
          : undefined,
    });
    const topic = await schedule(G7, { kind: "team", thread: 999, via: "group", nextAt: NOW + DAY });
    expect(await deliverTelegramDigest(env, job(topic), NOW)).toMatchObject({
      outcome: "drop",
      reason: "topic-gone",
    });
    expect(await claims(`telegram-group:${G7}:999`)).toHaveLength(1);
    expect(
      await env.DB.prepare(
        "SELECT count(*) n FROM telegram_routes WHERE chat_id = ? AND (paused = 1 OR needs_repair = 1)",
      )
        .bind(G7)
        .first(),
    ).toEqual({ n: 0 });
  });

  it("email goes through the group's relay, signed, carrying the digest; built in for the operator's groups", async () => {
    const s = stub();
    await activeRelay(G5);
    const id = await schedule(G5, {
      kind: "person",
      user: HANI,
      via: "email",
      tz: "Asia/Tashkent",
      nextAt: NOW + DAY,
    });
    expect((await deliverTelegramDigest(env, job(id), NOW)).outcome).toBe("sent");
    expect(s.relay).toHaveLength(1);
    const r = s.relay[0]!;
    expect(r.headers.get("x-gitnotify-id")).toBe(`telegram-digest:${id}:${NOW}`);
    expect(r.body).toMatchObject({
      version: 1,
      platform: "telegram",
      kind: "digest",
      reader: "h1n054ur",
      tz: "Asia/Tashkent",
      slot: NOW,
    });
    expect((r.body.digest as { reviews: unknown[] }).reviews).toHaveLength(1);
    expect(s.sends()).toEqual([]);
    expect(await claims(`telegram-email:${G5}:${HANI}`)).toEqual([
      { delivery_id: `telegram-digest:${id}:${NOW}` },
    ]);

    const mails: Record<string, string>[] = [];
    const builtIn = {
      ...env,
      EMAIL: { send: async (m: Record<string, string>) => void mails.push(m) },
      EMAIL_FROM: "gitnotify@example.com",
      EMAIL_GUILDS: String(G5),
      EMAIL_RECIPIENTS: JSON.stringify({ h1n054ur: "hani@example.com" }),
    } as unknown as Env;
    const slot = NOW + 12 * H;
    expect((await deliverTelegramDigest(builtIn, job(id, slot), slot)).outcome).toBe("sent");
    expect(mails).toHaveLength(1);
    expect(mails[0]!.to).toBe("hani@example.com");
    expect(mails[0]!.html).toContain("Change or stop it in Telegram with <strong>/digest me</strong>.");
    expect(mails[0]!.text).toContain("Change or stop it in Telegram with /digest me.");
    expect(s.relay).toHaveLength(1);
  });

  it("a queued telegram-digest job is delivered and acknowledged", async () => {
    const s = stub();
    const G = -1001000005035;
    await group(G);
    await follow(G, REPO);
    const id = await schedule(G, { kind: "team", via: "group", nextAt: NOW + DAY });
    const out = await consume([job(id)] as Job[]);
    expect(out.explicitAcks).toHaveLength(1);
    expect(out.retryMessages).toEqual([]);
    expect(s.sends().map((m) => m.chat_id)).toEqual([G]);
  });

  it("never logs titles, logins, the relay secret or address, or the token", async () => {
    const spies = [vi.spyOn(console, "log"), vi.spyOn(console, "warn"), vi.spyOn(console, "error")];
    const s = stub();
    const G = -1001000005036;
    await group(G);
    await follow(G, REPO);
    await person(G, HANI, "h1n054ur");
    const team = await schedule(G, { kind: "team", via: "group", nextAt: NOW + DAY });
    const mine = await schedule(G, { kind: "person", user: HANI, via: "dm", nextAt: NOW + DAY });
    await deliverTelegramDigest(env, job(team), NOW);
    await deliverTelegramDigest(env, job(mine), NOW);
    await command(G, "/digest email");
    const secret =
      /<pre>([A-Za-z0-9_-]{40,})<\/pre>/.exec(String(s.sends().at(-1)?.text))?.[1] ?? "no-secret";
    await command(G, `/digest email ${RELAY}`);
    await command(G, "/digest preview");
    const out = logged(spies);
    for (const leak of ["billing", "Arsh1a", "h1n054ur", "o/tdigest", secret, RELAY, BOT_TOKEN, "Ops <team>"])
      expect(out).not.toContain(leak);
  });
});

describe("people and groups", () => {
  it("forget_me removes the person's digest and its claims in that group, nothing else", async () => {
    const G = -1001000005040;
    const FORGET = 5000000011;
    await group(G);
    await person(G, FORGET, "forgetful");
    const mine = await schedule(G, { kind: "person", user: FORGET, via: "email", nextAt: NOW + DAY });
    const theirs = await schedule(G, { kind: "person", user: HANI, via: "dm", nextAt: NOW + DAY });
    const team = await schedule(G, { kind: "team", via: "group", nextAt: NOW + DAY });
    await env.DB.batch([
      env.DB.prepare(
        "INSERT INTO sends (delivery_id, target, sent_at) VALUES ('telegram-digest:1:1', ?, ?)",
      ).bind(`telegram-email:${G}:${FORGET}`, NOW),
      env.DB.prepare(
        "INSERT INTO sends (delivery_id, target, sent_at) VALUES ('telegram-digest:1:2', ?, ?)",
      ).bind(`telegram-dm:${G}:${FORGET}`, NOW),
    ]);
    const result = await forgetTelegramPerson(env.DB, G, FORGET);
    expect(result.linked).toBe(1);
    expect(result.records).toBeGreaterThanOrEqual(3);
    expect(await digestRow(mine)).toBeNull();
    expect(await digestRow(theirs)).not.toBeNull();
    expect(await digestRow(team)).not.toBeNull();
    expect(await claims(`telegram-email:${G}:${FORGET}`)).toEqual([]);
    expect(await claims(`telegram-dm:${G}:${FORGET}`)).toEqual([]);
  });

  it("revoking GitNotify on GitHub removes that person's personal digests in every group, nothing else", async () => {
    const A = -1001000005041;
    const B = -1001000005042;
    const REVOKED = 5000000012;
    for (const g of [A, B]) {
      await group(g);
      await person(g, REVOKED, "revoked-login", 4242);
      await person(g, OTHER, "Arsh1a");
    }
    const a = await schedule(A, { kind: "person", user: REVOKED, via: "dm", nextAt: NOW + DAY });
    const b = await schedule(B, { kind: "person", user: REVOKED, via: "dm", nextAt: NOW + DAY });
    const other = await schedule(A, { kind: "person", user: OTHER, via: "dm", nextAt: NOW + DAY });
    const team = await schedule(B, { kind: "team", via: "group", nextAt: NOW + DAY });
    expect(await removeTelegramGithubUser(env.DB, 4242, "revoked-login")).toBe(2);
    expect(await digestRow(a)).toBeNull();
    expect(await digestRow(b)).toBeNull();
    expect(await digestRow(other)).not.toBeNull();
    expect(await digestRow(team)).not.toBeNull();
  });

  it("a group upgraded to a supergroup keeps its digests and relay; a group removed for 30 days loses them", async () => {
    const FROM = -5005001;
    const TO = -1001000005050;
    await group(FROM, { type: "group" });
    await person(FROM, HANI, "h1n054ur");
    const team = await schedule(FROM, { kind: "team", via: "group", nextAt: NOW + DAY });
    const mine = await schedule(FROM, { kind: "person", user: HANI, via: "dm", nextAt: NOW + DAY });
    await activeRelay(FROM);
    await migrateGroup(env.DB, FROM, TO, NOW);
    expect((await digestRow(team))!.chat_id).toBe(TO);
    expect((await digestRow(mine))!.chat_id).toBe(TO);
    expect(await relayRow(FROM)).toBeNull();
    expect(await relayRow(TO)).toMatchObject({ status: "active" });

    const GONE = -1001000005051;
    await group(GONE, { status: "removed", removedAt: NOW - 31 * DAY });
    await schedule(GONE, { kind: "team", via: "group", nextAt: NOW + DAY });
    await activeRelay(GONE);
    await purgeRemovedGroups(env.DB, NOW);
    expect(
      await env.DB.prepare("SELECT 1 FROM telegram_digests WHERE chat_id = ?").bind(GONE).first(),
    ).toBeNull();
    expect(await relayRow(GONE)).toBeNull();
  });
});
