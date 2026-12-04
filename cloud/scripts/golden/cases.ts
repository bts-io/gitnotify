import { buildDigest, type DigestInput } from "../../src/core/digest";
import type { IncidentRow } from "../../src/core/incidents";
import { applyPrFact, type PrFact, type PrSnapshot, type PrState } from "../../src/core/pr";
import { route } from "../../src/core/route";
import { applyRunFact, type RunFact, type RunState } from "../../src/core/run";
import type { EntityFact, IncidentInfo, Intent, RepoRef } from "../../src/core/types";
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
} from "../../tests/fixtures/github";
import { NOW } from "./run";

/**
 * The golden cases, as inputs. Inputs that are entity state are built here by running fixture payloads through the
 * Worker's own route and apply functions, then written out in full, so a case file never depends on this code.
 */

export type CaseInput = { name: string; kind: string; description: string; input: unknown };

const T = Date.parse("2026-09-24T10:00:00Z");
const MIN = 60_000;
const NASTY =
  "**bold** @everyone <@123> <!channel> <script>alert(1)</script> & [x](https://evil) `tick` @h1n054ur";
const LONG = `${"A very long pull request title that keeps going ".repeat(6)}end`;

function work(event: string, payload: unknown, delivery: string): EntityFact[] {
  const r = route(SETTINGS, event, payload, delivery, T);
  if (r.kind !== "work") throw new Error(`fixture ${delivery} did not route: ${r.reason}`);
  return r.facts;
}

function prFacts(...steps: [string, unknown][]): PrFact[] {
  return steps.flatMap(([event, payload], n) =>
    work(event, payload, `d-pr-${n + 1}`).flatMap((f) => (f.fact.kind === "pr" ? [f.fact] : [])),
  );
}

function runFacts(...steps: [string, unknown][]): RunFact[] {
  return steps.flatMap(([event, payload], n) =>
    work(event, payload, `d-run-${n + 1}`).flatMap((f) => (f.fact.kind === "run" ? [f.fact] : [])),
  );
}

const prState = (facts: PrFact[]): PrState => {
  let s: PrState | undefined;
  for (const f of facts) s = applyPrFact(s, f);
  return s!;
};
const runState = (facts: RunFact[], runId = 555, attempt = 1): RunState => {
  let s: RunState | undefined;
  for (const f of facts) s = applyRunFact(s, f, { runId, attempt });
  return s!;
};

const job = (id: number, name: string, over: Record<string, unknown> = {}) =>
  workflowJobEvent({ id, name, html_url: `https://github.com/${REPO}/actions/runs/555/job/${id}`, ...over });
const failedJob = (id: number, name: string, step: string, over: Record<string, unknown> = {}) =>
  job(id, name, {
    ...over,
    conclusion: "failure",
    steps: [
      { name: "Set up job", status: "completed", conclusion: "success", number: 1 },
      { name: step, status: "completed", conclusion: "failure", number: 2 },
    ],
  });

// ── Shared entity states ────────────────────────────────────────────────────────────────────────────────────

const openedFacts = prFacts(["pull_request", pullRequestEvent("opened")]);
const reviewFlow = prFacts(
  ["pull_request", pullRequestEvent("opened")],
  [
    "pull_request",
    pullRequestEvent("review_requested", {
      requested_reviewer: { login: "Arsh1a", id: 42667460 },
    }),
  ],
  [
    "pull_request",
    pullRequestEvent("review_requested", { requested_team: { name: "Platform", slug: "platform" } }),
  ],
  [
    "pull_request",
    pullRequestEvent(
      "review_requested",
      { requested_reviewer: { login: "mark" } },
      pullRequest({ updated_at: "2026-09-24T10:06:00Z" }),
    ),
  ],
);
const approvedFlow = [
  ...prFacts(
    ["pull_request", pullRequestEvent("opened")],
    ["pull_request", pullRequestEvent("review_requested", { requested_reviewer: { login: "Arsh1a" } })],
  ),
  ...prFacts(["pull_request_review", reviewEvent("approved")]).map((f) => ({ ...f, id: "d-approve" })),
];
const changesFlow = [
  ...approvedFlow,
  ...prFacts([
    "pull_request_review",
    reviewEvent("changes_requested", "Please split this up.\nIt is big.", "mark"),
  ]).map((f) => ({ ...f, id: "d-changes", at: f.at + MIN })),
];
const mergedFacts = [
  ...approvedFlow,
  ...prFacts([
    "pull_request",
    pullRequestEvent(
      "closed",
      {},
      pullRequest({
        state: "closed",
        merged: true,
        merged_by: { login: "Arsh1a" },
        merge_commit_sha: "c".repeat(40),
        closed_at: "2026-09-24T11:30:00Z",
        updated_at: "2026-09-24T11:30:00Z",
      }),
    ),
  ]).map((f) => ({ ...f, id: "d-merged" })),
];
const closedFacts = [
  ...openedFacts,
  ...prFacts([
    "pull_request",
    pullRequestEvent("closed", {}, pullRequest({ state: "closed", closed_at: "2026-09-24T11:00:00Z" })),
  ]).map((f) => ({ ...f, id: "d-closed" })),
];
const draftFacts = prFacts(["pull_request", pullRequestEvent("opened", {}, pullRequest({ draft: true }))]);
const nastyFacts = prFacts([
  "pull_request",
  pullRequestEvent(
    "opened",
    {},
    pullRequest({
      title: NASTY,
      head: { ref: "feat/`evil`<b>", sha: "a".repeat(40) },
      user: { login: "h1n054ur" },
    }),
  ),
]);
const longFacts = prFacts(["pull_request", pullRequestEvent("opened", {}, pullRequest({ title: LONG }))]);
const busyFacts: PrFact[] = [
  ...openedFacts,
  ...Array.from({ length: 12 }, (_, n) => ({
    ...prFacts([
      "pull_request",
      pullRequestEvent("synchronize", { after: `${n}`.repeat(40) }, pullRequest({ commits: 4 + n })),
    ])[0]!,
    id: `d-push-${n}`,
    at: T + (n + 1) * MIN,
  })),
];

