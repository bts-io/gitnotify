import { env } from "cloudflare:test";
import { afterEach, describe, expect, it, vi } from "vitest";
import { route } from "../../src/core/route";
import { trackRepo } from "../../src/core/store";
import type { Intent } from "../../src/core/types";
import type { IngressJob, Job } from "../../src/queue";
import { purgeRemovedWorkspaces } from "../../src/slack/health";
import { pullRequestEvent } from "../fixtures/github";
import { consume, deliver, fakeQueue, hook, json, seedGuild } from "./helpers";
import { logged, seedWorkspace, slackGet, slackPost } from "./slack-helpers";

/**
 * Contract S5 of #6: people link themselves in Slack (/gitnotify link, the same GitHub sign-in as Discord's /link),
 * choose how they are reached (/gitnotify notify), can be forgotten (/gitnotify forget-me), get the review and
 * incident intents Discord gets (people.test.ts), and own incidents with buttons (interactions.test.ts).
 */

afterEach(() => vi.restoreAllMocks());

const PUBLIC = "https://api.gitnotify.app";
const ACTIONS_URL = (team: string) => `https://hooks.slack.com/actions/${team}/1/xyz`;

type SlackCall = { method: string; token: string | null; args: Record<string, string> };

/** Slack's Web API, response_url posts, Discord webhooks and GitHub's sign-in, behind one fetch spy. */
function stub(slack: (c: SlackCall) => Response | undefined = () => undefined) {
  const calls: SlackCall[] = [];
  const responses: { url: string; body: Record<string, unknown> }[] = [];
  const discord: { method: string; url: string; body: unknown }[] = [];
  const github: string[] = [];
  let ts = 0;
  vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
    const url = String(input instanceof Request ? input.url : input);
    const method = init?.method ?? "GET";
    if (url.startsWith("https://slack.com/api/")) {
      const call = {
        method: url.slice("https://slack.com/api/".length),
        token: new Headers(init?.headers).get("authorization"),
        args: Object.fromEntries(new URLSearchParams(String(init?.body ?? ""))),
      };
      calls.push(call);
      const custom = slack(call);
      if (custom) return custom;
      if (call.method === "conversations.open")
        return json(200, { ok: true, channel: { id: `D${call.args.users?.slice(1)}` } });
      if (call.method === "chat.postMessage")
        return json(200, {
          ok: true,
          channel: call.args.channel,
          ts: `1700000000.${String(++ts).padStart(6, "0")}`,
        });
      return json(200, { ok: false, error: "unknown_method" });
    }
    if (url.startsWith("https://hooks.slack.com/")) {
      responses.push({ url, body: JSON.parse(String(init?.body ?? "{}")) });
      return new Response("ok");
    }
    if (url.startsWith("https://discord.com/")) {
      discord.push({ method, url, body: init?.body ? JSON.parse(String(init.body)) : undefined });
      return json(200, { id: `m-${discord.length}` });
    }
    github.push(`${method} ${url}`);
    if (url === "https://github.com/login/oauth/access_token") return json(200, { access_token: "gho_test" });
    if (url.endsWith("/user")) return json(200, { id: 555, login: "octo" });
    if (url.includes("/applications/")) return new Response(null, { status: 204 });
    return json(404, {});
  });
  return { calls, responses, discord, github, methods: () => calls.map((c) => c.method) };
}

async function command(text: string, team: string, user: string) {
  const q = fakeQueue();
  const body = new URLSearchParams({
    team_id: team,
    user_id: user,
    command: "/gitnotify",
    text,
    response_url: `https://hooks.slack.com/commands/${team}/1/abc`,
    trigger_id: "1.2.abc",
  }).toString();
  const res = await slackPost("/slack/commands", body, { env: { ...env, NOTIFY: q.queue } });
  expect(res.status).toBe(200);
  const out = (await res.json()) as { response_type?: string; text?: string; blocks?: unknown[] };
  expect(out.response_type).toBe("ephemeral");
  return { ...out, text: out.text ?? "", raw: JSON.stringify(out), sent: q.sent };
}

