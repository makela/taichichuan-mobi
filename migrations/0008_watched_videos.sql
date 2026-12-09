-- The lessons whose own video each member has watched to the end, by the
-- lesson's key: until then the lesson's questions wait, and a lesson
-- passed by practice isn't passed yet. See `Members::needs_watching`.
CREATE TABLE watched_videos (
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    lesson TEXT NOT NULL,
    watched_at TEXT NOT NULL,
    PRIMARY KEY (user_id, lesson)
);