const deployOkFacts = runFacts(
  ["workflow_job", job(9001, "Migrate the database")],
  [
    "workflow_job",
    job(9002, "Deploy the web app", {
      started_at: "2026-09-24T10:01:00Z",
      completed_at: "2026-09-24T10:03:00Z",
    }),
  ],
  ["workflow_run", workflowRunEvent()],
);
const deployOk = runState(deployOkFacts);
const deployPush = runState(
  runFacts(
    ["workflow_job", job(9001, "Deploy")],
    [
      "workflow_run",
      workflowRunEvent({ display_title: "Deploy", event: "push", head_branch: "main", run_number: 58 }),
    ],
  ),
);
const ciFailed = runState(
  runFacts(
    [
      "workflow_job",
      job(9101, "Lint", { started_at: "2026-09-24T10:00:05Z", completed_at: "2026-09-24T10:00:40Z" }),
    ],
    ["workflow_job", failedJob(9102, "Unit tests", "Run vitest")],
    ["workflow_run", ciRunEvent()],
  ),
);
const ciRunning = runState(
  runFacts(
    ["workflow_job", job(9101, "Lint")],
    [
      "workflow_job",
      workflowJobEvent(
        { id: 9103, name: "Integration tests", status: "in_progress", conclusion: null, completed_at: null },
        "in_progress",
      ),
    ],
    [
      "workflow_job",
      workflowJobEvent(
        { id: 9104, name: "Build", status: "queued", conclusion: null, started_at: null, completed_at: null },
        "queued",
      ),
    ],
    ["workflow_run", ciRunEvent({ status: "in_progress", conclusion: null, run_attempt: 2 })],
  ),
  555,
  2,
);
const ciNasty = runState(
  runFacts(
    ["workflow_job", failedJob(9105, NASTY, `${NASTY} step`)],
    [
      "workflow_run",
      ciRunEvent({
        display_title: NASTY,
        head_branch: "fix/`x`<y>",
        head_commit: { message: `${NASTY}\nbody` },
      }),
    ],
  ),
);
const deploySkipped = runState(
  runFacts(
    ["workflow_job", job(9001, "Deploy", { conclusion: "skipped" })],
    ["workflow_run", workflowRunEvent({ conclusion: "skipped" })],
  ),
);
const deployCancelled = runState(
  runFacts(
    ["workflow_job", job(9001, "Deploy", { conclusion: "cancelled" })],
    ["workflow_run", workflowRunEvent({ conclusion: "cancelled" })],
  ),
);

const openIncident = {
  id: 7,
  kind: "ci" as const,
  scope: "main",
  status: "open" as const,
  owner: "Arsh1a",
  merger: "Arsh1a",
  author: "h1n054ur",
  pr: 12,
  prUrl: `https://github.com/${REPO}/pull/12`,
  failures: 2,
  firstFailure: 57,
};
const withIncident = (s: RunState, incident: RunState["incident"]): RunState => ({ ...s, incident });

const repo: RepoRef = { id: REPO_ID, fullName: REPO, installationId: 42 };
const snap = (s: PrState): PrSnapshot => s.pr;
const incidentInfo: IncidentInfo = {
  id: 7,
  kind: "ci",
  scope: "main",
  owner: "Arsh1a",
  merger: "Arsh1a",
  author: "h1n054ur",
  pr: 12,
  prUrl: `https://github.com/${REPO}/pull/12`,
  failures: 2,
  firstNumber: 57,
  openedAt: T,
};
const deployInfo: IncidentInfo = {
  id: 8,
  kind: "deploy",
  scope: "production",
  label: "Deploy to production",
  owner: "h1n054ur",
  failures: 1,
  firstNumber: 57,
  openedAt: T,
  resolvedNumber: 58,
  resolvedAt: T + 3 * 60 * MIN + 25 * MIN,
};

