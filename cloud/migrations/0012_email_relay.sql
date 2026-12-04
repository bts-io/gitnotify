-- #3 D4: a server's own email relay. The shared secret is sealed like webhook URLs (AES-GCM, versioned master key).
-- 'pending' until a signed test succeeds; 'paused' after repeated failures, until an admin tests it again.
CREATE TABLE discord_email_relays (
  guild_id TEXT PRIMARY KEY,
  url TEXT,
  secret_ciphertext TEXT NOT NULL,
  secret_iv TEXT NOT NULL,
  key_version INTEGER NOT NULL,
  status TEXT NOT NULL DEFAULT 'pending',
  failures INTEGER NOT NULL DEFAULT 0,
  verified_at INTEGER,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
