-- S3 of #6: one-time GitHub links for every chat platform, and Slack's connected repositories, channels and routes.

-- link_sessions loses its Discord-only columns: platform + space (server or workspace) + the person who asked.
CREATE TABLE link_sessions_new (
  nonce TEXT PRIMARY KEY,
  platform TEXT NOT NULL,
  space_id TEXT NOT NULL,
  user_id TEXT NOT NULL,
  purpose TEXT NOT NULL DEFAULT 'connect',
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL,
  used_at INTEGER,
  github_user_id INTEGER,
  github_login TEXT,
  proven TEXT
);
INSERT INTO link_sessions_new (nonce, platform, space_id, user_id, purpose, created_at, expires_at, used_at,
  github_user_id, github_login, proven)
  SELECT nonce, 'discord', guild_id, discord_user_id, purpose, created_at, expires_at, used_at,
    github_user_id, github_login, proven FROM link_sessions;
DROP TABLE link_sessions;
ALTER TABLE link_sessions_new RENAME TO link_sessions;
CREATE INDEX link_sessions_space ON link_sessions (platform, space_id);

-- Repositories a workspace may use, each proven administered by the person who connected it.
CREATE TABLE slack_workspace_repos (
  team_id TEXT NOT NULL,
  repo_id INTEGER NOT NULL,
  installation_id INTEGER NOT NULL,
  full_name TEXT NOT NULL,
  connected_by_slack TEXT NOT NULL,
  connected_by_github INTEGER NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (team_id, repo_id)
);
CREATE INDEX slack_workspace_repos_installation ON slack_workspace_repos (installation_id);
CREATE INDEX slack_workspace_repos_repo ON slack_workspace_repos (repo_id);

-- What /gitnotify setup created for a repository, so repair restores exactly that.
CREATE TABLE slack_layouts (
  team_id TEXT NOT NULL,
  repo_id INTEGER NOT NULL,
  activity_channel_id TEXT,
  deploys_channel_id TEXT,
  created_by TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (team_id, repo_id)
);

-- Where a repository's cards go in a workspace (S4 posts them). Paused while GitHub access is suspended or a
-- channel needs repair.
CREATE TABLE slack_routes (
  team_id TEXT NOT NULL,
  repo_id INTEGER NOT NULL,
  kind TEXT NOT NULL,
  channel_id TEXT NOT NULL,
  paused INTEGER NOT NULL DEFAULT 0,
  needs_repair INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (team_id, repo_id, kind)
);
CREATE INDEX slack_routes_repo ON slack_routes (repo_id);
