import { afterEach, describe, expect, it, vi } from "vitest";
import { authorizeUrl, exchange, githubUser, provenRepos, revoke } from "../../src/shared/github";

const oauth = {
  clientId: "test-client",
  clientSecret: "test-secret",
  redirectUri: "https://notify.test/oauth/github",
};

afterEach(() => vi.restoreAllMocks());

describe("shared GitHub sign-in", () => {
  it("uses the caller's callback and state for sign-in and code exchange", async () => {
    const url = new URL(authorizeUrl(oauth, "browser-state"));
    expect(url.origin + url.pathname).toBe("https://github.com/login/oauth/authorize");
    expect(Object.fromEntries(url.searchParams)).toEqual({
      client_id: oauth.clientId,
      redirect_uri: oauth.redirectUri,
      state: "browser-state",
    });
    const fetch = vi.spyOn(globalThis, "fetch").mockResolvedValue(Response.json({ access_token: "token" }));
    expect(await exchange(oauth, "code")).toBe("token");
    expect(JSON.parse(String(fetch.mock.calls[0]![1]!.body))).toEqual({
      client_id: oauth.clientId,
      client_secret: oauth.clientSecret,
      redirect_uri: oauth.redirectUri,
      code: "code",
    });
  });

  it("reads only /user for identity linking and refuses a failed GitHub response", async () => {
    const fetch = vi.spyOn(globalThis, "fetch").mockResolvedValue(Response.json({ id: 17, login: "reader" }));
    expect(await githubUser("token")).toEqual({ id: 17, login: "reader" });
    expect(fetch).toHaveBeenCalledExactlyOnceWith("https://api.github.com/user", {
      headers: {
        authorization: "Bearer token",
        accept: "application/vnd.github+json",
        "x-github-api-version": "2022-11-28",
        "user-agent": "GitNotify",
      },
    });
    fetch.mockResolvedValue(new Response(null, { status: 403 }));
    await expect(githubUser("token")).rejects.toThrow("GitHub /user → 403");
  });

  it("keeps admin proof across repository pages and installations, excluding read-only and missing permissions", async () => {
    const repo = { id: 1, full_name: "o/admin", private: true, permissions: { admin: true } };
    const fetch = vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
      const path = new URL(String(input)).pathname;
      if (path === "/user/installations") return Response.json({ installations: [{ id: 11 }, { id: 12 }] });
      if (path === "/user/installations/12/repositories")
        return Response.json({ repositories: [{ ...repo, id: 3, full_name: "o/other" }] });
      return Response.json({
        repositories:
          new URL(String(input)).searchParams.get("page") === "1"
            ? [repo, ...Array.from({ length: 99 }, () => ({ ...repo, permissions: { admin: false } }))]
            : [
                { ...repo, id: 2, full_name: "o/page-two" },
                { id: 4, full_name: "o/no-permissions" },
              ],
      });
    });
    expect(await provenRepos("token")).toEqual([
      { repoId: 1, fullName: "o/admin", installationId: 11, private: true },
      { repoId: 2, fullName: "o/page-two", installationId: 11, private: true },
      { repoId: 3, fullName: "o/other", installationId: 12, private: true },
    ]);
    expect(fetch).toHaveBeenCalledTimes(4);
  });

  it("retains the ten-page repository limit per installation", async () => {
    const fetch = vi
      .spyOn(globalThis, "fetch")
      .mockImplementation(async (input) =>
        String(input).includes("/repositories?")
          ? Response.json({ repositories: Array.from({ length: 100 }, () => ({ permissions: {} })) })
          : Response.json({ installations: [{ id: 11 }] }),
      );
    expect(await provenRepos("token")).toEqual([]);
    expect(fetch).toHaveBeenCalledTimes(11);
  });

  it("treats a rejected or malformed exchange as no token and revokes best effort", async () => {
    const fetch = vi.spyOn(globalThis, "fetch").mockResolvedValue(Response.json({ error: "bad_code" }));
    expect(await exchange(oauth, "bad")).toBeUndefined();
    fetch.mockResolvedValue(new Response("not-json"));
    expect(await exchange(oauth, "bad")).toBeUndefined();
    fetch.mockResolvedValue(new Response(null, { status: 204 }));
    await revoke(oauth, "token");
    expect(fetch).toHaveBeenLastCalledWith("https://api.github.com/applications/test-client/token", {
      method: "DELETE",
      headers: {
        authorization: `Basic ${btoa("test-client:test-secret")}`,
        accept: "application/vnd.github+json",
        "user-agent": "GitNotify",
        "content-type": "application/json",
      },
      body: JSON.stringify({ access_token: "token" }),
    });
    fetch.mockRejectedValue(new Error("offline"));
    await expect(revoke(oauth, "token")).resolves.toBeUndefined();
  });
});
