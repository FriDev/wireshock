ALTER TABLE users ADD COLUMN stripe_customer TEXT;
ALTER TABLE users ADD COLUMN paid_accounts INTEGER NOT NULL DEFAULT 0;
ALTER TABLE users ADD COLUMN billing_revision INTEGER NOT NULL DEFAULT 0;
ALTER TABLE users ADD COLUMN checkout_lock INTEGER NOT NULL DEFAULT 0;
CREATE UNIQUE INDEX users_stripe_customer ON users(stripe_customer);
