-- Final D1 schema through migration 0023. No application data is seeded.

CREATE TABLE audit (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  at INTEGER NOT NULL,
  actor TEXT NOT NULL,
  action TEXT NOT NULL,
  subject TEXT NOT NULL
);

CREATE TABLE deliveries (
  id TEXT PRIMARY KEY,
  received_at INTEGER NOT NULL
);

CREATE TABLE discord_digests (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  guild_id TEXT NOT NULL,
  kind TEXT NOT NULL,                 -- 'team' | 'person'
  discord_user_id TEXT NOT NULL DEFAULT '',
  channel_id TEXT,                    -- a team digest's channel
  via TEXT NOT NULL,                  -- 'channel' | 'dm' | 'email' | 'off'
  tz TEXT NOT NULL,
  times TEXT NOT NULL,                -- JSON, e.g. ["09:00","21:00"]
  next_at INTEGER,
  last_sent_at INTEGER,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  UNIQUE (guild_id, kind, discord_user_id)
);

CREATE TABLE discord_email_relays (
  guild_id TEXT PRIMARY KEY,
  url TEXT,
  secret_ciphertext TEXT NOT NULL,
  secret_iv TEXT NOT NULL,
  key_version INTEGER NOT NULL,
  status TEXT NOT NULL DEFAULT 'pending',
  failures INTEGER NOT NULL DEFAULT 0,
  verified_at INTEGER,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);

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

CREATE TABLE discord_guilds (
  guild_id TEXT PRIMARY KEY,
  status TEXT NOT NULL,
  created_at INTEGER NOT NULL
, installed_by TEXT, installed_at INTEGER, scopes TEXT, removed_at INTEGER, checked_at INTEGER);

CREATE TABLE discord_layouts (
  guild_id TEXT NOT NULL,
  repo_id INTEGER NOT NULL,
  layout TEXT NOT NULL,
  category_id TEXT NOT NULL,
  activity_channel_id TEXT,
  deploys_channel_id TEXT,
  roles TEXT NOT NULL DEFAULT '[]',
  created_at INTEGER NOT NULL,
  PRIMARY KEY (guild_id, repo_id)
);

CREATE TABLE discord_messages (
  entity TEXT NOT NULL,
  channel_id TEXT NOT NULL,
  guild_id TEXT NOT NULL,
  message_id TEXT NOT NULL,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (entity, channel_id)
);

CREATE TABLE discord_people (
  guild_id TEXT NOT NULL,
  discord_user_id TEXT NOT NULL,
  github_login TEXT NOT NULL,
  github_user_id INTEGER,
  dm_opt_in INTEGER NOT NULL DEFAULT 1,
  created_at INTEGER NOT NULL, notify TEXT NOT NULL DEFAULT 'mention',
  PRIMARY KEY (guild_id, discord_user_id),
  UNIQUE (guild_id, github_login)
);

CREATE TABLE discord_routes (
  guild_id TEXT NOT NULL,
  repo_id INTEGER NOT NULL,
  kind TEXT NOT NULL,
  channel_id TEXT NOT NULL,
  created_at INTEGER NOT NULL, paused INTEGER NOT NULL DEFAULT 0, needs_repair INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (guild_id, repo_id, kind)
);

CREATE TABLE discord_webhooks (
  channel_id TEXT PRIMARY KEY,
  guild_id TEXT NOT NULL,
  webhook_id TEXT NOT NULL,
  url_ciphertext TEXT NOT NULL,
  url_iv TEXT NOT NULL,
  key_version INTEGER NOT NULL,
  created_at INTEGER NOT NULL
);

CREATE TABLE entities (
  key TEXT PRIMARY KEY,
  repo_id INTEGER NOT NULL,
  state TEXT NOT NULL,
  updated_at INTEGER NOT NULL
, version INTEGER NOT NULL DEFAULT 0);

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

CREATE TABLE installations (
  installation_id INTEGER PRIMARY KEY,
  account_login TEXT,
  status TEXT NOT NULL,
  updated_at INTEGER NOT NULL
);

