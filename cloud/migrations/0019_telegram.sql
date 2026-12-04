-- T1 of #7: Telegram groups GitNotify was added to, learned from my_chat_member updates (and from a command in a
-- group the bot was already in). One bot token serves every group, so a group has no secret of its own.
-- status: 'active', 'public' (the group has a public username, so nothing is posted there) or 'removed'.
-- bot_status: the bot's own Telegram status in the group ('member', 'administrator', 'restricted', 'left',
-- 'kicked') or 'unknown' when the group was first seen through a command.
-- member_date: Telegram's `date` (seconds) of the newest update applied, so an older update never moves a group back.
-- 'removed' and 'public' groups are deleted 30 days after removed_at by the daily trigger, like Slack workspaces.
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
