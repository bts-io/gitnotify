import type { PrFact, PrSnapshot } from "./pr";
import type { RunFact, RunKind, RunSnapshot } from "./run";

/** A GitHub repository, by its stable numeric id. */
export type RepoRef = { id: number; fullName: string; installationId?: number };

/**
 * What core knows about a tracked repository: which workflows are its CI and deploy, and its sites. A repository
 * without settings is not tracked: its events are acknowledged and dropped.
 */
export type RepoSettings = {
  repoId: number;
  fullName: string;
  ciPath?: string;
  deployPath?: string;
  /** Environment name → site URL, for "Open site" on a successful deploy. */
  sites?: Record<string, string>;
  /** Branch → environment name, the fallback when a deploy's title names none. */
  branches?: Record<string, string>;
};

/** A GitHub user; `id` when the payload carries it (logins can change, ids cannot). */
export type Person = { login: string; id?: number };

/** A change to one entity's state (a PR, or a workflow run attempt). */
export type EntityFact =
  | { entity: string; repoId: number; fact: PrFact }
  | { entity: string; repoId: number; fact: RunFact; runId: number; attempt: number };

/** Core's view of an incident, for intents and cards. */
export type IncidentInfo = {
  id: number;
  kind: RunKind;
  scope: string;
  /** For a deploy: its title before " · " (e.g. "Deploy to production"). */
  label?: string;
  owner?: string;
  merger?: string;
  author?: string;
  pr?: number;
  prUrl?: string;
  failures: number;
  firstNumber?: number;
  openedAt: number;
  resolvedNumber?: number;
  resolvedAt?: number;
};

/**
 * "Tell this GitHub user about this." Integrations decide how (a DM, a mention) and whether they can (the person
 * must be linked there). `key` is unique per notification, so a retry never notifies twice.
 */
export type Intent =
  | { kind: "review_requested"; key: string; to: Person; repo: RepoRef; pr: PrSnapshot }
  | {
      kind: "review_result";
      key: string;
      to: Person;
      repo: RepoRef;
      pr: PrSnapshot;
      state: "approved" | "changes_requested";
      reviewer: string;
      /** The review's first line, raw. */
      said?: string;
      reviewUrl: string;
    }
  | {
      kind: "incident_opened";
      key: string;
      to: Person;
      repo: RepoRef;
      role: "owner" | "author";
      incident: IncidentInfo;
      run: RunSnapshot;
      failedJobs: { name: string; step?: string }[];
    }
  | { kind: "incident_handed"; key: string; to: Person; repo: RepoRef; by: string; incident: IncidentInfo }
  | {
      kind: "incident_resolved";
      key: string;
      to: Person;
      repo: RepoRef;
      incident: IncidentInfo;
      run: RunSnapshot;
    };

export type Routed =
  | { kind: "work"; repo: RepoRef; facts: EntityFact[]; intents: Intent[] }
  | { kind: "ignored"; repo?: RepoRef; reason: "untracked-repository" | "unhandled" | "unparsed" };

export const prEntity = (repoId: number, number: number) => `pr:${repoId}:${number}`;
export const runEntity = (repoId: number, runId: number, attempt: number) =>
  `run:${repoId}:${runId}:${attempt}`;
