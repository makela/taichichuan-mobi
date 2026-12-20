-- Reminders by email of the next lesson, for those who ask for them.
-- Since when they are on, or NULL when off.
ALTER TABLE users ADD COLUMN reminders_since TEXT;
-- The secret in the emails' link to turn them off, made when they are first
-- turned on and kept after that, so that the links in old emails work too.
-- All it can do is turn them off.
ALTER TABLE users ADD COLUMN reminder_token TEXT;
-- How many have been sent since the last visit, and when the last one was.
ALTER TABLE users ADD COLUMN reminders_sent INTEGER NOT NULL DEFAULT 0;
ALTER TABLE users ADD COLUMN reminded_at TEXT;
CREATE UNIQUE INDEX users_reminder_token ON users (reminder_token);