let trigger = 0;
async function interact(
  team: string,
  user: string,
  actionId: string,
  opts: { responseUrl?: string; sign?: boolean; ageSeconds?: number; type?: string } = {},
) {
  const q = fakeQueue();
  const payload = {
    type: opts.type ?? "block_actions",
    team: { id: team, domain: "acme" },
    user: { id: user, team_id: team },
    api_app_id: "A0000000001",
    trigger_id: `13345224609.738474920.${++trigger}`,
    response_url: opts.responseUrl ?? ACTIONS_URL(team),
    container: { type: "message", channel_id: "C0CARDS", message_ts: "1700000000.000001" },
    actions: [
      { type: "button", action_id: actionId, block_id: "b1", value: actionId, action_ts: "1700000001.1" },
    ],
  };
  const res = await slackPost(
    "/slack/interactions",
    new URLSearchParams({ payload: JSON.stringify(payload) }).toString(),
    {
      env: { ...env, NOTIFY: q.queue },
      ...(opts.sign === false ? { sign: false } : {}),
      ...(opts.ageSeconds ? { ageSeconds: opts.ageSeconds } : {}),
    },
  );
  return { res, sent: q.sent as Job[] };
}

/** A workspace following a repository through the routes S3's setup records. */
async function follow(
  team: string,
  repoId: number,
  channels: { activity?: string; deploys?: string },
  opts: { paused?: boolean; status?: "active" | "removed" } = {},
) {
  await trackRepo(env.DB, { repoId, fullName: `o/r${repoId}` });
  await seedWorkspace(team, {
    status: opts.status ?? "active",
    removedAt: opts.status === "removed" ? 1 : null,
  });
  for (const [kind, channel] of Object.entries(channels))
    await env.DB.prepare(
      `INSERT INTO slack_routes (team_id, repo_id, kind, channel_id, paused, needs_repair, created_at)
       VALUES (?, ?, ?, ?, ?, 0, ?) ON CONFLICT (team_id, repo_id, kind) DO UPDATE SET paused = excluded.paused`,
    )
      .bind(team, repoId, kind, channel, opts.paused ? 1 : 0, Date.now())
      .run();
}

async function linkPerson(
  team: string,
  user: string,
  login: string,
  notify = "mention",
  id: number | null = null,
) {
  await env.DB.prepare(
    `INSERT INTO slack_people (team_id, slack_user_id, github_login, github_user_id, notify, created_at)
     VALUES (?, ?, ?, ?, ?, ?)`,
  )
    .bind(team, user, login, id, notify, Date.now())
    .run();
}

const person = (team: string, user: string) =>
  env.DB.prepare("SELECT * FROM slack_people WHERE team_id = ? AND slack_user_id = ?")
    .bind(team, user)
    .first<{ github_login: string; github_user_id: number | null; notify: string }>();

const nonceIn = (text: string) => /\/slack\/connect\/([A-Za-z0-9_-]{43})\|/.exec(text)?.[1];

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
  expect(r.intents.length).toBeGreaterThan(0);
  return r.intents.map((intent) => ({
    deliveryId: id,
    event: "pull_request",
    repo: `o/r${repoId}`,
    type: "intent",
    intent,
  }));
}

/** An incident handed to `to` (as ownershipFollowUps makes it): incidents go to the deploys channel. */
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

const sends = (key: string) =>
  env.DB.prepare("SELECT target FROM sends WHERE delivery_id = ? ORDER BY target")
    .bind(key)
    .all<{ target: string }>()
    .then((r) => r.results.map((x) => x.target));

