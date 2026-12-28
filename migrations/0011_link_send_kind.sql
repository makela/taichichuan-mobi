-- Links to register have lower limits of their own, so that bots registering
-- strangers can't use up the links to log in (see `LinkKind::limits` in
-- src/accounts.rs). Those sent before this count as logins: they matter for
-- a day only.
ALTER TABLE link_sends ADD COLUMN kind TEXT NOT NULL DEFAULT 'login';
