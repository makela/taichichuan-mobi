-- When the warning of an unused account's deletion was first tried, so that
-- an account whose warning can't be delivered, e.g. to a closed address, is
-- still deleted a month later, as the privacy notice promises; see
-- `Accounts::to_delete` in src/accounts.rs.
ALTER TABLE users ADD COLUMN inactivity_warning_tried_at TEXT;
