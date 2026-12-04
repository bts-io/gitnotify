import { z } from "zod";

/**
 * Only the fields the cards read. Zod drops everything else, so nothing beyond these travels further into the
 * worker. Anything that fails to parse is acknowledged and ignored.
 */

const user = z.object({ login: z.string(), id: z.number().optional() });

const pullRequest = z.object({
  number: z.number(),
  title: z.string(),
  html_url: z.url(),
  state: z.string().optional(),
  draft: z.boolean().optional(),
  user: user,
  base: z.object({ ref: z.string() }),
  head: z.object({ ref: z.string(), sha: z.string().optional() }),
  // Present on `pull_request` events; the smaller pull request inside `pull_request_review` events lacks them.
  additions: z.number().optional(),
  deletions: z.number().optional(),
  changed_files: z.number().optional(),
  commits: z.number().optional(),
  merged: z.boolean().nullish(),
  merged_by: user.nullish(),
  merge_commit_sha: z.string().nullish(),
  created_at: z.string().nullish(),
  updated_at: z.string().nullish(),
  closed_at: z.string().nullish(),
});

export const repositoryEvent = z.object({
  repository: z.object({ id: z.number(), full_name: z.string() }),
  installation: z.object({ id: z.number() }).nullish(),
});

export const pullRequestEvent = z.object({
  action: z.string(),
  pull_request: pullRequest,
  // `review_requested` / `review_request_removed` carry exactly one of these.
  requested_reviewer: user.nullish(),
  requested_team: z.object({ name: z.string(), slug: z.string() }).nullish(),
  // `synchronize`: the new head commit.
  after: z.string().nullish(),
  // `edited`: what changed.
  changes: z.object({ title: z.object({ from: z.string() }).optional() }).nullish(),
  sender: user.optional(),
});

export const pullRequestReviewEvent = z.object({
  action: z.string(),
  review: z.object({
    // Lowercase in webhooks ("approved"), uppercase in the REST API; compare case-insensitively.
    state: z.string(),
    body: z.string().nullish(),
    html_url: z.url(),
    user: user,
    submitted_at: z.string().nullish(),
  }),
  pull_request: pullRequest,
  sender: user.optional(),
});

export const workflowRunEvent = z.object({
  action: z.string(),
  workflow_run: z.object({
    id: z.number(),
    name: z.string().nullish(),
    display_title: z.string(),
    path: z.string(),
    event: z.string(),
    status: z.string().nullish(),
    conclusion: z.string().nullish(),
    run_number: z.number().optional(),
    run_attempt: z.number().optional(),
    head_branch: z.string().nullish(),
    head_sha: z.string(),
    head_commit: z.object({ message: z.string() }).nullish(),
    html_url: z.url(),
    run_started_at: z.string().nullish(),
    updated_at: z.string().nullish(),
    // `actor` started the first attempt; `triggering_actor` started this one (they differ on re-runs).
    actor: user.nullish(),
    triggering_actor: user.nullish(),
  }),
});

export const workflowJobEvent = z.object({
  action: z.string(),
  workflow_job: z.object({
    id: z.number(),
    run_id: z.number(),
    run_attempt: z.number().optional(),
    name: z.string(),
    workflow_name: z.string().nullish(),
    status: z.string(),
    conclusion: z.string().nullish(),
    started_at: z.string().nullish(),
    completed_at: z.string().nullish(),
    html_url: z.string().nullish(),
    steps: z
      .array(
        z.object({
          name: z.string(),
          status: z.string(),
          conclusion: z.string().nullish(),
          number: z.number(),
        }),
      )
      .nullish(),
  }),
});

export type PullRequest = z.infer<typeof pullRequest>;
export type PullRequestEvent = z.infer<typeof pullRequestEvent>;
export type PullRequestReviewEvent = z.infer<typeof pullRequestReviewEvent>;
export type WorkflowRunEvent = z.infer<typeof workflowRunEvent>;
export type WorkflowRun = WorkflowRunEvent["workflow_run"];
export type WorkflowJobEvent = z.infer<typeof workflowJobEvent>;