const intents: [string, string, Intent, { interactive?: boolean; people?: string[] }?][] = [
  [
    "intent-review-requested",
    "A review request DM with the PR's size.",
    {
      kind: "review_requested",
      key: "d1:review:Arsh1a",
      to: { login: "Arsh1a", id: 42667460 },
      repo,
      pr: snap(prState(openedFacts)),
    },
  ],
  [
    "intent-approved",
    "An approval sent to the author.",
    {
      kind: "review_result",
      key: "d2:result:h1n054ur",
      to: { login: "h1n054ur" },
      repo,
      pr: snap(prState(openedFacts)),
      state: "approved",
      reviewer: "Arsh1a",
      reviewUrl: `https://github.com/${REPO}/pull/12#pullrequestreview-9`,
    },
  ],
  [
    "intent-changes-requested-injection",
    "Changes requested with a hostile review line: every platform escapes it.",
    {
      kind: "review_result",
      key: "d3:result:h1n054ur",
      to: { login: "h1n054ur" },
      repo,
      pr: snap(prState(nastyFacts)),
      state: "changes_requested",
      reviewer: "mark",
      said: NASTY,
      reviewUrl: `https://github.com/${REPO}/pull/12#pullrequestreview-10`,
    },
  ],
  [
    "intent-incident-opened-owner-interactive",
    "The owner's DM for a new CI incident, with ownership buttons for the linked people.",
    {
      kind: "incident_opened",
      key: "incident:x:owner",
      to: { login: "Arsh1a" },
      repo,
      role: "owner",
      incident: incidentInfo,
      run: ciFailed.run!,
      failedJobs: [{ name: "Unit tests", step: "Run vitest" }, { name: "Lint" }],
    },
    { interactive: true, people: ["Arsh1a", "h1n054ur", "mark"] },
  ],
  [
    "intent-incident-opened-author",
    "The PR author's FYI for an incident someone else owns.",
    {
      kind: "incident_opened",
      key: "incident:x:author",
      to: { login: "h1n054ur" },
      repo,
      role: "author",
      incident: incidentInfo,
      run: ciFailed.run!,
      failedJobs: [{ name: "Unit tests", step: "Run vitest" }],
    },
  ],
  [
    "intent-incident-opened-deploy-pushed",
    "A deploy incident with no PR: the line says who pushed it, the buttons have no PR.",
    {
      kind: "incident_opened",
      key: "incident:y:owner",
      to: { login: "h1n054ur" },
      repo,
      role: "owner",
      incident: { ...deployInfo, resolvedAt: undefined, resolvedNumber: undefined } as IncidentInfo,
      run: deployPush.run!,
      failedJobs: [],
    },
  ],
  [
    "intent-incident-handed-interactive",
    "A hand-over DM, interactive, the author's button reads Hand back.",
    {
      kind: "incident_handed",
      key: "own:i1:handed",
      to: { login: "mark" },
      repo,
      by: "Arsh1a",
      incident: { ...incidentInfo, owner: "mark" },
    },
    { interactive: true, people: ["Arsh1a", "h1n054ur", "mark"] },
  ],
  [
    "intent-incident-resolved",
    "The owner's resolution DM, with how long it was broken.",
    {
      kind: "incident_resolved",
      key: "incident:y:resolved",
      to: { login: "h1n054ur" },
      repo,
      incident: deployInfo,
      run: deployOk.run!,
    },
  ],
];

// ── Digest inputs ──────────────────────────────────────────────────────────────────────────────────────────

const incidentRow = (id: number, over: Partial<IncidentRow>): IncidentRow => ({
  id,
  key: `${REPO_ID}:ci:main-${id}`,
  repo_id: REPO_ID,
  repo: REPO,
  kind: "ci",
  scope: "main",
  label: null,
  status: "open",
  owner: "Arsh1a",
  merger: null,
  author: null,
  pr: null,
  pr_url: null,
  first_run: `run:${REPO_ID}:${id}:1`,
  first_number: 50 + id,
  last_run: `run:${REPO_ID}:${id}:1`,
  failures: 1,
  opened_at: NOW - 5 * 60 * MIN,
  resolved_run: null,
  resolved_number: null,
  resolved_at: null,
  ...over,
});
const digestIncidents: IncidentRow[] = [
  incidentRow(1, { failures: 3, pr: 12, pr_url: `https://github.com/${REPO}/pull/12` }),
  incidentRow(2, {
    kind: "deploy",
    scope: "production",
    label: "Deploy to production",
    owner: "h1n054ur",
    opened_at: NOW - 50 * 60 * MIN,
  }),
  incidentRow(3, {
    status: "resolved",
    resolved_at: NOW - 2 * 60 * MIN,
    resolved_number: 60,
    owner: "h1n054ur",
  }),
  incidentRow(4, { status: "resolved", resolved_at: NOW - 30 * 60 * MIN, resolved_number: 61 }),
];
const reviewers = (s: PrState, r: PrState["reviewers"]): PrState => ({ ...s, reviewers: r });
const digestPrs: PrState[] = [
  reviewers(prState(openedFacts), { Arsh1a: { state: "requested", at: NOW - 3 * 60 * MIN } }),
  reviewers(
    {
      ...prState(nastyFacts),
      pr: { ...prState(nastyFacts).pr, number: 13, url: `https://github.com/${REPO}/pull/13` },
    },
    { mark: { state: "changes_requested", at: NOW - 26 * 60 * MIN } },
  ),
  reviewers(
    {
      ...prState(openedFacts),
      pr: {
        ...prState(openedFacts).pr,
        number: 14,
        author: "mark",
        url: `https://github.com/${REPO}/pull/14`,
      },
    },
    {
      h1n054ur: { state: "requested", at: NOW - 20 * MIN },
      Arsh1a: { state: "approved", at: NOW - 10 * MIN },
    },
  ),
  reviewers(prState(draftFacts), { Arsh1a: { state: "requested", at: NOW - 60 * MIN } }),
];
const digestSince = NOW - 24 * 60 * MIN;

