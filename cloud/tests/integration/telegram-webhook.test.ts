import {
  createExecutionContext,
  createScheduledController,
  env,
  waitOnExecutionContext,
} from "cloudflare:test";
import { afterEach, beforeEach, describe, expect, it, type MockInstance, vi } from "vitest";
import worker from "../../src/index";
import { purgeRemovedGroups } from "../../src/telegram/health";
import { logged } from "./slack-helpers";
import {
  audits,
  BOT_USERNAME,
  botMember,
  chat,
  group,
  groupCount,
  HANI,
  memberUpdate,
  messageUpdate,
  replyOf,
  seedGroup,
  tgPost,
} from "./telegram-helpers";

const DAY = 24 * 60 * 60 * 1000;
let fetchSpy: MockInstance;

beforeEach(() => {
  // Replies ride on the webhook response. Since T2 the only call out is getChatMember, the admin check for /status
  // (and /connect, /setup, /repair), answered here as the group's creator.
  fetchSpy = vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
    const url = String(input instanceof Request ? input.url : input);
    if (url.endsWith("/getChatMember"))
      return Response.json({ ok: true, result: { status: "creator", user: { id: HANI, is_bot: false } } });
    throw new Error("the webhook must not fetch anything else");
  });
  vi.spyOn(env.RL_COMMANDS, "limit").mockResolvedValue({ success: true });
});
afterEach(() => {
  const urls = fetchSpy.mock.calls.map(([input]) => String(input instanceof Request ? input.url : input));
  expect(urls.every((u) => u.endsWith("/getChatMember"))).toBe(true);
  vi.restoreAllMocks();
});

describe("POST /telegram/webhook: the secret header", () => {
  it("refuses a missing, empty or wrong X-Telegram-Bot-Api-Secret-Token and records nothing", async () => {
    const c = chat(-1001000000001);
    const u = memberUpdate(c, botMember("left"), botMember("member"));
    expect((await tgPost(u, { secret: null })).status).toBe(401);
    expect((await tgPost(u, { secret: "" })).status).toBe(401);
    expect((await tgPost(u, { secret: "wrong-secret" })).status).toBe(401);
    expect(await groupCount(-1001000000001)).toBe(0);
  });

  it("answers 503 while TELEGRAM_WEBHOOK_SECRET isn't set, even with an empty header", async () => {
    const u = memberUpdate(chat(-1001000000002), botMember("left"), botMember("member"));
    expect((await tgPost(u, { secret: "", env: { ...env, TELEGRAM_WEBHOOK_SECRET: "" } })).status).toBe(503);
    expect(await groupCount(-1001000000002)).toBe(0);
  });

  it("refuses a body that isn't JSON once the secret matches", async () => {
    expect((await tgPost(null, { raw: "not json" })).status).toBe(400);
  });

  it("refuses a body over 64 KB", async () => {
    expect((await tgPost(null, { raw: `{"update_id":1,"pad":"${"x".repeat(70 * 1024)}"}` })).status).toBe(
      413,
    );
  });
});