describe("/gitnotify link", () => {
  it("anyone in an installed workspace gets a one-time GitHub sign-in link, no Slack role check", async () => {
    const T = "T5000000001";
    await seedWorkspace(T, { installedBy: "UOWNER0001" });
    const s = stub();
    const out = await command("link", T, "U0MEMBER01");
    const nonce = nonceIn(out.text);
    expect(nonce).toBeDefined();
    expect(out.text).toContain(`<${PUBLIC}/slack/connect/${nonce}|Sign in with GitHub>`);
    expect(out.text).toContain("Link your GitHub account");
    expect(s.methods()).not.toContain("users.info");
    expect(
      await env.DB.prepare("SELECT platform, space_id, user_id, purpose FROM link_sessions WHERE nonce = ?")
        .bind(nonce)
        .first(),
    ).toEqual({ platform: "slack", space_id: T, user_id: "U0MEMBER01", purpose: "link" });
  });

  it("a cancelled link sign-in tells the person to run /gitnotify link again", async () => {
    const T = "T5000000005";
    await seedWorkspace(T);
    stub();
    const nonce = nonceIn((await command("link", T, "U0CANCEL01")).text)!;
    const res = await slackGet(`/oauth/github?error=access_denied&state=${nonce}`, {
      cookie: `gn_link=${nonce}`,
    });
    expect(res.status).toBe(400);
    const page = await res.text();
    expect(page).toContain("Sign-in cancelled");
    expect(page).toContain("Run <code>/gitnotify link</code> again to retry.");
    expect(page).not.toContain("/gitnotify connect");
  });

  it("signing in links the Slack user to the GitHub account: mention by default, token revoked, no repository read", async () => {
    const T = "T5000000002";
    await seedWorkspace(T);
    const s = stub();
    const nonce = nonceIn((await command("link", T, "U0LINKER01")).text)!;
    const start = await slackGet(`/slack/connect/${nonce}`);
    expect(start.status).toBe(302);
    expect(start.headers.get("location")).toContain("github.com/login/oauth/authorize");
    expect(start.headers.get("set-cookie")).toContain(`gn_link=${nonce}`);

    const done = await slackGet(`/oauth/github?code=c&state=${nonce}`, { cookie: `gn_link=${nonce}` });
    expect(done.status).toBe(200);
    const page = await done.text();
    expect(page).toContain("linked as <strong>octo</strong>");
    expect(page).toContain("workspace");
    expect(page).toContain("/gitnotify notify");
    expect(page).toContain("/gitnotify forget-me");
    expect(page).not.toContain("Discord");
    expect(await person(T, "U0LINKER01")).toMatchObject({
      github_login: "octo",
      github_user_id: 555,
      notify: "mention",
    });
    expect(s.github.some((g) => g.includes("/applications/"))).toBe(true);
    expect(s.github.some((g) => g.includes("/installations"))).toBe(false);
    expect(
      await env.DB.prepare("SELECT action, subject FROM audit WHERE actor = ? ORDER BY id DESC LIMIT 1")
        .bind("slack:U0LINKER01")
        .first(),
    ).toEqual({ action: "person.link", subject: `${T}:555` });

    // Single use; without this browser's cookie, a mismatch; a link session never opens the repository picker.
    expect(
      (await slackGet(`/oauth/github?code=c&state=${nonce}`, { cookie: `gn_link=${nonce}` })).status,
    ).toBe(410);
    const other = nonceIn((await command("link", T, "U0OTHER001")).text)!;
    expect(
      (await slackGet(`/oauth/github?code=c&state=${other}`, { cookie: `gn_link=${nonce}` })).status,
    ).toBe(400);
    expect((await slackGet(`/slack/connect/${other}/select`, { cookie: `gn_link=${other}` })).status).toBe(
      410,
    );
  });

  it("linking again keeps the chosen notify; the same GitHub account linked by someone else moves to them", async () => {
    const T = "T5000000003";
    await seedWorkspace(T);
    await linkPerson(T, "U0FIRST001", "octo", "dm", 555);
    await linkPerson(T, "U0STAYS001", "someone-else", "mention", 777);
    stub();
    let nonce = nonceIn((await command("link", T, "U0FIRST001")).text)!;
    await slackGet(`/oauth/github?code=c&state=${nonce}`, { cookie: `gn_link=${nonce}` });
    expect((await person(T, "U0FIRST001"))?.notify).toBe("dm");

    nonce = nonceIn((await command("link", T, "U0SECOND01")).text)!;
    const res = await slackGet(`/oauth/github?code=c&state=${nonce}`, { cookie: `gn_link=${nonce}` });
    expect(res.status).toBe(200);
    expect(await person(T, "U0FIRST001")).toBeNull();
    expect(await person(T, "U0SECOND01")).toMatchObject({ github_login: "octo", notify: "mention" });
    expect(await person(T, "U0STAYS001")).toMatchObject({ github_login: "someone-else" });
  });

  it("not installed: the install hint, no link", async () => {
    const T = "T5000000004";
    await seedWorkspace(T, { status: "removed", removedAt: Date.now() });
    stub();
    const out = await command("link", T, "U0MEMBER01");
    expect(out.text).toContain("/slack/install");
    expect(nonceIn(out.text)).toBeUndefined();
    expect(
      await env.DB.prepare("SELECT count(*) n FROM link_sessions WHERE space_id = ?")
        .bind(T)
        .first<{ n: number }>(),
    ).toEqual({ n: 0 });
  });
});

