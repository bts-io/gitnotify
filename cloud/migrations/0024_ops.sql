-- Operator notices: how far the 15 minute trigger has read the audit trail (key 'audit', value the last audit id).
CREATE TABLE ops_state (
  key TEXT PRIMARY KEY,
  value INTEGER NOT NULL
);
