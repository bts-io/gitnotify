import { env } from "cloudflare:test";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { Job } from "../../src/queue";
import { purgeRemovedWorkspaces } from "../../src/slack/health";
import { consume, deliver, fakeQueue } from "./helpers";
import { fakeSlack } from "./slack-fake";
import { BOT_TOKEN, commandBody, logged, seedWorkspace, slackPost } from "./slack-helpers";

const ADMIN = "UINSTALL01";
const RESPONSE_URL = "https://hooks.slack.com/commands/T0000000001/1/abc";
/** Every Slack Web API method setup and repair may call. Nothing reads messages or changes who can see a channel. */
const ALLOWED = new Set([
  "users.info",
  "conversations.create",
  "conversations.invite",
  "conversations.info",
  "conversations.setPurpose",
]);

async function command(text: string, team: string, user = ADMIN) {
  const q = fakeQueue();
  const res = await slackPost("/slack/commands", commandBody(text, { team, user }), {
    env: { ...env, NOTIFY: q.queue },
  });
  expect(res.status).toBe(200);
  const body = (await res.json()) as { response_type?: string; text?: string };
  return { ...body, text: body.text ?? "", sent: q.sent as (Job & Record<string, unknown>)[] };
}

/** A repository connected to the workspace, as the connect flow saves it. */
async function connectRepo(team: string, repoId: number, fullName: string, installationId = 11) {
  await env.DB.prepare(
    `INSERT OR REPLACE INTO slack_workspace_repos (team_id, repo_id, installation_id, full_name, connected_by_slack, connected_by_github, created_at)
     VALUES (?, ?, ?, ?, ?, 78293294, ?)`,
  )
    .bind(team, repoId, installationId, fullName, ADMIN, Date.now())
    .run();
}

/** What an earlier setup recorded: the layout and both routes. */
async function seedLayout(team: string, repoId: number, activity: string, deploys: string, needsRepair = 0) {
  const now = Date.now();
  await env.DB.batch([
    env.DB.prepare(
      "INSERT OR REPLACE INTO slack_layouts (team_id, repo_id, activity_channel_id, deploys_channel_id, created_by, created_at) VALUES (?, ?, ?, ?, ?, ?)",
    ).bind(team, repoId, activity, deploys, ADMIN, now),
    env.DB.prepare(
      "INSERT OR REPLACE INTO slack_routes (team_id, repo_id, kind, channel_id, paused, needs_repair, created_at) VALUES (?, ?, 'activity', ?, ?, ?, ?)",
    ).bind(team, repoId, activity, needsRepair, needsRepair, now),
    env.DB.prepare(
      "INSERT OR REPLACE INTO slack_routes (team_id, repo_id, kind, channel_id, paused, needs_repair, created_at) VALUES (?, ?, 'deploys', ?, 0, 0, ?)",
    ).bind(team, repoId, deploys, now),
  ]);
}

const routes = async (team: string, repoId: number) =>
  (
    await env.DB.prepare(
      "SELECT kind, channel_id, paused, needs_repair FROM slack_routes WHERE team_id = ? AND repo_id = ? ORDER BY kind",
    )
      .bind(team, repoId)
      .all<{ kind: string; channel_id: string; paused: number; needs_repair: number }>()
  ).results;

const layout = (team: string, repoId: number) =>
  env.DB.prepare(
    "SELECT activity_channel_id, deploys_channel_id, created_by FROM slack_layouts WHERE team_id = ? AND repo_id = ?",
  )
    .bind(team, repoId)
    .first<{ activity_channel_id: string | null; deploys_channel_id: string | null; created_by: string }>();

afterEach(() => vi.restoreAllMocks());