describe("/gitnotify notify", () => {
  it("mention, dm, off, per workspace; unlinked people are told to link; anything else asks again", async () => {
    const [A, B] = ["T5000000011", "T5000000012"];
    await seedWorkspace(A);
    await seedWorkspace(B);
    await linkPerson(A, "U0NOTIFY01", "Arsh1a");
    await linkPerson(B, "U0NOTIFY01", "Arsh1a");
    stub();
    expect((await command("notify dm", A, "U0NOTIFY01")).text).toContain("DM you");
    expect((await person(A, "U0NOTIFY01"))?.notify).toBe("dm");
    expect((await person(B, "U0NOTIFY01"))?.notify).toBe("mention");
    expect((await command("notify mention", A, "U0NOTIFY01")).text).toContain("mention you");
    expect((await person(A, "U0NOTIFY01"))?.notify).toBe("mention");
    expect((await command("notify OFF", A, "U0NOTIFY01")).text).toContain("won't notify you");
    expect((await person(A, "U0NOTIFY01"))?.notify).toBe("off");
    for (const bad of ["notify", "notify loud", "notify <!channel>"]) {
      const t = (await command(bad, A, "U0NOTIFY01")).text;
      expect(t).toContain("`/gitnotify notify mention`");
      expect(t).not.toContain("<!channel>");
    }
    expect((await person(A, "U0NOTIFY01"))?.notify).toBe("off");
    expect((await command("notify dm", A, "U0NOBODY01")).text).toContain("Run `/gitnotify link` first");
    expect(
      await env.DB.prepare(
        "SELECT subject FROM audit WHERE actor = 'slack:U0NOTIFY01' AND action = 'person.notify' ORDER BY id",
      )
        .all<{ subject: string }>()
        .then((r) => r.results.map((x) => x.subject)),
    ).toEqual([`${A}:dm`, `${A}:mention`, `${A}:off`]);
  });

  it("help lists link, notify and forget-me as working; status shows who is linked", async () => {
    const T = "T5000000013";
    await seedWorkspace(T, { installedBy: "U0ADMIN001" });
    await linkPerson(T, "U0ADMIN001", "h1n054ur", "dm");
    await linkPerson(T, "U0OTHER001", "Arsh1a");
    stub();
    const help = (await command("help", T, "U0ADMIN001")).text;
    for (const sub of ["link", "notify", "forget-me"]) {
      const line = help.split("\n").find((l) => l.includes(`/gitnotify ${sub}`));
      expect(line).toBeDefined();
      expect(line).not.toContain("coming soon");
    }
    const status = (await command("status", T, "U0ADMIN001")).text;
    expect(status).toContain("*People linked:* 2 (including you, as h1n054ur, notified by DM)");
    await env.DB.prepare("DELETE FROM slack_people WHERE team_id = ? AND slack_user_id = 'U0ADMIN001'")
      .bind(T)
      .run();
    expect((await command("status", T, "U0ADMIN001")).text).toContain(
      "*People linked:* 1 (you aren't linked: `/gitnotify link`)",
    );
  });
});

