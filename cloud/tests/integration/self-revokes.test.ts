import { createExecutionContext, env, waitOnExecutionContext } from "cloudflare:test";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { personByDiscord, savePerson } from "../../src/discord/store";
import worker from "../../src/index";
import { type Platform as AnyPlatform, createLinkSession } from "../../src/shared/link";

/** The self-revoke tests cover the Discord and Slack sign-ins. */
type Platform = Exclude<AnyPlatform, "telegram">;

import { isSelfRevoke, noteSelfRevoke, SELF_REVOKE_WINDOW_MS } from "../../src/shared/self-revokes";
import { saveSlackPerson, slackPersonByUser } from "../../src/slack/people";
import { deliver, json } from "./helpers";
import { seedWorkspace } from "./slack-helpers";

afterEach(() => vi.restoreAllMocks());

const GITHUB_USER = { id: 555, login: "octo" };
const SPACE = { discord: "770000000000000003", slack: "T5000000054" };
const USER = { discord: "u-self-revoke", slack: "U0SELFREV01" };

beforeEach(async () => {
  await env.DB.batch([
    env.DB.prepare("DELETE FROM self_revokes WHERE github_user_id = ?").bind(GITHUB_USER.id),
    env.DB.prepare("DELETE FROM discord_people WHERE guild_id = ?").bind(SPACE.discord),
    env.DB.prepare("DELETE FROM slack_people WHERE team_id = ?").bind(SPACE.slack),
  ]);
});

async function saveLink(platform: Platform) {
  if (platform === "discord") {
    await savePerson(env.DB, {
      guildId: SPACE.discord,
      discordUserId: USER.discord,
      githubLogin: GITHUB_USER.login,
      githubUserId: GITHUB_USER.id,
      notify: "dm",
    });
  } else {
    await saveSlackPerson(env.DB, {
      teamId: SPACE.slack,
      slackUserId: USER.slack,
      githubLogin: GITHUB_USER.login,
      githubUserId: GITHUB_USER.id,
      notify: "dm",
    });
  }
}

async function linked(platform: Platform) {
  return platform === "discord"
    ? personByDiscord(env.DB, SPACE.discord, USER.discord)
    : slackPersonByUser(env.DB, SPACE.slack, USER.slack);
}

async function callback(platform: Platform, purpose: "link" | "connect") {
  if (platform === "slack") await seedWorkspace(SPACE.slack);
  const nonce = await createLinkSession(
    env.DB,
    { platform, spaceId: SPACE[platform], userId: USER[platform] },
    Date.now(),
    purpose,
  );
  const ctx = createExecutionContext();
  const res = await worker.fetch(
    new Request(`https://api.gitnotify.app/oauth/github?code=c&state=${nonce}`, {
      headers: { cookie: `gn_link=${nonce}` },
    }) as never,
    env,
    ctx,
  );
  await waitOnExecutionContext(ctx);
  return res;
}

function github(opts: { userStatus?: number; installationsStatus?: number } = {}) {
  const markers: ({ at: number } | null)[] = [];
  const fetch = vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
    const url = String(input instanceof Request ? input.url : input);
    if (url.endsWith("/login/oauth/access_token")) return json(200, { access_token: "gho_test" });
    if (url.endsWith("/user")) return json(opts.userStatus ?? 200, GITHUB_USER);
    if (url.includes("/user/installations?"))
      return json(opts.installationsStatus ?? 200, { installations: [] });
    if (url.includes("/applications/")) {
      markers.push(
        await env.DB.prepare("SELECT at FROM self_revokes WHERE github_user_id = ?")
          .bind(GITHUB_USER.id)
          .first<{ at: number }>(),
      );
      return new Response(null, { status: 204 });
    }
    return json(404, {});
  });
  return { fetch, markers };
}

const revoked = () => deliver("github_app_authorization", { action: "revoked", sender: GITHUB_USER });

