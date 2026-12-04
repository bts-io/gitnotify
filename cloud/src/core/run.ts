/**
 * A workflow run attempt's state as GitNotify core keeps it (a deploy, or CI on a push): its jobs as they queue,
 * run and finish, and the incident it belongs to. Platform-neutral and pure; integrations render it.
 */

export type RunKind = "deploy" | "ci";

/** What a `workflow_run` event says about the run. Text fields are raw; rendering escapes them. */
export type RunSnapshot = {
  repo: string;
  repoId: number;
  kind: RunKind;
  /** Pull-request CI and the like: tracked so its jobs are recognised, but never posted. */
  ignored: boolean;
  title: string;
  number?: number;
  status: string;
  conclusion?: string;
  branch?: string;
  sha: string;
  commit?: string;
  url: string;
  actor?: string;
  startedAt?: number;
  updatedAt?: number;
  /** The site for this environment, when the config names one. */
  site?: string;
  /** What an incident is tracked by: the branch for CI, the environment for a deploy. */
  scope?: string;
  /** False for a deploy started by CI finishing: GitHub reports the default branch's head, not what was deployed. */
  commitKnown?: boolean;
  /** The pull request the run is for, when its title names one ("Merge pull request #43"). */
  pr?: number;
};

/** The ownership of a CI or deploy breakage, as shown on the run cards it touches. */
export type IncidentView = {
  /** The incident's numeric id in D1, carried by ownership buttons. */
  id?: number;
  kind?: RunKind;
  scope?: string;
  status: "open" | "resolved";
  owner?: string;
  merger?: string;
  author?: string;
  pr?: number;
  prUrl?: string;
  failures: number;
  /** On the card of the failed run: the run number that fixed it. On the fixing run's card: the first failure. */
  resolvedBy?: number;
  firstFailure?: number;
};

export type JobSnapshot = {
  id: number;
  name: string;
  status: string;
  conclusion?: string;
  startedAt?: number;
  completedAt?: number;
  failedStep?: string;
  url?: string;
};

export type RunFact = {
  kind: "run";
  id: string;
  at: number;
  run?: RunSnapshot;
  job?: JobSnapshot;
  incident?: IncidentView;
};

export type RunState = {
  kind: "run";
  runId: number;
  attempt: number;
  run?: RunSnapshot;
  jobs: Record<string, JobSnapshot & { seen: number }>;
  incident?: IncidentView;
  /** Set once this run's completion has been checked against incidents. */
  incidentDone?: boolean;
  applied: string[];
};

const APPLIED = 400;

/** queued / waiting / pending → in_progress → completed; an older event never moves a run or job backwards. */
export function rank(status: string | undefined): number {
  return status === "completed" ? 2 : status === "in_progress" ? 1 : 0;
}

export function applyRunFact(
  state: RunState | undefined,
  fact: RunFact,
  ids: { runId: number; attempt: number },
): RunState {
  const s: RunState = state ? structuredClone(state) : { kind: "run", ...ids, jobs: {}, applied: [] };
  if (s.applied.includes(fact.id)) return s;
  s.applied = [...s.applied, fact.id].slice(-APPLIED);

  if (fact.run) {
    const prev = s.run;
    if (
      !prev ||
      rank(fact.run.status) > rank(prev.status) ||
      (rank(fact.run.status) === rank(prev.status) && (fact.run.updatedAt ?? 0) >= (prev.updatedAt ?? 0))
    )
      s.run = { ...prev, ...definedOnly(fact.run) } as RunSnapshot;
  }
  if (fact.incident) s.incident = fact.incident;
  if (fact.job) {
    const key = String(fact.job.id);
    const prev = s.jobs[key];
    if (!prev || rank(fact.job.status) >= rank(prev.status))
      s.jobs[key] = { ...prev, ...definedOnly(fact.job), seen: prev?.seen ?? fact.at } as JobSnapshot & {
        seen: number;
      };
  }
  return s;
}

/** Posted only once something actually runs: skipped deploys and pull-request CI never reach the channel. */
export function runVisible(s: RunState): boolean {
  if (!s.run || s.run.ignored) return false;
  const jobs = Object.values(s.jobs);
  const worked = jobs.some((j) => rank(j.status) >= 1 && j.conclusion !== "skipped");
  if (s.run.status === "completed") return s.run.conclusion !== "skipped" || worked;
  // GitHub marks a run in progress before deciding its jobs; a deploy whose jobs are all skipped (one started by a
  // pull request's CI) would flash a card stuck at "deploying". Show it once a job has actually started.
  return worked;
}

export const FAILED = new Set(["failure", "timed_out", "startup_failure"]);

export function duration(from: number | undefined, to: number | undefined): string | undefined {
  if (!from || !to) return undefined;
  const seconds = Math.round((to - from) / 1000);
  if (!Number.isFinite(seconds) || seconds < 0) return undefined;
  const h = Math.floor(seconds / 3600);
  const m = Math.floor((seconds % 3600) / 60);
  const sec = seconds % 60;
  return h > 0 ? `${h}h ${m}m` : m > 0 ? `${m}m ${sec}s` : `${sec}s`;
}

function definedOnly<T extends object>(o: T): Partial<T> {
  return Object.fromEntries(Object.entries(o).filter(([, v]) => v !== undefined)) as Partial<T>;
}
