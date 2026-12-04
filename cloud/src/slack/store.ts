import { audit } from "../shared/audit";
import { open, seal } from "../shared/crypto";
import type { ProvenRepo } from "../shared/github";
import type { LinkSession } from "../shared/link";
import type { SlackRouteKind } from "./names";

export type Workspace = {
  teamId: string;
  teamName: string | null;
  appId: string;
  botUserId: string;
  installedBy: string;
  installedAt: number;
  scopes: string;
  status: "active" | "removed";
  removedAt: number | null;
  createdAt: number;
};

type WorkspaceRow = {
  team_id: string;
  team_name: string | null;
  app_id: string;
  bot_user_id: string;
  installed_by: string;
  installed_at: number;
  scopes: string;
  status: string;
  removed_at: number | null;
  created_at: number;
};

export type NewWorkspace = {
  teamId: string;
  teamName: string | null;
  appId: string;
  botUserId: string;
  installedBy: string;
  scopes: string;
  token: string;
};

/** Installs or reinstalls a workspace: the bot token is sealed, a removed workspace becomes active again. */
export async function saveWorkspace(db: D1Database, masterKey: string, w: NewWorkspace, now = Date.now()) {
  const sealed = await seal(masterKey, w.token);
  await db
    .prepare(
      `INSERT INTO slack_workspaces (team_id, team_name, app_id, bot_user_id, installed_by, installed_at, scopes,
         token_ciphertext, token_iv, key_version, status, removed_at, created_at)
       VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'active', NULL, ?)
       ON CONFLICT (team_id) DO UPDATE SET team_name = excluded.team_name, app_id = excluded.app_id,
         bot_user_id = excluded.bot_user_id, installed_by = excluded.installed_by,
         installed_at = excluded.installed_at, scopes = excluded.scopes,
         token_ciphertext = excluded.token_ciphertext, token_iv = excluded.token_iv,
         key_version = excluded.key_version, status = 'active', removed_at = NULL`,
    )
    .bind(
      w.teamId,
      w.teamName,
      w.appId,
      w.botUserId,
      w.installedBy,
      now,
      w.scopes,
      sealed.ciphertext,
      sealed.iv,
      sealed.version,
      now,
    )
    .run();
}

export async function workspaceByTeam(db: D1Database, teamId: string): Promise<Workspace | undefined> {
  const r = await db
    .prepare(
      `SELECT team_id, team_name, app_id, bot_user_id, installed_by, installed_at, scopes, status, removed_at,
         created_at FROM slack_workspaces WHERE team_id = ?`,
    )
    .bind(teamId)
    .first<WorkspaceRow>();
  if (!r) return undefined;
  return {
    teamId: r.team_id,
    teamName: r.team_name,
    appId: r.app_id,
    botUserId: r.bot_user_id,
    installedBy: r.installed_by,
    installedAt: r.installed_at,
    scopes: r.scopes,
    status: r.status === "removed" ? "removed" : "active",
    removedAt: r.removed_at,
    createdAt: r.created_at,
  };
}

/**
 * GitNotify was uninstalled or its bot token revoked. The token is useless now, so it is wiped. Only an active row
 * changes, which keeps the two Slack events order-independent and a retry harmless.
 */
export async function markWorkspaceRemoved(db: D1Database, teamId: string, now = Date.now()) {
  const r = await db
    .prepare(
      `UPDATE slack_workspaces SET status = 'removed', removed_at = ?, token_ciphertext = NULL, token_iv = NULL,
         key_version = NULL WHERE team_id = ? AND status = 'active'`,
    )
    .bind(now, teamId)
    .run();
  if (r.meta.changes) await audit(db, "slack", "workspace.removed", teamId, now);
}

