-- Self-hosted runtime only: the tables that stand in for Cloudflare Queues and Durable Object storage.
-- Not part of the D1 schema (tests/schema.rs compares 0001_initial.sql alone).

-- The work queue (cloud/wrangler.jsonc "queues"). body is the job JSON queue.ts sends: facts and intents,
-- never a GitHub payload. leased_until is set while a consumer holds the message.
CREATE TABLE runtime_queue (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  body TEXT NOT NULL,
  attempts INTEGER NOT NULL DEFAULT 0,
  visible_at INTEGER NOT NULL,
  leased_until INTEGER,
  enqueued_at INTEGER NOT NULL
);
CREATE INDEX runtime_queue_visible ON runtime_queue (visible_at);

-- The dead-letter queue: no consumer, kept for inspection.
CREATE TABLE runtime_dead_letters (
  id INTEGER PRIMARY KEY,
  body TEXT NOT NULL,
  attempts INTEGER NOT NULL,
  enqueued_at INTEGER NOT NULL,
  dead_at INTEGER NOT NULL
);

-- One row per Discord server, Slack workspace or Telegram group (GuildDO, SlackWorkspaceDO, TelegramGroupDO):
-- the sequence counter, the pending alarm, and Telegram's rate-limit hold.
CREATE TABLE runtime_spaces (
  platform TEXT NOT NULL,
  space TEXT NOT NULL,
  seq INTEGER NOT NULL DEFAULT 0,
  alarm_at INTEGER,
  hold_until INTEGER,
  PRIMARY KEY (platform, space)
);
CREATE INDEX runtime_spaces_alarm ON runtime_spaces (alarm_at) WHERE alarm_at IS NOT NULL;

-- Pending entity marks (the DOs' `p:<entity>` keys).
CREATE TABLE runtime_marks (
  platform TEXT NOT NULL,
  space TEXT NOT NULL,
  entity TEXT NOT NULL,
  repo_id INTEGER NOT NULL,
  seq INTEGER NOT NULL,
  PRIMARY KEY (platform, space, entity)
);
