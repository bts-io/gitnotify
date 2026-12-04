import type { PrState } from "./pr";
import { FAILED, type IncidentView, type RunState } from "./run";
import { type EntityFact, type IncidentInfo, type Intent, prEntity, type RepoRef } from "./types";

/**
 * CI and deploy breakages on pushed branches (core, platform-neutral). The first failure after green opens an
 * incident owned by whoever merged the change (else the pusher); more failures add to it; the next green run of the
 * same workflow on the same branch or environment resolves it. Only the opening, a hand-over and the resolution
 * produce intents.
 */

export type IncidentRow = {
  id: number;
  key: string;
  repo_id: number;
  repo: string;
  kind: "ci" | "deploy";
  scope: string;
  label: string | null;
  status: "open" | "resolved";
  owner: string | null;
  merger: string | null;
  author: string | null;
  pr: number | null;
  pr_url: string | null;
  first_run: string;
  first_number: number | null;
  last_run: string;
  failures: number;
  opened_at: number;
  resolved_run: string | null;
  resolved_number: number | null;
  resolved_at: number | null;
};

/** Records a merged pull request's merge commit, so a failure on it can be traced to its merger. Idempotent. */
export async function recordMerge(db: D1Database, s: PrState, now = Date.now()): Promise<void> {
  if (s.pr.status !== "merged" || !s.pr.mergeSha) return;
  await db
    .prepare(
      `INSERT INTO merges (sha, repo_id, pr, pr_url, merger, author, merged_at) VALUES (?, ?, ?, ?, ?, ?, ?)
       ON CONFLICT (sha) DO NOTHING`,
    )
    .bind(s.pr.mergeSha, s.pr.repoId, s.pr.number, s.pr.url, s.pr.mergedBy ?? null, s.pr.author, now)
    .run();
}

export type Outcome = { view?: IncidentView; facts: EntityFact[]; intents: Intent[] };

/**
 * Checks a completed run against its incident. Returns what the run's own state shows, follow-up facts (the PR's
 * timeline, the earlier failed runs) and intents. Safe to call again for the same run: the database changes once,
 * and what it returns is idempotent (fact ids, intent keys).
 */
