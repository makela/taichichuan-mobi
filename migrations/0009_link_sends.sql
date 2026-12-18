-- When links to log in or register were emailed, kept a day for the limits
-- on how many go out (see `Accounts::new_link` in src/accounts.rs). The
-- address is kept only as its SHA-256, as the sends of addresses without an
-- account are counted too.
CREATE TABLE link_sends (
    email_hash TEXT NOT NULL,
    sent_at TEXT NOT NULL
);
CREATE INDEX link_sends_email ON link_sends (email_hash, sent_at);
CREATE INDEX link_sends_sent_at ON link_sends (sent_at);
