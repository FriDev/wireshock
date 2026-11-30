-- WireShock global D1 (`wireshock-global`): cross-tenant data only.
-- Tenant data (accounts, mail cache, push subscriptions…) lives in the
-- per-user `Tenant` Durable Object. Tenant id == users.id.

CREATE TABLE IF NOT EXISTS users (
  id              TEXT PRIMARY KEY,               -- usr_<ulid>
  email           TEXT NOT NULL UNIQUE COLLATE NOCASE,
  name            TEXT,
  avatar_url      TEXT,
  email_verified  INTEGER NOT NULL DEFAULT 0,     -- set by magic link / Google
  webauthn_handle TEXT NOT NULL UNIQUE,           -- base64url random user handle
  created_at      INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS passkeys (
  id              TEXT PRIMARY KEY,               -- credential id, base64url
  user_id         TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  public_key      TEXT NOT NULL,                  -- COSE_Key, base64url
  alg             INTEGER NOT NULL,               -- -7 ES256, -8 EdDSA, -257 RS256
  sign_count      INTEGER NOT NULL DEFAULT 0,
  transports      TEXT,                           -- JSON array
  name            TEXT NOT NULL,
  backup_eligible INTEGER NOT NULL DEFAULT 0,
  backed_up       INTEGER NOT NULL DEFAULT 0,
  created_at      INTEGER NOT NULL,
  last_used_at    INTEGER
);
CREATE INDEX IF NOT EXISTS passkeys_user ON passkeys(user_id);

CREATE TABLE IF NOT EXISTS sessions (
  id           TEXT PRIMARY KEY,                  -- sha256(token) hex
  user_id      TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  created_at   INTEGER NOT NULL,
  expires_at   INTEGER NOT NULL,
  last_seen_at INTEGER NOT NULL,
  user_agent   TEXT
);
CREATE INDEX IF NOT EXISTS sessions_user ON sessions(user_id);
CREATE INDEX IF NOT EXISTS sessions_expiry ON sessions(expires_at);

CREATE TABLE IF NOT EXISTS magic_links (
  token_hash TEXT PRIMARY KEY,                    -- sha256(token) hex
  email      TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL,
  used_at    INTEGER
);
CREATE INDEX IF NOT EXISTS magic_links_expiry ON magic_links(expires_at);

-- OAuth round-trips: Gmail BYO-client connect (kind='gmail') and
-- Sign in with Google (kind='login').
CREATE TABLE IF NOT EXISTS oauth_states (
  state      TEXT PRIMARY KEY,
  kind       TEXT NOT NULL,
  user_id    TEXT,
  account_id TEXT,
  verifier   TEXT NOT NULL,                       -- PKCE code_verifier
  nonce      TEXT,
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS oauth_states_expiry ON oauth_states(expires_at);

CREATE TABLE IF NOT EXISTS webauthn_challenges (
  id          TEXT PRIMARY KEY,
  challenge   TEXT NOT NULL,                      -- base64url
  kind        TEXT NOT NULL,                      -- signup | login | register
  user_id     TEXT,
  email       TEXT,
  name        TEXT,
  user_handle TEXT,
  created_at  INTEGER NOT NULL,
  expires_at  INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS webauthn_challenges_expiry ON webauthn_challenges(expires_at);

-- Fixed-window rate limiting for auth endpoints.
CREATE TABLE IF NOT EXISTS rate_limits (
  key          TEXT PRIMARY KEY,
  window_start INTEGER NOT NULL,
  count        INTEGER NOT NULL
);
