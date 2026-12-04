-- S6 of #6: digests in Slack, as discord_digests (0011) and discord_email_relays (0012) for Discord.
-- One row per team digest (a workspace's private digest channel) and per personal digest (a person in a workspace).
-- `next_at` is the next send in UTC, recomputed from the local times and zone after every slot.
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

CREATE INDEX slack_digests_next_at ON slack_digests (next_at);

-- A workspace's own email relay. The shared secret is sealed like bot tokens (AES-GCM, versioned master key).
-- 'pending' until a signed test succeeds, 'paused' after repeated failures, until an admin tests it again.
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
