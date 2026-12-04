import { env } from "cloudflare:test";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Job } from "../../src/queue";
import { purgeRemovedGroups } from "../../src/telegram/health";
import { consume, deliver, fakeQueue } from "./helpers";
import { logged } from "./slack-helpers";
import { BOT_TOKEN, fakeTelegram, TG_BOT_ID } from "./telegram-fake";
import {
  audits,
  chat,
  group,
  HANI,
  messageUpdate,
  OTHER,
  replyOf,
  seedGroup,
  tgPost,
} from "./telegram-helpers";

const DAY = 24 * 60 * 60 * 1000;
/** Every Bot API method T2 may call. Nothing reads messages, deletes anything or changes anyone's rights. */
const ALLOWED = new Set(["getChatMember", "sendMessage", "createForumTopic", "editForumTopic"]);

async function command(
  chatId: number,
  text: string,
  o: { by?: number; isForum?: boolean; thread?: number; title?: string } = {},
) {
  const q = fakeQueue();
  const u = messageUpdate(chat(chatId, { isForum: o.isForum, title: o.title }), text, {
    by: o.by ?? HANI,
    thread: o.thread,
  });
  const res = await tgPost(u, { env: { ...env, NOTIFY: q.queue } });
  expect(res.status).toBe(200);
  const reply = await replyOf(res);
  return {
    reply,
    text: String(reply?.text ?? ""),
    sent: q.sent as (Job & Record<string, unknown>)[],
    messageId: u.message.message_id,
  };
}

/** A repository connected to the group, as the connect flow saves it. */
async function connectRepo(chatId: number, repoId: number, fullName: string, installationId = 11) {
  await env.DB.prepare(
    `INSERT OR REPLACE INTO telegram_group_repos (chat_id, repo_id, installation_id, full_name, connected_by_telegram, connected_by_github, created_at)
     VALUES (?, ?, ?, ?, ?, 78293294, ?)`,
  )
    .bind(chatId, repoId, installationId, fullName, HANI, Date.now())
    .run();
}

/** A route an earlier setup saved. `thread` null means the group itself. */
async function seedRoute(
  chatId: number,
  repoId: number,
  kind: "activity" | "deploys",
  thread: number | null,
  o: { paused?: number; needsRepair?: number } = {},
) {
  const now = Date.now();
  await env.DB.prepare(
    `INSERT OR REPLACE INTO telegram_routes (chat_id, repo_id, kind, thread_id, paused, needs_repair, created_by, created_at, updated_at)
     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)`,
  )
    .bind(chatId, repoId, kind, thread, o.paused ?? 0, o.needsRepair ?? 0, HANI, now, now)
    .run();
}

const routes = async (chatId: number, repoId: number) =>
  (
    await env.DB.prepare(
      "SELECT kind, thread_id, paused, needs_repair FROM telegram_routes WHERE chat_id = ? AND repo_id = ? ORDER BY kind",
    )
      .bind(chatId, repoId)
      .all<{ kind: string; thread_id: number | null; paused: number; needs_repair: number }>()
  ).results;

const forum = { is_forum: 1, bot_status: "administrator", can_manage_topics: 1 } as const;

beforeEach(() => {
  vi.spyOn(env.RL_COMMANDS, "limit").mockResolvedValue({ success: true });
});
afterEach(() => vi.restoreAllMocks());

