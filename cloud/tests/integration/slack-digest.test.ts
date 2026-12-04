import {
  createExecutionContext,
  createScheduledController,
  env,
  waitOnExecutionContext,
} from "cloudflare:test";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { applyPrFact } from "../../src/core/pr";
import { nextOccurrence } from "../../src/core/schedule";
import { trackRepo } from "../../src/core/store";
import worker from "../../src/index";
import type { Job } from "../../src/queue";
import { seal } from "../../src/shared/crypto";
import { deliverSlackDigest, queueDueSlackDigests, type SlackDigestJob } from "../../src/slack/digest";
import { purgeRemovedWorkspaces } from "../../src/slack/health";
import { forgetSlackPerson } from "../../src/slack/people";
import { consume, fakeQueue, json } from "./helpers";
import { BOT_TOKEN, logged, seedWorkspace, slackPost } from "./slack-helpers";

/**
 * Contract S6 of #6: digests in Slack, as Discord's (#3, tests/integration/digest.test.ts and email.test.ts): the
 * `/gitnotify digest` subcommand, the 15-minute schedule (compare-and-swap, one send per slot), delivery to the team's
 * private channel, by DM or by email (built in or the workspace's relay), and the people lifecycle.
 */

const TD1 = "TDIG00001"; // follows REPO (and REPO3, paused)
const TD2 = "TDIG00002"; // follows REPO2 only
const TD5 = "TDIG00005"; // email delivery
const TD6 = "TDIG00006"; // removed, purged
const ADMIN = "U0ADMIN01"; // installed GitNotify in TD1
const BOSS = "U0BOSS002"; // a workspace admin, not linked
const HANI = "U0HANI001"; // linked as h1n054ur
const ARSH = "U0ARSH001"; // linked as Arsh1a
const NOBODY = "U0NOBODY1"; // a member, not linked
const REPO = 7101;
const REPO2 = 7102;
const REPO3 = 7103;
const H = 60 * 60 * 1000;
const DAY = 24 * H;
const NOW = Date.UTC(2026, 8, 24, 4, 0);
const RELAY = "https://relay.example.com";
const TITLE = "Add *billing* <!channel>";

afterEach(() => vi.restoreAllMocks());

type SlackCall = { method: string; token: string | null; args: Record<string, string> };
type RelayCall = { url: string; headers: Headers; body: Record<string, unknown>; raw: string };

/** Slack's Web API (private channels it made, DMs, posts), a relay and Discord, behind one fetch spy. */
function stub(slack: (c: SlackCall) => Response | undefined = () => undefined, relayStatus = 202) {
  const calls: SlackCall[] = [];
  const relay: RelayCall[] = [];
  const discord: string[] = [];
  let next = 500;
  let ts = 0;
  vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
    const url = String(input instanceof Request ? input.url : input);
    if (url.startsWith("https://slack.com/api/")) {
      const call = {
        method: url.slice("https://slack.com/api/".length),
        token: new Headers(init?.headers).get("authorization"),
        args: Object.fromEntries(new URLSearchParams(String(init?.body ?? ""))),
      };
      calls.push(call);
      const custom = slack(call);
      if (custom) return custom;
      const a = call.args;
      if (call.method === "users.info")
        return a.user === BOSS
          ? json(200, { ok: true, user: { id: a.user, is_admin: true } })
          : json(200, { ok: true, user: { id: a.user, is_admin: false } });
      if (call.method === "conversations.create") {
        const id = `C${next++}`;
        channels.set(id, { name: a.name!, private: a.is_private === "true" });
        return json(200, { ok: true, channel: { id, name: a.name, is_private: a.is_private === "true" } });
      }
      if (call.method === "conversations.info") {
        const ch = channels.get(a.channel ?? "");
        if (!ch || ch.gone) return json(200, { ok: false, error: "channel_not_found" });
        return json(200, {
          ok: true,
          channel: { id: a.channel, name: ch.name, is_private: ch.private, is_archived: false },
        });
      }
      if (call.method === "conversations.invite") {
        const ch = channels.get(a.channel ?? "");
        return !ch || ch.gone
          ? json(200, { ok: false, error: "channel_not_found" })
          : json(200, { ok: true, channel: { id: a.channel } });
      }
      if (call.method === "conversations.setPurpose") return json(200, { ok: true });
      if (call.method === "conversations.open")
        return json(200, { ok: true, channel: { id: `D${a.users?.slice(1)}` } });
      if (call.method === "chat.postMessage")
        return json(200, { ok: true, channel: a.channel, ts: `1700000000.${String(++ts).padStart(6, "0")}` });
      return json(200, { ok: false, error: "unknown_method" });
    }
    if (url.startsWith(RELAY)) {
      const raw = String(init?.body ?? "");
      relay.push({ url, headers: new Headers(init?.headers), body: JSON.parse(raw), raw });
      return json(relayStatus, relayStatus === 202 ? { sent: true } : { error: "nope" });
    }
    if (url.startsWith("https://discord.com/")) {
      discord.push(url);
      return json(200, { id: "m1" });
    }
    return json(404, {});
  });
  const posts = () => calls.filter((c) => c.method === "chat.postMessage");
  return { calls, relay, discord, posts, methods: () => calls.map((c) => c.method) };
}
/** Channels the fake workspace holds, by id (shared by the tests in this file, like the D1 rows). */
const channels = new Map<string, { name: string; private: boolean; gone?: boolean }>();

/** The text of a posted card: every block's mrkdwn, in order. */
function cardText(args: Record<string, string>): string {
  const attachments = JSON.parse(args.attachments ?? "[]") as {
    blocks: { text?: { text: string }; elements?: { text?: string }[] }[];
  }[];
  return attachments
    .flatMap((a) => a.blocks)
    .flatMap((b) => [b.text?.text ?? "", ...(b.elements ?? []).map((e) => e.text ?? "")])
    .join("\n");
}

