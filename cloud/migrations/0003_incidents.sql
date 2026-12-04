-- Who merged what: a failed run's commit is looked up here to find the person responsible. Purged after 30 days.
CREATE TABLE merges (
  sha TEXT PRIMARY KEY,
  repo TEXT NOT NULL,
  pr INTEGER NOT NULL,
  pr_url TEXT NOT NULL,
  merger TEXT,
  author TEXT NOT NULL,
  merged_at INTEGER NOT NULL
);

-- One row per repository × workflow kind × branch or environment: the current (or last) CI or deploy breakage.
-- A new failure after a resolution replaces the row. Resolved rows are purged after 30 days.
CREATE TABLE incidents (
  key TEXT PRIMARY KEY,
  repo TEXT NOT NULL,
  kind TEXT NOT NULL,
  scope TEXT NOT NULL,
  label TEXT NOT NULL,
  status TEXT NOT NULL,
  owner TEXT,
  merger TEXT,
  author TEXT,
  pr INTEGER,
  pr_url TEXT,
  first_run TEXT NOT NULL,
  first_number INTEGER,
  last_run TEXT NOT NULL,
  failures INTEGER NOT NULL,
  opened_at INTEGER NOT NULL,
  resolved_run TEXT,
  resolved_number INTEGER,
  resolved_at INTEGER,
  updated_at INTEGER NOT NULL
);

CREATE INDEX merges_merged_at ON merges (merged_at);
CREATE INDEX incidents_updated_at ON incidents (updated_at);