describe("/setup", () => {
  it("keeps an existing suspended route paused while finishing its missing kind", async () => {
    const id = -1001000003090;
    fakeTelegram({ roles: { [HANI]: "creator" } });
    await seedGroup(id, forum);
    await connectRepo(id, 790, "o/suspended");
    await seedRoute(id, 790, "activity", 990, { paused: 1 });
    const { sent } = await command(id, "/setup", { isForum: true });
    expect(sent).toHaveLength(1);
    await consume(sent);
    expect(await routes(id, 790)).toEqual([
      { kind: "activity", thread_id: 990, paused: 1, needs_repair: 0 },
      { kind: "deploys", thread_id: 1001, paused: 0, needs_repair: 0 },
    ]);
  });

  it("allows 50 connected repositories and refuses 51 without a job", async () => {
    const id = -1001000003091;
    fakeTelegram({ roles: { [HANI]: "creator" } });
    await seedGroup(id, forum);
    for (let n = 1; n <= 50; n++) await connectRepo(id, 800 + n, `o/repo-${n}`);
    expect((await command(id, "/setup", { isForum: true })).sent).toHaveLength(1);
    await connectRepo(id, 851, "o/repo-51");
    const limited = await command(id, "/setup", { isForum: true });
    expect(limited.text).toBe("A group can follow up to 50 repositories. Disconnecting comes later.");
    expect(limited.sent).toEqual([]);
  });

  it.each(["setup", "repair"])("rate limits /%s per user before checking their role", async (cmd) => {
    const id = -1001000003092;
    const tg = fakeTelegram({ roles: { [HANI]: "creator", [OTHER]: "creator" } });
    await seedGroup(id, forum);
    await connectRepo(id, 791, "o/limited-user");
    const key = `telegram:setup:${id}:${HANI}`;
    const limit = vi.mocked(env.RL_COMMANDS.limit).mockImplementation(async (input) => ({
      success: input.key !== key,
    }));
    const denied = await command(id, `/${cmd}`, { isForum: true });
    expect(denied.text).toBe("Slow down a little. Try again in a minute.");
    expect(denied.sent).toEqual([]);
    expect(tg.calls).toEqual([]);
    expect(limit).toHaveBeenCalledWith({ key });
    expect((await command(id, `/${cmd}`, { by: OTHER, isForum: true })).sent).toHaveLength(1);
  });

  it("makes a forum topic pair per connected repository, routes them, and posts the result in the group", async () => {
    const id = -1001000003001;
    const tg = fakeTelegram({ roles: { [HANI]: "creator" } });
    const log = vi.spyOn(console, "log");
    await seedGroup(id, forum);
    await connectRepo(id, 701, "h1n054ur/PingFlare");

    const { text, sent, messageId } = await command(id, "/setup", { isForum: true, thread: 77 });
    expect(text).toMatch(/Setting up/);
    expect(sent).toHaveLength(1);
    expect(sent[0]).toMatchObject({
      type: "telegram-setup",
      chatId: id,
      userId: HANI,
      messageId,
      threadId: 77,
    });
    // Inside the webhook only the admin check reaches Telegram.
    expect(tg.methods()).toEqual(["getChatMember"]);

    const result = await consume(sent);
    expect(result.retryMessages).toEqual([]);
    const creates = tg.calls.filter((c) => c.method === "createForumTopic").map((c) => c.body);
    expect(creates).toEqual([
      { chat_id: id, name: "PingFlare · activity", icon_color: 0x6fb9f0 },
      { chat_id: id, name: "PingFlare · deploys", icon_color: 0x8eee98 },
    ]);
    expect(tg.methods().every((m) => ALLOWED.has(m))).toBe(true);
    expect(tg.calls.every((c) => c.token === BOT_TOKEN)).toBe(true);
    // The job refreshes GitNotify's own rights first.
    expect(tg.calls.some((c) => c.method === "getChatMember" && c.body.user_id === TG_BOT_ID)).toBe(true);

    expect(await routes(id, 701)).toEqual([
      { kind: "activity", thread_id: 1001, paused: 0, needs_repair: 0 },
      { kind: "deploys", thread_id: 1002, paused: 0, needs_repair: 0 },
    ]);
    const tracked = await env.DB.prepare("SELECT full_name FROM repo_settings WHERE repo_id = 701").first();
    expect(tracked).toEqual({ full_name: "h1n054ur/PingFlare" });
    expect(await audits("setup.done", `${id}:701`)).toBe(1);

    const posts = tg.sent();
    expect(posts).toHaveLength(1);
    expect(posts[0]).toMatchObject({
      chat_id: id,
      parse_mode: "HTML",
      message_thread_id: 77,
      reply_parameters: { message_id: messageId, allow_sending_without_reply: true },
    });
    const out = String(posts[0]!.text);
    expect(out).toContain("GitNotify is set up");
    expect(out).toContain("h1n054ur/PingFlare");

    const logs = logged([log]);
    for (const s of ["PingFlare", BOT_TOKEN]) expect(logs).not.toContain(s);
  });

  it("routes to the group itself when topics are off, without creating anything", async () => {
    const id = -1001000003002;
    const tg = fakeTelegram({ roles: { [HANI]: "creator" } });
    await seedGroup(id, { is_forum: 0, bot_status: "administrator" });
    await connectRepo(id, 702, "o/plain");
    const { sent } = await command(id, "/setup");
    await consume(sent);
    expect(tg.methods()).not.toContain("createForumTopic");
    expect(await routes(id, 702)).toEqual([
      { kind: "activity", thread_id: null, paused: 0, needs_repair: 0 },
      { kind: "deploys", thread_id: null, paused: 0, needs_repair: 0 },
    ]);
    const out = String(tg.sent()[0]?.text);
    expect(out).toContain("GitNotify is set up");
    expect(out).toContain("this group");
  });

  it("falls back to the group in a forum when GitNotify can't manage topics, and says how to move them later", async () => {
    const id = -1001000003003;
    const tg = fakeTelegram({
      roles: { [HANI]: "creator" },
      bot: { status: "administrator", canManageTopics: false },
    });
    await seedGroup(id, forum);
    await connectRepo(id, 703, "o/nomanage");
    const { sent } = await command(id, "/setup", { isForum: true });
    await consume(sent);
    expect(tg.methods()).not.toContain("createForumTopic");
    expect((await routes(id, 703)).map((r) => r.thread_id)).toEqual([null, null]);
    expect(await group(id)).toMatchObject({ bot_status: "administrator", can_manage_topics: 0 });
    const out = String(tg.sent()[0]?.text);
    expect(out).toContain("can't manage");
    expect(out).toContain("/repair");
  });

  it("uses GitNotify's fresh rights from Telegram when the stored role is unknown", async () => {
    const id = -1001000003004;
    const tg = fakeTelegram({ roles: { [HANI]: "creator" } });
    await seedGroup(id, { is_forum: 1, bot_status: "unknown", can_manage_topics: 0 });
    await connectRepo(id, 704, "o/fresh");
    const { sent } = await command(id, "/setup", { isForum: true });
    await consume(sent);
    expect(tg.calls.filter((c) => c.method === "createForumTopic")).toHaveLength(2);
    expect(await group(id)).toMatchObject({ bot_status: "administrator", can_manage_topics: 1 });
  });

  it("builds only what is missing: routed repositories are left alone and a half-built one is finished", async () => {
    const id = -1001000003005;
    const tg = fakeTelegram({ roles: { [HANI]: "creator" } });
    await seedGroup(id, forum);
    await connectRepo(id, 705, "o/done");
    await seedRoute(id, 705, "activity", 900);
    await seedRoute(id, 705, "deploys", 901);
    await connectRepo(id, 706, "o/half");
    await seedRoute(id, 706, "activity", 902);
    const { sent } = await command(id, "/setup", { isForum: true });
    await consume(sent);
    const names = tg.calls.filter((c) => c.method === "createForumTopic").map((c) => c.body.name);
    expect(names).toEqual(["half · deploys"]);
    expect((await routes(id, 705)).map((r) => r.thread_id)).toEqual([900, 901]);
    expect((await routes(id, 706)).map((r) => r.thread_id)).toEqual([902, 1001]);
  });

  it("answers without a job when nothing is connected, and when everything already has its place", async () => {
    const id = -1001000003006;
    fakeTelegram({ roles: { [HANI]: "creator" } });
    await seedGroup(id, forum);
    const none = await command(id, "/setup", { isForum: true });
    expect(none.text).toContain("Nothing to set up");
    expect(none.text).toContain("/connect");
    expect(none.sent).toEqual([]);
    await connectRepo(id, 707, "o/all");
    await seedRoute(id, 707, "activity", 903);
    await seedRoute(id, 707, "deploys", 904);
    const all = await command(id, "/setup", { isForum: true });
    expect(all.text).toContain("already has");
    expect(all.text).toContain("/repair");
    expect(all.sent).toEqual([]);
  });

  it("refuses a plain member, queues nothing and shows nothing", async () => {
    const id = -1001000003007;
    fakeTelegram({ roles: { [OTHER]: "member" } });
    await seedGroup(id, forum);
    await connectRepo(id, 708, "o/hidden-name");
    for (const c of ["/setup", "/repair", "/status"]) {
      const r = await command(id, c, { by: OTHER, isForum: true });
      expect(r.text).toContain(`${c} needs a group admin.`);
      expect(r.text).not.toContain("hidden-name");
      expect(r.sent).toEqual([]);
    }
  });

  it("saves the first topic before a 429, and the queue retry finishes the rest after retry_after", async () => {
    const id = -1001000003008;
    const tg = fakeTelegram({ roles: { [HANI]: "creator" }, limitCreate: { nth: 2, after: 7 } });
    await seedGroup(id, forum);
    await connectRepo(id, 709, "o/limited");
    const { sent } = await command(id, "/setup", { isForum: true });
    const first = await consume(sent);
    expect(Object.values(first.delays)).toEqual([7]);
    expect((await routes(id, 709)).map((r) => [r.kind, r.thread_id])).toEqual([["activity", 1001]]);
    expect(tg.sent()).toEqual([]);

    await consume(sent, 2);
    const names = tg.calls.filter((c) => c.method === "createForumTopic").map((c) => c.body.name);
    expect(names).toEqual(["limited · activity", "limited · deploys", "limited · deploys"]);
    expect((await routes(id, 709)).map((r) => r.thread_id)).toEqual([1001, 1002]);
    expect(String(tg.sent()[0]?.text)).toContain("GitNotify is set up");
  });

  it("reports a Telegram refusal per repository, escaped, and keeps going", async () => {
    const id = -1001000003009;
    const tg = fakeTelegram({
      roles: { [HANI]: "creator" },
      createError: "Bad Request: not enough rights <x>",
    });
    await seedGroup(id, forum);
    await connectRepo(id, 710, "o/refused");
    const { sent } = await command(id, "/setup", { isForum: true });
    const result = await consume(sent);
    expect(result.retryMessages).toEqual([]);
    const out = String(tg.sent()[0]?.text);
    expect(out).toContain("Setup finished with problems");
    expect(out).toContain("not enough rights &lt;x&gt;");
    expect(await routes(id, 710)).toEqual([]);
    expect(await audits("setup.partial", `${id}:710`)).toBe(1);
  });

  it("does nothing for a group that was removed before the job ran", async () => {
    const id = -1001000003010;
    const tg = fakeTelegram({ roles: { [HANI]: "creator" } });
    await seedGroup(id, forum);
    await connectRepo(id, 711, "o/gone");
    const { sent } = await command(id, "/setup", { isForum: true });
    expect(sent).toHaveLength(1);
    await env.DB.prepare("UPDATE telegram_groups SET status = 'removed', removed_at = ? WHERE chat_id = ?")
      .bind(Date.now(), id)
      .run();
    const before = tg.calls.length;
    const result = await consume(sent);
    expect(result.retryMessages).toEqual([]);
    expect(tg.calls.length).toBe(before);
    expect(await routes(id, 711)).toEqual([]);
  });
});

