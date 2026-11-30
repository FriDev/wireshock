-- Per-user plan (limits come from server configuration). 'pro' is reserved
-- for the paid hosted plan.
ALTER TABLE users ADD COLUMN plan TEXT NOT NULL DEFAULT 'free';
