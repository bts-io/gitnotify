-- #3: digests. One row per team digest (a server's channel) and per personal digest (a person in a server).
-- `next_at` is the next send in UTC, recomputed from the local times and zone after every slot.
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

CREATE INDEX discord_digests_next_at ON discord_digests (next_at);