describe("/repair", () => {
  it("keeps suspended routes paused when they do not need repair, including a route moved into a topic", async () => {
    const id = -1001000003190;
    const tg = fakeTelegram({ roles: { [HANI]: "creator" } });
    await seedGroup(id, forum);
    await connectRepo(id, 890, "o/suspended-repair");
    tg.existing(930, id, "suspended-repair · activity");
    await seedRoute(id, 890, "activity", 930, { paused: 1, needsRepair: 0 });
    await seedRoute(id, 890, "deploys", null, { paused: 1, needsRepair: 0 });
    const { sent } = await command(id, "/repair", { isForum: true });
    expect((await consume(sent)).retryMessages).toEqual([]);
    expect(await routes(id, 890)).toEqual([
      { kind: "activity", thread_id: 930, paused: 1, needs_repair: 0 },
      { kind: "deploys", thread_id: 1001, paused: 1, needs_repair: 0 },
    ]);
  });

  it("recreates a deleted topic, leaves a fine one alone, and probes without renaming", async () => {
    const id = -1001000003101;
    const tg = fakeTelegram({ roles: { [HANI]: "creator" } });
    await seedGroup(id, forum);
    await connectRepo(id, 801, "o/fix");
    tg.existing(950, id, "fix · activity");
    tg.existing(951, id, "fix · deploys");
    await seedRoute(id, 801, "activity", 950, { paused: 1, needsRepair: 1 });
    await seedRoute(id, 801, "deploys", 951);
    tg.remove(950);

    const { text, sent } = await command(id, "/repair", { isForum: true });
    expect(text).toMatch(/Checking/);
    expect(sent[0]).toMatchObject({ type: "telegram-repair", chatId: id, userId: HANI });
    await consume(sent);

    const probes = tg.calls.filter((c) => c.method === "editForumTopic").map((c) => c.body);
    expect(probes).toEqual([
      { chat_id: id, message_thread_id: 950 },
      { chat_id: id, message_thread_id: 951 },
    ]);
    expect(tg.calls.filter((c) => c.method === "createForumTopic").map((c) => c.body.name)).toEqual([
      "fix · activity",
    ]);
    expect(await routes(id, 801)).toEqual([
      { kind: "activity", thread_id: 1001, paused: 0, needs_repair: 0 },
      { kind: "deploys", thread_id: 951, paused: 0, needs_repair: 0 },
    ]);
    const out = String(tg.sent()[0]?.text);
    expect(out).toContain("GitNotify repair");
    expect(out).toContain("restored");
    expect(tg.methods().every((m) => ALLOWED.has(m))).toBe(true);
    expect(await audits("repair", String(id))).toBe(1);
  });

  it("says fine when every topic is there", async () => {
    const id = -1001000003102;
    const tg = fakeTelegram({ roles: { [HANI]: "creator" } });
    await seedGroup(id, forum);
    await connectRepo(id, 802, "o/ok");
    tg.existing(960, id, "ok · activity");
    tg.existing(961, id, "ok · deploys");
    await seedRoute(id, 802, "activity", 960);
    await seedRoute(id, 802, "deploys", 961);
    const { sent } = await command(id, "/repair", { isForum: true });
    await consume(sent);
    expect(tg.methods()).not.toContain("createForumTopic");
    expect(String(tg.sent()[0]?.text)).toMatch(/o\/ok: fine/);
  });

  it("moves group routes into new topics once GitNotify can manage topics", async () => {
    const id = -1001000003103;
    const tg = fakeTelegram({ roles: { [HANI]: "creator" } });
    await seedGroup(id, forum);
    await connectRepo(id, 803, "o/move");
    await seedRoute(id, 803, "activity", null);
    await seedRoute(id, 803, "deploys", null);
    const { sent } = await command(id, "/repair", { isForum: true });
    await consume(sent);
    expect(tg.calls.filter((c) => c.method === "createForumTopic").map((c) => c.body.name)).toEqual([
      "move · activity",
      "move · deploys",
    ]);
    expect((await routes(id, 803)).map((r) => r.thread_id)).toEqual([1001, 1002]);
  });

  it("sends cards to the group itself when topics were turned off", async () => {
    const id = -1001000003104;
    const tg = fakeTelegram({ roles: { [HANI]: "creator" } });
    await seedGroup(id, forum);
    await connectRepo(id, 804, "o/off");
    await seedRoute(id, 804, "activity", 970);
    await seedRoute(id, 804, "deploys", 971);
    // The command comes from a chat without is_forum, which T1's store records.
    const { sent } = await command(id, "/repair", { isForum: false });
    await consume(sent);
    expect(tg.methods()).not.toContain("createForumTopic");
    expect(tg.methods()).not.toContain("editForumTopic");
    expect((await routes(id, 804)).map((r) => r.thread_id)).toEqual([null, null]);
    expect(String(tg.sent()[0]?.text)).toMatch(/[Tt]opics are off/);
  });

  it("can't recreate a deleted topic without Manage Topics: falls back to the group and says so", async () => {
    const id = -1001000003105;
    const tg = fakeTelegram({ roles: { [HANI]: "creator" }, bot: { status: "member" } });
    await seedGroup(id, forum);
    await connectRepo(id, 805, "o/norights");
    await seedRoute(id, 805, "activity", 980);
    await seedRoute(id, 805, "deploys", 981);
    tg.existing(981, id, "norights · deploys");
    const { sent } = await command(id, "/repair", { isForum: true });
    await consume(sent);
    expect(tg.methods()).not.toContain("createForumTopic");
    expect((await routes(id, 805)).map((r) => r.thread_id)).toEqual([null, 981]);
    expect(String(tg.sent()[0]?.text)).toContain("Manage Topics");
  });

  it("says when nothing was set up yet", async () => {
    const id = -1001000003106;
    const tg = fakeTelegram({ roles: { [HANI]: "creator" } });
    await seedGroup(id, forum);
    const { sent } = await command(id, "/repair", { isForum: true });
    await consume(sent);
    expect(String(tg.sent()[0]?.text)).toContain("Nothing set up by /setup in this group yet.");
  });
});

