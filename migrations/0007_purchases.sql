-- Courses bought, see src/accounts.rs: each form set is a course, bought
-- once for good. A refunded purchase keeps its row with refunded_at, so the
-- account page and the data download can tell. One granted by hand has no
-- Stripe checkout.
CREATE TABLE purchases (
    id INTEGER PRIMARY KEY,
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    -- The set's slug in the content's course.toml.
    set_slug TEXT NOT NULL,
    stripe_session_id TEXT UNIQUE,
    stripe_payment_intent TEXT,
    -- In the currency's smallest unit, e.g. cents.
    amount INTEGER,
    currency TEXT,
    purchased_at TEXT NOT NULL,
    refunded_at TEXT
);
CREATE INDEX purchases_user_id ON purchases (user_id);
CREATE INDEX purchases_payment_intent ON purchases (stripe_payment_intent);

-- The monthly and yearly membership is gone: the courses replace it.
ALTER TABLE users DROP COLUMN member_until;
ALTER TABLE users DROP COLUMN stripe_subscription_id;
