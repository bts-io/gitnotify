import { z } from "zod";

/**
 * GitHub App installation lifecycle (core). These events carry no repository, so they bypass the event router: they
 * update what core knows about installations, and say which repositories lost (or regained) access. Integrations
 * decide what that means for them (the Discord side removes or pauses routes).
 */

const installationEvent = z.object({
  action: z.string(),
  installation: z.object({ id: z.number(), account: z.object({ login: z.string() }).nullish() }),
  repositories_removed: z.array(z.object({ id: z.number(), full_name: z.string() })).nullish(),
});

export type AccessChange =
  | { kind: "removed"; installationId: number; repoIds: number[] }
  | { kind: "suspended" | "unsuspended"; installationId: number; repoIds: number[] }
  | { kind: "none"; installationId?: number };

export async function onInstallationEvent(
  db: D1Database,
  event: string,
  payload: unknown,
  now = Date.now(),
): Promise<AccessChange> {
  const p = installationEvent.safeParse(payload);
  if (!p.success) return { kind: "none" };
  const { action, installation } = p.data;
  const id = installation.id;
  const repoIds = async () =>
    (
      await db
        .prepare("SELECT repo_id FROM repos WHERE installation_id = ?")
        .bind(id)
        .all<{ repo_id: number }>()
    ).results.map((r) => r.repo_id);
  const setStatus = (status: string) =>
    db
      .prepare(
        `INSERT INTO installations (installation_id, account_login, status, updated_at) VALUES (?, ?, ?, ?)
         ON CONFLICT (installation_id) DO UPDATE SET account_login = excluded.account_login, status = excluded.status,
           updated_at = excluded.updated_at`,
      )
      .bind(id, installation.account?.login ?? null, status, now)
      .run();

  if (event === "installation") {
    if (action === "deleted") {
      await setStatus("deleted");
      return { kind: "removed", installationId: id, repoIds: await repoIds() };
    }
    if (action === "suspend") {
      await setStatus("suspended");
      return { kind: "suspended", installationId: id, repoIds: await repoIds() };
    }
    if (action === "unsuspend" || action === "created" || action === "new_permissions_accepted") {
      await setStatus("active");
      return action === "unsuspend"
        ? { kind: "unsuspended", installationId: id, repoIds: await repoIds() }
        : { kind: "none", installationId: id };
    }
  }
  if (event === "installation_repositories" && action === "removed") {
    const removed = (p.data.repositories_removed ?? []).map((r) => r.id);
    return { kind: "removed", installationId: id, repoIds: removed };
  }
  return { kind: "none", installationId: id };
}

const authorizationEvent = z.object({
  action: z.string(),
  sender: z.object({ id: z.number(), login: z.string() }),
});

/** A GitHub user revoked GitNotify in their GitHub settings: who, so integrations can drop that person's links. */
export function onAuthorizationEvent(payload: unknown): { githubUserId: number; login: string } | undefined {
  const p = authorizationEvent.safeParse(payload);
  if (!p.success || p.data.action !== "revoked") return undefined;
  return { githubUserId: p.data.sender.id, login: p.data.sender.login };
}