describe("my_chat_member: the bot added, promoted, demoted and removed", () => {
  it("records a private supergroup the bot was added to, audits it, and says hello in the group", async () => {
    const id = -1001000000101;
    const c = chat(id, { title: "Hani test", isForum: true });
    const res = await tgPost(memberUpdate(c, botMember("left"), botMember("member"), { date: 1000 }));
    expect(res.status).toBe(200);
    expect(await group(id)).toMatchObject({
      chat_id: id,
      type: "supergroup",
      title: "Hani test",
      is_forum: 1,
      status: "active",
      bot_status: "member",
      can_manage_topics: 0,
      member_date: 1000,
      removed_at: null,
    });
    expect((await group(id))?.added_at).toBeTypeOf("number");
    expect(await audits("group.added", String(id))).toBe(1);
    const reply = await replyOf(res);
    expect(reply).toMatchObject({ method: "sendMessage", chat_id: id, parse_mode: "HTML" });
    expect(String(reply?.text)).toContain("/help");
  });

  it("does not send a second welcome for a repeated join update", async () => {
    const id = -1001000000112;
    const update = memberUpdate(chat(id), botMember("left"), botMember("member"), { date: 1000 });
    const first = await tgPost(update);
    expect(first.status).toBe(200);
    expect(String((await replyOf(first))?.text)).toContain("GitNotify is here.");

    const repeated = await tgPost(update);
    expect(repeated.status).toBe(200);
    expect(await replyOf(repeated)).toBeNull();
    expect(await groupCount(id)).toBe(1);
    expect(await audits("group.added", String(id))).toBe(1);
  });

  it("records a basic group as type group", async () => {
    const id = -4000000102;
    await tgPost(memberUpdate(chat(id, { type: "group" }), botMember("left"), botMember("member")));
    expect(await group(id)).toMatchObject({ type: "group", status: "active", is_forum: 0 });
  });

  it("records a promotion to admin with Manage Topics, and a demotion back, without a message", async () => {
    const id = -1001000000103;
    const c = chat(id, { isForum: true });
    await tgPost(memberUpdate(c, botMember("left"), botMember("member"), { date: 1000 }));
    const up = await tgPost(
      memberUpdate(c, botMember("member"), botMember("administrator", { canManageTopics: true }), {
        date: 1001,
      }),
    );
    expect(up.status).toBe(200);
    expect(await replyOf(up)).toBeNull();
    expect(await group(id)).toMatchObject({
      bot_status: "administrator",
      can_manage_topics: 1,
      member_date: 1001,
    });

    const down = await tgPost(
      memberUpdate(c, botMember("administrator", { canManageTopics: true }), botMember("member"), {
        date: 1002,
      }),
    );
    expect(await replyOf(down)).toBeNull();
    expect(await group(id)).toMatchObject({ bot_status: "member", can_manage_topics: 0, status: "active" });
  });

  it("records the bot added straight in as an admin, and says hello", async () => {
    const id = -1001000000104;
    const res = await tgPost(
      memberUpdate(chat(id), botMember("left"), botMember("administrator", { canManageTopics: true })),
    );
    expect(await group(id)).toMatchObject({
      status: "active",
      bot_status: "administrator",
      can_manage_topics: 1,
    });
    expect((await replyOf(res))?.method).toBe("sendMessage");
  });

  it.each(["left", "kicked"] as const)("marks the group removed when the bot is %s, once", async (how) => {
    const id = how === "left" ? -1001000000105 : -1001000000106;
    const c = chat(id);
    await tgPost(memberUpdate(c, botMember("left"), botMember("member"), { date: 1000 }));
    const res = await tgPost(memberUpdate(c, botMember("member"), botMember(how), { date: 1001 }));
    expect(res.status).toBe(200);
    expect(await replyOf(res)).toBeNull();
    const row = await group(id);
    expect(row).toMatchObject({ status: "removed", bot_status: how });
    expect(row?.removed_at).toBeTypeOf("number");
    // A retry of the same update changes nothing more.
    await tgPost(memberUpdate(c, botMember("member"), botMember(how), { date: 1001 }));
    expect(await audits("group.removed", String(id))).toBe(1);
  });

  it("brings a removed group back when the bot is added again", async () => {
    const id = -1001000000107;
    const c = chat(id);
    await tgPost(memberUpdate(c, botMember("left"), botMember("member"), { date: 1000 }));
    await tgPost(memberUpdate(c, botMember("member"), botMember("left"), { date: 1001 }));
    await tgPost(memberUpdate(c, botMember("left"), botMember("member"), { date: 1002 }));
    expect(await group(id)).toMatchObject({ status: "active", removed_at: null, bot_status: "member" });
    expect(await groupCount(id)).toBe(1);
  });

  it("never lets an older update move a group back (out-of-order delivery)", async () => {
    const id = -1001000000108;
    const c = chat(id);
    await tgPost(memberUpdate(c, botMember("left"), botMember("member"), { date: 1000 }));
    await tgPost(
      memberUpdate(c, botMember("member"), botMember("administrator", { canManageTopics: true }), {
        date: 1005,
      }),
    );
    // A demotion and a removal from before the promotion arrive late.
    await tgPost(memberUpdate(c, botMember("administrator"), botMember("member"), { date: 1003 }));
    await tgPost(memberUpdate(c, botMember("member"), botMember("left"), { date: 1004 }));
    expect(await group(id)).toMatchObject({
      status: "active",
      bot_status: "administrator",
      can_manage_topics: 1,
      member_date: 1005,
    });
  });

  it("refuses a public group: a short message, and nothing recorded", async () => {
    const id = -1001000000109;
    const res = await tgPost(
      memberUpdate(chat(id, { username: "some_public_group" }), botMember("left"), botMember("member")),
    );
    expect(res.status).toBe(200);
    const reply = await replyOf(res);
    expect(reply).toMatchObject({ method: "sendMessage", chat_id: id });
    expect(String(reply?.text)).toContain("only works in private groups");
    expect(await groupCount(id)).toBe(0);
  });

  it("pauses a recorded group that turned public", async () => {
    const id = -1001000000110;
    await seedGroup(id, { member_date: 1000 });
    await tgPost(
      memberUpdate(
        chat(id, { username: "now_public" }),
        botMember("member"),
        botMember("administrator", { canManageTopics: true }),
        { date: 1001 },
      ),
    );
    const row = await group(id);
    expect(row?.status).toBe("public");
    expect(row?.removed_at).toBeTypeOf("number");
    expect(row?.member_date).toBe(1001);
  });

  it("ignores private chats and channels", async () => {
    const dm = await tgPost(
      memberUpdate(chat(HANI, { type: "private" }), botMember("member"), botMember("kicked")),
    );
    const channel = await tgPost(
      memberUpdate(chat(-1001000000111, { type: "channel" }), botMember("left"), botMember("administrator")),
    );
    expect(dm.status).toBe(200);
    expect(channel.status).toBe(200);
    expect(await replyOf(channel)).toBeNull();
    expect(await groupCount(HANI)).toBe(0);
    expect(await groupCount(-1001000000111)).toBe(0);
  });
});