describe("/gitnotify setup", () => {
  it("creates two private channels per connected repository, invites only the admin who ran it, and routes them", async () => {
    const TEAM = "TSETUP0001";
    const slack = fakeSlack();
    const log = vi.spyOn(console, "log");
    await seedWorkspace(TEAM, { installedBy: ADMIN });
    await connectRepo(TEAM, 501, "h1n054ur/PingFlare");

    const reply = await command("setup", TEAM);
    expect(reply.response_type).toBe("ephemeral");
    expect(reply.text).toMatch(/Creating channels/);
    expect(reply.sent).toHaveLength(1);
    expect(reply.sent[0]).toMatchObject({ type: "slack-setup", teamId: TEAM, userId: ADMIN });
    // Nothing was built inside Slack's 3 seconds.
    expect(slack.methods().filter((m) => m !== "users.info")).toEqual([]);

    const result = await consume(reply.sent);
    expect(result.retryMessages).toEqual([]);
    const creates = slack.calls.filter((c) => c.method === "conversations.create");
    expect(creates.map((c) => c.args.name)).toEqual(["gn-pingflare-activity", "gn-pingflare-deploys"]);
    expect(creates.every((c) => c.args.is_private === "true")).toBe(true);
    expect(slack.calls.every((c) => c.token === `Bearer ${BOT_TOKEN}`)).toBe(true);
    const invites = slack.calls.filter((c) => c.method === "conversations.invite");
    expect(invites.map((c) => [c.args.channel, c.args.users])).toEqual([
      ["C100", ADMIN],
      ["C101", ADMIN],
    ]);
    expect(slack.methods().every((m) => ALLOWED.has(m))).toBe(true);

    expect(await routes(TEAM, 501)).toEqual([
      { kind: "activity", channel_id: "C100", paused: 0, needs_repair: 0 },
      { kind: "deploys", channel_id: "C101", paused: 0, needs_repair: 0 },
    ]);
    expect(await layout(TEAM, 501)).toEqual({
      activity_channel_id: "C100",
      deploys_channel_id: "C101",
      created_by: ADMIN,
    });
    const tracked = await env.DB.prepare("SELECT full_name FROM repo_settings WHERE repo_id = 501").first();
    expect(tracked).toEqual({ full_name: "h1n054ur/PingFlare" });

    expect(slack.responses).toHaveLength(1);
    expect(slack.responses[0]!.url).toBe(RESPONSE_URL);
    expect(slack.responses[0]!.body.response_type).toBe("ephemeral");
    const text = slack.responses[0]!.body.text ?? "";
    expect(text).toMatch(/GitNotify is set up/);
    expect(text).toContain("h1n054ur/PingFlare");
    expect(text).toContain("<#C100>");
    expect(text).toContain("<#C101>");

    // Nothing from the response_url, the repository or the channel names reaches a log.
    const logs = logged([log]);
    for (const s of [RESPONSE_URL, "PingFlare", "gn-pingflare", BOT_TOKEN]) expect(logs).not.toContain(s);
  });

  it("builds every pending repository in one run and leaves routed ones alone", async () => {
    const TEAM = "TSETUP0002";
    const slack = fakeSlack();
    await seedWorkspace(TEAM, { installedBy: ADMIN });
    await connectRepo(TEAM, 502, "o/one");
    await connectRepo(TEAM, 503, "o/two");
    await connectRepo(TEAM, 504, "o/done");
    await seedLayout(TEAM, 504, "C800", "C801");
    const reply = await command("setup", TEAM);
    await consume(reply.sent);
    const names = slack.calls.filter((c) => c.method === "conversations.create").map((c) => c.args.name);
    expect(names.sort()).toEqual(["gn-one-activity", "gn-one-deploys", "gn-two-activity", "gn-two-deploys"]);
    expect(await routes(TEAM, 502)).toHaveLength(2);
    expect(await routes(TEAM, 503)).toHaveLength(2);
  });

  it("takes the next free name when Slack says a name is taken", async () => {
    const TEAM = "TSETUP0003";
    const slack = fakeSlack({ taken: ["gn-pingflare-activity", "gn-pingflare-2-activity"] });
    await seedWorkspace(TEAM, { installedBy: ADMIN });
    await connectRepo(TEAM, 505, "other/PingFlare");
    await consume((await command("setup", TEAM)).sent);
    const created = slack.calls.filter((c) => c.method === "conversations.create").map((c) => c.args.name);
    expect(created).toEqual([
      "gn-pingflare-activity",
      "gn-pingflare-2-activity",
      "gn-pingflare-3-activity",
      "gn-pingflare-deploys",
    ]);
    expect((await routes(TEAM, 505)).map((r) => r.kind)).toEqual(["activity", "deploys"]);
  });

  it("gives up on a repository after five taken names, and says so", async () => {
    const TEAM = "TSETUP0004";
    const taken = [
      "gn-x-activity",
      "gn-x-2-activity",
      "gn-x-3-activity",
      "gn-x-4-activity",
      "gn-x-5-activity",
    ];
    const slack = fakeSlack({ taken });
    await seedWorkspace(TEAM, { installedBy: ADMIN });
    await connectRepo(TEAM, 506, "o/x");
    await consume((await command("setup", TEAM)).sent);
    expect(slack.calls.filter((c) => c.method === "conversations.create")).toHaveLength(5);
    expect(await routes(TEAM, 506)).toEqual([]);
    const text = slack.responses[0]?.body.text ?? "";
    expect(text).toMatch(/finished with problems/);
    expect(text).toContain("o/x");
  });

  it("reports Slack's refusal (a workspace that restricts private channels) and routes nothing", async () => {
    const TEAM = "TSETUP0005";
    const slack = fakeSlack({ createError: "restricted_action" });
    await seedWorkspace(TEAM, { installedBy: ADMIN });
    await connectRepo(TEAM, 507, "o/blocked");
    await consume((await command("setup", TEAM)).sent);
    expect(await routes(TEAM, 507)).toEqual([]);
    const text = slack.responses[0]?.body.text ?? "";
    expect(text).toMatch(/finished with problems/);
    expect(text).toContain("restricted_action");
  });

  it("is resumable: a long 429 retries the job later, and the rerun creates only what is missing", async () => {
    const TEAM = "TSETUP0006";
    const slack = fakeSlack({ limitCreate: { nth: 2, after: "30" } });
    await seedWorkspace(TEAM, { installedBy: ADMIN });
    await connectRepo(TEAM, 508, "o/resume");
    const jobs = (await command("setup", TEAM)).sent;
    const first = await consume(jobs);
    expect(first.retryMessages).toHaveLength(1);
    expect(Object.values(first.delays)).toEqual([30]);
    expect(slack.responses).toEqual([]);
    expect((await layout(TEAM, 508))?.activity_channel_id).toBe("C100");

    await consume(jobs, 2);
    const names = slack.calls.filter((c) => c.method === "conversations.create").map((c) => c.args.name);
    expect(names).toEqual(["gn-resume-activity", "gn-resume-deploys", "gn-resume-deploys"]);
    expect((await routes(TEAM, 508)).map((r) => r.channel_id)).toEqual(["C100", "C101"]);
    expect(slack.responses).toHaveLength(1);
  });

  it("only answers through a response_url on hooks.slack.com", async () => {
    const TEAM = "TSETUP0007";
    const slack = fakeSlack();
    await seedWorkspace(TEAM, { installedBy: ADMIN });
    await connectRepo(TEAM, 509, "o/elsewhere");
    const [job] = (await command("setup", TEAM)).sent;
    await consume([{ ...job, responseUrl: "https://evil.example/hook" } as unknown as Job]);
    expect(slack.github.some((c) => c.includes("evil.example"))).toBe(false);
    expect(slack.responses).toEqual([]);
    expect(await routes(TEAM, 509)).toHaveLength(2);
  });

  it("says what to do when there is nothing to set up, without queueing anything", async () => {
    const TEAM = "TSETUP0008";
    fakeSlack();
    await seedWorkspace(TEAM, { installedBy: ADMIN });
    const none = await command("setup", TEAM);
    expect(none.text).toContain("Connect repositories first with `/gitnotify connect`");
    expect(none.sent).toEqual([]);
    await connectRepo(TEAM, 510, "o/routed");
    await seedLayout(TEAM, 510, "C810", "C811");
    const all = await command("setup", TEAM);
    expect(all.text).toMatch(/already has its channels/);
    expect(all.sent).toEqual([]);
  });

  it("refuses a plain member (decision 3), without queueing anything", async () => {
    const TEAM = "TSETUP0009";
    fakeSlack({ roles: { UMEMBER001: "member" } });
    await seedWorkspace(TEAM, { installedBy: ADMIN });
    await connectRepo(TEAM, 511, "o/x");
    const reply = await command("setup", TEAM, "UMEMBER001");
    expect(reply.text).toMatch(/workspace admin or owner/);
    expect(reply.sent).toEqual([]);
  });
});

