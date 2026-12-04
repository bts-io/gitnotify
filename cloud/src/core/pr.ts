/**
 * A pull request's state as GitNotify core keeps it: platform-neutral, keyed by GitHub ids, with a timeline of
 * structured events (not rendered text). Integrations (Discord today) decide how it looks. Pure.
 */

export type ReviewerState = "requested" | "approved" | "changes_requested" | "commented" | "dismissed";

export type PrSnapshot = {
  repo: string;
  repoId: number;
  number: number;
  title: string;
  url: string;
  author: string;
  base: string;
  head: string;
  draft?: boolean;
  status?: "open" | "closed" | "merged";
  mergedBy?: string;
  /** The merge commit, once merged: a failed run on it is traced back to this PR's merger. */
  mergeSha?: string;
  additions?: number;
  deletions?: number;
  changedFiles?: number;
  commits?: number;
};

/** What happened, in data. `said` fields are the first line of a review, raw (renderers escape everything). */
export type PrEvent =
  | { type: "opened"; actor: string; draft: boolean }
  | { type: "ready"; actor: string }
  | { type: "draft"; actor: string }
  | { type: "reopened"; actor: string }
  | { type: "pushed"; actor: string; sha?: string; commits?: number }
  | { type: "closed"; actor: string }
  | { type: "merged"; base: string; by?: string }
  | { type: "title"; actor: string }
  | { type: "review_requested"; reviewer?: string; team?: string }
  | { type: "review_request_removed"; reviewer?: string; team?: string }
  | { type: "approved"; reviewer: string }
  | { type: "changes_requested"; reviewer: string; said?: string }
  | { type: "commented"; reviewer: string; said?: string }
  | { type: "dismissed"; reviewer: string }
  | {
      type: "incident_opened";
      kind: "ci" | "deploy";
      scope: string;
      label?: string;
      run?: number;
      owner?: string;
    }
  | { type: "incident_fixed"; kind: "ci" | "deploy"; scope: string; label?: string; run?: number }
  | { type: "incident_owner"; kind: "ci" | "deploy"; scope: string; label?: string; by: string; to: string };

export type PrFact = {
  kind: "pr";
  /** The delivery id (or another unique id): applying the same fact twice changes nothing. */
  id: string;
  /** When it happened on GitHub (ms), for ordering; events can arrive out of order. */
  at: number;
  pr: PrSnapshot;
  event?: PrEvent;
  reviewer?: { login: string; state: ReviewerState | "removed" };
  team?: { name: string; add: boolean };
  /** A line added from elsewhere (an incident) that carries only part of the snapshot: skip if there is no state. */
  onlyIfExists?: boolean;
};

export type PrState = {
  kind: "pr";
  pr: PrSnapshot;
  snapshotAt: number;
  reviewers: Record<string, { state: ReviewerState; at: number }>;
  teams: string[];
  timeline: { id: string; at: number; event: PrEvent }[];
  /** How many timeline events were dropped to keep the state small. */
  earlier: number;
  applied: string[];
};

export const TIMELINE = 10;
const APPLIED = 200;

export function applyPrFact(state: PrState | undefined, fact: PrFact): PrState {
  const s: PrState = state
    ? structuredClone(state)
    : {
        kind: "pr",
        pr: fact.pr,
        snapshotAt: 0,
        reviewers: {},
        teams: [],
        timeline: [],
        earlier: 0,
        applied: [],
      };
  if (s.applied.includes(fact.id)) return s;
  s.applied = [...s.applied, fact.id].slice(-APPLIED);

  if (fact.at >= s.snapshotAt) {
    // Keep fields a smaller payload (a review's pull request) does not carry.
    const merged: PrSnapshot = { ...s.pr };
    for (const [k, v] of Object.entries(fact.pr))
      if (v !== undefined) (merged as Record<string, unknown>)[k] = v;
    s.pr = merged;
    s.snapshotAt = fact.at;
  }

  if (fact.reviewer) {
    const key = fact.reviewer.login;
    const prev = s.reviewers[key];
    if (!prev || fact.at >= prev.at) {
      if (fact.reviewer.state === "removed") delete s.reviewers[key];
      else s.reviewers[key] = { state: fact.reviewer.state, at: fact.at };
    }
  }
  if (fact.team) {
    s.teams = fact.team.add
      ? [...new Set([...s.teams, fact.team.name])]
      : s.teams.filter((t) => t !== fact.team?.name);
  }

  if (fact.event) {
    s.timeline.push({ id: fact.id, at: fact.at, event: fact.event });
    s.timeline.sort((a, b) => a.at - b.at);
    if (s.timeline.length > TIMELINE) {
      s.earlier += s.timeline.length - TIMELINE;
      s.timeline = s.timeline.slice(-TIMELINE);
    }
  }
  return s;
}

/** The pull request's overall state, for any renderer: what colour and headline it gets is up to the integration. */
export type PrPhase =
  | { phase: "merged"; by?: string }
  | { phase: "closed" }
  | { phase: "draft" }
  | { phase: "changes_requested"; by: string[] }
  | { phase: "waiting"; reviewers: string[]; teams: string[] }
  | { phase: "approved"; by: string[] }
  | { phase: "open" };

export function prPhase(s: PrState): PrPhase {
  const { pr } = s;
  if (pr.status === "merged") return { phase: "merged", ...(pr.mergedBy ? { by: pr.mergedBy } : {}) };
  if (pr.status === "closed") return { phase: "closed" };
  if (pr.draft) return { phase: "draft" };
  const by = (state: ReviewerState) =>
    Object.entries(s.reviewers)
      .filter(([, r]) => r.state === state)
      .map(([login]) => login);
  const changes = by("changes_requested");
  if (changes.length) return { phase: "changes_requested", by: changes };
  const requested = by("requested");
  if (requested.length || s.teams.length) return { phase: "waiting", reviewers: requested, teams: s.teams };
  const approved = by("approved");
  if (approved.length) return { phase: "approved", by: approved };
  return { phase: "open" };
}
