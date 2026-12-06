-- The quiz questions the site has had, by `Question::key` in src/lessons.rs,
-- and when each first came: one that came after a member passed its lesson
-- is new to them, until they answer it. Filled when the site starts, the
-- first time with the time 0, so that the questions there were then aren't
-- new to anyone.
CREATE TABLE known_questions (
    question TEXT PRIMARY KEY,
    lesson TEXT NOT NULL,
    added_at TEXT NOT NULL
);

-- New questions each member has answered right, see above.
CREATE TABLE answered_questions (
    user_id INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    question TEXT NOT NULL,
    answered_at TEXT NOT NULL,
    PRIMARY KEY (user_id, question)
);