describe("/gitnotify repair", () => {
  it("recreates a missing channel as a new private one, repoints its route, and leaves the rest", async () => {
    const TEAM = "TREPAIR001";
    const slack = fakeSlack();
    slack.existing("C900", "gn-fix-activity");
    slack.existing("C901", "gn-fix-deploys", [ADMIN]);
    await seedWorkspace(TEAM, { installedBy: ADMIN });
    await connectRepo(TEAM, 601, "o/fix");
    await seedLayout(TEAM, 601, "C900", "C901", 1);
    slack.remove("C900");

    const reply = await command("repair", TEAM);
    expect(reply.response_type).toBe("ephemeral");
    expect(reply.text).toMatch(/Checking/);
    expect(reply.sent[0]).toMatchObject({ type: "slack-repair", teamId: TEAM, userId: ADMIN });
    await consume(reply.sent);

    const creates = slack.calls.filter((c) => c.method === "conversations.create");
    expect(creates.length).toBeGreaterThanOrEqual(1);
    expect(creates.every((c) => c.args.is_private === "true")).toBe(true);
    expect(creates.at(-1)!.args.name).toMatch(/^gn-fix(-\d)?-activity$/);
    const fresh = (await routes(TEAM, 601)).find((r) => r.kind === "activity")!;
    expect(fresh.channel_id).not.toBe("C900");
    expect(fresh).toMatchObject({ paused: 0, needs_repair: 0 });
    expect((await routes(TEAM, 601)).find((r) => r.kind === "deploys")?.channel_id).toBe("C901");
    expect((await layout(TEAM, 601))?.activity_channel_id).toBe(fresh.channel_id);
    const text = slack.responses[0]?.body.text ?? "";
    expect(text).toMatch(/GitNotify repair/);
    expect(text).toMatch(/restored/);
    expect(text).toContain(`<#${fresh.channel_id}>`);
  });

  it.each([
    { scopes: [], lookup: "missing_scope" },
    { scopes: ["channels:read"], lookup: "public channel details" },
  ])(
    "replaces a channel made public and leaves it alone when the lookup returns $lookup",
    async ({ scopes }) => {
      const TEAM = "TREPAIR002";
      const slack = fakeSlack({ scopes });
      slack.existing("C910", "gn-open-activity", [ADMIN]);
      slack.existing("C911", "gn-open-deploys", [ADMIN]);
      await seedWorkspace(TEAM, { installedBy: ADMIN });
      await connectRepo(TEAM, 602, "o/open");
      await seedLayout(TEAM, 602, "C910", "C911");
      slack.publicize("C910");

      const result = await consume((await command("repair", TEAM)).sent);
      expect(result.retryMessages).toEqual([]);
      const activity = (await routes(TEAM, 602)).find((r) => r.kind === "activity")!;
      expect(activity.channel_id).not.toBe("C910");
      expect(activity).toMatchObject({ paused: 0, needs_repair: 0 });
      expect(slack.channels.get(activity.channel_id)?.private).toBe(true);
      expect(await layout(TEAM, 602)).toMatchObject({
        activity_channel_id: activity.channel_id,
        deploys_channel_id: "C911",
      });
      // The public channel got the probe and nothing else: GitNotify neither posts to it nor changes it.
      expect(slack.calls.filter((c) => c.args.channel === "C910").map((c) => c.method)).toEqual([
        "conversations.info",
      ]);
      expect(slack.channels.get("C910")).toEqual({
        name: "gn-open-activity",
        private: false,
        members: new Set([ADMIN]),
      });
      const text = slack.responses[0]?.body.text ?? "";
      expect(text).toMatch(/made public/);
      expect(text).toContain(`<#${activity.channel_id}>`);
    },
  );

  it("only ever creates private channels and invites only the admin who ran it", async () => {
    const TEAM = "TREPAIR003";
    const slack = fakeSlack({ roles: { UADMIN0003: "admin" } });
    slack.existing("C920", "gn-a-activity");
    slack.existing("C921", "gn-a-deploys");
    await seedWorkspace(TEAM, { installedBy: ADMIN });
    await connectRepo(TEAM, 603, "o/a");
    await seedLayout(TEAM, 603, "C920", "C921");
    slack.remove("C920");
    slack.remove("C921");
    await consume((await command("repair", TEAM, "UADMIN0003")).sent);
    expect(slack.methods().every((m) => ALLOWED.has(m))).toBe(true);
    expect(
      slack.calls
        .filter((c) => c.method === "conversations.create")
        .every((c) => c.args.is_private === "true"),
    ).toBe(true);
    expect(
      slack.calls
        .filter((c) => c.method === "conversations.invite")
        .every((c) => c.args.users === "UADMIN0003"),
    ).toBe(true);
  });

  it("reports healthy channels as fine and creates nothing", async () => {
    const TEAM = "TREPAIR004";
    const slack = fakeSlack();
    slack.existing("C930", "gn-ok-activity", [ADMIN]);
    slack.existing("C931", "gn-ok-deploys", [ADMIN]);
    await seedWorkspace(TEAM, { installedBy: ADMIN });
    await connectRepo(TEAM, 604, "o/ok");
    await seedLayout(TEAM, 604, "C930", "C931");
    await consume((await command("repair", TEAM)).sent);
    expect(slack.methods()).not.toContain("conversations.create");
    expect(slack.responses[0]?.body.text ?? "").toMatch(/fine/);
  });

  it("leaves healthy channels alone, preserves unrelated pauses, and clears stale repair flags", async () => {
    const TEAM = "TREPAIR006";
    const slack = fakeSlack();
    slack.existing("C940", "gn-healthy-activity");
    slack.existing("C941", "gn-healthy-deploys");
    await seedWorkspace(TEAM, { installedBy: ADMIN });
    await connectRepo(TEAM, 605, "o/healthy");
    await seedLayout(TEAM, 605, "C940", "C941", 1);
    await env.DB.prepare(
      "UPDATE slack_routes SET paused = 1 WHERE team_id = ? AND repo_id = ? AND kind = 'deploys'",
    )
      .bind(TEAM, 605)
      .run();

    await consume((await command("repair", TEAM)).sent);

    expect.soft(slack.methods()).not.toContain("conversations.invite");
    expect.soft(slack.methods()).not.toContain("conversations.setPurpose");
    expect.soft(slack.methods()).not.toContain("conversations.create");
    expect.soft(await routes(TEAM, 605)).toEqual([
      { kind: "activity", channel_id: "C940", paused: 0, needs_repair: 0 },
      { kind: "deploys", channel_id: "C941", paused: 1, needs_repair: 0 },
    ]);
    expect(slack.responses[0]?.body.text ?? "").toMatch(/fine/);
  });

  it("resumes repair with the private channel saved before its route was updated", async () => {
    const TEAM = "TREPAIR008";
    const slack = fakeSlack();
    slack.existing("C960", "gn-resume-activity", [ADMIN]);
    slack.existing("C961", "gn-resume-deploys", [ADMIN]);
    slack.existing("C962", "gn-resume-2-activity");
    await seedWorkspace(TEAM, { installedBy: ADMIN });
    await connectRepo(TEAM, 607, "o/resume");
    await seedLayout(TEAM, 607, "C960", "C961", 1);
    await env.DB.prepare("UPDATE slack_layouts SET activity_channel_id = ? WHERE team_id = ? AND repo_id = ?")
      .bind("C962", TEAM, 607)
      .run();

    const result = await consume((await command("repair", TEAM)).sent);

    expect(result.retryMessages).toEqual([]);
    expect(await routes(TEAM, 607)).toEqual([
      { kind: "activity", channel_id: "C962", paused: 0, needs_repair: 0 },
      { kind: "deploys", channel_id: "C961", paused: 0, needs_repair: 0 },
    ]);
    expect(await layout(TEAM, 607)).toEqual({
      activity_channel_id: "C962",
      deploys_channel_id: "C961",
      created_by: ADMIN,
    });
    expect(slack.methods()).not.toContain("conversations.create");
    expect(slack.calls.filter((c) => c.args.channel === "C960")).toEqual([]);
    expect(slack.channels.get("C960")).toEqual({
      name: "gn-resume-activity",
      private: true,
      members: new Set([ADMIN]),
    });
  });

  it.each(["internal_error", "fatal_error", "invalid_auth", "bad_response"])(
    "preserves routes and layout when conversations.info reports %s",
    async (error) => {
      const TEAM = "TREPAIR007";
      const slack = fakeSlack();
      slack.existing("C950", "gn-error-activity");
      slack.existing("C951", "gn-error-deploys");
      await seedWorkspace(TEAM, { installedBy: ADMIN });
      await connectRepo(TEAM, 606, "o/error");
      await seedLayout(TEAM, 606, "C950", "C951", 1);
      const beforeRoutes = await routes(TEAM, 606);
      const beforeLayout = await layout(TEAM, 606);
      const fakeFetch = vi.mocked(fetch).getMockImplementation()!;
      vi.mocked(fetch).mockImplementation(async (input, init) => {
        const url = String(input instanceof Request ? input.url : input);
        if (url === "https://slack.com/api/conversations.info") return Response.json({ ok: false, error });
        return fakeFetch(input, init);
      });

      await consume((await command("repair", TEAM)).sent);

      expect.soft(await routes(TEAM, 606)).toEqual(beforeRoutes);
      expect.soft(await layout(TEAM, 606)).toEqual(beforeLayout);
      expect.soft(slack.methods()).not.toContain("conversations.create");
      expect(slack.responses[0]?.body.text ?? "").toContain(error);
    },
  );

  it.each([
    {
      failure: "HTTP 429",
      delay: 45,
      respond: () => new Response(null, { status: 429, headers: { "retry-after": "45" } }),
    },
    { failure: "HTTP 503", delay: 30, respond: () => new Response(null, { status: 503 }) },
    {
      failure: "a network error",
      delay: 30,
      respond: () => {
        throw new TypeError("Network request failed");
      },
    },
  ])(
    "retries repair without changing routes or layout when conversations.info fails with $failure",
    async ({ delay, respond }) => {
      const TEAM = "TREPAIR009";
      const slack = fakeSlack();
      slack.existing("C970", "gn-retry-activity", [ADMIN]);
      slack.existing("C971", "gn-retry-deploys", [ADMIN]);
      await seedWorkspace(TEAM, { installedBy: ADMIN });
      await connectRepo(TEAM, 608, "o/retry");
      await seedLayout(TEAM, 608, "C970", "C971");
      await env.DB.prepare(
        "UPDATE slack_routes SET paused = 1, needs_repair = 1 WHERE team_id = ? AND repo_id = ? AND kind = 'deploys'",
      )
        .bind(TEAM, 608)
        .run();
      const beforeRoutes = await routes(TEAM, 608);
      const beforeLayout = await layout(TEAM, 608);
      const fakeFetch = vi.mocked(fetch).getMockImplementation()!;
      vi.mocked(fetch).mockImplementation(async (input, init) => {
        const url = String(input instanceof Request ? input.url : input);
        if (url === "https://slack.com/api/conversations.info") return respond();
        return fakeFetch(input, init);
      });

      const result = await consume((await command("repair", TEAM)).sent);

      expect(result.retryMessages).toHaveLength(1);
      expect(Object.values(result.delays)).toEqual([delay]);
      expect(await routes(TEAM, 608)).toEqual(beforeRoutes);
      expect(await layout(TEAM, 608)).toEqual(beforeLayout);
      expect(slack.methods()).not.toContain("conversations.create");
      expect(slack.responses).toEqual([]);
    },
  );

  it("says so when nothing was set up, and refuses a plain member", async () => {
    const TEAM = "TREPAIR005";
    const slack = fakeSlack({ roles: { UMEMBER001: "member" } });
    await seedWorkspace(TEAM, { installedBy: ADMIN });
    await consume((await command("repair", TEAM)).sent);
    expect(slack.responses[0]?.body.text ?? "").toContain(
      "Nothing set up by `/gitnotify setup` in this workspace yet.",
    );
    const refused = await command("repair", TEAM, "UMEMBER001");
    expect(refused.text).toMatch(/workspace admin or owner/);
    expect(refused.sent).toEqual([]);
  });
});

