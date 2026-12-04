import { describe, expect, it } from "vitest";
import type { PrFact } from "../../src/core/pr";
import { route, siteFor } from "../../src/core/route";
import type { RunFact } from "../../src/core/run";
import type { EntityFact, Routed } from "../../src/core/types";
import {
  ciRunEvent,
  pullRequest,
  pullRequestEvent,
  REPO,
  REPO_ID,
  reviewEvent,
  SETTINGS,
  withRepository,
  workflowJobEvent,
  workflowRunEvent,
} from "../fixtures/github";

const PR = `pr:${REPO_ID}:12`;
const RUN = `run:${REPO_ID}:555:1`;

function work(event: string, payload: unknown) {
  const r = route(SETTINGS, event, payload, "d1", 0);
  if (r.kind !== "work") throw new Error(`expected work, got ${r.kind}: ${r.reason}`);
  return r;
}
const ignored = (event: string, payload: unknown, settings: typeof SETTINGS | undefined = SETTINGS) => {
  const r = route(settings, event, payload, "d1", 0);
  expect(r.kind).toBe("ignored");
  return r as Routed & { kind: "ignored" };
};
const pr = (f: EntityFact): PrFact => {
  if (f.fact.kind !== "pr") throw new Error("expected a pr fact");
  return f.fact;
};
const run = (f: EntityFact): RunFact => {
  if (f.fact.kind !== "run") throw new Error("expected a run fact");
  return f.fact;
};

describe("core route: pull requests", () => {
  it.each([
    ["opened", {}, { type: "opened", actor: "h1n054ur", draft: false }],
    ["ready_for_review", {}, { type: "ready", actor: "h1n054ur" }],
    ["converted_to_draft", {}, { type: "draft", actor: "h1n054ur" }],
    ["reopened", {}, { type: "reopened", actor: "h1n054ur" }],
    [
      "synchronize",
      { after: "f".repeat(40) },
      { type: "pushed", actor: "h1n054ur", sha: "f".repeat(40), commits: 3 },
    ],
    ["closed", {}, { type: "closed", actor: "h1n054ur" }],
    ["edited", { changes: { title: { from: "Old" } } }, { type: "title", actor: "h1n054ur" }],
  ])("%s → a structured event on the PR entity (no text, no Discord), no intents", (action, extra, event) => {
    const r = work("pull_request", pullRequestEvent(action, extra));
    expect(r.repo).toEqual({ id: REPO_ID, fullName: REPO, installationId: 42 });
    expect(r.intents).toEqual([]);
    expect(r.facts).toHaveLength(1);
    expect(r.facts[0]).toMatchObject({ entity: PR, repoId: REPO_ID });
    expect(pr(r.facts[0]!).event).toEqual(event);
  });

  it("merged: event and snapshot carry the merge and its commit", () => {
    const p = pullRequest({
      state: "closed",
      merged: true,
      merged_by: { login: "Arsh1a" },
      merge_commit_sha: "m".repeat(40),
    });
    const f = pr(work("pull_request", pullRequestEvent("closed", {}, p)).facts[0]!);
    expect(f.event).toEqual({ type: "merged", base: "main", by: "Arsh1a" });
    expect(f.pr).toMatchObject({
      status: "merged",
      mergedBy: "Arsh1a",
      mergeSha: "m".repeat(40),
      repoId: REPO_ID,
    });
  });

  it("review requested: the reviewer on the entity, and an intent for them (by GitHub id)", () => {
    const r = work(
      "pull_request",
      pullRequestEvent("review_requested", { requested_reviewer: { login: "Arsh1a", id: 42667460 } }),
    );
    expect(pr(r.facts[0]!)).toMatchObject({
      event: { type: "review_requested", reviewer: "Arsh1a" },
      reviewer: { login: "Arsh1a", state: "requested" },
    });
    expect(r.intents).toEqual([
      expect.objectContaining({
        kind: "review_requested",
        key: "d1:review:Arsh1a",
        to: { login: "Arsh1a", id: 42667460 },
      }),
    ]);
  });

  it("a team review request: on the entity, no intent", () => {
    const r = work(
      "pull_request",
      pullRequestEvent("review_requested", { requested_team: { name: "Web", slug: "web" } }),
    );
    expect(pr(r.facts[0]!).team).toEqual({ name: "Web", add: true });
    expect(r.intents).toEqual([]);
  });

  it("labeled, assigned and a body-only edit: ignored", () => {
    ignored("pull_request", pullRequestEvent("labeled"));
    ignored("pull_request", pullRequestEvent("assigned"));
    ignored("pull_request", pullRequestEvent("edited", { changes: { body: { from: "x" } } }));
  });
});

