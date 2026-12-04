import { env } from "cloudflare:test";
import { beforeAll, describe, expect, it } from "vitest";
import worker from "../../src/index";
import { pullRequestEvent, REPO, REPO_ID, withRepository } from "../fixtures/github";
import { deliver, fakeQueue, G1, seedGuild } from "./helpers";

const reviewRequested = pullRequestEvent("review_requested", {
  requested_reviewer: { login: "Arsh1a", id: 42667460 },
});
const deliveryRow = (id: string) => env.DB.prepare("SELECT id FROM deliveries WHERE id = ?").bind(id).first();

beforeAll(() => seedGuild(G1));

describe("POST /github", () => {
  it("refuses a missing or wrong signature with 401, recording nothing", async () => {
    const q = fakeQueue();
    expect(
      (
        await deliver("pull_request", reviewRequested, {
          signature: null,
          queue: q.queue,
          delivery: "g-nosig",
        })
      ).status,
    ).toBe(401);
    expect((await deliver("pull_request", reviewRequested, { secret: "wrong" })).status).toBe(401);
    expect(q.sent).toEqual([]);
    expect(await deliveryRow("g-nosig")).toBeNull();
  });

  it("answers ping with 200", async () => {
    expect((await deliver("ping", { zen: "hi", hook_id: 1 })).status).toBe(200);
  });

  it("acknowledges and ignores an untracked repository", async () => {
    const q = fakeQueue();
    const res = await deliver("pull_request", withRepository(reviewRequested, "someone/else", 555), {
      queue: q.queue,
      delivery: "g-untracked",
    });
    expect(res.status).toBe(202);
    expect(await res.json()).toMatchObject({ ignored: "untracked-repository" });
    expect(q.sent).toEqual([]);
    expect(await deliveryRow("g-untracked")).toBeNull();
  });

  it("queues a core fact (by repo id) and an intent (by GitHub user), never the payload", async () => {
    const q = fakeQueue();
    const res = await deliver("pull_request", reviewRequested, { queue: q.queue, delivery: "g-accepted" });
    expect(res.status).toBe(202);
    expect(await res.json()).toEqual({ ok: true, queued: 2 });
    expect(q.sent[0]).toMatchObject({
      type: "fact",
      entity: `pr:${REPO_ID}:12`,
      repoId: REPO_ID,
      deliveryId: "g-accepted",
    });
    expect(q.sent[1]).toMatchObject({
      type: "intent",
      intent: { kind: "review_requested", to: { login: "Arsh1a", id: 42667460 } },
    });
    expect(JSON.stringify(q.sent)).not.toContain("must never reach logs");
    expect(JSON.stringify(q.sent)).not.toContain(G1);
    const repo = await env.DB.prepare("SELECT full_name, installation_id FROM repos WHERE repo_id = ?")
      .bind(REPO_ID)
      .first();
    expect(repo).toEqual({ full_name: REPO, installation_id: 42 });
  });

  it("does nothing the second time the same X-GitHub-Delivery arrives", async () => {
    const q = fakeQueue();
    await deliver("pull_request", reviewRequested, { queue: q.queue, delivery: "g-twice" });
    const second = await deliver("pull_request", reviewRequested, { queue: q.queue, delivery: "g-twice" });
    expect(await second.json()).toMatchObject({ duplicate: true });
    expect(q.sent).toHaveLength(2);
  });

  it("answers 500 and forgets the delivery when the queue refuses", async () => {
    expect(
      (await deliver("pull_request", reviewRequested, { queue: fakeQueue(true).queue, delivery: "g-retry" }))
        .status,
    ).toBe(500);
    expect(await deliveryRow("g-retry")).toBeNull();
  });

  it("rejects invalid JSON, a missing delivery id, and bodies over 1 MB", async () => {
    expect((await deliver("pull_request", null, { raw: "{not json" })).status).toBe(400);
    expect((await deliver("pull_request", reviewRequested, { delivery: "" })).status).toBe(400);
    expect((await deliver("pull_request", null, { raw: `"${"x".repeat(1024 * 1024 + 10)}"` })).status).toBe(
      413,
    );
  });

  it("GET / is a small health response; anything else 404", async () => {
    const ok = await worker.fetch(new Request("https://notify.test/") as never, env, {} as ExecutionContext);
    expect(await ok.json()).toEqual({ service: "gitnotify", ok: true });
    expect(
      (await worker.fetch(new Request("https://notify.test/nope") as never, env, {} as ExecutionContext))
        .status,
    ).toBe(404);
  });
});