describe("/gitnotify status and help after S3", () => {
  it("lists followed repositories with their channels, and connected ones still waiting for setup", async () => {
    const TEAM = "TSTATUS001";
    fakeSlack();
    await seedWorkspace(TEAM, { installedBy: ADMIN });
    await connectRepo(TEAM, 701, "o/followed");
    await connectRepo(TEAM, 702, "o/pending");
    await seedLayout(TEAM, 701, "C700", "C701", 1);
    const text = (await command("status", TEAM)).text;
    expect(text).toContain("o/followed");
    expect(text).toContain("<#C700>");
    expect(text).toContain("<#C701>");
    expect(text).toMatch(/needs `\/gitnotify repair`/);
    expect(text).toContain("o/pending");
    expect(text).toContain("/gitnotify setup");
    expect(text).not.toMatch(/Follows nothing yet/);
  });

  it("is for workspace admins and owners, like Discord's Manage Server status", async () => {
    const TEAM = "TSTATUS002";
    fakeSlack({ roles: { UMEMBER001: "member" } });
    await seedWorkspace(TEAM, { installedBy: ADMIN });
    expect((await command("status", TEAM, "UMEMBER001")).text).toMatch(/workspace admin or owner/);
  });

  it("help no longer marks connect, setup and repair as coming soon", async () => {
    fakeSlack();
    await seedWorkspace("TSTATUS003", { installedBy: ADMIN });
    const lines = (await command("help", "TSTATUS003")).text.split("\n");
    for (const sub of ["connect", "setup", "repair", "link", "notify", "forget-me"]) {
      const line = lines.find((l) => l.includes(`/gitnotify ${sub}\``));
      expect(line, sub).toBeTruthy();
      expect(line, sub).not.toMatch(/coming soon/i);
    }
  });
});

