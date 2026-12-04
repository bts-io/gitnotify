import { createExecutionContext, env, waitOnExecutionContext } from "cloudflare:test";
import { beforeAll, beforeEach, describe, expect, it } from "vitest";
import worker from "../../src/index";
import type { IngressJob as Job } from "../../src/queue";
import { REPO, REPO_ID } from "../fixtures/github";
import { fakeQueue, G1, seedGuild } from "./helpers";

let ID = 0;
async function interact(body: unknown, opts: { sign?: boolean; ts?: number } = {}) {
  const raw = JSON.stringify(body);
  const ts = String(opts.ts ?? Math.floor(Date.now() / 1000));
  const headers = new Headers({ "content-type": "application/json", "x-signature-timestamp": ts });
  if (opts.sign !== false) {
    // Node writes alg "Ed25519" into the JWK; workerd expects none (or "EdDSA"), so drop it.
    const { alg: _alg, ...jwk } = JSON.parse(env.TEST_DISCORD_PRIVATE_JWK) as JsonWebKey;
    const key = await crypto.subtle.importKey("jwk", jwk, { name: "Ed25519" }, false, ["sign"]);
    const sig = await crypto.subtle.sign("Ed25519", key, new TextEncoder().encode(ts + raw));
    headers.set(
      "x-signature-ed25519",
      [...new Uint8Array(sig)].map((b) => b.toString(16).padStart(2, "0")).join(""),
    );
  }
  const q = fakeQueue();
  const ctx = createExecutionContext();
  const res = await worker.fetch(
    new Request("https://notify.test/discord/interactions", { method: "POST", headers, body: raw }) as never,
    { ...env, NOTIFY: q.queue },
    ctx,
  );
  await waitOnExecutionContext(ctx);
  return {
    res,
    sent: q.sent as Job[],
    data:
      res.status === 200
        ? ((await res.clone().json()) as { data?: { content: string; flags: number } })
        : undefined,
  };
}
const click = (customId: string, userId: string, guildId: string | undefined = G1) => ({
  id: `i-${Math.random()}`,
  type: 3,
  ...(guildId ? { guild_id: guildId, member: { user: { id: userId } } } : { user: { id: userId } }),
  data: { custom_id: customId, component_type: 2 },
});
const owner = async () =>
  (await env.DB.prepare("SELECT owner FROM incidents WHERE id = ?").bind(ID).first<{ owner: string }>())
    ?.owner;

beforeAll(() => seedGuild(G1));
beforeEach(async () => {
  await env.DB.prepare(
    `INSERT INTO incidents (key, repo_id, repo, kind, scope, status, owner, merger, author, pr, pr_url, first_run, first_number, last_run, failures, opened_at, updated_at)
     VALUES ('k', ?, ?, 'ci', 'main', 'open', 'Arsh1a', 'Arsh1a', 'h1n054ur', 42, 'https://github.com/x/y/pull/42', ?, 7, ?, 2, 0, 0)
     ON CONFLICT (key) DO UPDATE SET status = 'open', owner = 'Arsh1a'`,
  )
    .bind(REPO_ID, REPO, `run:${REPO_ID}:1:1`, `run:${REPO_ID}:2:1`)
    .run();
  ID = (await env.DB.prepare("SELECT id FROM incidents WHERE key = 'k'").first<{ id: number }>())!.id;
});

describe("POST /discord/interactions", () => {
  it("refuses unsigned and stale requests with 401; answers PING", async () => {
    expect((await interact({ type: 1 }, { sign: false })).res.status).toBe(401);
    expect((await interact({ type: 1 }, { ts: Math.floor(Date.now() / 1000) - 600 })).res.status).toBe(401);
    expect(await (await interact({ type: 1 })).res.json()).toEqual({ type: 1 });
  });

  it("I'll take it (a linked person in a following server): owner changes, cards and PR card updated, no DM", async () => {
    const { data, sent } = await interact(click(`own:take:${ID}`, `${G1}:h1n054ur`));
    expect(data?.data).toMatchObject({ flags: 64 });
    expect(data?.data?.content).toContain("You own");
    expect(await owner()).toBe("h1n054ur");
    expect(sent.map((j) => (j.type === "fact" ? j.entity : j.intent.kind))).toEqual([
      `run:${REPO_ID}:1:1`,
      `run:${REPO_ID}:2:1`,
      `pr:${REPO_ID}:42`,
    ]);
  });

  it("Hand to: only to someone linked in this server; they get an intent", async () => {
    const { sent } = await interact(click(`own:give:h1n054ur:${ID}`, `${G1}:Arsh1a`));
    expect(await owner()).toBe("h1n054ur");
    expect(sent.find((j) => j.type === "intent")).toMatchObject({
      intent: { kind: "incident_handed", to: { login: "h1n054ur" }, by: "Arsh1a" },
    });
    const nobody = await interact(click(`own:give:stranger:${ID}`, `${G1}:Arsh1a`));
    expect(nobody.data?.data?.content).toContain("isn't linked");
  });

  it("a click from a DM is matched to the person in a server following the repo", async () => {
    await interact(click(`own:take:${ID}`, `${G1}:h1n054ur`, undefined));
    expect(await owner()).toBe("h1n054ur");
  });

  it("unlinked people, other servers, resolved incidents and unknown buttons: refused privately", async () => {
    expect((await interact(click(`own:take:${ID}`, "999"))).data?.data?.content).toContain(
      "Only people linked",
    );
    await seedGuild("500000000000000005", { repoId: 4242, fullName: "a/b", channels: { activity: "o-a" } });
    expect(
      (await interact(click(`own:take:${ID}`, "500000000000000005:h1n054ur", "500000000000000005"))).data
        ?.data?.content,
    ).toContain("doesn't follow");
    expect(await owner()).toBe("Arsh1a");
    await env.DB.prepare("UPDATE incidents SET status = 'resolved' WHERE id = ?").bind(ID).run();
    expect((await interact(click(`own:take:${ID}`, `${G1}:h1n054ur`))).data?.data?.content).toContain(
      "already resolved",
    );
    expect((await interact(click("delete:everything", `${G1}:h1n054ur`))).data?.data?.content).toContain(
      "isn't recognised",
    );
  });
});
