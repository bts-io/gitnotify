-- T5 of #7: digests in Telegram, as slack_digests (0017) and slack_email_relays for Slack.
-- One row per team digest (posted in the group, or in the forum topic it was turned on in) and per personal digest
-- (a person linked in a group, by private message or email). `next_at` is the next send in UTC, recomputed from the
-- local times and zone after every slot. `telegram_user_id` is 0 for the team digest.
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

CREATE INDEX telegram_digests_next_at ON telegram_digests (next_at);

-- A group's own email relay. The shared secret is sealed like bot tokens (AES-GCM, versioned master key).
-- 'pending' until a signed test succeeds, 'paused' after repeated failures, until an admin tests it again.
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