describe("group to supergroup upgrades", () => {
  it("moves the group's row to the new id on migrate_to_chat_id, once", async () => {
    const old = -4000000201;
    const neu = -1001000000201;
    await seedGroup(old, { type: "group", title: "Before", bot_status: "member", member_date: 1000 });
    const res = await tgPost(
      messageUpdate(chat(old, { type: "group" }), undefined, { extra: { migrate_to_chat_id: neu } }),
    );
    expect(res.status).toBe(200);
    expect(await replyOf(res)).toBeNull();
    expect(await groupCount(old)).toBe(0);
    expect(await group(neu)).toMatchObject({
      chat_id: neu,
      type: "supergroup",
      status: "active",
      title: "Before",
      migrated_from: old,
    });
    // Telegram also tells the new supergroup: the second message changes nothing.
    await tgPost(messageUpdate(chat(neu), undefined, { extra: { migrate_from_chat_id: old } }));
    expect(await groupCount(neu)).toBe(1);
    expect(await groupCount(old)).toBe(0);
    expect(await audits("group.migrated", `${old}->${neu}`)).toBe(1);
  });

  it("works when migrate_from_chat_id arrives first", async () => {
    const old = -4000000202;
    const neu = -1001000000202;
    await seedGroup(old, { type: "group" });
    await tgPost(messageUpdate(chat(neu), undefined, { extra: { migrate_from_chat_id: old } }));
    await tgPost(
      messageUpdate(chat(old, { type: "group" }), undefined, { extra: { migrate_to_chat_id: neu } }),
    );
    expect(await groupCount(old)).toBe(0);
    expect(await group(neu)).toMatchObject({ type: "supergroup", migrated_from: old });
    expect(await audits("group.migrated", `${old}->${neu}`)).toBe(1);
  });

  it("keeps the new supergroup's own row when it was recorded before the upgrade message", async () => {
    const old = -4000000203;
    const neu = -1001000000203;
    await seedGroup(old, { type: "group", bot_status: "member" });
    await seedGroup(neu, { bot_status: "administrator", can_manage_topics: 1, member_date: 2000 });
    await tgPost(
      messageUpdate(chat(old, { type: "group" }), undefined, { extra: { migrate_to_chat_id: neu } }),
    );
    expect(await groupCount(old)).toBe(0);
    expect(await group(neu)).toMatchObject({
      bot_status: "administrator",
      can_manage_topics: 1,
      member_date: 2000,
      migrated_from: old,
    });
  });

  it("ignores an upgrade of a group GitNotify never recorded", async () => {
    const res = await tgPost(
      messageUpdate(chat(-4000000204, { type: "group" }), undefined, {
        extra: { migrate_to_chat_id: -1001000000204 },
      }),
    );
    expect(res.status).toBe(200);
    expect(await groupCount(-1001000000204)).toBe(0);
  });
});