describe("/gitnotify forget-me", () => {
  it("asks first, with buttons only the asker can answer; yes removes the link and that person's records here", async () => {
    const T = "T5000000021";
    await seedWorkspace(T);
    await linkPerson(T, "U0FORGET01", "Arsh1a", "dm");
    const now = Date.now();
    for (const target of [
      `slack-dm:${T}:U0FORGET01`,
      `slack-mention:${T}:U0FORGET01`,
      `slack-mention:${T}:U0KEEP0001`,
      "dm:U0FORGET01",
    ])
      await env.DB.prepare("INSERT INTO sends (delivery_id, target, sent_at) VALUES ('fm-1', ?, ?)")
        .bind(target, now)
        .run();
    const s = stub();

    const ask = await command("forget-me", T, "U0FORGET01");
    expect(ask.text).toContain("Forget you in this workspace?");
    expect(ask.raw).toContain('"action_id":"forget:yes:U0FORGET01"');
    expect(ask.raw).toContain('"action_id":"forget:no:U0FORGET01"');
    expect(await person(T, "U0FORGET01")).not.toBeNull();

    const stranger = await interact(T, "U0STRANGE1", "forget:yes:U0FORGET01");
    expect(stranger.res.status).toBe(200);
    expect(s.responses.at(-1)?.body.text).toContain(
      "Only the person who ran `/gitnotify forget-me` can answer this.",
    );
    expect(await person(T, "U0FORGET01")).not.toBeNull();

    const no = await interact(T, "U0FORGET01", "forget:no:U0FORGET01");
    expect(no.res.status).toBe(200);
    expect(s.responses.at(-1)?.body).toMatchObject({ replace_original: true, text: "Nothing removed." });
    expect(await person(T, "U0FORGET01")).not.toBeNull();

    const yes = await interact(T, "U0FORGET01", "forget:yes:U0FORGET01");
    expect(yes.res.status).toBe(200);
    expect(await yes.res.text()).toBe("");
    expect(s.responses.at(-1)?.url).toBe(ACTIONS_URL(T));
    expect(s.responses.at(-1)?.body.replace_original).toBe(true);
    expect(String(s.responses.at(-1)?.body.text)).toContain("2 notification record(s) are gone");
    expect(await person(T, "U0FORGET01")).toBeNull();
    // Discord's own records and other people's stay.
    expect(await sends("fm-1")).toEqual(["dm:U0FORGET01", `slack-mention:${T}:U0KEEP0001`]);
    expect(
      await env.DB.prepare(
        "SELECT subject FROM audit WHERE actor = 'slack:U0FORGET01' AND action = 'person.forget'",
      ).first(),
    ).toEqual({ subject: T });
    await interact(T, "U0FORGET01", "forget:yes:U0FORGET01");
    expect(String(s.responses.at(-1)?.body.text)).toContain("Nothing to forget");
  });
});

