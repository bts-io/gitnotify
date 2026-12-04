-- P4 of #4: /setup builds channels itself; /gitnotify repair restores them.

-- The wizard's state between clicks (custom ids stay short). 15 minutes, owned by the person who ran /setup.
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
);

-- What /setup created for a repository in a server, so repair can restore exactly that (never broader access).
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

-- A route whose webhook or channel disappeared: paused, and shown in /gitnotify status until repaired.
ALTER TABLE discord_routes ADD COLUMN needs_repair INTEGER NOT NULL DEFAULT 0;
