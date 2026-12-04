-- T4 of #7: people in a Telegram group who linked their GitHub account (/link), and how GitNotify reaches them
-- there (/notify): a mention in the repository's topic (or the group), a private message, or nothing.
-- Telegram user ids are global, so a private message goes out once per intent even when someone is linked in
-- several groups (as Discord). One GitHub account per group: a newer link by someone else replaces the older one.
CREATE TABLE telegram_people (
  chat_id INTEGER NOT NULL,
  telegram_user_id INTEGER NOT NULL,
  github_login TEXT NOT NULL,
  github_user_id INTEGER,
  notify TEXT NOT NULL DEFAULT 'mention',
  created_at INTEGER NOT NULL,
  PRIMARY KEY (chat_id, telegram_user_id)
);
CREATE UNIQUE INDEX telegram_people_login ON telegram_people (chat_id, lower(github_login));
CREATE INDEX telegram_people_github_user ON telegram_people (github_user_id);
CREATE INDEX telegram_people_user ON telegram_people (telegram_user_id);
