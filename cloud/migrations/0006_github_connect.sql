-- P3 of #4: connecting GitHub to a Discord server, with proof of repository admin.

-- GitHub App installations (core): lifecycle from `installation` webhooks.
CREATE TABLE installations (
  installation_id INTEGER PRIMARY KEY,
  account_login TEXT,
  status TEXT NOT NULL,
  updated_at INTEGER NOT NULL
);

-- One-time links from /github connect: bound to a server and a person, 10 minutes, single use. After GitHub sign-in
-- they hold the proven repositories (the GitHub token itself is never stored).
CREATE TABLE link_sessions (
  nonce TEXT PRIMARY KEY,
  guild_id TEXT NOT NULL,
  discord_user_id TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL,
  used_at INTEGER,
  github_user_id INTEGER,
  github_login TEXT,
  proven TEXT
);

-- Repositories a server may use, each proven administered by the person who connected it.
CREATE TABLE discord_guild_repos (
  guild_id TEXT NOT NULL,
  repo_id INTEGER NOT NULL,
  installation_id INTEGER NOT NULL,
  full_name TEXT NOT NULL,
  connected_by_discord TEXT NOT NULL,
  connected_by_github INTEGER NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (guild_id, repo_id)
);

-- Routes pause (not delete) while an installation is suspended.
ALTER TABLE discord_routes ADD COLUMN paused INTEGER NOT NULL DEFAULT 0;

CREATE INDEX discord_guild_repos_installation ON discord_guild_repos (installation_id);
CREATE INDEX repos_installation ON repos (installation_id);