describe("commands", () => {
  it("/help answers in the group with every command, none marked coming soon", async () => {
    const id = -1001000000301;
    await seedGroup(id);
    const u = messageUpdate(chat(id), "/help");
    const res = await tgPost(u);
    expect(res.status).toBe(200);
    const reply = await replyOf(res);
    expect(reply).toMatchObject({
      method: "sendMessage",
      chat_id: id,
      parse_mode: "HTML",
      link_preview_options: { is_disabled: true },
      reply_parameters: { message_id: u.message.message_id, allow_sending_without_reply: true },
    });
    expect(reply).not.toHaveProperty("message_thread_id");
    const text = String(reply?.text);
    for (const c of [
      "/connect",
      "/setup",
      "/status",
      "/repair",
      "/link",
      "/notify",
      "/digest",
      "/forget_me",
      "/help",
    ])
      expect(text).toContain(c);
    expect(text).not.toContain("coming soon");
    expect(text).toContain("never reads");
  });

  it("answers in the same forum topic, and takes the bot's own @name and /start", async () => {
    const id = -1001000000302;
    await seedGroup(id, { is_forum: 1 });
    const res = await tgPost(
      messageUpdate(chat(id, { isForum: true }), `/help@${BOT_USERNAME}`, { thread: 42 }),
    );
    expect(await replyOf(res)).toMatchObject({ method: "sendMessage", message_thread_id: 42 });
    const start = await replyOf(await tgPost(messageUpdate(chat(id, { isForum: true }), "/start")));
    expect(String(start?.text)).toContain("/status");
  });

  it("/status shows the group (escaped), GitNotify's role, and that it follows nothing yet", async () => {
    const id = -1001000000303;
    const title = "<b>Ops</b> & @alice";
    await seedGroup(id, { title, is_forum: 1, bot_status: "administrator", can_manage_topics: 1 });
    const reply = await replyOf(await tgPost(messageUpdate(chat(id, { title, isForum: true }), "/status")));
    const text = String(reply?.text);
    expect(text).toContain("GitNotify status");
    expect(text).toContain("&lt;b&gt;Ops&lt;/b&gt; &amp; @⁠alice");
    expect(text).not.toContain("<b>Ops</b>");
    expect(text).toContain("can manage topics");
    expect(text).toContain("Follows nothing yet");
  });

  it("/status says when GitNotify isn't an admin, and when topics are off", async () => {
    const a = -1001000000304;
    await seedGroup(a, { is_forum: 1, bot_status: "member" });
    expect(
      String((await replyOf(await tgPost(messageUpdate(chat(a, { isForum: true }), "/status"))))?.text),
    ).toContain("isn't an admin");
    const b = -1001000000305;
    await seedGroup(b, { is_forum: 0, bot_status: "administrator" });
    expect(String((await replyOf(await tgPost(messageUpdate(chat(b), "/status"))))?.text)).toContain(
      "Topics are off",
    );
  });

  it("/status explains when GitNotify has not reported its role yet", async () => {
    const id = -1001000000314;
    await seedGroup(id, { is_forum: 1, bot_status: "unknown" });
    const res = await tgPost(messageUpdate(chat(id, { isForum: true }), "/status"));
    expect(res.status).toBe(200);
    const text = String((await replyOf(res))?.text);
    expect(text.split("\n")).toContain(
      "GitNotify hasn't reported its role here yet. Make it an admin with Manage Topics so /setup can make a topic per repository.",
    );
  });

  it("an unknown command addressed to GitNotify gets help, an unaddressed one or another bot's gets nothing", async () => {
    const id = -1001000000307;
    await seedGroup(id);
    const mine = String(
      (await replyOf(await tgPost(messageUpdate(chat(id), `/nope@${BOT_USERNAME}`))))?.text,
    );
    expect(mine).toContain("isn't a GitNotify command");
    expect(mine).toContain("/status");
    expect(mine).not.toContain("nope");
    const bare = await tgPost(messageUpdate(chat(id), "/nope"));
    expect(bare.status).toBe(200);
    expect(await replyOf(bare)).toBeNull();
    const other = await tgPost(messageUpdate(chat(id), "/help@otherbot"));
    expect(other.status).toBe(200);
    expect(await replyOf(other)).toBeNull();
  });

  it("a command in a public group gets the refusal, pauses a recorded group, and records nothing new", async () => {
    const fresh = -1001000000308;
    const reply = await replyOf(await tgPost(messageUpdate(chat(fresh, { username: "pub_one" }), "/help")));
    expect(String(reply?.text)).toContain("only works in private groups");
    expect(await groupCount(fresh)).toBe(0);

    const known = -1001000000309;
    await seedGroup(known);
    await tgPost(messageUpdate(chat(known, { username: "pub_two" }), "/status"));
    expect((await group(known))?.status).toBe("public");
  });

  it("a public command in the same second as the last update refuses and pauses the group", async () => {
    const id = -1001000000315;
    await seedGroup(id, { member_date: 1000 });
    const res = await tgPost(messageUpdate(chat(id, { username: "now_public" }), "/status", { date: 1000 }));
    expect(res.status).toBe(200);
    expect(String((await replyOf(res))?.text)).toContain("only works in private groups");
    const row = await group(id);
    expect(row).toMatchObject({ status: "public", member_date: 1000 });
    expect(row?.removed_at).toBeTypeOf("number");
  });

  it("an older command on an active group gets no answer and writes nothing", async () => {
    const id = -1001000000316;
    await seedGroup(id, { title: "Current title", member_date: 1000, updated_at: 100 });
    const before = await group(id);
    const res = await tgPost(
      messageUpdate(chat(id, { title: "Stale title", isForum: true }), "/help", { date: 999 }),
    );
    expect(res.status).toBe(200);
    expect(await replyOf(res)).toBeNull();
    expect(await group(id)).toEqual(before);
    expect(await audits("group.added", String(id))).toBe(0);
  });

  it("a command from a private group the bot was already in records it (role unknown) and answers", async () => {
    const id = -1001000000310;
    const res = await tgPost(messageUpdate(chat(id, { title: "Old group" }), "/status", { date: 3000 }));
    expect(await group(id)).toMatchObject({
      status: "active",
      bot_status: "unknown",
      title: "Old group",
      member_date: 3000,
    });
    expect(String((await replyOf(res))?.text)).toContain("GitNotify status");
  });

  it("a command newer than a removal brings the group back, an older one doesn't and gets no answer", async () => {
    const back = -1001000000311;
    await seedGroup(back, {
      status: "removed",
      bot_status: "left",
      member_date: 1000,
      removed_at: Date.now(),
    });
    await tgPost(messageUpdate(chat(back), "/help", { date: 1001 }));
    expect(await group(back)).toMatchObject({ status: "active", removed_at: null });

    const stale = -1001000000312;
    await seedGroup(stale, {
      status: "removed",
      bot_status: "left",
      member_date: 1000,
      removed_at: Date.now(),
    });
    const res = await tgPost(messageUpdate(chat(stale), "/help", { date: 999 }));
    expect(res.status).toBe(200);
    expect(await replyOf(res)).toBeNull();
    expect((await group(stale))?.status).toBe("removed");
  });

  it("in a private chat /start and /help answer help, and nothing is recorded", async () => {
    for (const c of ["/start", "/help"]) {
      const reply = await replyOf(await tgPost(messageUpdate(chat(HANI, { type: "private" }), c)));
      expect(reply).toMatchObject({ method: "sendMessage", chat_id: HANI });
      expect(String(reply?.text)).toContain("/status");
    }
    expect(await groupCount(HANI)).toBe(0);
  });

  it("stays quiet when the group's command rate limit is spent", async () => {
    const id = -1001000000313;
    await seedGroup(id);
    vi.mocked(env.RL_COMMANDS.limit).mockResolvedValue({ success: false });
    const res = await tgPost(messageUpdate(chat(id), "/help"));
    expect(res.status).toBe(200);
    expect(await replyOf(res)).toBeNull();
    expect(env.RL_COMMANDS.limit).toHaveBeenCalledWith({ key: `telegram:cmd:${id}` });
  });
});