describe("/status for admins", () => {
  it("keeps status and repair replies within 4096 characters at whole lines for 80 repositories", async () => {
    const id = -1001000003290;
    const tg = fakeTelegram({ roles: { [HANI]: "creator" } });
    await seedGroup(id, { is_forum: 0, bot_status: "administrator" });
    const names = Array.from(
      { length: 80 },
      (_, n) => `org/repo-${String(n).padStart(2, "0")}-${"long".repeat(12)}<&>`,
    );
    for (const [n, name] of names.entries()) {
      await connectRepo(id, 9800 + n, name);
      await seedRoute(id, 9800 + n, "activity", null);
      await seedRoute(id, 9800 + n, "deploys", null);
    }
    await command(id, "/digest team UTC 09:00");
    const { text } = await command(id, "/status");
    const { sent } = await command(id, "/repair");
    expect((await consume(sent)).retryMessages).toEqual([]);
    const repaired = String(tg.sent().at(-1)?.text);
    expect(text).toContain("<b>People linked:</b> 0 (you aren't linked: /link)");
    expect(text).toContain(
      "<b>Digests:</b> team digest in this group at 09:00 (UTC) · 0 personal · email off (/digest email)",
    );
    const escapedNames = names.map((name) => name.replace("<&>", "&lt;&amp;&gt;"));
    for (const [reply, prefix, suffix] of [
      [text, "• ", ": activity in this group · deploys in this group"],
      [repaired, "✅ ", ": fine"],
    ]) {
      expect(reply!.length).toBeLessThanOrEqual(4096);
      const rows = reply!.split("\n").filter((line) => line.startsWith(prefix!));
      expect(rows.length).toBeGreaterThan(0);
      expect(rows.length).toBeLessThan(80);
      expect(reply!.match(/<i>and \d+ more<\/i>/g)).toEqual([`<i>and ${80 - rows.length} more</i>`]);
      for (const row of rows) expect(escapedNames.map((name) => `${prefix}${name}${suffix}`)).toContain(row);
      expect(reply!.match(/<b>/g)?.length).toBe(reply!.match(/<\/b>/g)?.length);
      expect(reply!.match(/<i>/g)?.length).toBe(reply!.match(/<\/i>/g)?.length);
    }
  });

  it("lists routed repositories with where their cards go, problems, and connected ones not set up yet", async () => {
    const id = -1001000003201;
    fakeTelegram({ roles: { [HANI]: "administrator" } });
    await seedGroup(id, forum);
    await connectRepo(id, 901, "o/topics");
    await seedRoute(id, 901, "activity", 990);
    await seedRoute(id, 901, "deploys", 991);
    await connectRepo(id, 902, "o/<grouped>");
    await seedRoute(id, 902, "activity", null);
    await seedRoute(id, 902, "deploys", null, { paused: 1 });
    await connectRepo(id, 903, "o/broken");
    await seedRoute(id, 903, "activity", 992, { paused: 1, needsRepair: 1 });
    await seedRoute(id, 903, "deploys", 993);
    await connectRepo(id, 904, "o/waiting");
    const { text } = await command(id, "/status", { isForum: true });
    const lines = text.split("\n");
    expect(text).toContain("GitNotify status");
    expect(lines).toContain("• o/topics: activity in a topic · deploys in a topic");
    expect(lines).toContain(
      "• o/&lt;grouped&gt;: activity in this group · deploys in this group ⏸️ paused (GitHub access suspended)",
    );
    expect(lines).toContain("• o/broken: activity in a topic · deploys in a topic ⚠️ needs /repair");
    expect(text).toContain("Connected, not set up yet");
    expect(lines).toContain("• o/waiting");
    expect(text).not.toContain("Follows nothing yet");
  });

  it("says how to start when nothing is connected", async () => {
    const id = -1001000003202;
    fakeTelegram({ roles: { [HANI]: "creator" } });
    await seedGroup(id, forum);
    const { text } = await command(id, "/status", { isForum: true });
    expect(text).toContain("Follows nothing yet.");
    expect(text).toContain("/connect");
    expect(text).toContain("/setup");
    expect(text).not.toContain("coming soon");
  });
});

