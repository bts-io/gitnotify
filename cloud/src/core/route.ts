import {
  type PullRequest,
  pullRequestEvent,
  pullRequestReviewEvent,
  repositoryEvent,
  type WorkflowRun,
  workflowJobEvent,
  workflowRunEvent,
} from "./github/events";
import type { PrEvent, PrFact, PrSnapshot } from "./pr";
import type { RunKind, RunSnapshot } from "./run";
import {
  type EntityFact,
  type Intent,
  type Person,
  prEntity,
  type RepoRef,
  type RepoSettings,
  type Routed,
  runEntity,
} from "./types";

/** The repository an event is about, before settings are looked up. */
export function repositoryOf(payload: unknown): RepoRef | undefined {
  const p = repositoryEvent.safeParse(payload);
  if (!p.success) return undefined;
  return {
    id: p.data.repository.id,
    fullName: p.data.repository.full_name,
    ...(p.data.installation?.id ? { installationId: p.data.installation.id } : {}),
  };
}

/**
 * From a GitHub event to what it changes: facts for PR and run state, and intents to notify people. Pure: no I/O,
 * no platform. `settings` is the tracked repository's (undefined = untracked); `id` the delivery id; `now` is used
 * when the event carries no time of its own.
 */
export function route(
  settings: RepoSettings | undefined,
  event: string,
  payload: unknown,
  id: string,
  now = Date.now(),
): Routed {
  const repo = repositoryOf(payload);
  if (!repo) return { kind: "ignored", reason: "unparsed" };
  if (!settings || settings.repoId !== repo.id)
    return { kind: "ignored", repo, reason: "untracked-repository" };

  const done = (facts: EntityFact[], intents: Intent[] = []): Routed =>
    facts.length || intents.length
      ? { kind: "work", repo, facts, intents }
      : { kind: "ignored", repo, reason: "unhandled" };
  const prFact = (pr: PullRequest, f: Omit<PrFact, "kind" | "pr" | "id">): EntityFact => ({
    entity: prEntity(repo.id, pr.number),
    repoId: repo.id,
    fact: { kind: "pr", id, pr: snapshot(repo, pr), ...f },
  });

  switch (event) {
    case "pull_request": {
      const p = pullRequestEvent.safeParse(payload);
      if (!p.success) return { kind: "ignored", repo, reason: "unparsed" };
      const e = p.data;
      const pr = e.pull_request;
      const actor = e.sender?.login ?? pr.user.login;
      const at = time(
        e.action === "opened" ? pr.created_at : e.action === "closed" ? pr.closed_at : pr.updated_at,
        now,
      );
      const with_ = (event: PrEvent, extra: Omit<PrFact, "kind" | "pr" | "id" | "at" | "event"> = {}) =>
        prFact(pr, { at, event, ...extra });
      switch (e.action) {
        case "opened":
          return done([with_({ type: "opened", actor: pr.user.login, draft: Boolean(pr.draft) })]);
        case "ready_for_review":
          return done([with_({ type: "ready", actor })]);
        case "converted_to_draft":
          return done([with_({ type: "draft", actor })]);
        case "reopened":
          return done([with_({ type: "reopened", actor })]);
        case "synchronize": {
          const sha = e.after ?? pr.head.sha;
          return done([
            with_({
              type: "pushed",
              actor,
              ...(sha ? { sha } : {}),
              ...(pr.commits !== undefined ? { commits: pr.commits } : {}),
            }),
          ]);
        }
        case "closed":
          return done([
            with_(
              pr.merged
                ? { type: "merged", base: pr.base.ref, ...(pr.merged_by ? { by: pr.merged_by.login } : {}) }
                : { type: "closed", actor },
            ),
          ]);
        case "edited":
          return e.changes?.title ? done([with_({ type: "title", actor })]) : done([]);
        case "review_requested": {
          if (e.requested_team)
            return done([
              with_(
                { type: "review_requested", team: e.requested_team.name },
                { team: { name: e.requested_team.name, add: true } },
              ),
            ]);
          const reviewer = e.requested_reviewer;
          if (!reviewer) return done([]);
          return done(
            [
              with_(
                { type: "review_requested", reviewer: reviewer.login },
                { reviewer: { login: reviewer.login, state: "requested" } },
              ),
            ],
            [
              {
                kind: "review_requested",
                key: `${id}:review:${reviewer.login}`,
                to: person(reviewer),
                repo,
                pr: snapshot(repo, pr),
              },
            ],
          );
        }
        case "review_request_removed": {
          if (e.requested_team)
            return done([
              with_(
                { type: "review_request_removed", team: e.requested_team.name },
                { team: { name: e.requested_team.name, add: false } },
              ),
            ]);
          const reviewer = e.requested_reviewer?.login;
          if (!reviewer) return done([]);
          return done([
            with_(
              { type: "review_request_removed", reviewer },
              { reviewer: { login: reviewer, state: "removed" } },
            ),
          ]);
        }
        default:
          return done([]);
      }
    }

    case "pull_request_review": {
      const p = pullRequestReviewEvent.safeParse(payload);
      if (!p.success) return { kind: "ignored", repo, reason: "unparsed" };
      const e = p.data;
      const pr = e.pull_request;
      const reviewer = e.review.user.login;
      const at = time(e.review.submitted_at ?? pr.updated_at, now);
      const state = e.review.state.toLowerCase();
      const said = firstLineRaw(e.review.body, 300);
      if (e.action === "dismissed")
        return done([
          prFact(pr, {
            at,
            event: { type: "dismissed", reviewer },
            reviewer: { login: reviewer, state: "dismissed" },
          }),
        ]);
      if (e.action !== "submitted") return done([]);
      if (state === "approved" || state === "changes_requested") {
        const event: PrEvent =
          state === "approved"
            ? { type: "approved", reviewer }
            : { type: "changes_requested", reviewer, ...(said ? { said } : {}) };
        return done(
          [prFact(pr, { at, event, reviewer: { login: reviewer, state } })],
          [
            {
              kind: "review_result",
              key: `${id}:result:${pr.user.login}`,
              to: person(pr.user),
              repo,
              pr: snapshot(repo, pr),
              state,
              reviewer,
              ...(said ? { said } : {}),
              reviewUrl: e.review.html_url,
            },
          ],
        );
      }
      if (state === "commented")
        return done([
          prFact(pr, {
            at,
            event: { type: "commented", reviewer, ...(said ? { said } : {}) },
            reviewer: { login: reviewer, state: "commented" },
          }),
        ]);
      return done([]);
    }

    case "workflow_run": {
      const p = workflowRunEvent.safeParse(payload);
      if (!p.success) return { kind: "ignored", repo, reason: "unparsed" };
      const run = p.data.workflow_run;
      const kind: RunKind | undefined = isWorkflow(settings.deployPath, run, /deploy\.ya?ml$/)
        ? "deploy"
        : isWorkflow(settings.ciPath, run, /(^|\/)ci\.ya?ml$/)
          ? "ci"
          : undefined;
      if (!kind) return done([]);
      // CI is shown for pushes only; a pull request's author sees its CI in GitHub. Still recorded (ignored) so
      // that run's job events are recognised and dropped.
      const ignored = kind === "ci" && run.event !== "push";
      const attempt = run.run_attempt ?? 1;
      // A deploy started by CI finishing reports the default branch and its latest commit, not what it deployed.
      // Its title carries CI's ("… · Merge pull request #43 from …"), which names the pull request instead.
      const viaCi = kind === "deploy" && run.event === "workflow_run";
      const pr = Number(/Merge pull request #(\d+)/.exec(run.display_title)?.[1]) || undefined;
      const snap: RunSnapshot = {
        repo: repo.fullName,
        repoId: repo.id,
        kind,
        ignored,
        title: run.display_title,
        number: run.run_number,
        status: run.status ?? "queued",
        conclusion: run.conclusion ?? undefined,
        branch: viaCi ? undefined : (run.head_branch ?? undefined),
        sha: run.head_sha,
        commit: viaCi ? undefined : firstLineRaw(run.head_commit?.message, 200),
        commitKnown: !viaCi,
        pr,
        url: run.html_url,
        actor: run.triggering_actor?.login ?? run.actor?.login,
        startedAt: optTime(run.run_started_at),
        updatedAt: optTime(run.updated_at),
        site: kind === "deploy" ? siteFor(settings, run) : undefined,
        // Incidents are tracked per branch for CI and per environment for deploys.
        scope:
          kind === "deploy"
            ? (environmentFor(settings, run) ?? (viaCi ? undefined : run.head_branch) ?? "deploy")
            : (run.head_branch ?? undefined),
      };
      return done([
        {
          entity: runEntity(repo.id, run.id, attempt),
          repoId: repo.id,
          runId: run.id,
          attempt,
          fact: { kind: "run", id, at: snap.updatedAt ?? now, run: snap },
        },
      ]);
    }

    case "workflow_job": {
      const p = workflowJobEvent.safeParse(payload);
      if (!p.success) return { kind: "ignored", repo, reason: "unparsed" };
      const job = p.data.workflow_job;
      // Job events don't say which workflow file they belong to (their workflow_name is the run-name), so every
      // job of a tracked repository is recorded; its card only shows once a matching workflow_run is seen.
      const attempt = job.run_attempt ?? 1;
      const failed = job.steps?.find((s) =>
        ["failure", "timed_out", "cancelled"].includes(s.conclusion ?? ""),
      );
      return done([
        {
          entity: runEntity(repo.id, job.run_id, attempt),
          repoId: repo.id,
          runId: job.run_id,
          attempt,
          fact: {
            kind: "run",
            id,
            at: optTime(job.completed_at) ?? optTime(job.started_at) ?? now,
            job: {
              id: job.id,
              name: job.name,
              status: job.status,
              conclusion: job.conclusion ?? undefined,
              startedAt: optTime(job.started_at),
              completedAt: optTime(job.completed_at),
              failedStep: failed?.name,
              url: job.html_url ?? undefined,
            },
          },
        },
      ]);
    }

    default:
      return { kind: "ignored", repo, reason: "unhandled" };
  }
}

export function snapshot(repo: RepoRef, pr: PullRequest): PrSnapshot {
  return {
    repo: repo.fullName,
    repoId: repo.id,
    number: pr.number,
    title: pr.title,
    url: pr.html_url,
    author: pr.user.login,
    base: pr.base.ref,
    head: pr.head.ref,
    draft: pr.draft,
    status: pr.merged
      ? "merged"
      : pr.state === "closed"
        ? "closed"
        : pr.state === "open"
          ? "open"
          : undefined,
    mergedBy: pr.merged_by?.login,
    mergeSha: pr.merged ? (pr.merge_commit_sha ?? undefined) : undefined,
    additions: pr.additions,
    deletions: pr.deletions,
    changedFiles: pr.changed_files,
    commits: pr.commits,
  };
}

const person = (u: { login: string; id?: number | undefined }): Person => ({
  login: u.login,
  ...(u.id ? { id: u.id } : {}),
});

/** A workflow by its file path when the settings name one, else by the conventional file name. */
export function isWorkflow(path: string | undefined, run: WorkflowRun, fallback: RegExp): boolean {
  // `path` may carry a ref suffix ("…/deploy.yml@main") for reusable or dynamic workflows.
  const file = run.path.split("@")[0] ?? run.path;
  return path ? file === path : fallback.test(file);
}

/**
 * The environment named in the run title ("Deploy to staging · …"), else the one mapped from the run's branch (not
 * for a deploy started by CI, whose branch is always the default branch).
 */
export function environmentFor(settings: RepoSettings, run: WorkflowRun): string | undefined {
  const title = run.display_title.toLowerCase();
  const names = new Set([...Object.keys(settings.sites ?? {}), ...Object.values(settings.branches ?? {})]);
  for (const environment of names)
    if (new RegExp(`\\b${escapeRegExp(environment.toLowerCase())}\\b`).test(title)) return environment;
  // A deploy started by CI finishing always reports the default branch, so its branch says nothing.
  if (run.event === "workflow_run") return undefined;
  return run.head_branch ? settings.branches?.[run.head_branch] : undefined;
}

export function siteFor(settings: RepoSettings, run: WorkflowRun): string | undefined {
  const environment = environmentFor(settings, run);
  return environment ? settings.sites?.[environment] : undefined;
}

function time(iso: string | null | undefined, fallback: number): number {
  return optTime(iso) ?? fallback;
}

function optTime(iso: string | null | undefined): number | undefined {
  if (!iso) return undefined;
  const t = Date.parse(iso);
  return Number.isFinite(t) ? t : undefined;
}

/** The first non-empty line, trimmed and clipped; raw text (renderers escape it). */
export function firstLineRaw(text: string | null | undefined, max: number): string | undefined {
  const line = (text ?? "").split(/\r?\n/).find((l) => l.trim() !== "");
  const t = line?.trim();
  if (!t) return undefined;
  return t.length <= max ? t : `${t.slice(0, max - 1)}…`;
}

function escapeRegExp(text: string) {
  return text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}
