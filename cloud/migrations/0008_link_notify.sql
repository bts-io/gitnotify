-- P5 of #4: people link themselves (/link), and choose how GitNotify reaches them in each server (/notify).

-- One-time links now serve two purposes: connecting repositories (P3) and linking a person (P5).
ALTER TABLE link_sessions ADD COLUMN purpose TEXT NOT NULL DEFAULT 'connect';

-- dm | mention | off. Existing links keep DMs (what they had); new links default to mentions.
ALTER TABLE discord_people ADD COLUMN notify TEXT NOT NULL DEFAULT 'mention';
UPDATE discord_people SET notify = CASE WHEN dm_opt_in = 1 THEN 'dm' ELSE 'off' END;
