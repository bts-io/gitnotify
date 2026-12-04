-- P6 of #4: scale and safety.

-- Optimistic concurrency: several consumers may apply facts to one entity; a save only lands on the version it read.
ALTER TABLE entities ADD COLUMN version INTEGER NOT NULL DEFAULT 0;

-- Removed-server detection: when each active server was last confirmed to still have GitNotify.
ALTER TABLE discord_guilds ADD COLUMN checked_at INTEGER;