describe("removal and GitHub access changes", () => {
  it("purging a removed workspace deletes its repositories, routes, layouts and Slack links", async () => {
    const GONE = "TPURGE0001";
    const KEPT = "TPURGE0002";
    await seedWorkspace(GONE, {
      status: "removed",
      token: null,
      removedAt: Date.now() - 31 * 24 * 60 * 60 * 1000,
    });
    await seedWorkspace(KEPT);
    for (const team of [GONE, KEPT]) {
      await connectRepo(team, 801, "o/purge");
      await seedLayout(team, 801, `${team}-a`, `${team}-d`);
    }
    const now = Date.now();
    for (const [nonce, platform] of [
      ["p".repeat(43), "slack"],
      ["q".repeat(43), "discord"],
    ])
      await env.DB.prepare(
        "INSERT INTO link_sessions (nonce, platform, space_id, user_id, purpose, created_at, expires_at) VALUES (?, ?, ?, 'U1', 'connect', ?, ?)",
      )
        .bind(nonce, platform, GONE, now, now + 600_000)
        .run();

    expect(await purgeRemovedWorkspaces(env.DB)).toBe(1);
    for (const table of ["slack_workspace_repos", "slack_routes", "slack_layouts"]) {
      const count = async (team: string) =>
        (
          await env.DB.prepare(`SELECT count(*) n FROM ${table} WHERE team_id = ?`)
            .bind(team)
            .first<{ n: number }>()
        )?.n;
      expect(await count(GONE), table).toBe(0);
      expect(await count(KEPT), table).toBeGreaterThan(0);
    }
    const links = await env.DB.prepare("SELECT platform FROM link_sessions WHERE space_id = ?")
      .bind(GONE)
      .all();
    expect(links.results).toEqual([{ platform: "discord" }]);
  });

  it("a suspended installation pauses Slack routes, unsuspending resumes, removal deletes them", async () => {
    const TEAM = "TACCESS001";
    await seedWorkspace(TEAM);
    await connectRepo(TEAM, 4242, "o/access", 4343);
    await seedLayout(TEAM, 4242, "C4242a", "C4242d");
    await env.DB.prepare(
      "INSERT INTO repos (repo_id, full_name, installation_id, updated_at) VALUES (4242, 'o/access', 4343, 0) ON CONFLICT DO UPDATE SET installation_id = 4343",
    ).run();
    const installation = { id: 4343, account: { login: "o" } };
    await deliver("installation", { action: "suspend", installation });
    expect((await routes(TEAM, 4242)).every((r) => r.paused === 1)).toBe(true);
    await deliver("installation", { action: "unsuspend", installation });
    expect((await routes(TEAM, 4242)).every((r) => r.paused === 0)).toBe(true);
    await deliver("installation_repositories", {
      action: "removed",
      installation: { id: 4343 },
      repositories_removed: [{ id: 4242, full_name: "o/access" }],
    });
    expect(await routes(TEAM, 4242)).toEqual([]);
    const left = await env.DB.prepare("SELECT count(*) n FROM slack_workspace_repos WHERE team_id = ?")
      .bind(TEAM)
      .first<{ n: number }>();
    expect(left?.n).toBe(0);
  });
});