describe("everything else is dropped unread", () => {
  it("a plain message: 200, no reply, nothing recorded, nothing of it logged", async () => {
    const spies = [vi.spyOn(console, "log"), vi.spyOn(console, "warn"), vi.spyOn(console, "error")];
    const id = -1001000000401;
    const res = await tgPost(
      messageUpdate(chat(id, { title: "Secret Project Title" }), "our launch code is 4471"),
    );
    expect(res.status).toBe(200);
    expect(await replyOf(res)).toBeNull();
    expect(await groupCount(id)).toBe(0);
    const out = logged(spies);
    expect(out).not.toContain("launch code");
    expect(out).not.toContain("Secret Project Title");
  });

  it("edited messages and unknown update kinds: 200, no reply", async () => {
    for (const u of [
      { update_id: 9002, edited_message: messageUpdate(chat(-1001000000402), "/help").message },
      { update_id: 9003, poll: { id: "p" } },
    ]) {
      const res = await tgPost(u);
      expect(res.status).toBe(200);
      expect(await replyOf(res)).toBeNull();
    }
    expect(await groupCount(-1001000000402)).toBe(0);
  });

  it("logs ids and outcomes only: no text, titles, usernames or the secret", async () => {
    const spies = [vi.spyOn(console, "log"), vi.spyOn(console, "warn"), vi.spyOn(console, "error")];
    const id = -1001000000403;
    await tgPost(
      memberUpdate(chat(id, { title: "Hidden Title 77" }), botMember("left"), botMember("member")),
    );
    await tgPost(messageUpdate(chat(id, { title: "Hidden Title 77" }), "/status extra-arg-zz"));
    await tgPost(messageUpdate(chat(-1001000000404, { username: "pub_name_qq" }), "/help"));
    await tgPost(messageUpdate(chat(id), "/help"), { secret: "wrong-secret-yy" });
    const out = logged(spies);
    for (const s of [
      "Hidden Title 77",
      "extra-arg-zz",
      "pub_name_qq",
      "wrong-secret-yy",
      "test-telegram-webhook-secret",
    ])
      expect(out).not.toContain(s);
    expect(out).toContain(String(id));
  });
});

