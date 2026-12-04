import type { PrState } from "./pr";
import type { RunState } from "./run";
import type { RepoRef, RepoSettings } from "./types";

export type EntityState = PrState | RunState;

/** Core state in D1: platform-neutral, keyed by GitHub ids. */

export type Versioned = { state: EntityState; version: number };

export async function loadEntity(db: D1Database, key: string): Promise<Versioned | undefined> {
  const row = await db
    .prepare("SELECT state, version FROM entities WHERE key = ?")
    .bind(key)
    .first<{ state: string; version: number }>();
  return row ? { state: JSON.parse(row.state) as EntityState, version: row.version } : undefined;
}

/**
 * Compare-and-swap: saves only if nobody saved since `version` was read (undefined: only if it doesn't exist yet).
 * Returns false on a conflict, and the caller re-reads and re-applies (facts are idempotent).
 */
export async function saveEntity(
  db: D1Database,
  key: string,
  repoId: number,
  state: EntityState,
  version: number | undefined,
  now = Date.now(),
): Promise<boolean> {
  const r =
    version === undefined
      ? await db
          .prepare(
            "INSERT INTO entities (key, repo_id, state, updated_at, version) VALUES (?, ?, ?, ?, 1) ON CONFLICT (key) DO NOTHING",
          )
          .bind(key, repoId, JSON.stringify(state), now)
          .run()
      : await db
          .prepare(
            "UPDATE entities SET state = ?, updated_at = ?, version = version + 1 WHERE key = ? AND version = ?",
          )
          .bind(JSON.stringify(state), now, key, version)
          .run();
  return r.meta.changes === 1;
}

export async function loadRepoSettings(db: D1Database, repoId: number): Promise<RepoSettings | undefined> {
  const row = await db
    .prepare(
      "SELECT repo_id, full_name, ci_path, deploy_path, sites, branches FROM repo_settings WHERE repo_id = ?",
    )
    .bind(repoId)
    .first<{
      repo_id: number;
      full_name: string;
      ci_path: string | null;
      deploy_path: string | null;
      sites: string | null;
      branches: string | null;
    }>();
  if (!row) return undefined;
  return {
    repoId: row.repo_id,
    fullName: row.full_name,
    ...(row.ci_path ? { ciPath: row.ci_path } : {}),
    ...(row.deploy_path ? { deployPath: row.deploy_path } : {}),
    ...(row.sites ? { sites: JSON.parse(row.sites) as Record<string, string> } : {}),
    ...(row.branches ? { branches: JSON.parse(row.branches) as Record<string, string> } : {}),
  };
}

/** Starts tracking a repository (idempotent; existing settings are kept unless given). */
export async function trackRepo(db: D1Database, s: RepoSettings, now = Date.now()): Promise<void> {
  await db
    .prepare(
      `INSERT INTO repo_settings (repo_id, full_name, ci_path, deploy_path, sites, branches, created_at)
       VALUES (?, ?, ?, ?, ?, ?, ?)
       ON CONFLICT (repo_id) DO UPDATE SET full_name = excluded.full_name,
         ci_path = COALESCE(excluded.ci_path, repo_settings.ci_path),
         deploy_path = COALESCE(excluded.deploy_path, repo_settings.deploy_path),
         sites = COALESCE(excluded.sites, repo_settings.sites),
         branches = COALESCE(excluded.branches, repo_settings.branches)`,
    )
    .bind(
      s.repoId,
      s.fullName,
      s.ciPath ?? null,
      s.deployPath ?? null,
      s.sites ? JSON.stringify(s.sites) : null,
      s.branches ? JSON.stringify(s.branches) : null,
      now,
    )
    .run();
}

/** Remembers the latest name and installation of a repository an event came from. */
export async function noteRepo(db: D1Database, repo: RepoRef, now = Date.now()): Promise<void> {
  await db
    .prepare(
      `INSERT INTO repos (repo_id, full_name, installation_id, updated_at) VALUES (?, ?, ?, ?)
       ON CONFLICT (repo_id) DO UPDATE SET full_name = excluded.full_name,
         installation_id = COALESCE(excluded.installation_id, repos.installation_id), updated_at = excluded.updated_at`,
    )
    .bind(repo.id, repo.fullName, repo.installationId ?? null, now)
    .run();
}
