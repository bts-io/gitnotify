/** GitHub user sign-in and repository admin proof, independent of the chat that requested it. */
export type GitHubOAuth = { clientId: string; clientSecret: string; redirectUri: string };
export type GitHubUser = { id: number; login: string };
export type ProvenRepo = { repoId: number; fullName: string; installationId: number; private: boolean };

const GITHUB_API = "https://api.github.com";

export function authorizeUrl(config: GitHubOAuth, state: string): string {
  const authorize = new URL("https://github.com/login/oauth/authorize");
  authorize.search = new URLSearchParams({
    client_id: config.clientId,
    redirect_uri: config.redirectUri,
    state,
  }).toString();
  return authorize.toString();
}

export function githubUser(token: string): Promise<GitHubUser> {
  return gh<GitHubUser>(token, "/user");
}

/** Every repository on every installation this user can see, where the user is an admin. */
export async function provenRepos(token: string): Promise<ProvenRepo[]> {
  const out: ProvenRepo[] = [];
  const installations = await gh<{ installations: { id: number }[] }>(
    token,
    "/user/installations?per_page=100",
  );
  for (const inst of installations.installations) {
    for (let pageNo = 1; pageNo <= 10; pageNo++) {
      const res = await gh<{
        repositories: {
          id: number;
          full_name: string;
          private: boolean;
          permissions?: { admin?: boolean };
        }[];
      }>(token, `/user/installations/${inst.id}/repositories?per_page=100&page=${pageNo}`);
      for (const r of res.repositories)
        if (r.permissions?.admin)
          out.push({ repoId: r.id, fullName: r.full_name, installationId: inst.id, private: r.private });
      if (res.repositories.length < 100) break;
    }
  }
  return out;
}

export async function exchange(config: GitHubOAuth, code: string): Promise<string | undefined> {
  const res = await fetch("https://github.com/login/oauth/access_token", {
    method: "POST",
    headers: { accept: "application/json", "content-type": "application/json" },
    body: JSON.stringify({
      client_id: config.clientId,
      client_secret: config.clientSecret,
      code,
      redirect_uri: config.redirectUri,
    }),
  });
  const data = (await res.json().catch(() => ({}))) as { access_token?: string };
  return data.access_token;
}

/** Best effort: the token has done its job and shouldn't outlive the request. */
export async function revoke(config: GitHubOAuth, token: string) {
  await fetch(`${GITHUB_API}/applications/${config.clientId}/token`, {
    method: "DELETE",
    headers: {
      authorization: `Basic ${btoa(`${config.clientId}:${config.clientSecret}`)}`,
      accept: "application/vnd.github+json",
      "user-agent": "GitNotify",
      "content-type": "application/json",
    },
    body: JSON.stringify({ access_token: token }),
  }).catch(() => undefined);
}

async function gh<T>(token: string, path: string): Promise<T> {
  const res = await fetch(`${GITHUB_API}${path}`, {
    headers: {
      authorization: `Bearer ${token}`,
      accept: "application/vnd.github+json",
      "x-github-api-version": "2022-11-28",
      "user-agent": "GitNotify",
    },
  });
  if (!res.ok) throw new Error(`GitHub ${path} → ${res.status}`);
  return (await res.json()) as T;
}