async function command(
  text: string,
  user: string,
  opts: { team?: string; env?: Partial<Env>; rateLimit?: boolean } = {},
): Promise<{ text: string; raw: string; attachments?: unknown[]; sent: Job[] }> {
  if (!opts.rateLimit) vi.spyOn(env.RL_COMMANDS, "limit").mockResolvedValue({ success: true });
  const q = fakeQueue();
  const team = opts.team ?? TD1;
  const body = new URLSearchParams({
    team_id: team,
    user_id: user,
    command: "/gitnotify",
    text,
    response_url: `https://hooks.slack.com/commands/${team}/1/abc`,
    trigger_id: "1.2.abc",
  }).toString();
  const res = await slackPost("/slack/commands", body, {
    env: { ...env, NOTIFY: q.queue, ...opts.env } as Env,
  });
  expect(res.status).toBe(200);
  const out = (await res.json()) as { response_type?: string; text?: string; attachments?: unknown[] };
  expect(out.response_type).toBe("ephemeral");
  return {
    text: out.text ?? "",
    raw: JSON.stringify(out),
    ...(out.attachments ? { attachments: out.attachments } : {}),
    sent: q.sent,
  };
}

async function follow(team: string, repoId: number, opts: { paused?: boolean } = {}) {
  for (const kind of ["activity", "deploys"])
    await env.DB.prepare(
      `INSERT INTO slack_routes (team_id, repo_id, kind, channel_id, paused, needs_repair, created_at)
       VALUES (?, ?, ?, ?, ?, 0, ?) ON CONFLICT (team_id, repo_id, kind) DO NOTHING`,
    )
      .bind(team, repoId, kind, `C${team}${repoId}${kind[0]}`, opts.paused ? 1 : 0, NOW)
      .run();
}

async function person(team: string, user: string, login: string) {
  await env.DB.prepare(
    `INSERT INTO slack_people (team_id, slack_user_id, github_login, github_user_id, notify, created_at)
     VALUES (?, ?, ?, NULL, 'mention', ?) ON CONFLICT (team_id, slack_user_id) DO NOTHING`,
  )
    .bind(team, user, login, NOW)
    .run();
}