describe("POST /slack/interactions", () => {
  const seedIncident = async (repoId: number, status = "open") => {
    await env.DB.prepare(
      `INSERT INTO incidents (key, repo_id, repo, kind, scope, status, owner, merger, author, pr, pr_url, first_run, first_number, last_run, failures, opened_at, updated_at)
       VALUES (?, ?, ?, 'ci', 'main', ?, 'Arsh1a', 'Arsh1a', 'h1n054ur', 42, ?, ?, 7, ?, 2, 0, 0)
       ON CONFLICT (key) DO UPDATE SET status = excluded.status, owner = 'Arsh1a'`,
    )
      .bind(
        `sk-${repoId}`,
        repoId,
        `o/r${repoId}`,
        status,
        `https://github.com/o/r${repoId}/pull/42`,
        `run:${repoId}:1:1`,
        `run:${repoId}:2:1`,
      )
      .run();
    return (await env.DB.prepare("SELECT id FROM incidents WHERE key = ?")
      .bind(`sk-${repoId}`)
      .first<{ id: number }>())!.id;
  };
  const owner = (id: number) =>
    env.DB.prepare("SELECT owner FROM incidents WHERE id = ?")
      .bind(id)
      .first<{ owner: string }>()
      .then((r) => r?.owner);

  it("refuses unsigned and stale requests; link buttons and other payloads are acknowledged and ignored", async () => {
    const s = stub();
    expect((await interact("T5000000031", "U0X0000001", "link-0", { sign: false })).res.status).toBe(401);
    expect((await interact("T5000000031", "U0X0000001", "link-0", { ageSeconds: 600 })).res.status).toBe(401);
    const link = await interact("T5000000031", "U0X0000001", "link-0");
    expect(link.res.status).toBe(200);
    expect(link.sent).toEqual([]);
    const shortcut = await interact("T5000000031", "U0X0000001", "own:take:1", { type: "shortcut" });
    expect(shortcut.res.status).toBe(200);
    expect(s.responses).toEqual([]);
    expect(s.calls).toEqual([]);
  });

  it("I'll take it: a linked person in a following workspace becomes the owner; cards and PR card updated", async () => {
    const T = "T5000000032";
    await follow(T, 9532, { activity: "C0A9532", deploys: "C0D9532" });
    await linkPerson(T, "U0TAKER001", "h1n054ur");
    const id = await seedIncident(9532);
    const s = stub();
    const { res, sent } = await interact(T, "U0TAKER001", `own:take:${id}`);
    expect(res.status).toBe(200);
    expect(await res.text()).toBe("");
    expect(await owner(id)).toBe("h1n054ur");
    expect(
      sent.map((j) => (j.type === "fact" ? j.entity : j.type === "intent" ? j.intent.kind : j.type)),
    ).toEqual(["run:9532:1:1", "run:9532:2:1", "pr:9532:42"]);
    expect(s.responses.at(-1)).toMatchObject({
      url: ACTIONS_URL(T),
      body: { response_type: "ephemeral", replace_original: false },
    });
    expect(String(s.responses.at(-1)?.body.text)).toContain("You own CI on `main` now");
    expect(
      await env.DB.prepare(
        "SELECT subject FROM audit WHERE actor = 'slack:U0TAKER001' AND action = 'incident.owner'",
      ).first(),
    ).toEqual({ subject: `${id}:h1n054ur` });
  });

  it("Hand to: only to someone linked in this workspace, who gets an intent", async () => {
    const T = "T5000000033";
    await follow(T, 9533, { deploys: "C0D9533" });
    await linkPerson(T, "U0GIVER001", "Arsh1a");
    await linkPerson(T, "U0TAKER001", "h1n054ur");
    const id = await seedIncident(9533);
    const s = stub();
    const { sent } = await interact(T, "U0GIVER001", `own:give:H1N054UR:${id}`);
    expect(await owner(id)).toBe("h1n054ur");
    expect(sent.find((j) => j.type === "intent")).toMatchObject({
      intent: { kind: "incident_handed", to: { login: "h1n054ur" }, by: "Arsh1a" },
    });
    expect(String(s.responses.at(-1)?.body.text)).toContain("Handed CI on `main` to h1n054ur");
    await interact(T, "U0GIVER001", `own:give:stranger:${id}`);
    expect(String(s.responses.at(-1)?.body.text)).toContain("isn't linked in this workspace");
    expect(await owner(id)).toBe("h1n054ur");
  });

  it("unlinked people, workspaces not following, resolved incidents and unknown buttons: refused privately", async () => {
    const T = "T5000000034";
    const OTHER = "T5000000035";
    await follow(T, 9534, { deploys: "C0D9534" });
    await follow(OTHER, 9999, { deploys: "C0D9999" });
    await linkPerson(T, "U0LINKED01", "h1n054ur");
    await linkPerson(OTHER, "U0LINKED01", "h1n054ur");
    const id = await seedIncident(9534);
    const s = stub();
    const last = () => String(s.responses.at(-1)?.body.text);
    await interact(T, "U0NOBODY01", `own:take:${id}`);
    expect(last()).toContain("Only people linked to GitNotify in this workspace");
    await interact(OTHER, "U0LINKED01", `own:take:${id}`);
    expect(last()).toContain("This workspace doesn't follow that repository.");
    await env.DB.prepare("UPDATE slack_routes SET paused = 1 WHERE team_id = ?").bind(T).run();
    await interact(T, "U0LINKED01", `own:take:${id}`);
    expect(last()).toContain("doesn't follow");
    expect(await owner(id)).toBe("Arsh1a");
    await env.DB.prepare("UPDATE slack_routes SET paused = 0 WHERE team_id = ?").bind(T).run();
    await env.DB.prepare("UPDATE incidents SET status = 'resolved' WHERE id = ?").bind(id).run();
    await interact(T, "U0LINKED01", `own:take:${id}`);
    expect(last()).toContain("already resolved");
    await interact(T, "U0LINKED01", "delete:everything");
    expect(last()).toContain("isn't recognised");
    for (const r of s.responses)
      expect(r.body).toMatchObject({ response_type: "ephemeral", replace_original: false });
  });

  it("answers only through Slack's own response_url; logs carry ids, never the URL or names", async () => {
    const T = "T5000000036";
    await follow(T, 9536, { deploys: "C0D9536" });
    await linkPerson(T, "U0TAKER001", "h1n054ur");
    const id = await seedIncident(9536);
    const s = stub();
    const log = vi.spyOn(console, "log");
    const warn = vi.spyOn(console, "warn");
    const { res } = await interact(T, "U0TAKER001", `own:take:${id}`, {
      responseUrl: "https://evil.example/hook",
    });
    expect(res.status).toBe(200);
    expect(await owner(id)).toBe("h1n054ur");
    expect(s.responses).toEqual([]);
    expect(s.github.filter((g) => g.includes("evil.example"))).toEqual([]);
    const out = logged([log, warn]);
    expect(out).toContain('"msg":"slack-interaction"');
    expect(out).toContain(T);
    expect(out).not.toContain("evil.example");
    expect(out).not.toContain("hooks.slack.com");
    expect(out).not.toContain("h1n054ur");
  });
});

