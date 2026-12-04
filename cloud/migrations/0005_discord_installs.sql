-- P2 of #4: who installed GitNotify in a server, when, and with which OAuth scopes (from APPLICATION_AUTHORIZED).
ALTER TABLE discord_guilds ADD COLUMN installed_by TEXT;
ALTER TABLE discord_guilds ADD COLUMN installed_at INTEGER;
ALTER TABLE discord_guilds ADD COLUMN scopes TEXT;
ALTER TABLE discord_guilds ADD COLUMN removed_at INTEGER;