describe("purgeRemovedGroups", () => {
  it("deletes removed and public groups after 30 days, keeps the rest, and audits each", async () => {
    const t = Date.now();
    await seedGroup(-1001000000501, { status: "removed", removed_at: t - 31 * DAY });
    await seedGroup(-1001000000502, { status: "public", removed_at: t - 31 * DAY });
    await seedGroup(-1001000000503, { status: "removed", removed_at: t - 29 * DAY });
    await seedGroup(-1001000000504, { status: "active" });
    expect(await purgeRemovedGroups(env.DB, t)).toBeGreaterThanOrEqual(2);
    expect(await groupCount(-1001000000501)).toBe(0);
    expect(await groupCount(-1001000000502)).toBe(0);
    expect(await groupCount(-1001000000503)).toBe(1);
    expect(await groupCount(-1001000000504)).toBe(1);
    expect(await audits("group.deleted", "-1001000000501")).toBe(1);
  });

  it("runs on the daily trigger", async () => {
    await seedGroup(-1001000000505, { status: "removed", removed_at: Date.now() - 40 * DAY });
    const ctx = createExecutionContext();
    await worker.scheduled(
      createScheduledController({ scheduledTime: Date.now(), cron: "17 3 * * *" }),
      env,
      ctx,
    );
    await waitOnExecutionContext(ctx);
    expect(await groupCount(-1001000000505)).toBe(0);
  });
});
