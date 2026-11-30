-- Admins + invites (signup policy), 6-digit email sign-in codes, and invite
-- codes carried through the passkey / magic-link / Google sign-up flows.

ALTER TABLE users ADD COLUMN is_admin INTEGER NOT NULL DEFAULT 0;

ALTER TABLE magic_links ADD COLUMN code_hash TEXT;               -- sha256(email ":" code) hex
ALTER TABLE magic_links ADD COLUMN attempts INTEGER NOT NULL DEFAULT 0;
ALTER TABLE magic_links ADD COLUMN invite TEXT;
CREATE INDEX IF NOT EXISTS magic_links_email ON magic_links(email, created_at);

ALTER TABLE oauth_states ADD COLUMN invite TEXT;
ALTER TABLE webauthn_challenges ADD COLUMN invite TEXT;

CREATE TABLE IF NOT EXISTS invites (
  code       TEXT PRIMARY KEY,
  note       TEXT,
  email      TEXT COLLATE NOCASE,                 -- optional: only this address may use it
  created_by TEXT,
  created_at INTEGER NOT NULL,
  expires_at INTEGER,                             -- NULL = never
  used_by    TEXT,
  used_at    INTEGER
);
