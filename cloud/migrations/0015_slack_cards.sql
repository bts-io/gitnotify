-- S4 of #6: the Slack message behind each live card, so later changes edit it (chat.update) instead of posting
-- again. Keyed by workspace too: a channel shared between workspaces (Slack Connect) keeps the same channel id.
-- Rows untouched for 30 days are deleted by the daily trigger, like discord_messages.
CREATE TABLE slack_messages (
  team_id TEXT NOT NULL,
  entity TEXT NOT NULL,
  channel_id TEXT NOT NULL,
  ts TEXT NOT NULL,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (team_id, entity, channel_id)
);
CREATE INDEX slack_messages_updated_at ON slack_messages (updated_at);
