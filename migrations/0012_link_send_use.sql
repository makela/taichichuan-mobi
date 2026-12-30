-- For the limits on emailed links (see `Accounts::new_link` in
-- src/accounts.rs): whether the link has been used, as people's links are
-- and those bots send to strangers aren't; which link it was, to tell that or to
-- forget one that failed to go; and the network the form came from, only
-- as a code that can't be turned back into an address (`FormGuard::network`).
ALTER TABLE link_sends ADD COLUMN used INTEGER NOT NULL DEFAULT 0;
ALTER TABLE link_sends ADD COLUMN token_hash TEXT;
ALTER TABLE link_sends ADD COLUMN network TEXT;
CREATE INDEX link_sends_token ON link_sends (token_hash);
