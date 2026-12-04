import { createExecutionContext, env, waitOnExecutionContext } from "cloudflare:test";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { createLinkSession } from "../../src/discord/store";
import worker from "../../src/index";
import { REPO, REPO_ID } from "../fixtures/github";
import { deliver, G1, json, seedGuild } from "./helpers";

const GUILD = "700000000000000007";
const BASE = "https://api.gitnotify.app";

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

/** GitHub: the user is admin on repo 1 (installation 11) and only a reader on repo 2. */
function github() {
  const calls: string[] = [];
  vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
    const url = String(input instanceof Request ? input.url : input);
    calls.push(`${init?.method ?? "GET"} ${url}`);
    if (url === "https://github.com/login/oauth/access_token") return json(200, { access_token: "gho_test" });
    if (url.endsWith("/user")) return json(200, { id: 78293294, login: "h1n054ur" });
    if (url.includes("/user/installations?")) return json(200, { installations: [{ id: 11 }] });
    if (url.includes("/user/installations/11/repositories"))
      return json(200, {
        repositories: [
          { id: 1, full_name: "h1n054ur/admin-repo", private: false, permissions: { admin: true } },
          { id: 2, full_name: "someone/read-only", private: true, permissions: { admin: false, pull: true } },
        ],
      });
    if (url.includes("/applications/")) return new Response(null, { status: 204 });
    return json(404, {});
  });
  return calls;
}
afterEach(() => vi.restoreAllMocks());

describe("/github connect web flow", () => {
  it("proves admin, offers only administered repos, saves only proven ones, and revokes the token", async () => {
    const calls = github();
    const nonce = await createLinkSession(env.DB, GUILD, "u-admin");

    const start = await get(`/connect/${nonce}`);
    expect(start.status).toBe(302);
    expect(start.headers.get("set-cookie")).toContain(`gn_link=${nonce}`);
    expect(start.headers.get("set-cookie")).toContain("HttpOnly");
    const to = new URL(start.headers.get("location")!);
    expect(`${to.origin}${to.pathname}`).toBe("https://github.com/login/oauth/authorize");
    expect(to.searchParams.get("state")).toBe(nonce);
    expect(to.searchParams.get("client_id")).toBe("Iv-test-client");

    const back = await get(`/oauth/github?code=abc&state=${nonce}`, nonce);
    expect(back.headers.get("location")).toBe(`/connect/${nonce}/select`);
    expect(
      calls.some((c) => c.startsWith("DELETE https://api.github.com/applications/Iv-test-client/token")),
    ).toBe(true);

    const select = await (await get(`/connect/${nonce}/select`, nonce)).text();
    expect(select).toContain("h1n054ur/admin-repo");
    expect(select).not.toContain("someone/read-only");
    // The search box is there, and each row carries the name it filters on.
    expect(select).toContain('id="q"');
    expect(select).toContain('data-name="h1n054ur/admin-repo"');

    // A forged form adds repo 2 (not administered) and 999 (not seen): both ignored.
    const save = await get(`/connect/${nonce}`, nonce, {
      method: "POST",
      headers: { "content-type": "application/x-www-form-urlencoded" },
      body: "repo=1&repo=2&repo=999",
    });
    expect(await save.text()).toContain("h1n054ur/admin-repo");
    const rows = await env.DB.prepare(
      "SELECT repo_id, installation_id, connected_by_github FROM discord_guild_repos WHERE guild_id = ?",
    )
      .bind(GUILD)
      .all();
    expect(rows.results).toEqual([{ repo_id: 1, installation_id: 11, connected_by_github: 78293294 }]);

    // Single use.
    expect((await get(`/connect/${nonce}`)).status).toBe(410);
  });

  it("refuses a callback whose state isn't this browser's link", async () => {
    github();
    const nonce = await createLinkSession(env.DB, GUILD, "u-admin");
    const other = await createLinkSession(env.DB, GUILD, "u-attacker");
    expect((await get(`/oauth/github?code=abc&state=${nonce}`, other)).status).toBe(400);
    expect((await get(`/oauth/github?code=abc&state=${nonce}`)).status).toBe(400);
  });

  it("an expired or unknown link is refused", async () => {
    const nonce = await createLinkSession(env.DB, GUILD, "u", Date.now() - 11 * 60 * 1000);
    expect((await get(`/connect/${nonce}`)).status).toBe(410);
    expect((await get("/connect/not-a-real-link")).status).toBe(410);
  });
});

describe("installation lifecycle", () => {
  beforeAll(async () => {
    await seedGuild(G1);
    await env.DB.prepare(
      "INSERT INTO repos (repo_id, full_name, installation_id, updated_at) VALUES (?, ?, 42, 0) ON CONFLICT DO UPDATE SET installation_id = 42",
    )
      .bind(REPO_ID, REPO)
      .run();
  });
  const routes = async () =>
    (
      await env.DB.prepare("SELECT paused FROM discord_routes WHERE repo_id = ? AND guild_id = ?")
        .bind(REPO_ID, G1)
        .all<{ paused: number }>()
    ).results;

  it("suspend pauses the repository's routes, unsuspend resumes them", async () => {
    await deliver("installation", {
      action: "suspend",
      installation: { id: 42, account: { login: "Northwind-Co-Software" } },
    });
    expect((await routes()).every((r) => r.paused === 1)).toBe(true);
    await deliver("installation", {
      action: "unsuspend",
      installation: { id: 42, account: { login: "Northwind-Co-Software" } },
    });
    expect((await routes()).every((r) => r.paused === 0)).toBe(true);
  });

  it("removing a repository (or the whole installation) removes its routes", async () => {
    const res = await deliver("installation_repositories", {
      action: "removed",
      installation: { id: 42 },
      repositories_removed: [{ id: REPO_ID, full_name: REPO }],
    });
    expect(await res.json()).toMatchObject({ access: "removed" });
    expect(await routes()).toEqual([]);
  });
});

describe("/github connect command", () => {
  it("gives a Manage Server user a one-time link; refuses others", async () => {
    const { alg: _alg, ...jwk } = JSON.parse(env.TEST_DISCORD_PRIVATE_JWK) as JsonWebKey;
    const key = await crypto.subtle.importKey("jwk", jwk, { name: "Ed25519" }, false, ["sign"]);
    const send = async (permissions: string) => {
      const raw = JSON.stringify({
        id: "i",
        type: 2,
        guild_id: GUILD,
        member: { user: { id: "u1" }, permissions },
        data: { name: "github", options: [{ name: "connect", type: 1 }] },
      });
      const ts = String(Math.floor(Date.now() / 1000));
      const sig = await crypto.subtle.sign("Ed25519", key, new TextEncoder().encode(ts + raw));
      const ctx = createExecutionContext();
      const res = await worker.fetch(
        new Request(`${BASE}/discord/interactions`, {
          method: "POST",
          headers: {
            "x-signature-timestamp": ts,
            "x-signature-ed25519": [...new Uint8Array(sig)]
              .map((b) => b.toString(16).padStart(2, "0"))
              .join(""),
          },
          body: raw,
        }) as never,
        env,
        ctx,
      );
      await waitOnExecutionContext(ctx);
      return JSON.stringify(await res.json());
    };
    const ok = await send("32");
    expect(ok).toMatch(/https:\/\/api\.gitnotify\.app\/connect\/[A-Za-z0-9_-]{43}/);
    expect(await send("0")).toContain("needs the **Manage Server** permission");
  });
});
