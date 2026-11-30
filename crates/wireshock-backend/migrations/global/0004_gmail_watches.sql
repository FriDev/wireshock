CREATE TABLE gmail_watches (
  user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  account_id TEXT NOT NULL,
  mailbox_key TEXT NOT NULL,
  expires_at INTEGER NOT NULL,
  PRIMARY KEY (user_id, account_id)
);
CREATE INDEX gmail_watches_mailbox ON gmail_watches(mailbox_key, expires_at);