// ── Incident inputs ────────────────────────────────────────────────────────────────────────────────────────

const RUN = (id: number, attempt = 1) => `run:${REPO_ID}:${id}:${attempt}`;
const ciRunAt = (id: number, number: number, conclusion: string, over: Record<string, unknown> = {}) =>
  runState(
    runFacts(
      [
        "workflow_job",
        conclusion === "failure"
          ? failedJob(id * 10, "Unit tests", "Run vitest", { run_id: id })
          : job(id * 10, "Unit tests", { run_id: id, conclusion }),
      ],
      ["workflow_run", ciRunEvent({ id, run_number: number, conclusion, ...over })],
    ).map((f) => ({ ...f, id: `${f.id}-${id}` })),
    id,
  );
const merge = {
  sha: "abcdef1234567890abcdef1234567890abcdef12",
  repo_id: REPO_ID,
  pr: 12,
  pr_url: `https://github.com/${REPO}/pull/12`,
  merger: "Arsh1a",
  author: "h1n054ur",
  merged_at: T - 10 * MIN,
};
const storedIncident = (over: Partial<IncidentRow> = {}) => ({
  ...incidentRow(1, {
    key: `${REPO_ID}:ci:main`,
    first_run: RUN(601),
    first_number: 57,
    last_run: RUN(601),
    opened_at: T,
    merger: "Arsh1a",
    author: "h1n054ur",
    pr: 12,
    pr_url: `https://github.com/${REPO}/pull/12`,
    ...over,
  }),
  updated_at: T,
});

const incidentCases: [string, string, Record<string, unknown>][] = [
  [
    "ci-failure-opens-pusher-owns",
    "The first CI failure on a branch with no merge record: the run's actor owns it, one owner intent, no PR line.",
    { runKey: RUN(601), state: ciRunAt(601, 57, "failure"), incidents: [], merges: [] },
  ],
  [
    "ci-failure-opens-merger-owns",
    "The first failure on a merge commit: its merger owns it, the PR author gets an FYI, the PR timeline gets a line.",
    { runKey: RUN(601), state: ciRunAt(601, 57, "failure"), incidents: [], merges: [merge] },
  ],
  [
    "ci-second-failure-adds",
    "A later failure adds to the open incident and notifies nobody.",
    { runKey: RUN(602), state: ciRunAt(602, 58, "failure"), incidents: [storedIncident()], merges: [merge] },
  ],
  [
    "ci-opening-run-retry",
    "The opening run checked again (a queue retry): nothing changes in the table, its follow-ups come back the same.",
    { runKey: RUN(601), state: ciRunAt(601, 57, "failure"), incidents: [storedIncident()], merges: [merge] },
  ],
  [
    "ci-green-resolves",
    "The next green run resolves it: an intent for the owner, facts for the failed runs and the PR.",
    {
      runKey: RUN(603),
      state: ciRunAt(603, 59, "success"),
      incidents: [storedIncident({ failures: 2, last_run: RUN(602) })],
      merges: [merge],
    },
  ],
  [
    "ci-green-again-same-run",
    "The resolving run checked again returns the same follow-ups.",
    {
      runKey: RUN(603),
      state: ciRunAt(603, 59, "success"),
      incidents: [
        storedIncident({
          status: "resolved",
          resolved_run: RUN(603),
          resolved_number: 59,
          resolved_at: T + 30 * MIN,
        }),
      ],
      merges: [merge],
    },
  ],
  [
    "ci-green-no-incident",
    "A green run with nothing broken does nothing.",
    { runKey: RUN(603), state: ciRunAt(603, 59, "success"), incidents: [], merges: [] },
  ],
  [
    "ci-green-later-run-after-resolved",
    "Another green run after the resolution does nothing.",
    {
      runKey: RUN(604),
      state: ciRunAt(604, 60, "success"),
      incidents: [
        storedIncident({
          status: "resolved",
          resolved_run: RUN(603),
          resolved_number: 59,
          resolved_at: T + 30 * MIN,
        }),
      ],
      merges: [],
    },
  ],
  [
    "ci-failure-after-resolved-reopens",
    "A new failure after a resolution reopens the same row (same id) from scratch.",
    {
      runKey: RUN(605),
      state: ciRunAt(605, 61, "failure", { head_sha: "f".repeat(40) }),
      incidents: [
        storedIncident({
          status: "resolved",
          resolved_run: RUN(603),
          resolved_number: 59,
          resolved_at: T + 30 * MIN,
        }),
      ],
      merges: [merge],
    },
  ],
  [
    "ci-failure-retry-on-resolved",
    "A retry of a failure the resolved incident already counted changes nothing.",
    {
      runKey: RUN(601),
      state: ciRunAt(601, 57, "failure"),
      incidents: [
        storedIncident({
          status: "resolved",
          resolved_run: RUN(603),
          resolved_number: 59,
          resolved_at: T + 30 * MIN,
        }),
      ],
      merges: [merge],
    },
  ],
  [
    "ci-cancelled-ignored",
    "A cancelled run neither opens nor resolves.",
    { runKey: RUN(606), state: ciRunAt(606, 62, "cancelled"), incidents: [storedIncident()], merges: [] },
  ],
  [
    "ci-pull-request-ignored",
    "Pull-request CI is ignored state: it never touches incidents.",
    {
      runKey: RUN(607),
      state: ciRunAt(607, 63, "failure", { event: "pull_request" }),
      incidents: [],
      merges: [],
    },
  ],
  [
    "deploy-via-ci-failure-by-pr",
    "A deploy started by CI fails: the merge is found by the PR its title names, not by the reported commit.",
    {
      runKey: RUN(555),
      state: runState(
        runFacts(
          ["workflow_job", failedJob(9001, "Deploy the web app", "fly deploy")],
          ["workflow_run", workflowRunEvent({ conclusion: "failure" })],
        ),
      ),
      incidents: [],
      merges: [{ ...merge, sha: "d".repeat(40), pr: 43, pr_url: `https://github.com/${REPO}/pull/43` }],
    },
  ],
];

