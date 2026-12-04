-- Short-lived markers for token revocations initiated by GitNotify after GitHub sign-in.
CREATE TABLE self_revokes (
  github_user_id INTEGER PRIMARY KEY,
  at INTEGER NOT NULL
);