export async function onRunCompleted(
  db: D1Database,
  s: RunState,
  runKey: string,
  now = Date.now(),
): Promise<Outcome> {
  const none: Outcome = { facts: [], intents: [] };
  const run = s.run;
  if (!run || run.ignored || run.status !== "completed") return none;
  const conclusion = run.conclusion ?? "";
  const failed = FAILED.has(conclusion);
  if (!failed && conclusion !== "success") return none;

  const scope = run.scope ?? run.branch ?? "?";
  const key = `${run.repoId}:${run.kind}:${scope}`;
  const label = run.kind === "deploy" ? (run.title.split(" · ")[0] ?? run.title).slice(0, 120) : null;
  const repo: RepoRef = { id: run.repoId, fullName: run.repo };
  const tag = `incident:${key}:${runKey}`;
  let row = await db.prepare("SELECT * FROM incidents WHERE key = ?").bind(key).first<IncidentRow>();

  if (failed) {
    // A retry of a failure this incident already counted (even if it has since been resolved) changes nothing.
    if (row && row.status !== "open" && (row.first_run === runKey || row.last_run === runKey))
      return { ...none, view: view(row) };
    if (row?.status === "open") {
      if (row.last_run !== runKey && row.first_run !== runKey) {
        await db
          .prepare("UPDATE incidents SET failures = failures + 1, last_run = ?, updated_at = ? WHERE key = ?")
          .bind(runKey, now, key)
          .run();
        row = { ...row, failures: row.failures + 1, last_run: runKey };
      }
      // The opening run regenerates its follow-ups on a retry; later failures notify nobody.
      return row.first_run === runKey
        ? { view: view(row), ...opening(row, s, repo, tag) }
        : { ...none, view: view(row) };
    }
    // The PR the run names (a deploy started by CI), else the merge commit it built.
    type Merge = { pr: number; pr_url: string; merger: string | null; author: string };
    const merge = run.pr
      ? await db
          .prepare(
            "SELECT pr, pr_url, merger, author FROM merges WHERE repo_id = ? AND pr = ? ORDER BY merged_at DESC",
          )
          .bind(run.repoId, run.pr)
          .first<Merge>()
      : run.commitKnown === false
        ? null
        : await db
            .prepare("SELECT pr, pr_url, merger, author FROM merges WHERE sha = ?")
            .bind(run.sha)
            .first<Merge>();
    const owner = merge?.merger ?? run.actor ?? null;
    await db
      .prepare(
        `INSERT INTO incidents (key, repo_id, repo, kind, scope, label, status, owner, merger, author, pr, pr_url,
           first_run, first_number, last_run, failures, opened_at, resolved_run, resolved_number, resolved_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, 'open', ?, ?, ?, ?, ?, ?, ?, ?, 1, ?, NULL, NULL, NULL, ?)
         ON CONFLICT (key) DO UPDATE SET repo = excluded.repo, label = excluded.label, status = 'open',
           owner = excluded.owner, merger = excluded.merger, author = excluded.author, pr = excluded.pr,
           pr_url = excluded.pr_url, first_run = excluded.first_run, first_number = excluded.first_number,
           last_run = excluded.last_run, failures = 1, opened_at = excluded.opened_at, resolved_run = NULL,
           resolved_number = NULL, resolved_at = NULL, updated_at = excluded.updated_at`,
      )
      .bind(
        key,
        run.repoId,
        run.repo,
        run.kind,
        scope,
        label,
        owner,
        merge?.merger ?? null,
        merge?.author ?? null,
        merge?.pr ?? null,
        merge?.pr_url ?? null,
        runKey,
        run.number ?? null,
        runKey,
        now,
        now,
      )
      .run();
    const opened = await db.prepare("SELECT * FROM incidents WHERE key = ?").bind(key).first<IncidentRow>();
    return opened ? { view: view(opened), ...opening(opened, s, repo, tag) } : none;
  }

  // A green run.
  if (!row) return none;
  if (row.status === "open") {
    await db
      .prepare(
        "UPDATE incidents SET status = 'resolved', resolved_run = ?, resolved_number = ?, resolved_at = ?, updated_at = ? WHERE key = ?",
      )
      .bind(runKey, run.number ?? null, now, now, key)
      .run();
    row = {
      ...row,
      status: "resolved",
      resolved_run: runKey,
      resolved_number: run.number ?? null,
      resolved_at: now,
    };
  } else if (row.resolved_run !== runKey) {
    return none;
  }
  return {
    view: { ...view(row), ...(row.first_number ? { firstFailure: row.first_number } : {}) },
    ...resolved(row, s, repo, tag, runKey),
  };
}

export function info(row: IncidentRow): IncidentInfo {
  return {
    id: row.id,
    kind: row.kind,
    scope: row.scope,
    ...(row.label ? { label: row.label } : {}),
    ...(row.owner ? { owner: row.owner } : {}),
    ...(row.merger ? { merger: row.merger } : {}),
    ...(row.author ? { author: row.author } : {}),
    ...(row.pr ? { pr: row.pr } : {}),
    ...(row.pr_url ? { prUrl: row.pr_url } : {}),
    failures: row.failures,
    ...(row.first_number ? { firstNumber: row.first_number } : {}),
    openedAt: row.opened_at,
    ...(row.resolved_number ? { resolvedNumber: row.resolved_number } : {}),
    ...(row.resolved_at ? { resolvedAt: row.resolved_at } : {}),
  };
}

