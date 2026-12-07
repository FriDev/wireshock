CREATE TABLE IF NOT EXISTS open_tracking (
    token_hash TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    account_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    expires_at INTEGER NOT NULL,
    sent_at INTEGER,
    first_fetch_at INTEGER,
    first_automatic_at INTEGER,
    UNIQUE (user_id, account_id, message_id)
);
CREATE INDEX IF NOT EXISTS open_tracking_expiry ON open_tracking (expires_at);
