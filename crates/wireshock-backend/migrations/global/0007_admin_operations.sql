CREATE INDEX IF NOT EXISTS users_created_id ON users(created_at DESC, id DESC);

CREATE TABLE IF NOT EXISTS housekeeping_status (
  singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
  scheduled_at INTEGER NOT NULL,
  finished_at INTEGER NOT NULL,
  succeeded INTEGER NOT NULL CHECK (succeeded IN (0, 1)),
  last_success_at INTEGER
);