describe("core route: reviews", () => {
  it("approved: event + an intent for the author", () => {
    const r = work("pull_request_review", reviewEvent("approved"));
    expect(pr(r.facts[0]!).event).toEqual({ type: "approved", reviewer: "Arsh1a" });
    expect(r.intents).toEqual([
      expect.objectContaining({
        kind: "review_result",
        state: "approved",
        to: { login: "h1n054ur", id: 78293294 },
      }),
    ]);
  });

  it("changes requested: the raw first line travels (renderers escape it)", () => {
    const r = work(
      "pull_request_review",
      reviewEvent("CHANGES_REQUESTED", "\n\nPlease split *this*: now.\nAlso…"),
    );
    expect(pr(r.facts[0]!).event).toEqual({
      type: "changes_requested",
      reviewer: "Arsh1a",
      said: "Please split *this*: now.",
    });
    expect(r.intents[0]).toMatchObject({
      kind: "review_result",
      state: "changes_requested",
      said: "Please split *this*: now.",
    });
  });

  it("commented and dismissed: events, no intents; edited: ignored", () => {
    expect(work("pull_request_review", reviewEvent("commented", "nit")).intents).toEqual([]);
    expect(
      pr(work("pull_request_review", { ...reviewEvent("approved"), action: "dismissed" }).facts[0]!).event,
    ).toEqual({
      type: "dismissed",
      reviewer: "Arsh1a",
    });
    ignored("pull_request_review", { ...reviewEvent("approved"), action: "edited" });
  });
});

describe("core route: workflow runs and jobs", () => {
  it("a deploy started by CI: the PR from its title, no commit, the environment and site", () => {
    const r = work("workflow_run", workflowRunEvent({ status: "in_progress", conclusion: null }));
    expect(r.intents).toEqual([]);
    expect(r.facts[0]).toMatchObject({ entity: RUN, runId: 555, attempt: 1 });
    expect(run(r.facts[0]!).run).toMatchObject({
      repoId: REPO_ID,
      kind: "deploy",
      commitKnown: false,
      pr: 43,
      scope: "production",
      site: "https://shipyard-web.fly.dev",
    });
  });

  it("CI on a push is shown; on a pull request it is recorded as ignored", () => {
    expect(run(work("workflow_run", ciRunEvent({ conclusion: "success" })).facts[0]!).run).toMatchObject({
      kind: "ci",
      ignored: false,
    });
    expect(run(work("workflow_run", ciRunEvent({ event: "pull_request" })).facts[0]!).run).toMatchObject({
      ignored: true,
    });
  });

  it("workflows match by path; without settings paths, by conventional file names", () => {
    ignored("workflow_run", ciRunEvent({ path: ".github/workflows/codeql.yml" }));
    const bare = { repoId: REPO_ID, fullName: REPO };
    const d = route(bare, "workflow_run", workflowRunEvent(), "d", 0);
    expect(d.kind === "work" && run(d.facts[0]!).run?.kind).toBe("deploy");
  });

  it("a job: a job fact on its run with the failing step", () => {
    const f = run(
      work(
        "workflow_job",
        workflowJobEvent({
          conclusion: "failure",
          steps: [{ name: "wrangler deploy", status: "completed", conclusion: "failure", number: 2 }],
        }),
      ).facts[0]!,
    );
    expect(f.job).toMatchObject({ id: 9001, conclusion: "failure", failedStep: "wrangler deploy" });
  });

  it("the site follows the title, then the branch (not for CI-started deploys)", () => {
    const w = (o: Record<string, unknown>) => workflowRunEvent(o).workflow_run as never;
    expect(siteFor(SETTINGS, w({ display_title: "Deploy to staging · x" }))).toBe(
      "https://shipyard-web-staging.fly.dev",
    );
    expect(
      siteFor(
        SETTINGS,
        w({ display_title: "Deploy · x", event: "workflow_dispatch", head_branch: "staging" }),
      ),
    ).toBe("https://shipyard-web-staging.fly.dev");
    expect(siteFor(SETTINGS, w({ display_title: "Deploy · x" }))).toBeUndefined();
  });
});

describe("core route: tracking", () => {
  it("an untracked repository (no settings, or another repo's) is ignored", () => {
    const untracked = route(undefined, "pull_request", pullRequestEvent("opened"), "d", 0);
    expect(untracked).toMatchObject({ kind: "ignored", reason: "untracked-repository" });
    expect(
      ignored("pull_request", withRepository(pullRequestEvent("opened"), "someone/else", 7)).reason,
    ).toBe("untracked-repository");
  });

  it("unhandled events and unparseable payloads are ignored", () => {
    expect(ignored("issues", pullRequestEvent("opened")).reason).toBe("unhandled");
    expect(ignored("pull_request", { repository: { id: REPO_ID, full_name: REPO } }).reason).toBe("unparsed");
    expect(ignored("pull_request", "nonsense").reason).toBe("unparsed");
  });
});