// ── Route inputs ───────────────────────────────────────────────────────────────────────────────────────────

const reqReviewer = { requested_reviewer: { login: "Arsh1a", id: 42667460 } };
const routeCases: [string, string, string, unknown, (typeof SETTINGS | null)?][] = [
  [
    "pr-opened",
    "A pull request opened: one PR fact with the full snapshot.",
    "pull_request",
    pullRequestEvent("opened"),
  ],
  [
    "pr-opened-draft",
    "Opened as a draft.",
    "pull_request",
    pullRequestEvent("opened", {}, pullRequest({ draft: true })),
  ],
  ["pr-ready-for-review", "Marked ready.", "pull_request", pullRequestEvent("ready_for_review")],
  [
    "pr-converted-to-draft",
    "Back to draft.",
    "pull_request",
    pullRequestEvent("converted_to_draft", {}, pullRequest({ draft: true })),
  ],
  ["pr-reopened", "Reopened.", "pull_request", pullRequestEvent("reopened")],
  [
    "pr-synchronize",
    "New commits pushed: the sha comes from `after`.",
    "pull_request",
    pullRequestEvent("synchronize", { after: "e".repeat(40) }, pullRequest({ commits: 4 })),
  ],
  [
    "pr-closed",
    "Closed without merging: the time is closed_at.",
    "pull_request",
    pullRequestEvent("closed", {}, pullRequest({ state: "closed", closed_at: "2026-09-24T11:00:00Z" })),
  ],
  [
    "pr-merged",
    "Merged: the merge commit and merger travel in the snapshot.",
    "pull_request",
    pullRequestEvent(
      "closed",
      {},
      pullRequest({
        state: "closed",
        merged: true,
        merged_by: { login: "Arsh1a", id: 42667460 },
        merge_commit_sha: "c".repeat(40),
        closed_at: "2026-09-24T11:30:00Z",
      }),
    ),
  ],
  [
    "pr-edited-title",
    "A title edit is a timeline event.",
    "pull_request",
    pullRequestEvent("edited", { changes: { title: { from: "Old" } } }, pullRequest({ title: "New title" })),
  ],
  [
    "pr-edited-body-only",
    "A body-only edit is unhandled.",
    "pull_request",
    pullRequestEvent("edited", { changes: { body: { from: "x" } } }),
  ],
  [
    "pr-review-requested-user",
    "A user review request: a reviewer fact and an intent for the reviewer.",
    "pull_request",
    pullRequestEvent("review_requested", reqReviewer),
  ],
  [
    "pr-review-requested-team",
    "A team review request: a team fact, no intent.",
    "pull_request",
    pullRequestEvent("review_requested", { requested_team: { name: "Platform", slug: "platform" } }),
  ],
  [
    "pr-review-request-removed-user",
    "A removed user request.",
    "pull_request",
    pullRequestEvent("review_request_removed", reqReviewer),
  ],
  [
    "pr-review-request-removed-team",
    "A removed team request.",
    "pull_request",
    pullRequestEvent("review_request_removed", { requested_team: { name: "Platform", slug: "platform" } }),
  ],
  ["pr-labeled", "An action GitNotify does not show.", "pull_request", pullRequestEvent("labeled")],
  [
    "pr-missing-title-unparsed",
    "A pull request event missing a required field is unparsed.",
    "pull_request",
    pullRequestEvent("opened", {}, { ...pullRequest(), title: undefined } as never),
  ],
  [
    "review-approved",
    "An approval: a reviewer fact and an intent for the author.",
    "pull_request_review",
    reviewEvent("approved"),
  ],
  [
    "review-changes-requested",
    "Changes requested: only the first non-empty line of the body travels, raw.",
    "pull_request_review",
    reviewEvent("changes_requested", "\n\n  Please split this up.  \nSecond line."),
  ],
  [
    "review-commented-uppercase",
    "A comment review, state in upper case as the REST API writes it.",
    "pull_request_review",
    reviewEvent("COMMENTED", "Looks fine overall"),
  ],
  [
    "review-dismissed",
    "A dismissed review.",
    "pull_request_review",
    { ...reviewEvent("dismissed"), action: "dismissed" },
  ],
  [
    "review-edited",
    "An edited review is unhandled.",
    "pull_request_review",
    { ...reviewEvent("approved"), action: "edited" },
  ],
  [
    "review-long-body-clipped",
    "A review line over 300 characters is clipped with an ellipsis.",
    "pull_request_review",
    reviewEvent("changes_requested", "x".repeat(400)),
  ],
  [
    "run-deploy-via-ci",
    "A deploy started by CI: no branch or commit, the environment from the title, the PR from the title.",
    "workflow_run",
    workflowRunEvent(),
  ],
  [
    "run-deploy-push-branch-map",
    "A pushed deploy whose title names no environment: the branch map picks it.",
    "workflow_run",
    workflowRunEvent({ display_title: "Deploy", event: "push", head_branch: "main", run_number: 58 }),
  ],
  [
    "run-deploy-ref-suffix-in-progress",
    "A path with a ref suffix still matches, an in-progress run has no conclusion.",
    "workflow_run",
    workflowRunEvent({
      path: ".github/workflows/deploy.yml@refs/heads/main",
      status: "in_progress",
      conclusion: null,
      display_title: "Deploy to staging",
      event: "push",
    }),
  ],
  ["run-ci-push-failure", "CI on a push.", "workflow_run", ciRunEvent()],
  [
    "run-ci-pull-request-ignored",
    "CI on a pull request is recorded as ignored.",
    "workflow_run",
    ciRunEvent({ event: "pull_request", head_branch: "feat/billing" }),
  ],
  [
    "run-other-workflow",
    "A workflow that is neither CI nor deploy is unhandled.",
    "workflow_run",
    workflowRunEvent({ path: ".github/workflows/lint.yml" }),
  ],
  [
    "run-fallback-paths",
    "Settings without paths fall back to the conventional file names (deploy.yaml).",
    "workflow_run",
    workflowRunEvent({ path: ".github/workflows/deploy.yaml", event: "push", display_title: "Ship it" }),
    { repoId: REPO_ID, fullName: REPO } as never,
  ],
  [
    "job-failed-step",
    "A failed job: the first failed step's name travels.",
    "workflow_job",
    failedJob(9102, "Unit tests", "Run vitest"),
  ],
  [
    "job-queued",
    "A queued job with no times: the fact time falls back to `now`.",
    "workflow_job",
    workflowJobEvent(
      { status: "queued", conclusion: null, started_at: null, completed_at: null, steps: [] },
      "queued",
    ),
  ],
  [
    "untracked-repository",
    "No settings for the repository.",
    "pull_request",
    pullRequestEvent("opened"),
    null,
  ],
  [
    "other-repository",
    "Settings for a different repository id are not this repository's.",
    "pull_request",
    withRepository(pullRequestEvent("opened"), "someone/else"),
  ],
  [
    "no-repository-unparsed",
    "A payload without a repository.",
    "ping",
    { zen: "Keep it logically awesome." },
  ],
  ["unknown-event", "An event name core does not handle.", "issues", pullRequestEvent("opened")],
];

