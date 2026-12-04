-- T2 of #7: repositories connected to a Telegram group, and where each repository's cards go in it.

-- Repositories a group may use, each proven administered (on GitHub) by the group admin who connected it.
CREATE TABLE telegram_group_repos (
  chat_id INTEGER NOT NULL,
  repo_id INTEGER NOT NULL,
  installation_id INTEGER NOT NULL,
  full_name TEXT NOT NULL,
  connected_by_telegram INTEGER NOT NULL,
  connected_by_github INTEGER NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (chat_id, repo_id)
);
CREATE INDEX telegram_group_repos_installation ON telegram_group_repos (installation_id);
CREATE INDEX telegram_group_repos_repo ON telegram_group_repos (repo_id);

-- Where a repository's cards go in a group (T3 posts them). thread_id is the forum topic GitNotify made
-- (`<repo> · activity` or `<repo> · deploys`), or NULL for the group itself when topics are off or GitNotify can't
-- manage them. Paused while GitHub access is suspended or the topic needs /repair.
CREATE TABLE telegram_routes (
  chat_id INTEGER NOT NULL,
  repo_id INTEGER NOT NULL,
  kind TEXT NOT NULL,
  thread_id INTEGER,
  paused INTEGER NOT NULL DEFAULT 0,
  needs_repair INTEGER NOT NULL DEFAULT 0,
  created_by INTEGER NOT NULL,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (chat_id, repo_id, kind)
);
CREATE INDEX telegram_routes_repo ON telegram_routes (repo_id);
