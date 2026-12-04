-- /gitnotify access reuses the /setup wizard's session: 'setup' builds channels, 'access' changes who can read them.
ALTER TABLE setup_sessions ADD COLUMN mode TEXT NOT NULL DEFAULT 'setup';