// ── Apply inputs ───────────────────────────────────────────────────────────────────────────────────────────

const applyCases: [string, string, Record<string, unknown>][] = [
  [
    "pr-review-flow",
    "Opened, then a user, a team and a second user asked.",
    { entity: "pr", state: null, facts: reviewFlow },
  ],
  ["pr-approved", "Opened, asked, approved.", { entity: "pr", state: null, facts: approvedFlow }],
  [
    "pr-changes-requested",
    "Approved by one, changes requested by another: changes win the phase.",
    { entity: "pr", state: null, facts: changesFlow },
  ],
  ["pr-merged", "The whole flow ending in a merge.", { entity: "pr", state: null, facts: mergedFacts }],
  ["pr-closed", "Opened then closed.", { entity: "pr", state: null, facts: closedFacts }],
  ["pr-draft", "Opened as a draft.", { entity: "pr", state: null, facts: draftFacts }],
  [
    "pr-out-of-order",
    "An approval arrives before the older review request: the reviewer stays approved, the older snapshot loses.",
    {
      entity: "pr",
      state: prState(openedFacts),
      facts: [
        approvedFlow[2]!,
        { ...approvedFlow[1]!, pr: { ...approvedFlow[1]!.pr, title: "Stale title" } },
      ],
    },
  ],
  [
    "pr-duplicate-fact",
    "The same delivery applied twice changes nothing the second time.",
    { entity: "pr", state: null, facts: [openedFacts[0]!, openedFacts[0]!] },
  ],
  [
    "pr-timeline-overflow",
    "Thirteen events: the timeline keeps ten and counts the rest as earlier.",
    { entity: "pr", state: null, facts: busyFacts },
  ],
  [
    "pr-review-keeps-size",
    "A review's smaller pull request keeps the size fields an earlier snapshot had.",
    {
      entity: "pr",
      state: prState(openedFacts),
      facts: prFacts(["pull_request_review", reviewEvent("commented", "ok")]),
    },
  ],
  [
    "pr-request-removed",
    "A removed request takes the reviewer off.",
    {
      entity: "pr",
      state: prState(reviewFlow),
      facts: prFacts([
        "pull_request",
        pullRequestEvent("review_request_removed", { requested_reviewer: { login: "mark" } }),
      ]).map((f) => ({ ...f, id: "d-removed", at: T + 10 * MIN })),
    },
  ],
  [
    "pr-incident-line-only-if-exists",
    "A line from an incident carries a partial snapshot: stored fields stay.",
    {
      entity: "pr",
      state: prState(mergedFacts),
      facts: [
        {
          kind: "pr",
          id: "incident:x:pr",
          at: NOW,
          pr: { repo: REPO, repoId: REPO_ID, number: 12, url: `https://github.com/${REPO}/pull/12` },
          event: { type: "incident_opened", kind: "ci", scope: "main", run: 57, owner: "Arsh1a" },
          onlyIfExists: true,
        },
      ],
    },
  ],
  [
    "run-deploy-lifecycle",
    "Jobs then the completed run.",
    {
      entity: "run",
      state: null,
      ids: { runId: 555, attempt: 1 },
      facts: runFacts(
        ["workflow_job", job(9001, "Migrate the database")],
        ["workflow_run", workflowRunEvent()],
      ),
    },
  ],
  [
    "run-out-of-order",
    "The completed run arrives before the older in-progress event: it stays completed.",
    {
      entity: "run",
      state: null,
      ids: { runId: 555, attempt: 1 },
      facts: [
        ...runFacts(["workflow_run", workflowRunEvent()]),
        ...runFacts([
          "workflow_run",
          workflowRunEvent({ status: "in_progress", conclusion: null, updated_at: "2026-09-24T10:00:30Z" }),
        ]).map((f) => ({ ...f, id: "d-late" })),
      ],
    },
  ],
  [
    "run-job-out-of-order",
    "A completed job is not moved back by its older in-progress event.",
    {
      entity: "run",
      state: null,
      ids: { runId: 555, attempt: 1 },
      facts: [
        ...runFacts(["workflow_job", job(9001, "Deploy")]),
        ...runFacts([
          "workflow_job",
          workflowJobEvent(
            { id: 9001, name: "Deploy", status: "in_progress", conclusion: null, completed_at: null },
            "in_progress",
          ),
        ]).map((f) => ({ ...f, id: "d-late-job" })),
      ],
    },
  ],
  [
    "run-skipped-invisible",
    "A skipped deploy whose jobs were skipped is never shown.",
    {
      entity: "run",
      state: null,
      ids: { runId: 555, attempt: 1 },
      facts: runFacts(
        ["workflow_job", job(9001, "Deploy", { conclusion: "skipped" })],
        ["workflow_run", workflowRunEvent({ conclusion: "skipped" })],
      ),
    },
  ],
  [
    "run-in-progress-no-jobs-invisible",
    "A run in progress with no started job is not shown yet.",
    {
      entity: "run",
      state: null,
      ids: { runId: 555, attempt: 1 },
      facts: runFacts(["workflow_run", workflowRunEvent({ status: "in_progress", conclusion: null })]),
    },
  ],
  [
    "run-duplicate-and-incident",
    "A duplicate fact is dropped, an incident view replaces the stored one.",
    {
      entity: "run",
      state: deployOk,
      ids: { runId: 555, attempt: 1 },
      facts: [deployOkFacts[0]!, { kind: "run", id: "incident:x:run", at: NOW, incident: openIncident }],
    },
  ],
];

