-- T3 of #7: the Telegram message behind each live card, so later changes edit it (editMessageText) instead of
-- posting again. thread_id is the forum topic the card was posted in, or 0 for the group itself (0 rather than
-- NULL, because NULLs never collide in a primary key). Message ids are per chat, so chat_id is part of the key.
-- Rows untouched for 30 days are deleted by the daily trigger, like discord_messages and slack_messages.
CREATE TABLE telegram_messages (
  chat_id INTEGER NOT NULL,
  entity TEXT NOT NULL,
  thread_id INTEGER NOT NULL DEFAULT 0,
  message_id INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (chat_id, entity, thread_id)
);
CREATE INDEX telegram_messages_updated_at ON telegram_messages (updated_at);
