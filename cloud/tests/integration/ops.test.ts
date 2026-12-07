import { env } from "cloudflare:test";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { onInstallationEvent } from "../../src/core/installations";
import { digest, digestCard, digestFigures, notices } from "../../src/ops";
import { audit } from "../../src/shared/audit";
import { json } from "./helpers";

const OPS = "https://discord.com/api/webhooks/900/ops-token";
const opsEnv = () => ({ ...env, OPS_WEBHOOK_URL: OPS }) as Env;

type Posted = { url: string; text: string };

function capture() {
  const posted: Posted[] = [];
  vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
    const url = String(input instanceof Request ? input.url : input);
    if (url.startsWith("https://discord.com/api/webhooks/")) {
      const body = JSON.parse(String(init?.body)) as { components: { components: { content?: string }[] }[] };
      posted.push({
        url,
        text: (body.components[0]?.components ?? []).map((c) => c.content ?? "").join("\n"),
      });
      return json(200, { id: `m${posted.length}` });
    }
    if (url.includes("/guilds/")) return json(200, { name: "Harbour Crew", approximate_member_count: 42 });
    if (url.endsWith("/releases?per_page=100"))
      return json(200, [{ tag_name: "v1.0.0", assets: [{ download_count: 7 }, { download_count: 5 }] }]);
    if (url.startsWith("https://api.github.com/repos/"))
      return json(200, { stargazers_count: 31, forks_count: 4 });
    return json(404, {});
  });
  return posted;
}

beforeEach(async () => {
  await env.DB.prepare("DELETE FROM ops_state").run();
});
afterEach(() => vi.restoreAllMocks());

describe("operator notices", () => {
  it("send nothing and read nothing without OPS_WEBHOOK_URL", async () => {
    const posted = capture();
    expect(await notices(env)).toBe(0);
    await digest(env);
    expect(posted).toEqual([]);
    expect(await env.DB.prepare("SELECT * FROM ops_state").first()).toBeNull();
  });

  it("start at the end of the audit trail, then card each new install change once", async () => {
    const posted = capture();
    await audit(env.DB, "x", "guild.installed", "old-server");
    expect(await notices(opsEnv())).toBe(0);
    expect(posted).toEqual([]);

    await onInstallationEvent(env.DB, "installation", {
      action: "created",
      installation: {
        id: 7001,
        account: { login: "Northwind-Co-Software" },
        repository_selection: "selected",
      },
      repositories: [{ id: 1 }, { id: 2 }, { id: 3 }],
    });
    await audit(env.DB, "discord:1", "guild.installed", "100000000000000077");
    await audit(env.DB, "slack:1", "repo.connect", "T1:1");
    await onInstallationEvent(env.DB, "installation", {
      action: "deleted",
      installation: { id: 7001, account: { login: "Northwind-Co-Software" } },
    });

    expect(await notices(opsEnv())).toBe(3);
    expect(posted.map((p) => p.url)).toEqual([OPS, OPS, OPS].map((u) => expect.stringContaining(u)));
    expect(posted[0]?.text).toContain("GitHub account added: Northwind\\-Co\\-Software");
    expect(posted[0]?.text).toContain("3 repositories");
    expect(posted[1]?.text).toContain("Discord server added: Harbour Crew");
    expect(posted[1]?.text).toContain("42 members");
    expect(posted[2]?.text).toContain("GitHub account removed: Northwind\\-Co\\-Software");

    expect(await notices(opsEnv())).toBe(0);
    expect(posted).toHaveLength(3);
  });

  it("sum up a burst in one card instead of flooding the channel", async () => {
    const posted = capture();
    await notices(opsEnv());
    for (let i = 0; i < 14; i++) await audit(env.DB, "telegram", "group.added", String(-1000 - i));
    expect(await notices(opsEnv())).toBe(10);
    expect(posted).toHaveLength(11);
    expect(posted[10]?.text).toContain("4 more install changes");
  });
});

describe("operator digest", () => {
  it("counts installs, chats and activity, and adds the public repository's figures", async () => {
    const posted = capture();
    const now = Date.now();
    await env.DB.prepare(
      "INSERT INTO installations (installation_id, account_login, status, updated_at) VALUES (8001, 'Contoso-Labs', 'active', ?)",
    )
      .bind(now)
      .run();
    await audit(env.DB, "github", "install.created", "8001:all", now);
    await env.DB.prepare("INSERT INTO deliveries (id, received_at) VALUES ('ops-d1', ?), ('ops-d2', ?)")
      .bind(now, now)
      .run();

    const d = await digestFigures(env.DB, now + 1);
    expect(d.totals.github).toBeGreaterThanOrEqual(1);
    expect(d.added.github).toBeGreaterThanOrEqual(1);
    expect(d.deliveries).toBeGreaterThanOrEqual(2);
    expect(digestCard(d, now).heading).toBe("📬 Daily digest");

    await digest(opsEnv(), now + 1);
    expect(posted).toHaveLength(1);
    expect(posted[0]?.text).toContain("**GitHub installs**");
    expect(posted[0]?.text).toContain("31 stars");
    expect(posted[0]?.text).toContain("12 across releases");
  });
});
