-- P1 of #4: GitNotify core (keyed by GitHub ids, no Discord) and the Discord integration (scoped by guild_id).
-- `cards`, `incidents` and `merges` held only test data (cleaned in step 0), so they are replaced, not migrated.

DROP TABLE IF EXISTS cards;
DROP TABLE IF EXISTS incidents;
DROP TABLE IF EXISTS merges;

-- ── Core ────────────────────────────────────────────────────────────────────────────────────────────────────

-- A tracked repository and how to read its workflows. No row: its events are acknowledged and dropped.
CREATE TABLE repo_settings (
  repo_id INTEGER PRIMARY KEY,
  full_name TEXT NOT NULL,
  ci_path TEXT,
  deploy_path TEXT,
  sites TEXT,
  branches TEXT,
  created_at INTEGER NOT NULL
);

-- Last seen name and installation of every repository and installation events came from.
CREATE TABLE repos (
  repo_id INTEGER PRIMARY KEY,
  full_name TEXT NOT NULL,
  installation_id INTEGER,
  updated_at INTEGER NOT NULL
);

-- PR and workflow-run state: pr:<repo id>:<number>, run:<repo id>:<run id>:<attempt>. Platform-neutral.
CREATE TABLE entities (
  key TEXT PRIMARY KEY,
  repo_id INTEGER NOT NULL,
  state TEXT NOT NULL,
  updated_at INTEGER NOT NULL
);

-- Who merged what, to find who is responsible for a broken run.
CREATE TABLE merges (
  sha TEXT PRIMARY KEY,
  repo_id INTEGER NOT NULL,
  pr INTEGER NOT NULL,
  pr_url TEXT NOT NULL,
  merger TEXT,
  author TEXT NOT NULL,
  merged_at INTEGER NOT NULL
);

-- One per repository × workflow kind × branch/environment (`key`); a short numeric id for buttons.
CREATE TABLE incidents (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  key TEXT NOT NULL UNIQUE,
  repo_id INTEGER NOT NULL,
  repo TEXT NOT NULL,
  kind TEXT NOT NULL,
  scope TEXT NOT NULL,
  label TEXT,
  status TEXT NOT NULL,
  owner TEXT,
  merger TEXT,
  author TEXT,
  pr INTEGER,
  pr_url TEXT,
  first_run TEXT NOT NULL,
  first_number INTEGER,
  last_run TEXT NOT NULL,
  failures INTEGER NOT NULL,
  opened_at INTEGER NOT NULL,
  resolved_run TEXT,
  resolved_number INTEGER,
  resolved_at INTEGER,
  updated_at INTEGER NOT NULL
);

-- ── Discord integration ─────────────────────────────────────────────────────────────────────────────────────

CREATE TABLE discord_guilds (
  guild_id TEXT PRIMARY KEY,
  status TEXT NOT NULL,
  created_at INTEGER NOT NULL
);

-- Application-owned channel webhooks. The URL (it carries the token) is AES-GCM encrypted; key_version picks the key.
CREATE TABLE discord_webhooks (
  channel_id TEXT PRIMARY KEY,
  guild_id TEXT NOT NULL,
  webhook_id TEXT NOT NULL,
  url_ciphertext TEXT NOT NULL,
  url_iv TEXT NOT NULL,
  key_version INTEGER NOT NULL,
  created_at INTEGER NOT NULL
);

-- Which channel of which server shows a repository's PR cards (activity) and run cards (deploys).
CREATE TABLE discord_routes (
  guild_id TEXT NOT NULL,
  repo_id INTEGER NOT NULL,
  kind TEXT NOT NULL,
  channel_id TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (guild_id, repo_id, kind)
);

-- The Discord message showing an entity in a channel, so it can be edited.
CREATE TABLE discord_messages (
  entity TEXT NOT NULL,
  channel_id TEXT NOT NULL,
  guild_id TEXT NOT NULL,
  message_id TEXT NOT NULL,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (entity, channel_id)
);

-- A GitHub user linked to a Discord user in one server. Only linked people are ever notified.
CREATE TABLE discord_people (
  guild_id TEXT NOT NULL,
  discord_user_id TEXT NOT NULL,
  github_login TEXT NOT NULL,
  github_user_id INTEGER,
  dm_opt_in INTEGER NOT NULL DEFAULT 1,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (guild_id, discord_user_id),
  UNIQUE (guild_id, github_login)
);

CREATE TABLE audit (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  at INTEGER NOT NULL,
  actor TEXT NOT NULL,
  action TEXT NOT NULL,
  subject TEXT NOT NULL
);

CREATE INDEX entities_updated_at ON entities (updated_at);
CREATE INDEX merges_merged_at ON merges (merged_at);
CREATE INDEX incidents_updated_at ON incidents (updated_at);
CREATE INDEX discord_routes_repo ON discord_routes (repo_id);
CREATE INDEX discord_messages_updated_at ON discord_messages (updated_at);
CREATE INDEX discord_people_discord_user ON discord_people (discord_user_id);
