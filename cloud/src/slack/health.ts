import { audit } from "../shared/audit";

const DAY = 24 * 60 * 60 * 1000;

/**
 * Workspaces that removed GitNotify (app_uninstalled or tokens_revoked). They stay paused for 30 days, then the
 * daily trigger deletes everything about them.
 */
export async function purgeRemovedWorkspaces(db: D1Database, now = Date.now()): Promise<number> {
  const { results } = await db
    .prepare("SELECT team_id FROM slack_workspaces WHERE status = 'removed' AND removed_at < ?")
    .bind(now - 30 * DAY)
    .all<{ team_id: string }>();
  for (const { team_id } of results) {
    await db.batch([
      ...[
        "slack_digests",
        "slack_email_relays",
        "slack_people",
        "slack_messages",
        "slack_routes",
        "slack_layouts",
        "slack_workspace_repos",
        "slack_workspaces",
      ].map((t) => db.prepare(`DELETE FROM ${t} WHERE team_id = ?`).bind(team_id)),
      db.prepare("DELETE FROM link_sessions WHERE platform = 'slack' AND space_id = ?").bind(team_id),
    ]);
    await audit(db, "purge", "workspace.deleted", team_id);
  }
  return results.length;
}
