-- S5 of #6: people in a Slack workspace who linked their GitHub account (/gitnotify link), and how GitNotify
-- reaches them there (/gitnotify notify): a mention in the repository's channel, a DM, or nothing.
-- One GitHub account per workspace: a newer link by someone else replaces the older one (they proved the account).
CREATE TABLE slack_people (
  team_id TEXT NOT NULL,
  slack_user_id TEXT NOT NULL,
  github_login TEXT NOT NULL,
  github_user_id INTEGER,
  notify TEXT NOT NULL DEFAULT 'mention',
  created_at INTEGER NOT NULL,
  PRIMARY KEY (team_id, slack_user_id)
);
CREATE UNIQUE INDEX slack_people_login ON slack_people (team_id, lower(github_login));
CREATE INDEX slack_people_github_user ON slack_people (github_user_id);
