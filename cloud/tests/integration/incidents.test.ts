import { env } from "cloudflare:test";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { route } from "../../src/core/route";
import type { Job as AnyJob, IngressJob as Job } from "../../src/queue";
import {
  ciRunEvent,
  pullRequest,
  pullRequestEvent,
  REPO_ID,
  SETTINGS,
  workflowJobEvent,
  workflowRunEvent,
} from "../fixtures/github";
import { consume, discord, G1, seedGuild } from "./helpers";

function jobs(event: string, payload: unknown, deliveryId: string): Job[] {
  const r = route(SETTINGS, event, payload, deliveryId);
  if (r.kind !== "work") throw new Error(`expected work, got ${r.reason}`);
  const tag = { deliveryId, event, repo: r.repo.fullName };
  return [
    ...r.facts.map((f) => ({ ...tag, type: "fact" as const, ...f })),
    ...r.intents.map((intent) => ({ ...tag, type: "intent" as const, intent })),
  ];
}
const keys = (sent: AnyJob[]) =>
  sent.map((j) =>
    j.type === "fact"
      ? `fact:${j.entity}`
      : j.type === "intent"
        ? `${j.intent.kind}:${j.intent.to.login}`
        : j.type,
  );
const incident = (key: string) =>
  env.DB.prepare(
    "SELECT id, status, owner, merger, author, pr, failures, resolved_number FROM incidents WHERE key = ?",
  )
    .bind(key)
    .first();

const posted: string[] = [];
beforeAll(() => seedGuild(G1));
beforeEach(() => {
  posted.length = 0;
  discord((c) => {
    posted.push(JSON.stringify(c.body ?? ""));
    return new Response(JSON.stringify({ id: `m${posted.length}` }), { status: 200 });
  });
});
afterEach(() => vi.restoreAllMocks());

describe("incidents (core) delivered to Discord", () => {
  it("a merged PR breaks CI: owned by its merger, intents for owner and author, resolved by the next green run", async () => {
    const MERGE = "5".repeat(40);
    await consume(
      jobs(
        "pull_request",
        pullRequestEvent(
          "closed",
          {},
          pullRequest({
            number: 201,
            state: "closed",
            merged: true,
            merged_by: { login: "Arsh1a" },
            merge_commit_sha: MERGE,
          }),
        ),
        "inc-merge",
      ),
    );

    const job = workflowJobEvent({
      run_id: 3001,
      name: "Worker tests",
      conclusion: "failure",
      steps: [{ name: "bun test", status: "completed", conclusion: "failure", number: 3 }],
    });
    const fail1 = ciRunEvent({ id: 3001, run_number: 90, head_sha: MERGE, conclusion: "failure" });
    const opened = await consume([
      ...jobs("workflow_job", job, "inc-job"),
      ...jobs("workflow_run", fail1, "inc-f1"),
    ]);
    const KEY = `${REPO_ID}:ci:main`;
    expect(await incident(KEY)).toMatchObject({
      status: "open",
      owner: "Arsh1a",
      merger: "Arsh1a",
      author: "h1n054ur",
      pr: 201,
      failures: 1,
    });
    expect(keys(opened.followUps)).toEqual([
      `fact:pr:${REPO_ID}:201`,
      "incident_opened:Arsh1a",
      "incident_opened:h1n054ur",
    ]);
    expect(posted.at(-1)).toContain("owner: Arsh1a");

    expect(
      (
        await consume(
          jobs(
            "workflow_run",
            ciRunEvent({ id: 3002, run_number: 91, head_sha: "6".repeat(40), conclusion: "failure" }),
            "inc-f2",
          ),
        )
      ).followUps,
    ).toEqual([]);
    expect(await incident(KEY)).toMatchObject({ failures: 2 });
    expect(posted.at(-1)).toContain("still failing (2 failed runs)");

    const resolved = await consume(
      jobs(
        "workflow_run",
        ciRunEvent({ id: 3003, run_number: 92, head_sha: "7".repeat(40), conclusion: "success" }),
        "inc-ok",
      ),
    );
    expect(await incident(KEY)).toMatchObject({ status: "resolved", resolved_number: 92 });
    expect(keys(resolved.followUps)).toEqual([
      `fact:run:${REPO_ID}:3001:1`,
      `fact:run:${REPO_ID}:3002:1`,
      `fact:pr:${REPO_ID}:201`,
      "incident_resolved:Arsh1a",
    ]);

    // The follow-ups: the owner is DM'd through the linked person; the failed card and PR card update.
    await consume(opened.followUps);
    expect(posted.some((p) => p.includes("you own this"))).toBe(true);
    await consume(resolved.followUps);
    const failed = await env.DB.prepare("SELECT state FROM entities WHERE key = ?")
      .bind(`run:${REPO_ID}:3001:1`)
      .first<{ state: string }>();
    expect(JSON.parse(failed!.state).incident).toMatchObject({ status: "resolved", resolvedBy: 92 });
    const prState = await env.DB.prepare("SELECT state FROM entities WHERE key = ?")
      .bind(`pr:${REPO_ID}:201`)
      .first<{ state: string }>();
    expect(JSON.parse(prState!.state).timeline.map((e: { event: { type: string } }) => e.event.type)).toEqual(
      ["merged", "incident_opened", "incident_fixed"],
    );
  });

  it("a deploy started by CI is traced through the PR in its title; a direct push by its pusher", async () => {
    await consume(
      jobs(
        "pull_request",
        pullRequestEvent(
          "closed",
          {},
          pullRequest({
            number: 243,
            state: "closed",
            merged: true,
            merged_by: { login: "Arsh1a" },
            merge_commit_sha: "e".repeat(40),
          }),
        ),
        "d-merge",
      ),
    );
    await consume(
      jobs(
        "workflow_run",
        workflowRunEvent({
          id: 5101,
          display_title: "Deploy to production · Merge pull request #243 from x",
          conclusion: "failure",
        }),
        "d-243",
      ),
    );
    expect(await incident(`${REPO_ID}:deploy:production`)).toMatchObject({ owner: "Arsh1a", pr: 243 });
    await consume(
      jobs(
        "workflow_run",
        ciRunEvent({
          id: 4001,
          head_branch: "staging",
          head_sha: "8".repeat(40),
          conclusion: "failure",
          triggering_actor: { login: "h1n054ur" },
        }),
        "p-f",
      ),
    );
    expect(await incident(`${REPO_ID}:ci:staging`)).toMatchObject({ owner: "h1n054ur", pr: null });
  });

  it("processing the same run again changes nothing; cancelled runs and PR CI never open incidents", async () => {
    const batch = jobs(
      "workflow_run",
      workflowRunEvent({ id: 5001, display_title: "Deploy to staging · x", conclusion: "failure" }),
      "dep-f",
    );
    await consume(batch);
    expect((await consume(batch)).followUps).toEqual([]);
    expect(await incident(`${REPO_ID}:deploy:staging`)).toMatchObject({ failures: 1 });
    await consume(
      jobs("workflow_run", ciRunEvent({ id: 6001, head_branch: "x1", conclusion: "cancelled" }), "c-1"),
    );
    await consume(
      jobs("workflow_run", ciRunEvent({ id: 6002, head_branch: "x2", event: "pull_request" }), "c-2"),
    );
    expect(await incident(`${REPO_ID}:ci:x1`)).toBeNull();
    expect(await incident(`${REPO_ID}:ci:x2`)).toBeNull();
  });
});
