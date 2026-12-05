-- What each emailed link is for, so that a login link, unlike a
-- registration link, never makes an account: one asked for before the
-- account was deleted mustn't bring it back. See `Accounts::use_link` in
-- src/accounts.rs. Links made before this were all treated as
-- registrations.
ALTER TABLE login_links ADD COLUMN kind TEXT NOT NULL DEFAULT 'register';