CREATE TABLE "link_sessions" (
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

CREATE TABLE merges (
  sha TEXT PRIMARY KEY,
  repo_id INTEGER NOT NULL,
  pr INTEGER NOT NULL,
  pr_url TEXT NOT NULL,
  merger TEXT,
  author TEXT NOT NULL,
  merged_at INTEGER NOT NULL
);

CREATE TABLE repo_settings (
  repo_id INTEGER PRIMARY KEY,
  full_name TEXT NOT NULL,
  ci_path TEXT,
  deploy_path TEXT,
  sites TEXT,
  branches TEXT,
  created_at INTEGER NOT NULL
);

CREATE TABLE repos (
  repo_id INTEGER PRIMARY KEY,
  full_name TEXT NOT NULL,
  installation_id INTEGER,
  updated_at INTEGER NOT NULL
);

CREATE TABLE self_revokes (
  github_user_id INTEGER PRIMARY KEY,
  at INTEGER NOT NULL
);

CREATE TABLE sends (
  delivery_id TEXT NOT NULL,
  target TEXT NOT NULL,
  sent_at INTEGER NOT NULL,
  PRIMARY KEY (delivery_id, target)
);

CREATE TABLE setup_sessions (
  id TEXT PRIMARY KEY,
  guild_id TEXT NOT NULL,
  discord_user_id TEXT NOT NULL,
  repos TEXT NOT NULL DEFAULT '[]',
  roles TEXT NOT NULL DEFAULT '[]',
  layout TEXT NOT NULL DEFAULT 'repo',
  status TEXT NOT NULL DEFAULT 'open',
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL
, mode TEXT NOT NULL DEFAULT 'setup');

CREATE TABLE slack_digests (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  team_id TEXT NOT NULL,
  kind TEXT NOT NULL,                 -- 'team' | 'person'
  slack_user_id TEXT NOT NULL DEFAULT '',
  channel_id TEXT,                    -- a team digest's channel
  via TEXT NOT NULL,                  -- 'channel' | 'dm' | 'email' | 'off'
  tz TEXT NOT NULL,
  times TEXT NOT NULL,                -- JSON, e.g. ["09:00","21:00"]
  next_at INTEGER,
  last_sent_at INTEGER,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  UNIQUE (team_id, kind, slack_user_id)
);

CREATE TABLE slack_email_relays (
  team_id TEXT PRIMARY KEY,
  url TEXT,
  secret_ciphertext TEXT NOT NULL,
  secret_iv TEXT NOT NULL,
  key_version INTEGER NOT NULL,
  status TEXT NOT NULL DEFAULT 'pending',
  failures INTEGER NOT NULL DEFAULT 0,
  verified_at INTEGER,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);

CREATE TABLE slack_install_sessions (
  state TEXT PRIMARY KEY,
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL,
  used_at INTEGER
);

CREATE TABLE slack_layouts (
  team_id TEXT NOT NULL,
  repo_id INTEGER NOT NULL,
  activity_channel_id TEXT,
  deploys_channel_id TEXT,
  created_by TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (team_id, repo_id)
);

CREATE TABLE slack_messages (
  team_id TEXT NOT NULL,
  entity TEXT NOT NULL,
  channel_id TEXT NOT NULL,
  ts TEXT NOT NULL,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (team_id, entity, channel_id)
);

CREATE TABLE slack_people (
  team_id TEXT NOT NULL,
  slack_user_id TEXT NOT NULL,
  github_login TEXT NOT NULL,
  github_user_id INTEGER,
  notify TEXT NOT NULL DEFAULT 'mention',
  created_at INTEGER NOT NULL,
  PRIMARY KEY (team_id, slack_user_id)
);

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

CREATE TABLE slack_workspaces (
  team_id TEXT PRIMARY KEY,
  team_name TEXT,
  app_id TEXT NOT NULL,
  bot_user_id TEXT NOT NULL,
  installed_by TEXT NOT NULL,
  installed_at INTEGER NOT NULL,
  scopes TEXT NOT NULL,
  token_ciphertext TEXT,
  token_iv TEXT,
  key_version INTEGER,
  status TEXT NOT NULL,
  removed_at INTEGER,
  created_at INTEGER NOT NULL
);

CREATE TABLE telegram_digests (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  chat_id INTEGER NOT NULL,
  kind TEXT NOT NULL,                 -- 'team' | 'person'
  telegram_user_id INTEGER NOT NULL DEFAULT 0,
  thread_id INTEGER,                  -- a team digest's forum topic, NULL for the group itself
  via TEXT NOT NULL,                  -- 'group' | 'dm' | 'email' | 'off'
  tz TEXT NOT NULL,
  times TEXT NOT NULL,                -- JSON, e.g. ["09:00","21:00"]
  next_at INTEGER,
  last_sent_at INTEGER,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  UNIQUE (chat_id, kind, telegram_user_id)
);

CREATE TABLE telegram_email_relays (
  chat_id INTEGER PRIMARY KEY,
  url TEXT,
  secret_ciphertext TEXT NOT NULL,
  secret_iv TEXT NOT NULL,
  key_version INTEGER NOT NULL,
  status TEXT NOT NULL DEFAULT 'pending',
  failures INTEGER NOT NULL DEFAULT 0,
  verified_at INTEGER,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);

CREATE TABLE telegram_group_repos (
  chat_id INTEGER NOT NULL,
  repo_id INTEGER NOT NULL,
  installation_id INTEGER NOT NULL,
  full_name TEXT NOT NULL,
  connected_by_telegram INTEGER NOT NULL,
  connected_by_github INTEGER NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (chat_id, repo_id)
);

CREATE TABLE telegram_groups (
  chat_id INTEGER PRIMARY KEY,
  type TEXT NOT NULL,
  title TEXT,
  is_forum INTEGER NOT NULL DEFAULT 0,
  status TEXT NOT NULL,
  bot_status TEXT NOT NULL,
  can_manage_topics INTEGER NOT NULL DEFAULT 0,
  member_date INTEGER NOT NULL DEFAULT 0,
  migrated_from INTEGER,
  added_at INTEGER,
  removed_at INTEGER,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);

CREATE TABLE telegram_messages (
  chat_id INTEGER NOT NULL,
  entity TEXT NOT NULL,
  thread_id INTEGER NOT NULL DEFAULT 0,
  message_id INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (chat_id, entity, thread_id)
);

CREATE TABLE telegram_people (
  chat_id INTEGER NOT NULL,
  telegram_user_id INTEGER NOT NULL,
  github_login TEXT NOT NULL,
  github_user_id INTEGER,
  notify TEXT NOT NULL DEFAULT 'mention',
  created_at INTEGER NOT NULL,
  PRIMARY KEY (chat_id, telegram_user_id)
);

CREATE TABLE telegram_routes (
  chat_id INTEGER NOT NULL,
  repo_id INTEGER NOT NULL,
  kind TEXT NOT NULL,
  thread_id INTEGER,
  paused INTEGER NOT NULL DEFAULT 0,
  needs_repair INTEGER NOT NULL DEFAULT 0,
  created_by INTEGER NOT NULL,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (chat_id, repo_id, kind)
);

CREATE INDEX deliveries_received_at ON deliveries (received_at);

CREATE INDEX discord_digests_next_at ON discord_digests (next_at);

CREATE INDEX discord_guild_repos_installation ON discord_guild_repos (installation_id);

CREATE INDEX discord_messages_updated_at ON discord_messages (updated_at);

CREATE INDEX discord_people_discord_user ON discord_people (discord_user_id);

CREATE INDEX discord_routes_repo ON discord_routes (repo_id);

CREATE INDEX entities_updated_at ON entities (updated_at);

CREATE INDEX incidents_updated_at ON incidents (updated_at);

CREATE INDEX link_sessions_space ON link_sessions (platform, space_id);

CREATE INDEX merges_merged_at ON merges (merged_at);

CREATE INDEX repos_installation ON repos (installation_id);

CREATE INDEX sends_sent_at ON sends (sent_at);

CREATE INDEX slack_digests_next_at ON slack_digests (next_at);

CREATE INDEX slack_messages_updated_at ON slack_messages (updated_at);

CREATE INDEX slack_people_github_user ON slack_people (github_user_id);

CREATE UNIQUE INDEX slack_people_login ON slack_people (team_id, lower(github_login));

CREATE INDEX slack_routes_repo ON slack_routes (repo_id);

CREATE INDEX slack_workspace_repos_installation ON slack_workspace_repos (installation_id);

CREATE INDEX slack_workspace_repos_repo ON slack_workspace_repos (repo_id);

CREATE INDEX telegram_digests_next_at ON telegram_digests (next_at);

CREATE INDEX telegram_group_repos_installation ON telegram_group_repos (installation_id);

CREATE INDEX telegram_group_repos_repo ON telegram_group_repos (repo_id);

CREATE INDEX telegram_messages_updated_at ON telegram_messages (updated_at);

CREATE INDEX telegram_people_github_user ON telegram_people (github_user_id);

CREATE UNIQUE INDEX telegram_people_login ON telegram_people (chat_id, lower(github_login));

CREATE INDEX telegram_people_user ON telegram_people (telegram_user_id);

CREATE INDEX telegram_routes_repo ON telegram_routes (repo_id);