describe("intents in Slack", () => {
  it("mention: the card in the repository's activity channel, mentioning only that linked person", async () => {
    const T = "T5000000041";
    await follow(T, 9541, { activity: "C0A9541", deploys: "C0D9541" });
    await linkPerson(T, "U0REVIEW01", "Arsh1a", "mention", 42667460);
    await linkPerson(T, "U0BYSTAND1", "h1n054ur", "mention");
    const s = stub();
    const jobs = reviewJobs("sp-mention", 9541);
    await consume(jobs);
    const posts = s.calls.filter((c) => c.method === "chat.postMessage");
    expect(posts).toHaveLength(1);
    const p = posts[0]!;
    expect(p.token).toBe("Bearer xoxb-1111-2222-test-bot-token");
    expect(p.args.channel).toBe("C0A9541");
    expect(p.args.text).toBe("<@U0REVIEW01>");
    expect(p.args.link_names).toBe("false");
    expect(p.args.unfurl_links).toBe("false");
    expect(p.args.blocks).toBeUndefined();
    expect(JSON.parse(p.args.attachments!)[0].blocks.length).toBeGreaterThan(0);
    expect(JSON.stringify(p.args).match(/<@/g)).toHaveLength(1);
    expect(s.methods()).not.toContain("conversations.open");
    expect(await sends(jobs[0]!.type === "intent" ? jobs[0]!.intent.key : "")).toEqual([
      `slack-mention:${T}:U0REVIEW01`,
    ]);

    // Retried (any reason): never sent twice.
    const again = stub();
    await consume(jobs, 2);
    expect(again.calls).toEqual([]);
  });

  it("dm: conversations.open then a post in the DM; off and unlinked: nothing", async () => {
    const T = "T5000000042";
    await follow(T, 9542, { activity: "C0A9542" });
    await linkPerson(T, "U0DMME0001", "Arsh1a", "dm");
    const s = stub();
    await consume(reviewJobs("sp-dm", 9542));
    expect(s.methods()).toEqual(["conversations.open", "chat.postMessage"]);
    expect(s.calls[0]!.args).toEqual({ users: "U0DMME0001" });
    expect(s.calls[1]!.args.channel).toBe("D0DMME0001");
    expect(s.calls[1]!.args.text).toBeUndefined();

    await env.DB.prepare("UPDATE slack_people SET notify = 'off' WHERE team_id = ?").bind(T).run();
    const off = stub();
    await consume(reviewJobs("sp-off", 9542));
    expect(off.calls).toEqual([]);

    const nobody = stub();
    await consume(reviewJobs("sp-nobody", 9542, { login: "stranger", id: 1 }));
    expect(nobody.calls).toEqual([]);
  });

  it("found by GitHub id after a login change; incidents go to the deploys channel", async () => {
    const T = "T5000000043";
    await follow(T, 9543, { activity: "C0A9543", deploys: "C0D9543" });
    await linkPerson(T, "U0RENAMED1", "old-login", "mention", 42667460);
    await linkPerson(T, "U0OWNER001", "h1n054ur", "mention");
    const s = stub();
    await consume(reviewJobs("sp-renamed", 9543));
    expect(s.calls.find((c) => c.method === "chat.postMessage")?.args.text).toBe("<@U0RENAMED1>");
    const inc = stub();
    await consume([handedJob("sp-inc", 9543, "h1n054ur")]);
    const post = inc.calls.find((c) => c.method === "chat.postMessage")!;
    expect(post.args.channel).toBe("C0D9543");
    expect(post.args.text).toBe("<@U0OWNER001>");
  });

  it("one intent reaches Discord and Slack; a Slack 429 retries the message without a second Discord send", async () => {
    const T = "T5000000044";
    const G = "500000000000000044";
    await seedGuild(G, {
      repoId: 9544,
      fullName: "o/r9544",
      channels: { activity: "g-a-9544" },
      people: ["Arsh1a"],
    });
    await env.DB.prepare("UPDATE discord_people SET notify = 'mention' WHERE guild_id = ?").bind(G).run();
    await follow(T, 9544, { activity: "C0A9544" });
    await linkPerson(T, "U0BOTH0001", "Arsh1a", "mention");
    const jobs = reviewJobs("sp-both", 9544);

    const limited = stub((c) =>
      c.method === "chat.postMessage"
        ? new Response(JSON.stringify({ ok: false, error: "ratelimited" }), {
            status: 429,
            headers: { "retry-after": "12" },
          })
        : undefined,
    );
    const first = await consume(jobs);
    expect(limited.discord.filter((d) => d.url.startsWith(hook("g-a-9544")))).toHaveLength(1);
    expect(first.retryMessages.length).toBe(1);
    expect(Object.values(first.delays)).toEqual([12]);

    const ok = stub();
    const second = await consume(jobs, 2);
    expect(ok.discord).toEqual([]);
    expect(ok.calls.filter((c) => c.method === "chat.postMessage")).toHaveLength(1);
    expect(second.retryMessages).toEqual([]);
  });

  it("paused routes, removed workspaces and Slack refusals: nothing sent or dropped, never retried; logs hold no titles", async () => {
    const [P, R, X] = ["T5000000045", "T5000000046", "T5000000047"];
    await follow(P, 9545, { activity: "C0A9545" }, { paused: true });
    await linkPerson(P, "U0PAUSED01", "Arsh1a");
    await follow(R, 9546, { activity: "C0A9546" }, { status: "removed" });
    await linkPerson(R, "U0REMOVE01", "Arsh1a");
    const none = stub();
    await consume(reviewJobs("sp-paused", 9545));
    await consume(reviewJobs("sp-removed", 9546));
    expect(none.calls).toEqual([]);

    await follow(X, 9547, { activity: "C0A9547" });
    await linkPerson(X, "U0REFUSE01", "Arsh1a", "dm");
    stub((c) =>
      c.method === "conversations.open" ? json(200, { ok: false, error: "user_disabled" }) : undefined,
    );
    const log = vi.spyOn(console, "log");
    const warn = vi.spyOn(console, "warn");
    const refused = await consume(reviewJobs("sp-refused", 9547));
    expect(refused.retryMessages).toEqual([]);
    expect(await sends("sp-refused")).toEqual([]);
    const out = logged([log, warn]);
    expect(out).toContain("user_disabled");
    expect(out).toContain('"msg":"intent"');
    expect(out).not.toContain(pullRequestEvent("review_requested").pull_request.title);
  });
});

