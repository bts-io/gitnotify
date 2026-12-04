import type { IncidentRow } from "./incidents";
import type { PrState } from "./pr";

/**
 * The digest (#3): what needs attention across some repositories, for a team or for one GitHub user. Pure over rows
 * core already keeps (PR state, incidents); which repositories and which reader is the integration's business, as is
 * every word of how it looks. Raw GitHub text only: renderers escape.
 *
 * A personal digest holds only what involves the reader (incidents they own, reviews asked of them, their own PRs):
 * things GitHub already shows them. Anyone can link in a server, so the whole picture is for the team digest, which
 * only goes to a private channel.
 */

export type DigestIncident = {
  id: number;
  repo: string;
  kind: "ci" | "deploy";
  scope: string;
  label?: string;
  owner?: string;
  pr?: number;
  prUrl?: string;
  failures: number;
  openedAt: number;
  resolvedAt?: number;
  resolvedNumber?: number;
  /** The reader owns it (always, in a personal digest). */
  yours: boolean;
};

export type DigestPr = {
  repo: string;
  number: number;
  title: string;
  url: string;
  author: string;
  /** Who it waits on (reviews), or who asked for changes. */
  people: string[];
  /** Since when: the oldest pending request, or the latest change request. */
  since: number;
};

export type Digest = {
  at: number;
  since: number;
  /** A GitHub login for a personal digest; absent for a team's. */
  reader?: string;
  open: DigestIncident[];
  resolved: DigestIncident[];
  /** PRs waiting on review: all of them for a team, the reader's review requests for a person. */
  reviews: DigestPr[];
  /** PRs with changes requested: all of them for a team, the reader's own PRs for a person. */
  changes: DigestPr[];
};

export type DigestInput = {
  now: number;
  since: number;
  reader?: string;
  prs: PrState[];
  incidents: IncidentRow[];
};

const same = (a: string | undefined | null, b: string | undefined) =>
  !!a && !!b && a.toLowerCase() === b.toLowerCase();

export function buildDigest({ now, since, reader, prs, incidents }: DigestInput): Digest {
  const item = (r: IncidentRow): DigestIncident => ({
    id: r.id,
    repo: r.repo,
    kind: r.kind,
    scope: r.scope,
    ...(r.label ? { label: r.label } : {}),
    ...(r.owner ? { owner: r.owner } : {}),
    ...(r.pr ? { pr: r.pr } : {}),
    ...(r.pr_url ? { prUrl: r.pr_url } : {}),
    failures: r.failures,
    openedAt: r.opened_at,
    ...(r.resolved_at ? { resolvedAt: r.resolved_at } : {}),
    ...(r.resolved_number ? { resolvedNumber: r.resolved_number } : {}),
    yours: same(r.owner, reader),
  });
  const mine = (r: IncidentRow) => !reader || same(r.owner, reader);
  // Longest broken first.
  const open = incidents
    .filter((r) => r.status === "open" && mine(r))
    .map(item)
    .sort((a, b) => a.openedAt - b.openedAt);
  const resolved = incidents
    .filter(
      (r) =>
        r.status === "resolved" && mine(r) && (r.resolved_at ?? 0) > since && (r.resolved_at ?? 0) <= now,
    )
    .map(item)
    .sort((a, b) => (a.resolvedAt ?? 0) - (b.resolvedAt ?? 0));

  const reviews: DigestPr[] = [];
  const changes: DigestPr[] = [];
  for (const s of prs) {
    const pr = s.pr;
    if ((pr.status ?? "open") !== "open" || pr.draft) continue;
    const base = { repo: pr.repo, number: pr.number, title: pr.title, url: pr.url, author: pr.author };
    const entries = Object.entries(s.reviewers);
    const asked = entries.filter(([, r]) => r.state === "changes_requested");
    if (asked.length) {
      if (!reader || same(pr.author, reader))
        changes.push({
          ...base,
          people: asked.map(([l]) => l),
          since: Math.max(...asked.map(([, r]) => r.at)),
        });
      // Waiting on the author, not on reviewers: not a review to do.
      continue;
    }
    const waiting = entries.filter(([, r]) => r.state === "requested");
    if (!waiting.length) continue;
    if (reader && !waiting.some(([l]) => same(l, reader))) continue;
    reviews.push({
      ...base,
      people: waiting.map(([l]) => l),
      since: Math.min(...waiting.map(([, r]) => r.at)),
    });
  }
  const oldest = (a: DigestPr, b: DigestPr) => a.since - b.since;
  return {
    at: now,
    since,
    ...(reader ? { reader } : {}),
    open,
    resolved,
    reviews: reviews.sort(oldest),
    changes: changes.sort(oldest),
  };
}

/** Nothing to say: the digest isn't sent (Hani, 2026-09-24). */
export const isEmpty = (d: Digest) =>
  !d.open.length && !d.resolved.length && !d.reviews.length && !d.changes.length;

/** The rows a digest is built from, for some repositories. Open PRs come from entities kept up to 30 days. */
export async function digestRows(
  db: D1Database,
  repoIds: number[],
  since: number,
): Promise<{ prs: PrState[]; incidents: IncidentRow[] }> {
  if (!repoIds.length) return { prs: [], incidents: [] };
  const ids = repoIds.map(() => "?").join(", ");
  const [prs, incidents] = await db.batch([
    db.prepare(`SELECT state FROM entities WHERE repo_id IN (${ids}) AND key LIKE 'pr:%'`).bind(...repoIds),
    db
      .prepare(
        `SELECT * FROM incidents WHERE repo_id IN (${ids}) AND (status = 'open' OR resolved_at > ?) ORDER BY id`,
      )
      .bind(...repoIds, since),
  ]);
  return {
    prs: (prs!.results as { state: string }[]).map((r) => JSON.parse(r.state) as PrState),
    incidents: incidents!.results as IncidentRow[],
  };
}