async function pr(repoId: number, fullName: string, number: number, title: string) {
  const state = applyPrFact(undefined, {
    kind: "pr",
    id: `sd${repoId}-${number}`,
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
  team: string,
  row: {
    kind: "team" | "person";
    user?: string;
    channel?: string;
    via: string;
    tz?: string;
    times?: string[];
    nextAt: number | null;
  },
): Promise<number> {
  const r = await env.DB.prepare(
    `INSERT INTO slack_digests (team_id, kind, slack_user_id, channel_id, via, tz, times, next_at, created_at, updated_at)
     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
     ON CONFLICT (team_id, kind, slack_user_id) DO UPDATE SET channel_id = excluded.channel_id, via = excluded.via,
       tz = excluded.tz, times = excluded.times, next_at = excluded.next_at, last_sent_at = NULL
     RETURNING id`,
  )
    .bind(
      team,
      row.kind,
      row.user ?? "",
      row.channel ?? null,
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

const digestRow = (id: number) =>
  env.DB.prepare("SELECT * FROM slack_digests WHERE id = ?").bind(id).first<{
    next_at: number | null;
    last_sent_at: number | null;
    via: string;
    channel_id: string | null;
    tz: string;
    times: string;
    updated_at: number;
  }>();
const claims = (target: string) =>
  env.DB.prepare("SELECT delivery_id FROM sends WHERE target = ?")
    .bind(target)
    .all<{ delivery_id: string }>();
const job = (id: number, slot = NOW): SlackDigestJob => ({
  type: "slack-digest",
  id,
  slot,
  deliveryId: `slack-digest:${id}:${slot}`,
  event: "digest",
  repo: "-",
});

beforeAll(async () => {
  await trackRepo(env.DB, { repoId: REPO, fullName: "o/sdigest" });
  await trackRepo(env.DB, { repoId: REPO2, fullName: "o/other" });
  await trackRepo(env.DB, { repoId: REPO3, fullName: "o/paused" });
  await seedWorkspace(TD1, { installedBy: ADMIN });
  await seedWorkspace(TD2, { installedBy: ADMIN });
  await seedWorkspace(TD5, { installedBy: ADMIN });
  await follow(TD1, REPO);
  await follow(TD1, REPO3, { paused: true });
  await follow(TD2, REPO2);
  await follow(TD5, REPO);
  await pr(REPO, "o/sdigest", 12, TITLE);
  await pr(REPO2, "o/other", 5, "Other team PR");
  await pr(REPO3, "o/paused", 6, "Paused PR");
  await env.DB.prepare(
    `INSERT INTO incidents (key, repo_id, repo, kind, scope, status, owner, first_run, last_run, failures, opened_at, updated_at)
     VALUES (?, ?, 'o/sdigest', 'ci', 'main', 'open', 'Arsh1a', 'run:1:1:1', 'run:1:2:1', 2, ?, ?)`,
  )
    .bind(`${REPO}:ci:main`, REPO, NOW - 5 * H, NOW)
    .run();
  for (const team of [TD1, TD2, TD5]) {
    await person(team, HANI, "h1n054ur");
    await person(team, ARSH, "Arsh1a");
  }
});

describe("/gitnotify digest", () => {
  it("rate limits digest team and digest email with the real command limiter", async () => {
    stub();
    expect(vi.isMockFunction(env.RL_COMMANDS.limit)).toBe(false);
    for (const sub of ["team", "email"]) {
      const user = sub === "team" ? "U0RATET01" : "U0RATEE01";
      for (let i = 0; i < 5; i++)
        expect((await command(`digest ${sub}`, user, { rateLimit: true })).text).toContain(
          "workspace admin or owner",
        );
      expect((await command(`digest ${sub}`, user, { rateLimit: true })).text).toBe(
        "Slow down a little. Try again in a minute.",
      );
    }
  });

  it("is live: help marks nothing as coming soon, and `digest` alone explains its subcommands", async () => {
    stub();
    const help = (await command("help", NOBODY)).text;
    expect(help).toContain("/gitnotify digest");
    expect(help).not.toMatch(/coming soon/i);
    for (const typed of ["digest", "digest weekly <!channel> stuff"]) {
      const out = await command(typed, NOBODY);
      for (const sub of ["team", "me", "email", "off", "preview"])
        expect(out.text).toContain(`/gitnotify digest ${sub}`);
      expect(out.text).not.toMatch(/isn't available in Slack yet/);
      expect(out.raw).not.toContain("<!channel>");
      expect(out.raw).not.toContain("stuff");
    }
  });

  it("team needs a workspace admin, a real time zone and real times, before any Slack call", async () => {
    const s = stub();
    expect((await command("digest team UTC", HANI)).text).toContain(
      "needs a Slack workspace admin or owner, or the person who installed GitNotify",
    );
    expect((await command("digest team Mars/Base", ADMIN)).text).toContain("isn't a time zone");
    expect((await command("digest team", ADMIN)).text).toContain("isn't a time zone");
    expect((await command("digest team UTC 9am", ADMIN)).text).toContain("Times look like");
    expect(s.methods().filter((m) => m.startsWith("conversations."))).toEqual([]);
    expect(
      await env.DB.prepare("SELECT 1 FROM slack_digests WHERE team_id = ? AND kind = 'team'")
        .bind(TD1)
        .first(),
    ).toBeNull();
  });

  it("team makes GitNotify's own private channel, invites the admin, says when it's next, and reuses it", async () => {
    const s = stub();
    const out = await command("digest team asia/tashkent 21:00 9:00", ADMIN);
    const create = s.calls.filter((c) => c.method === "conversations.create");
    expect(create).toHaveLength(1);
    expect(create[0]!.args).toMatchObject({ name: "gn-digest", is_private: "true" });
    expect(create[0]!.token).toBe(`Bearer ${BOT_TOKEN}`);
    const channel = [...channels.entries()].find(([, c]) => c.name === "gn-digest")![0];
    expect(s.calls.find((c) => c.method === "conversations.invite")?.args).toMatchObject({
      channel,
      users: ADMIN,
    });
    expect(out.text).toContain("Team digest on");
    expect(out.text).toContain(`<#${channel}>`);
    expect(out.text).toContain("09:00 and 21:00 (Asia/Tashkent)");
    expect(out.text).toContain("<!date^");
    expect(out.text).toContain("Skipped when there's nothing to say");
    const row = await env.DB.prepare("SELECT * FROM slack_digests WHERE team_id = ? AND kind = 'team'")
      .bind(TD1)
      .first<{
        id: number;
        channel_id: string;
        via: string;
        tz: string;
        times: string;
        next_at: number;
        updated_at: number;
        slack_user_id: string;
      }>();
    expect(row).toMatchObject({
      channel_id: channel,
      via: "channel",
      tz: "Asia/Tashkent",
      times: '["09:00","21:00"]',
      slack_user_id: "",
    });
    expect(row!.next_at).toBe(nextOccurrence(row!.updated_at, "Asia/Tashkent", ["09:00", "21:00"]));

    // Again: the channel is still private and there, so it's reused.
    await command("digest team UTC", ADMIN);
    expect(s.calls.filter((c) => c.method === "conversations.create")).toHaveLength(1);
    expect(
      (await env.DB.prepare("SELECT count(*) n FROM slack_digests WHERE team_id = ? AND kind = 'team'")
        .bind(TD1)
        .first<{ n: number }>())!.n,
    ).toBe(1);

    // Deleted in Slack: a new private one is made.
    channels.get(channel)!.gone = true;
    const again = await command("digest team UTC", ADMIN);
    const creates = s.calls.filter((c) => c.method === "conversations.create");
    expect(creates).toHaveLength(2);
    expect(creates[1]!.args.is_private).toBe("true");
    const fresh = (await env.DB.prepare(
      "SELECT channel_id FROM slack_digests WHERE team_id = ? AND kind = 'team'",
    )
      .bind(TD1)
      .first<{ channel_id: string }>())!.channel_id;
    expect(fresh).not.toBe(channel);
    expect(again.text).toContain(`<#${fresh}>`);
  });

  it("team reuses its created channel when the first admin invite is throttled", async () => {
    const team = "TDIGRETRY";
    await seedWorkspace(team, { installedBy: ADMIN });
    const names = new Set<string>();
    let invites = 0;
    const s = stub((call) => {
      if (call.method === "conversations.create") {
        const name = call.args.name!;
        if (names.has(name)) return json(200, { ok: false, error: "name_taken" });
        names.add(name);
      }
      if (call.method === "conversations.invite" && ++invites === 1)
        return new Response("", { status: 429, headers: { "retry-after": "30" } });
      return undefined;
    });

    const first = await command("digest team UTC", ADMIN, { team });
    expect(first.text).toContain("Slack asked to wait");
    const channel = s.calls.find((c) => c.method === "conversations.invite")!.args.channel!;
    const row = await env.DB.prepare(
      "SELECT channel_id, via, next_at FROM slack_digests WHERE team_id = ? AND kind = 'team'",
    )
      .bind(team)
      .first();
    expect.soft(row).toEqual({ channel_id: channel, via: "off", next_at: null });

    const second = await command("digest team UTC", ADMIN, { team });
    expect(second.text).toContain("Team digest on");
    expect(second.text).toContain(`<#${channel}>`);
    expect(s.calls.filter((c) => c.method === "conversations.create").map((c) => c.args.name)).toEqual([
      "gn-digest",
    ]);
    expect(s.calls.filter((c) => c.method === "conversations.invite").map((c) => c.args.channel)).toEqual([
      channel,
      channel,
    ]);
    expect(
      await env.DB.prepare("SELECT channel_id, via FROM slack_digests WHERE team_id = ? AND kind = 'team'")
        .bind(team)
        .first(),
    ).toEqual({ channel_id: channel, via: "channel" });
  });

  it("me: link first, then DM by default, and email only with a working relay", async () => {
    stub();
    expect((await command("digest me UTC", NOBODY)).text).toContain(
      "Link your GitHub account first with `/gitnotify link`",
    );
    expect((await command("digest me Mars/Base", HANI)).text).toContain("isn't a time zone");
    expect((await command("digest me UTC 9:00 email", HANI)).text).toContain("no working email relay");
    const on = await command("digest me UTC 9:00", HANI);
    expect(on.text).toContain("Your digest is on");
    expect(on.text).toContain("By DM");
    expect(on.text).toContain("only what involves you");
    const row = await env.DB.prepare(
      "SELECT via, tz, times FROM slack_digests WHERE team_id = ? AND kind = 'person' AND slack_user_id = ?",
    )
      .bind(TD1, HANI)
      .first();
    expect(row).toEqual({ via: "dm", tz: "UTC", times: '["09:00"]' });
  });

  it("built-in email for the operator's workspaces: a test email at once, or no address", async () => {
    stub();
    const mails: Record<string, string>[] = [];
    const builtIn = {
      EMAIL: { send: async (m: Record<string, string>) => void mails.push(m) },
      EMAIL_FROM: "gitnotify@example.com",
      EMAIL_GUILDS: `123, ${TD2}`,
      EMAIL_RECIPIENTS: JSON.stringify({ H1N054UR: "hani@example.com" }),
    } as unknown as Partial<Env>;
    expect((await command("digest me UTC email", ARSH, { team: TD2, env: builtIn })).text).toContain(
      "GitNotify has no email address for Arsh1a",
    );
    expect(mails).toHaveLength(0);
    const on = await command("digest me UTC 21:00 email", HANI, { team: TD2, env: builtIn });
    expect(on.text).toContain("Your digest is on");
    expect(mails).toHaveLength(1);
    expect(mails[0]).toMatchObject({ from: "gitnotify@example.com", to: "hani@example.com" });
    expect(mails[0]!.html).toContain(
      "Change or stop it in Slack with <strong>/gitnotify digest me</strong>.",
    );
    expect(mails[0]!.text).toContain("Change or stop it in Slack with /gitnotify digest me.");
    expect(
      await env.DB.prepare("SELECT via FROM slack_digests WHERE team_id = ? AND slack_user_id = ?")
        .bind(TD2, HANI)
        .first(),
    ).toEqual({ via: "email" });
    expect((await command("digest email", ADMIN, { team: TD2, env: builtIn })).text).toContain(
      "no relay needed",
    );
  });

  it("relay: admins only, a one-time secret, then the address and a signed test; off email moves people to DM", async () => {
    const s = stub();
    expect((await command("digest email", HANI)).text).toContain("workspace admin or owner");
    const first = await command("digest email", ADMIN);
    expect(first.text).toContain("GITNOTIFY_SECRET");
    const secret = /```\n?([A-Za-z0-9_-]{40,})\n?```/.exec(first.text)?.[1];
    expect(secret).toBeTruthy();
    const stored = await env.DB.prepare("SELECT * FROM slack_email_relays WHERE team_id = ?")
      .bind(TD1)
      .first<{ status: string; secret_ciphertext: string }>();
    expect(stored?.status).toBe("pending");
    expect(JSON.stringify(stored)).not.toContain(secret!);

    expect((await command("digest email http://relay.example.com", ADMIN)).text).toContain("https://");
    // The test email goes to the admin's own address on the relay: they link first.
    expect((await command(`digest email <${RELAY}>`, ADMIN)).text).toContain("/gitnotify link");
    await person(TD1, ADMIN, "boss");
    const ok = await command(`digest email <${RELAY}>`, ADMIN);
    expect(ok.text).toContain("Email digests on");
    expect(s.relay).toHaveLength(1);
    const r = s.relay[0]!;
    expect(r.url).toBe(`${RELAY}/digest`);
    expect(r.body).toMatchObject({ version: 1, platform: "slack", kind: "test", reader: "boss" });
    const id = r.headers.get("x-gitnotify-id")!;
    expect(id).toMatch(new RegExp(`^test:${TD1}:\\d+$`));
    const key = await crypto.subtle.importKey(
      "raw",
      new TextEncoder().encode(secret!),
      { name: "HMAC", hash: "SHA-256" },
      false,
      ["sign"],
    );
    const sig = new Uint8Array(
      await crypto.subtle.sign(
        "HMAC",
        key,
        new TextEncoder().encode(`${r.headers.get("x-gitnotify-timestamp")}.${id}.${r.raw}`),
      ),
    );
    expect(r.headers.get("x-gitnotify-signature")).toBe(
      `v1=${[...sig].map((b) => b.toString(16).padStart(2, "0")).join("")}`,
    );
    expect(
      await env.DB.prepare("SELECT status, url FROM slack_email_relays WHERE team_id = ?").bind(TD1).first(),
    ).toEqual({
      status: "active",
      url: RELAY,
    });

    expect((await command("digest me UTC email", HANI)).text).toContain("By email");
    expect((await command("digest off email", HANI)).text).toContain("workspace admin or owner");
    const off = await command("digest off email", ADMIN);
    expect(off.text).toContain("Email is off for this workspace");
    expect(off.text).toContain("moved to DM");
    expect(
      await env.DB.prepare("SELECT 1 FROM slack_email_relays WHERE team_id = ?").bind(TD1).first(),
    ).toBeNull();
    expect(
      await env.DB.prepare("SELECT via FROM slack_digests WHERE team_id = ? AND slack_user_id = ?")
        .bind(TD1, HANI)
        .first(),
    ).toEqual({ via: "dm" });
  });

  it("off: your own for anyone, the team's for admins, and it says when there was nothing", async () => {
    stub();
    expect((await command("digest off", HANI)).text).toContain("/gitnotify digest off me");
    expect((await command("digest off team", HANI)).text).toContain("workspace admin or owner");
    expect((await command("digest off me", ARSH)).text).toContain("There was no digest to turn off.");
    expect((await command("digest off me", HANI)).text).toContain("Off. Turn it on again any time.");
    expect(
      await env.DB.prepare("SELECT via FROM slack_digests WHERE team_id = ? AND slack_user_id = ?")
        .bind(TD1, HANI)
        .first(),
    ).toEqual({ via: "off" });
  });

  it("preview: yours when linked, the team's for an unlinked admin, never another workspace's or a paused repository's", async () => {
    stub();
    expect((await command("digest preview", NOBODY)).text).toContain("Link your GitHub account first");
    const mine = await command("digest preview", HANI);
    const mineText = JSON.stringify(mine.attachments ?? []);
    expect(mineText).toContain("Your GitNotify digest");
    expect(mineText).toContain("o/sdigest #12");
    expect(mineText).toContain("&lt;!channel&gt;");
    expect(mineText).not.toContain("CI on"); // Arsh1a's incident
    expect(mineText).not.toContain("Other team PR");
    expect(mineText).not.toContain("Paused PR");
    const team = await command("digest preview", BOSS);
    const teamText = JSON.stringify(team.attachments ?? []);
    expect(teamText).toContain("GitNotify digest");
    expect(teamText).toContain("CI on `main`");
    expect(teamText).not.toContain("Your GitNotify digest");
    expect(teamText).not.toContain("Other team PR");
    expect(teamText).not.toContain("Paused PR");
    expect(team.raw).not.toMatch(/<[!@#](?!date\^)/);
    // Nothing involves this reader: says so instead of an empty card.
    await person(TD1, "U0EMPTY01", "nobody-at-all");
    const empty = await command("digest preview", "U0EMPTY01");
    expect(empty.attachments).toBeUndefined();
    expect(empty.text).toContain("Nothing involves you right now");
  });

  it("status shows the team digest, how many personal ones, and email", async () => {
    stub();
    const status = (await command("status", ADMIN)).text;
    expect(status).toMatch(/\*Digests:\* team digest in <#C\d+> at 09:00 \(UTC\)/);
    expect(status).toMatch(/\d+ personal/);
    expect(status).toContain("email off (`/gitnotify digest email`)");
  });
});

describe("the schedule", () => {
  it("queues each due schedule once and moves it on, even when two crons overlap", async () => {
    const T = "TDIG00003";
    await seedWorkspace(T, { installedBy: ADMIN });
    const team = await schedule(T, {
      kind: "team",
      channel: "CTEAM",
      via: "channel",
      tz: "Asia/Tashkent",
      times: ["09:00", "21:00"],
      nextAt: NOW - 60_000,
    });
    const mine = await schedule(T, { kind: "person", user: HANI, via: "dm", nextAt: NOW - 120_000 });
    const off = await schedule(T, { kind: "person", user: ARSH, via: "off", nextAt: NOW - 60_000 });
    const later = await schedule(T, { kind: "person", user: "U0LATER01", via: "dm", nextAt: NOW + H });
    await env.DB.prepare(
      `INSERT INTO discord_digests (guild_id, kind, discord_user_id, via, tz, times, next_at, created_at, updated_at)
       VALUES ('500000000000000005', 'person', 'x', 'dm', 'UTC', '["09:00"]', ?, ?, ?)`,
    )
      .bind(NOW - 60_000, NOW, NOW)
      .run();
    const q = fakeQueue();
    const e = { ...env, NOTIFY: q.queue } as Env;
    const [a, b] = await Promise.all([queueDueSlackDigests(e, NOW), queueDueSlackDigests(e, NOW)]);
    expect(a + b).toBe(2);
    expect(q.sent).toHaveLength(2);
    expect(q.sent).toContainEqual(job(team, NOW - 60_000));
    expect(q.sent).toContainEqual(job(mine, NOW - 120_000));
    expect((await digestRow(team))!.next_at).toBe(nextOccurrence(NOW, "Asia/Tashkent", ["09:00", "21:00"]));
    expect((await digestRow(off))!.next_at).toBe(NOW - 60_000);
    expect((await digestRow(later))!.next_at).toBe(NOW + H);
    // Discord's schedules are Discord's.
    expect(
      (await env.DB.prepare(
        "SELECT next_at FROM discord_digests WHERE guild_id = '500000000000000005'",
      ).first<{ next_at: number }>())!.next_at,
    ).toBe(NOW - 60_000);
    expect(await queueDueSlackDigests(e, NOW)).toBe(0);
  });

  it("missed slots send once, for the oldest, and the schedule jumps to the next future slot", async () => {
    const T = "TDIG00004";
    await seedWorkspace(T, { installedBy: ADMIN });
    const id = await schedule(T, {
      kind: "person",
      user: HANI,
      via: "dm",
      times: ["09:00"],
      nextAt: NOW - 3 * DAY,
    });
    const q = fakeQueue();
    expect(await queueDueSlackDigests({ ...env, NOTIFY: q.queue } as Env, NOW)).toBe(1);
    expect(q.sent).toEqual([job(id, NOW - 3 * DAY)]);
    const row = await digestRow(id);
    expect(row!.next_at).toBe(nextOccurrence(NOW, "UTC", ["09:00"]));
    expect(row!.next_at!).toBeGreaterThan(NOW);
  });

  it("the 15-minute cron runs Slack's schedules beside Discord's", async () => {
    const T = "TDIG00007";
    await seedWorkspace(T, { installedBy: ADMIN });
    const id = await schedule(T, { kind: "person", user: HANI, via: "dm", nextAt: Date.now() - 60_000 });
    const q = fakeQueue();
    const ctx = createExecutionContext();
    await worker.scheduled!(
      createScheduledController({ scheduledTime: Date.now(), cron: "*/15 * * * *" }),
      { ...env, NOTIFY: q.queue } as Env,
      ctx,
    );
    await waitOnExecutionContext(ctx);
    expect(
      q.sent.some((j) => (j as SlackDigestJob).type === "slack-digest" && (j as SlackDigestJob).id === id),
    ).toBe(true);
  });

  it("POST /admin/slack/digests/run refuses a wrong admin token", async () => {
    const ctx = createExecutionContext();
    const res = await worker.fetch(
      new Request("https://notify.test/admin/slack/digests/run", {
        method: "POST",
        headers: { authorization: "Bearer wrong", "content-type": "application/json" },
        body: JSON.stringify({ teamId: "TDIG00008" }),
      }) as never,
      env,
      ctx,
    );
    await waitOnExecutionContext(ctx);
    expect(res.status).toBe(401);
  });

  it("POST /admin/slack/digests/run makes a workspace's schedules due now, for the live test", async () => {
    const T = "TDIG00008";
    await seedWorkspace(T, { installedBy: ADMIN });
    const id = await schedule(T, { kind: "person", user: HANI, via: "dm", nextAt: Date.now() + 5 * H });
    await schedule(T, { kind: "person", user: ARSH, via: "off", nextAt: Date.now() + 5 * H });
    const q = fakeQueue();
    const call = async (body: unknown, token = "test-admin-token") => {
      const ctx = createExecutionContext();
      const res = await worker.fetch(
        new Request("https://notify.test/admin/slack/digests/run", {
          method: "POST",
          headers: { authorization: `Bearer ${token}`, "content-type": "application/json" },
          body: JSON.stringify(body),
        }) as never,
        { ...env, NOTIFY: q.queue } as Env,
        ctx,
      );
      await waitOnExecutionContext(ctx);
      return res;
    };
    expect((await call({ teamId: T }, "wrong")).status).toBe(401);
    expect((await call({ teamId: "nope" })).status).toBe(400);
    const res = await call({ teamId: T });
    expect(res.status).toBe(202);
    expect(await res.json()).toEqual({ queued: 1 });
    expect(q.sent).toHaveLength(1);
    expect((q.sent[0] as SlackDigestJob).id).toBe(id);
    expect(
      await env.DB.prepare(
        "SELECT 1 FROM audit WHERE actor = 'admin' AND action = 'digests.run' AND subject = ?",
      )
        .bind(T)
        .first(),
    ).not.toBeNull();
  });
});

describe("sending", () => {
  it("the team digest goes once to its channel with the workspace's token, from its own unpaused repositories", async () => {
    const s = stub();
    const id = await schedule(TD1, { kind: "team", channel: "CDIGEST1", via: "channel", nextAt: NOW + DAY });
    expect(await deliverSlackDigest(env, job(id), NOW)).toEqual({ outcome: "sent", status: 0 });
    const posts = s.posts();
    expect(posts).toHaveLength(1);
    expect(posts[0]!.token).toBe(`Bearer ${BOT_TOKEN}`);
    expect(posts[0]!.args).toMatchObject({
      channel: "CDIGEST1",
      unfurl_links: "false",
      unfurl_media: "false",
      link_names: "false",
    });
    const text = cardText(posts[0]!.args);
    expect(text).toContain("GitNotify digest");
    expect(text).toContain("o/sdigest #12 Add *billing* &lt;!channel&gt;");
    expect(text).toContain("CI on `main` in o/sdigest");
    expect(text).not.toContain("Other team PR");
    expect(text).not.toContain("Paused PR");
    expect(JSON.stringify(posts[0]!.args)).not.toMatch(/<[!@#](?!date\^)/);
    expect((await claims(`slack-channel:${TD1}:CDIGEST1`)).results).toEqual([
      { delivery_id: `slack-digest:${id}:${NOW}` },
    ]);
    expect((await digestRow(id))!.last_sent_at).toBe(NOW);
    // A retry of the same slot never posts twice.
    expect((await deliverSlackDigest(env, job(id), NOW)).outcome).toBe("sent");
    expect(s.posts()).toHaveLength(1);
    expect(s.discord).toEqual([]);
  });

  it("a personal digest goes by DM and holds only what involves the reader, since the last one", async () => {
    const s = stub();
    const id = await schedule(TD1, { kind: "person", user: HANI, via: "dm", nextAt: NOW + DAY });
    expect((await deliverSlackDigest(env, job(id), NOW)).outcome).toBe("sent");
    expect(s.calls.find((c) => c.method === "conversations.open")?.args.users).toBe(HANI);
    const post = s.posts()[0]!;
    expect(post.args.channel).toBe(`D${HANI.slice(1)}`);
    const text = cardText(post.args);
    expect(text).toContain("Your GitNotify digest");
    expect(text).toContain("o/sdigest #12");
    expect(text).not.toContain("CI on"); // Arsh1a owns it
    expect((await claims(`slack-dm:${TD1}:${HANI}`)).results).toContainEqual({
      delivery_id: `slack-digest:${id}:${NOW}`,
    });
  });

  it("an empty digest is skipped but counts as sent", async () => {
    const s = stub();
    await person(TD1, "U0EMPTY02", "quiet-person");
    const id = await schedule(TD1, { kind: "person", user: "U0EMPTY02", via: "dm", nextAt: NOW + DAY });
    expect(await deliverSlackDigest(env, job(id), NOW)).toEqual({ outcome: "sent", status: 0 });
    expect(s.calls).toEqual([]);
    expect((await claims(`slack-dm:${TD1}:U0EMPTY02`)).results).toHaveLength(1);
    expect((await digestRow(id))!.last_sent_at).toBe(NOW);
  });

  it("someone no longer linked loses their digest; a removed workspace gets nothing", async () => {
    const s = stub();
    const gone = await schedule(TD1, { kind: "person", user: "U0GONE001", via: "dm", nextAt: NOW + DAY });
    expect(await deliverSlackDigest(env, job(gone), NOW)).toMatchObject({
      outcome: "drop",
      reason: "not-linked",
    });
    expect(await digestRow(gone)).toBeNull();
    const T = "TDIG00009";
    await seedWorkspace(T, { installedBy: ADMIN, status: "removed", removedAt: NOW - DAY, token: null });
    await follow(T, REPO);
    const removed = await schedule(T, {
      kind: "team",
      channel: "CREMOVED",
      via: "channel",
      nextAt: NOW + DAY,
    });
    expect(await deliverSlackDigest(env, job(removed), NOW)).toMatchObject({
      outcome: "drop",
      reason: "workspace-removed",
    });
    const off = await schedule(TD1, { kind: "person", user: ARSH, via: "off", nextAt: NOW + DAY });
    expect(await deliverSlackDigest(env, job(off), NOW)).toMatchObject({
      outcome: "drop",
      reason: "no-digest",
    });
    expect(s.calls).toEqual([]);
  });

  it("Slack says wait: retried with its delay and not claimed; a broken channel is dropped and claimed, not repaired here", async () => {
    let limited = true;
    stub((c) => {
      if (c.method !== "chat.postMessage") return undefined;
      if (c.args.channel === "CLIMITED" && limited) {
        limited = false;
        return new Response(JSON.stringify({ ok: false, error: "ratelimited" }), {
          status: 429,
          headers: { "retry-after": "30" },
        });
      }
      if (c.args.channel === "CBROKEN") return json(200, { ok: false, error: "channel_not_found" });
      return undefined;
    });
    const T = "TDIG00010";
    await seedWorkspace(T, { installedBy: ADMIN });
    await follow(T, REPO);
    const id = await schedule(T, { kind: "team", channel: "CLIMITED", via: "channel", nextAt: NOW + DAY });
    expect(await deliverSlackDigest(env, job(id), NOW)).toMatchObject({ outcome: "retry", after: 30 });
    expect((await claims(`slack-channel:${T}:CLIMITED`)).results).toEqual([]);
    expect((await digestRow(id))!.last_sent_at).toBeNull();
    expect((await deliverSlackDigest(env, job(id), NOW)).outcome).toBe("sent");

    const T2 = "TDIG00011";
    await seedWorkspace(T2, { installedBy: ADMIN });
    await follow(T2, REPO);
    const broken = await schedule(T2, {
      kind: "team",
      channel: "CBROKEN",
      via: "channel",
      nextAt: NOW + DAY,
    });
    expect(await deliverSlackDigest(env, job(broken), NOW)).toMatchObject({
      outcome: "drop",
      reason: "channel_not_found",
    });
    expect((await claims(`slack-channel:${T2}:CBROKEN`)).results).toHaveLength(1);
    expect(
      await env.DB.prepare(
        "SELECT count(*) n FROM slack_routes WHERE team_id = ? AND (paused = 1 OR needs_repair = 1)",
      )
        .bind(T2)
        .first(),
    ).toEqual({ n: 0 });
  });

  it("email goes through the workspace's relay, signed, carrying the digest; built in for the operator's workspaces", async () => {
    const s = stub();
    const secret = "relay-secret-for-the-test-0123456789abcdef";
    const sealed = await seal(env.GITNOTIFY_MASTER_KEY, secret);
    await env.DB.prepare(
      `INSERT INTO slack_email_relays (team_id, url, secret_ciphertext, secret_iv, key_version, status, failures, verified_at, created_at, updated_at)
       VALUES (?, ?, ?, ?, ?, 'active', 0, ?, ?, ?)`,
    )
      .bind(TD5, RELAY, sealed.ciphertext, sealed.iv, sealed.version, NOW, NOW, NOW)
      .run();
    const id = await schedule(TD5, {
      kind: "person",
      user: HANI,
      via: "email",
      tz: "Asia/Tashkent",
      nextAt: NOW + DAY,
    });
    expect((await deliverSlackDigest(env, job(id), NOW)).outcome).toBe("sent");
    expect(s.relay).toHaveLength(1);
    const r = s.relay[0]!;
    expect(r.headers.get("x-gitnotify-id")).toBe(`slack-digest:${id}:${NOW}`);
    expect(r.body).toMatchObject({
      version: 1,
      platform: "slack",
      kind: "digest",
      reader: "h1n054ur",
      tz: "Asia/Tashkent",
      slot: NOW,
    });
    expect((r.body.digest as { reviews: unknown[] }).reviews).toHaveLength(1);
    expect(s.posts()).toEqual([]);
    expect((await claims(`slack-email:${TD5}:${HANI}`)).results).toEqual([
      { delivery_id: `slack-digest:${id}:${NOW}` },
    ]);

    const mails: Record<string, string>[] = [];
    const builtIn = {
      ...env,
      EMAIL: { send: async (m: Record<string, string>) => void mails.push(m) },
      EMAIL_FROM: "gitnotify@example.com",
      EMAIL_GUILDS: TD5,
      EMAIL_RECIPIENTS: JSON.stringify({ h1n054ur: "hani@example.com" }),
    } as unknown as Env;
    const slot = NOW + 12 * H;
    expect((await deliverSlackDigest(builtIn, job(id, slot), slot)).outcome).toBe("sent");
    expect(mails).toHaveLength(1);
    expect(mails[0]!.to).toBe("hani@example.com");
    expect(mails[0]!.html).toContain(
      "Change or stop it in Slack with <strong>/gitnotify digest me</strong>.",
    );
    expect(mails[0]!.text).toContain("Change or stop it in Slack with /gitnotify digest me.");
    expect(s.relay).toHaveLength(1);
  });

  it("a queued slack-digest job is delivered and acknowledged", async () => {
    const s = stub();
    const T = "TDIG00012";
    await seedWorkspace(T, { installedBy: ADMIN });
    await follow(T, REPO);
    const id = await schedule(T, { kind: "team", channel: "CQUEUED", via: "channel", nextAt: NOW + DAY });
    const out = await consume([job(id)]);
    expect(out.explicitAcks).toHaveLength(1);
    expect(out.retryMessages).toEqual([]);
    expect(s.posts().map((p) => p.args.channel)).toEqual(["CQUEUED"]);
  });

  it("never logs titles, logins, addresses, relay secrets or URLs", async () => {
    const spies = [vi.spyOn(console, "log"), vi.spyOn(console, "warn"), vi.spyOn(console, "error")];
    stub();
    const T = "TDIG00013";
    await seedWorkspace(T, { installedBy: ADMIN });
    await follow(T, REPO);
    await person(T, HANI, "h1n054ur");
    const team = await schedule(T, { kind: "team", channel: "CLOGS", via: "channel", nextAt: NOW + DAY });
    const mine = await schedule(T, { kind: "person", user: HANI, via: "dm", nextAt: NOW + DAY });
    await deliverSlackDigest(env, job(team), NOW);
    await deliverSlackDigest(env, job(mine), NOW);
    const secretReply = await command("digest email", ADMIN, { team: T });
    const secret = /```\n?([A-Za-z0-9_-]{40,})\n?```/.exec(secretReply.text)?.[1] ?? "no-secret";
    await command("digest preview", HANI, { team: T });
    const out = logged(spies);
    for (const leak of ["billing", "Arsh1a", "h1n054ur", "o/sdigest", secret, "hooks.slack.com", BOT_TOKEN])
      expect(out).not.toContain(leak);
  });
});

describe("people and workspaces", () => {
  it("forget-me removes the person's digest and its email claims, nothing else", async () => {
    const T = "TDIG00014";
    await seedWorkspace(T, { installedBy: ADMIN });
    await person(T, "U0FORGET1", "forgetful");
    const mine = await schedule(T, { kind: "person", user: "U0FORGET1", via: "email", nextAt: NOW + DAY });
    const theirs = await schedule(T, { kind: "person", user: HANI, via: "dm", nextAt: NOW + DAY });
    const team = await schedule(T, { kind: "team", channel: "CKEEP", via: "channel", nextAt: NOW + DAY });
    await env.DB.prepare("INSERT INTO sends (delivery_id, target, sent_at) VALUES ('slack-digest:1:1', ?, ?)")
      .bind(`slack-email:${T}:U0FORGET1`, NOW)
      .run();
    const result = await forgetSlackPerson(env.DB, T, "U0FORGET1");
    expect(result.linked).toBe(1);
    expect(result.records).toBeGreaterThanOrEqual(1);
    expect(await digestRow(mine)).toBeNull();
    expect(await digestRow(theirs)).not.toBeNull();
    expect(await digestRow(team)).not.toBeNull();
    expect((await claims(`slack-email:${T}:U0FORGET1`)).results).toEqual([]);
  });

  it("a workspace removed for 30 days loses its digests and its relay", async () => {
    await seedWorkspace(TD6, {
      installedBy: ADMIN,
      status: "removed",
      removedAt: NOW - 31 * DAY,
      token: null,
    });
    await schedule(TD6, { kind: "team", channel: "CPURGE", via: "channel", nextAt: NOW + DAY });
    await env.DB.prepare(
      `INSERT INTO slack_email_relays (team_id, secret_ciphertext, secret_iv, key_version, created_at, updated_at)
       VALUES (?, 'x', 'y', 1, ?, ?)`,
    )
      .bind(TD6, NOW, NOW)
      .run();
    await purgeRemovedWorkspaces(env.DB, NOW);
    expect(
      await env.DB.prepare("SELECT 1 FROM slack_digests WHERE team_id = ?").bind(TD6).first(),
    ).toBeNull();
    expect(
      await env.DB.prepare("SELECT 1 FROM slack_email_relays WHERE team_id = ?").bind(TD6).first(),
    ).toBeNull();
  });
});
