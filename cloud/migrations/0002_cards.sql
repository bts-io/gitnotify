-- One row per live Discord card (a pull request or a workflow run attempt), edited in place as events arrive.
-- `state` holds only what the card shows (titles, branches, reviewer and job states, the last timeline lines).
-- Purged after 30 days without an update.
CREATE TABLE cards (
  key TEXT PRIMARY KEY,
  channel TEXT NOT NULL,
  message_id TEXT,
  state TEXT NOT NULL,
  updated_at INTEGER NOT NULL
);

CREATE INDEX cards_updated_at ON cards (updated_at);