describe.each(["discord", "slack"] as const)("%s self revocation", (platform) => {
  it.each(["link", "connect"] as const)(
    "keeps the link after a %s callback revokes its token",
    async (purpose) => {
      if (purpose === "connect") await saveLink(platform);
      const { fetch, markers } = github();
      const log = vi.spyOn(console, "log");
      const res = await callback(platform, purpose);
      expect(res.status).toBe(purpose === "link" ? 200 : 302);
      expect(await linked(platform)).toMatchObject({ githubUserId: 555 });
      expect(fetch.mock.calls.some(([, init]) => init?.method === "DELETE")).toBe(true);
      expect(markers).toEqual([{ at: expect.any(Number) }]);

      expect((await revoked()).status).toBe(202);
      expect(await linked(platform)).toMatchObject({ githubUserId: 555 });
      expect(log).toHaveBeenCalledWith(expect.objectContaining({ outcome: "authorization-revoked-self" }));
      // A duplicate or delayed self-revoke delivery must still be ignored during the window.
      expect((await revoked()).status).toBe(202);
      expect(await linked(platform)).toMatchObject({ githubUserId: 555 });
    },
  );

  it.each(["link", "connect"] as const)(
    "still revokes the token when the marker write fails during %s",
    async (purpose) => {
      const { fetch, markers } = github();
      const warn = vi.spyOn(console, "warn");
      const prepare = env.DB.prepare.bind(env.DB);
      vi.spyOn(env.DB, "prepare").mockImplementation((sql) => {
        if (sql.startsWith("INSERT INTO self_revokes")) throw new Error("marker write failed");
        return prepare(sql);
      });

      const res = await callback(platform, purpose);
      expect(
        fetch.mock.calls.filter(([, init]) => init?.method === "DELETE").map(([input]) => String(input)),
      ).toEqual(["https://api.github.com/applications/Iv-test-client/token"]);
      expect(markers).toEqual([null]);
      expect(res.status).toBe(purpose === "link" ? 200 : 302);
      expect(warn.mock.calls).toEqual([[{ msg: "self-revoke", outcome: "note-failed" }]]);
    },
  );

  it.each(["absent", "expired"])("removes links when the self-revoke marker is %s", async (marker) => {
    await saveLink(platform);
    if (marker === "expired") {
      await env.DB.prepare("INSERT INTO self_revokes (github_user_id, at) VALUES (?, ?)")
        .bind(GITHUB_USER.id, Date.now() - 120_001)
        .run();
    }
    expect((await revoked()).status).toBe(202);
    expect(await linked(platform)).toBeFalsy();
  });

  it.each(["link", "connect"] as const)(
    "still revokes an unidentified token after a failed %s user lookup",
    async (purpose) => {
      const { fetch, markers } = github({ userStatus: 502 });
      expect((await callback(platform, purpose)).status).toBe(500);
      expect(fetch.mock.calls.some(([, init]) => init?.method === "DELETE")).toBe(true);
      expect(markers).toEqual([null]);
    },
  );

  it("marks the known user before revoking even when repository proof fails", async () => {
    await saveLink(platform);
    const { markers } = github({ installationsStatus: 502 });
    expect((await callback(platform, "connect")).status).toBe(500);
    expect(markers).toEqual([{ at: expect.any(Number) }]);
    expect((await revoked()).status).toBe(202);
    expect(await linked(platform)).toMatchObject({ githubUserId: 555 });
  });
});

describe("self-revoke markers", () => {
  it("includes exactly 120 seconds and expires one millisecond later", async () => {
    const now = 1_000_000;
    await noteSelfRevoke(env.DB, GITHUB_USER.id, now);
    expect(await isSelfRevoke(env.DB, GITHUB_USER.id, now + SELF_REVOKE_WINDOW_MS)).toBe(true);
    expect(await isSelfRevoke(env.DB, GITHUB_USER.id, now + SELF_REVOKE_WINDOW_MS + 1)).toBe(false);
    expect(await isSelfRevoke(env.DB, 556, now)).toBe(false);
  });

  it("refreshes an existing marker and prunes expired rows", async () => {
    const now = Date.now();
    await noteSelfRevoke(env.DB, 556, now - SELF_REVOKE_WINDOW_MS - 1);
    await noteSelfRevoke(env.DB, GITHUB_USER.id, now - SELF_REVOKE_WINDOW_MS);
    await noteSelfRevoke(env.DB, GITHUB_USER.id, now);
    expect(
      await env.DB.prepare("SELECT at FROM self_revokes WHERE github_user_id = ?")
        .bind(GITHUB_USER.id)
        .first(),
    ).toEqual({ at: now });
    expect(await isSelfRevoke(env.DB, GITHUB_USER.id, now + SELF_REVOKE_WINDOW_MS)).toBe(true);
    expect(await env.DB.prepare("SELECT 1 FROM self_revokes WHERE github_user_id = 556").first()).toBeNull();
  });
});