// ── Renderer inputs ────────────────────────────────────────────────────────────────────────────────────────

const PEOPLE = { interactive: true, people: ["Arsh1a", "h1n054ur", "mark", "dana", "eve", "frank"] };
const prCards: [string, string, PrState][] = [
  ["pr-open", "An open PR with its size and no reviewers.", prState(openedFacts)],
  ["pr-waiting", "Waiting on two people and a team.", prState(reviewFlow)],
  ["pr-changes-requested", "Changes requested beats an approval.", prState(changesFlow)],
  ["pr-merged", "Merged: no Review changes button.", prState(mergedFacts)],
  ["pr-closed", "Closed.", prState(closedFacts)],
  ["pr-draft", "A draft.", prState(draftFacts)],
  ["pr-injection", "A hostile title and branch: escaped for each platform.", prState(nastyFacts)],
  ["pr-long-title", "A title over 150 characters is clipped.", prState(longFacts)],
  ["pr-timeline-earlier", "A long timeline with the earlier marker.", prState(busyFacts)],
];
const runCards: [string, string, RunState, { interactive?: boolean; people?: string[] }?][] = [
  [
    "run-deploy-success-site",
    "A deploy started by CI that succeeded: Open PR and Open site buttons.",
    deployOk,
  ],
  ["run-deploy-push", "A pushed deploy: commit and branch shown.", deployPush],
  ["run-ci-failed", "Failed CI, no incident yet.", ciFailed],
  [
    "run-ci-incident-interactive",
    "Failed CI with an open incident and ownership buttons (at most five).",
    withIncident(ciFailed, openIncident),
    PEOPLE,
  ],
  [
    "run-ci-incident-plain",
    "The same incident without interactive buttons.",
    withIncident(ciFailed, { ...openIncident, failures: 1 }),
  ],
  [
    "run-ci-fixed-by",
    "The failed run's card after the fix.",
    withIncident(ciFailed, { ...openIncident, status: "resolved", resolvedBy: 59 }),
    PEOPLE,
  ],
  [
    "run-ci-fixes",
    "The green run's card says what it fixed.",
    withIncident(
      runState(runFacts(["workflow_run", ciRunEvent({ conclusion: "success", run_number: 59 })])),
      { ...openIncident, status: "resolved", resolvedBy: 59 },
    ),
  ],
  ["run-ci-running-attempt-2", "CI running, second attempt, jobs in three states.", ciRunning],
  ["run-ci-injection", "Hostile title, branch, commit, job and step names.", ciNasty],
  ["run-deploy-cancelled", "A cancelled deploy.", deployCancelled],
  ["run-skipped-hidden", "A skipped deploy renders nothing (null).", deploySkipped],
];