export function view(row: IncidentRow): IncidentView {
  return {
    id: row.id,
    kind: row.kind,
    scope: row.scope,
    status: row.status,
    ...(row.owner ? { owner: row.owner } : {}),
    ...(row.merger ? { merger: row.merger } : {}),
    ...(row.author ? { author: row.author } : {}),
    ...(row.pr ? { pr: row.pr } : {}),
    ...(row.pr_url ? { prUrl: row.pr_url } : {}),
    failures: row.failures,
    ...(row.resolved_number ? { resolvedBy: row.resolved_number } : {}),
    ...(row.first_number ? { firstFailure: row.first_number } : {}),
  };
}

function opening(row: IncidentRow, s: RunState, repo: RepoRef, tag: string): Omit<Outcome, "view"> {
  const run = s.run!;
  const failedJobs = Object.values(s.jobs)
    .filter((j) => FAILED.has(j.conclusion ?? ""))
    .map((j) => ({ name: j.name, ...(j.failedStep ? { step: j.failedStep } : {}) }));
  const inc = info(row);
  const intents: Intent[] = [];
  if (row.owner)
    intents.push({
      kind: "incident_opened",
      key: `${tag}:owner`,
      to: { login: row.owner },
      repo,
      role: "owner",
      incident: inc,
      run,
      failedJobs,
    });
  if (row.author && row.author.toLowerCase() !== (row.owner ?? "").toLowerCase())
    intents.push({
      kind: "incident_opened",
      key: `${tag}:author`,
      to: { login: row.author },
      repo,
      role: "author",
      incident: inc,
      run,
      failedJobs,
    });
  const facts = prLine(row, `${tag}:pr`, {
    type: "incident_opened",
    kind: row.kind,
    scope: row.scope,
    ...(row.label ? { label: row.label } : {}),
    ...(run.number ? { run: run.number } : {}),
    ...(row.owner ? { owner: row.owner } : {}),
  });
  return { facts, intents };
}

function resolved(
  row: IncidentRow,
  s: RunState,
  repo: RepoRef,
  tag: string,
  runKey: string,
): Omit<Outcome, "view"> {
  const run = s.run!;
  const intents: Intent[] = row.owner
    ? [
        {
          kind: "incident_resolved",
          key: `${tag}:resolved`,
          to: { login: row.owner },
          repo,
          incident: info(row),
          run,
        },
      ]
    : [];
  // The failed runs' states learn who fixed them.
  const v = view(row);
  const facts: EntityFact[] = [];
  for (const failedKey of new Set([row.first_run, row.last_run])) {
    if (failedKey === runKey) continue;
    // run:<repo id>:<run id>:<attempt>
    const [, repoId, runId, attempt] = failedKey.split(":");
    facts.push({
      entity: failedKey,
      repoId: Number(repoId),
      runId: Number(runId),
      attempt: Number(attempt),
      fact: { kind: "run", id: `${tag}:${failedKey}`, at: Date.now(), incident: v },
    });
  }
  facts.push(
    ...prLine(row, `${tag}:pr`, {
      type: "incident_fixed",
      kind: row.kind,
      scope: row.scope,
      ...(row.label ? { label: row.label } : {}),
      ...(run.number ? { run: run.number } : {}),
    }),
  );
  return { facts, intents };
}

/** A line on the PR's timeline, when the incident came from a merged PR. */
export function prLine(
  row: IncidentRow,
  id: string,
  event: NonNullable<import("./pr").PrFact["event"]>,
): EntityFact[] {
  if (!row.pr || !row.pr_url) return [];
  return [
    {
      entity: prEntity(row.repo_id, row.pr),
      repoId: row.repo_id,
      fact: {
        kind: "pr",
        id,
        at: Date.now(),
        // Only the number and URL are known here; the stored state keeps everything else (see applyPrFact).
        pr: { repo: row.repo, repoId: row.repo_id, number: row.pr, url: row.pr_url } as never,
        event,
        onlyIfExists: true,
      },
    },
  ];
}
