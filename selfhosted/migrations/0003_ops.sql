-- D1 migration 0024: the hosted Worker's operator notices keep their audit cursor here. The self-hosted server
-- sends no operator notices; the table keeps the schema equal to D1 (tests/schema.rs).
CREATE TABLE ops_state (
  key TEXT PRIMARY KEY,
  value INTEGER NOT NULL
);