const digestCases: [string, string, Record<string, unknown>][] = [
  [
    "team",
    "A team digest over every PR and incident.",
    { now: NOW, since: digestSince, prs: digestPrs, incidents: digestIncidents },
  ],
  [
    "personal",
    "A personal digest for h1n054ur: only what involves them.",
    { now: NOW, since: digestSince, reader: "h1n054ur", prs: digestPrs, incidents: digestIncidents },
  ],
  [
    "personal-empty",
    "A reader with nothing to see.",
    { now: NOW, since: digestSince, reader: "nobody", prs: digestPrs, incidents: digestIncidents },
  ],
  [
    "team-many",
    "More than eight open incidents: the renderers say how many more.",
    {
      now: NOW,
      since: digestSince,
      prs: [],
      incidents: Array.from({ length: 10 }, (_, n) =>
        incidentRow(n + 1, { scope: `branch-${n}`, opened_at: NOW - (n + 1) * 60 * MIN }),
      ),
    },
  ],
];

const texts: [string, string, "text" | "code", string, number?][] = [
  ["text-injection", "Mentions, markup and HTML from GitHub.", "text", NASTY],
  [
    "text-multiline-clip",
    "Whitespace folded to one line, clipped to 20.",
    "text",
    "line one\n\n  line two\tand three, longer",
    20,
  ],
  [
    "text-telegram-mention",
    "A plain @name and a tg:// link.",
    "text",
    'ping @alice tg://user?id=1 <a href="x">y</a>',
  ],
  [
    "code-backticks",
    "Backticks dropped from inline code, HTML escaped where the platform needs it.",
    "code",
    "feat/`x`<b>&</b>",
  ],
  ["code-clip", "Inline code clipped.", "code", "b".repeat(30), 10],
];

// ── All cases ──────────────────────────────────────────────────────────────────────────────────────────────

const PLATFORMS = ["discord", "slack", "telegram"] as const;

export function cases(): CaseInput[] {
  const out: CaseInput[] = [];
  for (const [name, description, event, payload, settings] of routeCases)
    out.push({
      name: `core/route-${name}`,
      kind: "core.route",
      description,
      input: {
        settings: settings === undefined ? SETTINGS : settings,
        event,
        delivery: `delivery-${name}`,
        payload,
        now: NOW,
      },
    });
  for (const [name, description, input] of applyCases)
    out.push({ name: `core/apply-${name}`, kind: "core.apply", description, input });
  for (const [name, description, input] of incidentCases)
    out.push({
      name: `core/incident-${name}`,
      kind: "core.incident",
      description,
      input: { now: NOW, ...input },
    });
  const owned = { ...storedIncident({ failures: 2, last_run: RUN(602) }) };
  out.push(
    {
      name: "core/ownership-take",
      kind: "core.ownership",
      description: "Someone takes an incident: run and PR facts, no intent (they clicked it themselves).",
      input: {
        row: { ...owned, owner: "h1n054ur" },
        interaction: "i-1",
        clicker: "h1n054ur",
        newOwner: "h1n054ur",
      },
    },
    {
      name: "core/ownership-give",
      kind: "core.ownership",
      description: "Someone hands an incident to another: plus an incident_handed intent for the new owner.",
      input: { row: { ...owned, owner: "mark" }, interaction: "i-2", clicker: "Arsh1a", newOwner: "mark" },
    },
    {
      name: "core/ownership-give-no-pr",
      kind: "core.ownership",
      description:
        "An incident from a push (no PR): no PR line, one run fact (first and last run are the same).",
      input: {
        row: storedIncident({ pr: null, pr_url: null, merger: null, author: null, owner: "dana" }),
        interaction: "i-3",
        clicker: "Arsh1a",
        newOwner: "dana",
      },
    },
  );
  for (const [name, description, input] of digestCases)
    out.push({ name: `core/digest-${name}`, kind: "core.digest", description, input });

  for (const platform of PLATFORMS) {
    for (const [name, description, state] of prCards)
      out.push({ name: `${platform}/${name}`, kind: "render.pr", description, input: { platform, state } });
    for (const [name, description, state, options] of runCards)
      out.push({
        name: `${platform}/${name}`,
        kind: "render.run",
        description,
        input: { platform, state, ...(options ? { options } : {}) },
      });
    for (const [name, description, intent, options] of intents)
      out.push({
        name: `${platform}/${name}`,
        kind: "render.intent",
        description,
        input: { platform, intent, ...(options ? { options } : {}) },
      });
    out.push(
      ...digestCases.slice(0, 2).map(([name, description, input]) => ({
        name: `${platform}/digest-${name}`,
        kind: "render.digest",
        description: `${description} Rendered at a slot in Australia/Sydney.`,
        input: { platform, digest: buildDigest(input as DigestInput), tz: "Australia/Sydney", slot: NOW },
      })),
    );
    for (const [name, description, fn, text, max] of texts)
      out.push({
        name: `${platform}/${name}`,
        kind: "render.text",
        description,
        input: { platform, fn, text, ...(max !== undefined ? { max } : {}) },
      });
  }
  return out;
}