describe("GitHub revocation and workspace purge", () => {
  it("revoking GitNotify on GitHub removes the person's Slack links everywhere", async () => {
    const [A, B] = ["T5000000051", "T5000000052"];
    await seedWorkspace(A);
    await seedWorkspace(B);
    await linkPerson(A, "U0REVOKE01", "octo", "dm", 555);
    await linkPerson(B, "U0REVOKE02", "octo", "mention", null);
    await linkPerson(B, "U0KEEPME01", "other", "mention", 556);
    // Model a genuine user revoke after the OAuth cleanup window.
    await env.DB.prepare("DELETE FROM self_revokes WHERE github_user_id = ?").bind(555).run();
    stub();
    const res = await deliver("github_app_authorization", {
      action: "revoked",
      sender: { id: 555, login: "octo" },
    });
    expect(res.status).toBe(202);
    expect(await person(A, "U0REVOKE01")).toBeNull();
    expect(await person(B, "U0REVOKE02")).toBeNull();
    expect(await person(B, "U0KEEPME01")).not.toBeNull();
  });

  it("a workspace removed for 30 days loses its people too", async () => {
    const T = "T5000000053";
    await seedWorkspace(T, { status: "removed", removedAt: Date.now() - 31 * 24 * 60 * 60 * 1000 });
    await linkPerson(T, "U0PURGE001", "octo");
    await purgeRemovedWorkspaces(env.DB);
    expect(await person(T, "U0PURGE001")).toBeNull();
  });
});
