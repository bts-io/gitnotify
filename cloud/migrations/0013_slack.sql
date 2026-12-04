-- S2 of #6: Slack workspaces that installed GitNotify (OAuth v2). The bot token is sealed like webhook URLs
-- (AES-GCM, versioned master key) and wiped when the workspace removes the app. 'removed' workspaces are deleted
-- after 30 days by the daily trigger, like Discord servers.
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

-- "Add to Slack" state: one row per /slack/install visit, bound to the browser by a cookie, single use, 10 minutes.
CREATE TABLE slack_install_sessions (
  state TEXT PRIMARY KEY,
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL,
  used_at INTEGER
);