describe("GitHub access, upgrades and purge", () => {
  it("a suspended installation pauses Telegram routes, unsuspending resumes, removal deletes them", async () => {
    const id = -1001000003301;
    await seedGroup(id, forum);
    await connectRepo(id, 4252, "o/access", 4353);
    await seedRoute(id, 4252, "activity", 1);
    await seedRoute(id, 4252, "deploys", 2);
    await env.DB.prepare(
      "INSERT INTO repos (repo_id, full_name, installation_id, updated_at) VALUES (4252, 'o/access', 4353, 0) ON CONFLICT DO UPDATE SET installation_id = 4353",
    ).run();
    const installation = { id: 4353, account: { login: "o" } };
    await deliver("installation", { action: "suspend", installation });
    expect((await routes(id, 4252)).every((r) => r.paused === 1)).toBe(true);
    await deliver("installation", { action: "unsuspend", installation });
    expect((await routes(id, 4252)).every((r) => r.paused === 0)).toBe(true);
    await deliver("installation_repositories", {
      action: "removed",
      installation: { id: 4353 },
      repositories_removed: [{ id: 4252, full_name: "o/access" }],
    });
    expect(await routes(id, 4252)).toEqual([]);
    const left = await env.DB.prepare("SELECT count(*) n FROM telegram_group_repos WHERE chat_id = ?")
      .bind(id)
      .first<{ n: number }>();
    expect(left?.n).toBe(0);
  });

  it("unsuspending leaves a route that needs repair paused", async () => {
    const id = -1001000003302;
    await seedGroup(id, forum);
    await connectRepo(id, 4262, "o/held", 4363);
    await seedRoute(id, 4262, "activity", 1, { paused: 1, needsRepair: 1 });
    await seedRoute(id, 4262, "deploys", 2, { paused: 1 });
    await env.DB.prepare(
      "INSERT INTO repos (repo_id, full_name, installation_id, updated_at) VALUES (4262, 'o/held', 4363, 0) ON CONFLICT DO UPDATE SET installation_id = 4363",
    ).run();
    await deliver("installation", {
      action: "unsuspend",
      installation: { id: 4363, account: { login: "o" } },
    });
    expect((await routes(id, 4262)).map((r) => [r.kind, r.paused])).toEqual([
      ["activity", 1],
      ["deploys", 0],
    ]);
  });

  it("a group upgraded to a supergroup keeps its connected repositories and routes under the new id", async () => {
    const from = -3001;
    const to = -1001000003303;
    await seedGroup(from, { type: "group" });
    await connectRepo(from, 4272, "o/upgraded");
    await seedRoute(from, 4272, "activity", null);
    await seedRoute(from, 4272, "deploys", null);
    await tgPost(
      messageUpdate(chat(from, { type: "group" }), undefined, { extra: { migrate_to_chat_id: to } }),
    );
    expect((await routes(to, 4272)).map((r) => r.kind)).toEqual(["activity", "deploys"]);
    expect(await routes(from, 4272)).toEqual([]);
    const repos = await env.DB.prepare("SELECT chat_id FROM telegram_group_repos WHERE repo_id = 4272").all();
    expect(repos.results).toEqual([{ chat_id: to }]);
  });

  it("purging a removed group also deletes its repositories, routes and Telegram links", async () => {
    const id = -1001000003304;
    const keep = -1001000003305;
    await seedGroup(id, { status: "removed", bot_status: "left", removed_at: Date.now() - 31 * DAY });
    await seedGroup(keep, forum);
    for (const c of [id, keep]) {
      await connectRepo(c, 4282, "o/purge");
      await seedRoute(c, 4282, "activity", null);
    }
    const now = Date.now();
    await env.DB.batch([
      env.DB.prepare(
        "INSERT INTO link_sessions (nonce, platform, space_id, user_id, purpose, created_at, expires_at) VALUES (?, 'telegram', ?, ?, 'connect', ?, ?)",
      ).bind("p".repeat(43), String(id), String(HANI), now, now + 600_000),
      env.DB.prepare(
        "INSERT INTO link_sessions (nonce, platform, space_id, user_id, purpose, created_at, expires_at) VALUES (?, 'slack', ?, 'U1', 'connect', ?, ?)",
      ).bind("q".repeat(43), String(id), now, now + 600_000),
    ]);
    await purgeRemovedGroups(env.DB);
    expect(await routes(id, 4282)).toEqual([]);
    expect(await routes(keep, 4282)).toHaveLength(1);
    const repos = await env.DB.prepare("SELECT chat_id FROM telegram_group_repos WHERE repo_id = 4282").all();
    expect(repos.results).toEqual([{ chat_id: keep }]);
    const links = await env.DB.prepare("SELECT platform FROM link_sessions WHERE space_id = ?")
      .bind(String(id))
      .all();
    expect(links.results).toEqual([{ platform: "slack" }]);
  });
});