export async function newInstallSession(db: D1Database, now = Date.now()): Promise<string> {
  const bytes = crypto.getRandomValues(new Uint8Array(32));
  const state = btoa(String.fromCharCode(...bytes))
    .replace(/\+/g, "-")
    .replace(/\//g, "_")
    .replace(/=+$/, "");
  await db
    .prepare("INSERT INTO slack_install_sessions (state, created_at, expires_at) VALUES (?, ?, ?)")
    .bind(state, now, now + 10 * 60 * 1000)
    .run();
  return state;
}

/** An install session that is still usable (issued by us, unexpired, unused). */
export async function liveInstallSession(db: D1Database, state: string, now = Date.now()): Promise<boolean> {
  if (!/^[A-Za-z0-9_-]{43}$/.test(state)) return false;
  const row = await db
    .prepare(
      "SELECT state FROM slack_install_sessions WHERE state = ? AND expires_at > ? AND used_at IS NULL",
    )
    .bind(state, now)
    .first();
  return row !== null;
}

export async function useInstallSession(db: D1Database, state: string, now = Date.now()): Promise<boolean> {
  const r = await db
    .prepare("UPDATE slack_install_sessions SET used_at = ? WHERE state = ? AND used_at IS NULL")
    .bind(now, state)
    .run();
  return r.meta.changes === 1;
}

/** Opens the existing sealed token only for an active workspace. */
export async function workspaceToken(
  db: D1Database,
  team: string,
  masterKey: string,
): Promise<string | undefined> {
  const row = await db
    .prepare(
      "SELECT token_ciphertext, token_iv, key_version FROM slack_workspaces WHERE team_id = ? AND status = 'active'",
    )
    .bind(team)
    .first<{ token_ciphertext: string | null; token_iv: string | null; key_version: number | null }>();
  if (!row?.token_ciphertext || !row.token_iv || !row.key_version) return undefined;
  return open(masterKey, { ciphertext: row.token_ciphertext, iv: row.token_iv, version: row.key_version });
}

export async function connectSlackRepos(
  db: D1Database,
  s: LinkSession,
  repos: ProvenRepo[],
  now = Date.now(),
): Promise<void> {
  const stmts = repos.map((r) =>
    db
      .prepare(`INSERT INTO slack_workspace_repos
    (team_id, repo_id, installation_id, full_name, connected_by_slack, connected_by_github, created_at)
    VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT (team_id, repo_id) DO UPDATE SET
      installation_id = excluded.installation_id, full_name = excluded.full_name,
      connected_by_slack = excluded.connected_by_slack, connected_by_github = excluded.connected_by_github`)
      .bind(s.spaceId, r.repoId, r.installationId, r.fullName, s.userId, s.githubUserId ?? 0, now),
  );
  if (stmts.length) await db.batch(stmts);
  for (const r of repos) await audit(db, `slack:${s.userId}`, "repo.connect", `${s.spaceId}:${r.repoId}`);
}

export async function slackConnectedRepos(
  db: D1Database,
  team: string,
): Promise<{ repoId: number; fullName: string; routed: boolean }[]> {
  const { results } = await db
    .prepare(`SELECT g.repo_id, g.full_name,
    (SELECT count(*) FROM slack_routes r WHERE r.team_id = g.team_id AND r.repo_id = g.repo_id AND r.kind IN ('activity', 'deploys')) = 2 AS routed
    FROM slack_workspace_repos g WHERE g.team_id = ? ORDER BY g.full_name`)
    .bind(team)
    .all<{ repo_id: number; full_name: string; routed: number }>();
  return results.map((r) => ({ repoId: r.repo_id, fullName: r.full_name, routed: r.routed === 1 }));
}

export async function saveSlackRoute(
  db: D1Database,
  route: { teamId: string; repoId: number; kind: SlackRouteKind; channelId: string },
  now = Date.now(),
) {
  await db
    .prepare(`INSERT INTO slack_routes (team_id, repo_id, kind, channel_id, created_at) VALUES (?, ?, ?, ?, ?)
    ON CONFLICT (team_id, repo_id, kind) DO UPDATE SET channel_id = excluded.channel_id`)
    .bind(route.teamId, route.repoId, route.kind, route.channelId, now)
    .run();
}

export type SlackLayout = {
  repoId: number;
  fullName: string;
  activityChannelId: string | null;
  deploysChannelId: string | null;
  activityRouteChannelId: string | null;
  deploysRouteChannelId: string | null;
  createdBy: string;
};

export async function slackLayouts(db: D1Database, team: string): Promise<SlackLayout[]> {
  const { results } = await db
    .prepare(`SELECT l.repo_id, r.full_name, l.activity_channel_id, l.deploys_channel_id, l.created_by,
      activity.channel_id AS activity_route_channel_id, deploys.channel_id AS deploys_route_channel_id
    FROM slack_layouts l JOIN slack_workspace_repos r ON r.team_id = l.team_id AND r.repo_id = l.repo_id
    LEFT JOIN slack_routes activity ON activity.team_id = l.team_id AND activity.repo_id = l.repo_id AND activity.kind = 'activity'
    LEFT JOIN slack_routes deploys ON deploys.team_id = l.team_id AND deploys.repo_id = l.repo_id AND deploys.kind = 'deploys'
    WHERE l.team_id = ? ORDER BY r.full_name`)
    .bind(team)
    .all<{
      repo_id: number;
      full_name: string;
      activity_channel_id: string | null;
      deploys_channel_id: string | null;
      activity_route_channel_id: string | null;
      deploys_route_channel_id: string | null;
      created_by: string;
    }>();
  return results.map((r) => ({
    repoId: r.repo_id,
    fullName: r.full_name,
    activityChannelId: r.activity_channel_id,
    deploysChannelId: r.deploys_channel_id,
    activityRouteChannelId: r.activity_route_channel_id,
    deploysRouteChannelId: r.deploys_route_channel_id,
    createdBy: r.created_by,
  }));
}

/** GitHub access changes affect Slack independently of Discord. */
export async function applySlackAccessChange(
  db: D1Database,
  change: { kind: string; installationId?: number; repoIds?: number[] },
): Promise<number> {
  const ids = [...new Set(change.repoIds ?? [])];
  if (change.kind === "removed" && change.installationId) {
    const connected = await db
      .prepare("SELECT repo_id FROM slack_workspace_repos WHERE installation_id = ?")
      .bind(change.installationId)
      .all<{ repo_id: number }>();
    if (!change.repoIds?.length) for (const r of connected.results) ids.push(r.repo_id);
  }
  if (!ids.length) return 0;
  const marks = ids.map(() => "?").join(",");
  if (change.kind === "removed") {
    await db.batch([
      db.prepare(`DELETE FROM slack_routes WHERE repo_id IN (${marks})`).bind(...ids),
      db.prepare(`DELETE FROM slack_workspace_repos WHERE repo_id IN (${marks})`).bind(...ids),
    ]);
  } else if (change.kind === "suspended" || change.kind === "unsuspended") {
    await db
      .prepare(
        `UPDATE slack_routes SET paused = ? WHERE repo_id IN (${marks})${change.kind === "unsuspended" ? " AND needs_repair = 0" : ""}`,
      )
      .bind(change.kind === "suspended" ? 1 : 0, ...ids)
      .run();
  }
  await audit(db, "github", `access.${change.kind}`, `${change.installationId ?? "?"}:${ids.join(",")}`);
  return ids.length;
}

export type SlackRoute = {
  teamId: string;
  repoId: number;
  kind: SlackRouteKind;
  channelId: string;
};

/** Removed workspaces and paused routes receive no cards, even if their routes still exist. */
export async function slackRoutesForRepo(db: D1Database, repoId: number): Promise<SlackRoute[]> {
  const { results } = await db
    .prepare(`SELECT r.team_id, r.repo_id, r.kind, r.channel_id FROM slack_routes r
      JOIN slack_workspaces w ON w.team_id = r.team_id
      WHERE r.repo_id = ? AND r.paused = 0 AND w.status = 'active'`)
    .bind(repoId)
    .all<{ team_id: string; repo_id: number; kind: SlackRouteKind; channel_id: string }>();
  return results.map((r) => ({
    teamId: r.team_id,
    repoId: r.repo_id,
    kind: r.kind,
    channelId: r.channel_id,
  }));
}

export async function slackMessageFor(
  db: D1Database,
  teamId: string,
  entity: string,
  channelId: string,
): Promise<string | undefined> {
  const row = await db
    .prepare("SELECT ts FROM slack_messages WHERE team_id = ? AND entity = ? AND channel_id = ?")
    .bind(teamId, entity, channelId)
    .first<{ ts: string }>();
  return row?.ts;
}

/** Both a post and a successful edit keep a live card's retention clock current. */
export async function saveSlackMessage(
  db: D1Database,
  m: { teamId: string; entity: string; channelId: string; ts: string },
  now = Date.now(),
): Promise<void> {
  await db
    .prepare(`INSERT INTO slack_messages (team_id, entity, channel_id, ts, updated_at) VALUES (?, ?, ?, ?, ?)
      ON CONFLICT (team_id, entity, channel_id) DO UPDATE SET ts = excluded.ts, updated_at = excluded.updated_at`)
    .bind(m.teamId, m.entity, m.channelId, m.ts, now)
    .run();
}

export async function forgetSlackMessage(
  db: D1Database,
  teamId: string,
  entity: string,
  channelId: string,
): Promise<void> {
  await db
    .prepare("DELETE FROM slack_messages WHERE team_id = ? AND entity = ? AND channel_id = ?")
    .bind(teamId, entity, channelId)
    .run();
}

export async function markSlackRouteForRepair(
  db: D1Database,
  teamId: string,
  channelId: string,
): Promise<void> {
  await db
    .prepare("UPDATE slack_routes SET paused = 1, needs_repair = 1 WHERE team_id = ? AND channel_id = ?")
    .bind(teamId, channelId)
    .run();
}
