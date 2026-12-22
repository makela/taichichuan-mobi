//! The course: sets of lessons, such as the slow set, the fast set or a
//! weapon form, and collections of practices beside them. Read from a content
//! directory kept outside this repository (`CONTENT_DIR`):
//!
//! ```text
//! course.toml                   the sets, in the order they are shown
//! en.md, fi.md                  optional: the course's intro, above the sets
//! <name>.mp4                    videos the course's intro shows
//! <set>/lessons.toml            the set's lessons, in order
//! <set>/en.md, <set>/fi.md      optional: the set's intro, above its lessons
//! <set>/done.en.md, done.fi.md  optional: shown once the whole set is passed
//! <set>/<name>.mp4              videos the intro and those texts show
//! <set>/<lesson>/en.md          lesson text in English, Markdown
//! <set>/<lesson>/fi.md          lesson text in Finnish
//! <set>/<lesson>/<name>.mp4     videos, shown where a text puts them
//! ```
//!
//! A text puts a video in its place like a Markdown image, on a line of its
//! own, with the caption in the brackets:
//!
//! ```markdown
//! ![Swing hands from the front](front.mp4)
//! ```
//!
//! The file is in the lesson's directory, its name of letters, digits, `-`
//! and `_`. Each language's text shows the videos it names, the same files or
//! its own. A video named but missing is warned about, not refused, as videos
//! are copied to the server separately.
//!
//! A form's lesson texts link to a movement by its number, to the lesson that
//! teaches it, at the movement's heading there:
//!
//! ```markdown
//! 12. [Play the Guitar](movement:12)
//! ```
//!
//! A heading that links to a movement, "### After: [Brush Left Knee and
//! Push](movement:11)" or "### Edeltävä liike: [...](movement:11)", starts a
//! section on how the lesson's movements that come after it start, here 12,
//! which goes on to the next heading of its level or higher. It is where the
//! links to those movements land (`#movement-12`). These sections come first
//! on the lesson's page, before the rest of its text, their headings marked
//! "← ". When the lesson teaching the linked movement comes later in the form,
//! the section is shown once that lesson is passed.
//!
//! A lesson teaching a movement at several places shows the videos of them
//! as far as the learner has come: its own `video.mp4` of the first place,
//! and for each later one the `video.mp4` of the lesson where the movement
//! next comes in the form, a reiteration, once that lesson can be opened.
//! The page shows the video of the last place reached where the lesson's
//! own is written, and those before it behind a toggle; the places not
//! reached yet aren't shown.
//!
//! Other headings that name movements, like "### Movement 12" or "### Liikkeet
//! 17 ja 50", are where links to those land.
//!
//! Under the text and its questions, the page links to what the Tai Chi
//! Wayfarer blog has on the lesson's movement, a search for its English
//! name, unless the text links to the blog's search itself: then the text
//! has the say, as in a sentence linking the movement and its parts
//! together.
//!
//! A set's intro is written like a lesson text, with videos and links to
//! movements, in both languages or neither. Its videos are for those logged
//! in; others see the text without them. The course's intro is written the
//! same way, without links to movements, which belong to a set.
//!
//! A set's text for passing the whole of it, `done.en.md` and `done.fi.md`,
//! is written like its intro, in both languages or neither. It is shown on
//! the set's last lesson once every lesson of the set is passed; without
//! it, a short congratulation is.
//!
//! Each set in `course.toml`:
//!
//! ```toml
//! [[set]]
//! slug = "slow-set"            # in the URL: a-z, 0-9 and -
//! title = { en = "Slow Set", fi = "Hidas sarja" }
//! movements = 89               # how many movements the form has
//! requires = ["other-set"]     # optional: sets to finish first, listed above
//! [set.search]                 # optional: what search engines and link previews show
//! title = { en = "Learn the Slow Set", fi = "Opi hidas sarja" }
//! description = { en = "All the 89 movements.", fi = "Kaikki 89 liikettä." }
//!
//! [[set]]
//! slug = "practices"
//! title = { en = "Practices", fi = "Harjoitukset" }
//! practices = true             # practices instead of a form
//! ```
//!
//! A form is at /courses/<slug>, practices at /<slug>, so their slug can't
//! be the name of another page at the top, such as "login" or "courses".
//!
//! The lessons of a form are taken in order, each passed to open the next.
//! In `<set>/lessons.toml`:
//!
//! ```toml
//! [[lesson]]
//! slug = "preparation"
//! title = { en = "Preparation", fi = "Valmistautuminen" }
//! chinese = "预备式"            # optional, with pinyin: shown by the title
//! pinyin = "Yùbèi shì"
//! movements = [1]              # the form's movements, repetitions included
//! passing = "practice"         # "practice" or "quiz"
//! free = true                  # optional; free lessons come first
//! pause = true                 # optional; the next lesson opens on a later day
//! opens_after = "slow-set/cross-hands"  # optional; see below
//! ```
//!
//! With `opens_after`, a lesson also opens as soon as that earlier lesson of
//! the same form is passed, before the lessons between them, and without
//! waiting out a pause: a form's ending can open where a section of it ends.
//! That lesson's page links to it besides the next one.
//!
//! A pause gives members time to practice: once they pass a lesson with
//! `pause = true` (one passed by practice, by opening it), the next one
//! opens the next day, which starts at 4:00
//! Finnish time (see `day_start`). A developer can wait one out with the
//! development tools. Free lessons are open
//! without the course, but in a form they too wait for the one before.
//!
//! Each form is a course, bought once. The practices are open to everyone
//! logged in, without a course.
//!
//! A quiz lesson asks one or more questions; answering all of them right
//! passes it. A question is answered either with the name of a lesson of the
//! same set, which the member picks among a few others of the set's lessons
//! chosen at random, or with one of its own `choices`, the first of them
//! right, offered in a random order. A question with an `order` instead has
//! the member put things in order, choosing what comes in each place; the
//! same thing may come in more than one. One with `answers` is answered with
//! the names of lessons before it, in any order, each chosen from a list of
//! its own with a few others before it: familiar movements. With one lesson,
//! it is chosen among the others like `answer`, but only earlier ones.
//!
//! ```toml
//! [[lesson]]
//! slug = "preparation"
//! title = { en = "Preparation", fi = "Valmiusasento" }
//! movements = [1]
//! passing = "quiz"
//!
//! [[lesson.question]]
//! text = { en = "What's the name of the next movement?", fi = "Mikä on seuraavan liikkeen nimi?" }
//! answer = "opening"           # a lesson of the set with a title of its own
//!
//! [[lesson.question]]
//! text = { en = "How high do you raise your hands?", fi = "Kuinka korkealle nostat kädet?" }
//! choices = [                  # instead of answer; the first one is right
//!   { en = "To shoulder height", fi = "Olkapäiden korkeudelle" },
//!   { en = "Above the head", fi = "Pään yläpuolelle" },
//! ]
//!
//! [[lesson.question]]
//! text = { en = "Put the parts in order.", fi = "Laita osat järjestykseen." }
//! order = [                    # instead of answer, in the right order
//!   { en = "Péng", fi = "Péng" },
//!   { en = "Lǚ", fi = "Lǚ" },
//! ]
//! ```
//!
//! A later lesson can ask for movements learned before it. Each answer has
//! a list of its own, and the others offered are shared out among them:
//!
//! ```toml
//! [[lesson.question]]
//! text = { en = "Which two movements does this one combine?", fi = "Mitkä kaksi liikettä tässä yhdistyvät?" }
//! answers = ["preparation", "opening"]   # instead of answer, in any order
//! others = ["single-whip"]               # optional; offered always, besides those at random
//! ```
//!
//! In a reiteration, `order = "movements"` asks for the names of its
//! movements in the form's order.
//!
//! A question is known by its English text: one added to a lesson later, or
//! reworded, is a new question, which members who passed the lesson before
//! are asked on its page without it holding anything back. To fix a typo
//! without asking it again, give the question the `id` it had: the first 12
//! characters of the SHA-256 of its old English text, in hexadecimal.
//!
//! A reiteration practices movements taught in earlier lessons of the form,
//! in the form's order. It takes its place among the lessons and is passed
//! like them, but its movements stay those of the lessons that teach them.
//! Without a title, it is named after them: on its page their names one
//! after another, separated by commas, and in the list of lessons one name
//! per line.
//!
//! ```toml
//! [[lesson]]
//! slug = "movements-11-13"
//! movements = [11, 12, 13]     # each taught in a lesson above
//! passing = "practice"
//! reiteration = true
//! ```
//!
//! Practices are not passed, and need no order:
//!
//! ```toml
//! [[lesson]]
//! slug = "standing"
//! title = { en = "Standing", fi = "Seisominen" }
//! free = true                          # optional: never waits, see below
//! opens_after = "slow-set/opening"     # optional: once that lesson is passed
//! ```
//!
//! A practice is open to everyone logged in from the start, or with
//! `opens_after` once that lesson is passed; a free one can't wait. Free lessons
//! and practices are only in sets that require no other set.

use chrono::{DateTime, Datelike, Days, NaiveDate, TimeDelta, Utc};
use maud::{PreEscaped, html};
use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::Language;

/// How a member passes a lesson, which opens the next one.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Passing {
    /// Passed once the member opens it.
    Practice,
    /// The member answers a quiz.
    Quiz,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CourseFile {
    #[serde(rename = "set", default)]
    sets: Vec<SetEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetEntry {
    slug: String,
    title: Titles,
    #[serde(default)]
    practices: bool,
    movements: Option<u8>,
    #[serde(default)]
    requires: Vec<String>,
    search: Option<SearchEntry>,
}

/// What search engines and link previews show of a set's page.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchEntry {
    title: Titles,
    description: Titles,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LessonsFile {
    #[serde(rename = "lesson", default)]
    lessons: Vec<LessonEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LessonEntry {
    slug: String,
    /// None only for a reiteration, named after its movements.
    title: Option<Titles>,
    /// The name in Chinese characters, and in pinyin.
    chinese: Option<String>,
    pinyin: Option<String>,
    #[serde(default)]
    movements: Vec<u8>,
    passing: Option<Passing>,
    #[serde(default)]
    free: bool,
    #[serde(default)]
    pause: bool,
    opens_after: Option<String>,
    #[serde(default)]
    reiteration: bool,
    #[serde(rename = "question", default)]
    questions: Vec<QuestionEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QuestionEntry {
    /// What the question is known by, see `Question::key`; by default from
    /// its English text.
    id: Option<String>,
    text: Titles,
    /// The slug of the lesson whose name answers it.
    answer: Option<String>,
    /// Or answers of its own, the first of them right.
    choices: Option<Vec<Titles>>,
    /// Or things to put in this order.
    order: Option<OrderEntry>,
    /// Or the slugs of the lessons whose names answer it, in any order.
    answers: Option<Vec<String>>,
    /// With answers, lessons always offered besides them.
    others: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum OrderEntry {
    /// "movements": a reiteration's movements.
    Movements(String),
    Written(Vec<Titles>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[derive(Clone)]
struct Titles {
    en: String,
    fi: String,
}

impl Titles {
    fn get(&self, language: Language) -> &str {
        match language {
            Language::En => &self.en,
            Language::Fi => &self.fi,
        }
    }

    fn any_empty(&self) -> bool {
        self.en.trim().is_empty() || self.fi.trim().is_empty()
    }
}

/// A lesson by its set's and its own position, counted from 0.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LessonId {
    pub set: usize,
    pub lesson: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// A form, learned lesson by lesson in order.
    Form,
    /// Practices, open by their own rules.
    Practices,
}

pub struct Set {
    pub slug: String,
    pub kind: Kind,
    titles: Titles,
    search: Option<SearchEntry>,
    /// Positions of the sets to finish first.
    requires: Vec<usize>,
    pub lessons: Vec<Lesson>,
    intro: Intro,
    /// Shown once the whole set is passed.
    done: Intro,
}

impl Set {
    /// Where the set's page is, its lessons under it.
    pub fn path(&self) -> String {
        set_path(self.kind, &self.slug)
    }

    pub fn title(&self, language: Language) -> &str {
        self.titles.get(language)
    }

    /// The title and description for search engines and link previews, if
    /// the set has its own.
    pub fn search(&self, language: Language) -> Option<(&str, &str)> {
        self.search
            .as_ref()
            .map(|search| (search.title.get(language), search.description.get(language)))
    }

    /// The answers to choose from for `question`: its own choices, the
    /// things to put in order, each once, or the lesson answering it among
    /// up to `others` more of the set's lessons named otherwise,
    /// reiterations left out. `random(n)` gives a number below n, to pick
    /// and order them.
    pub fn choices<'a>(
        &'a self,
        question: &'a Question,
        others: usize,
        mut random: impl FnMut(usize) -> usize,
    ) -> Vec<Choice<'a>> {
        let mut choices = match &question.answer {
            Answer::Lesson(answer) => self
                .lesson_choices(&[*answer], &[], self.lessons.len(), others, &mut random)
                .into_iter()
                .map(Choice::of)
                .collect(),
            Answer::Lessons { .. } => {
                return self
                    .place_choices(question, others, random)
                    .into_iter()
                    .flatten()
                    .collect();
            }
            Answer::Choices(written) => written
                .iter()
                .map(|titles| Choice {
                    value: &titles.en,
                    titles,
                })
                .collect::<Vec<_>>(),
            Answer::Order(order) => {
                let mut items: Vec<Choice<'a>> = Vec::new();
                for titles in order {
                    if items.iter().all(|item| item.value != titles.en) {
                        items.push(Choice {
                            value: &titles.en,
                            titles,
                        });
                    }
                }
                items
            }
        };
        // Shuffled, so the answer isn't always in the same place.
        shuffle(&mut choices, &mut random);
        choices
    }

    /// For a question answered with more than one thing, the answers to
    /// choose from in each place: for an order, all of them in each; for
    /// lessons in any order, one of them in each, with its share of the
    /// others, the question's own and up to `others` chosen at random, so
    /// that no two lists offer the same.
    pub fn place_choices<'a>(
        &'a self,
        question: &'a Question,
        others: usize,
        mut random: impl FnMut(usize) -> usize,
    ) -> Vec<Vec<Choice<'a>>> {
        let Answer::Lessons {
            answers,
            others: offered,
            before,
        } = &question.answer
        else {
            let choices = self.choices(question, others, random);
            return vec![choices; question.places().unwrap_or(1)];
        };
        let all = self.lesson_choices(answers, offered, *before, others, &mut random);
        if all.len() < answers.len() {
            return Vec::new();
        }
        let (answers, extra) = all.split_at(answers.len());
        let mut answers = answers.to_vec();
        let mut extra = extra.to_vec();
        shuffle(&mut answers, &mut random);
        shuffle(&mut extra, &mut random);
        let mut places: Vec<Vec<Choice<'a>>> = answers
            .into_iter()
            .map(|answer| vec![Choice::of(answer)])
            .collect();
        let count = places.len();
        for (index, lesson) in extra.into_iter().enumerate() {
            places[index % count].push(Choice::of(lesson));
        }
        for place in &mut places {
            shuffle(place, &mut random);
        }
        places
    }

    /// The right answer to `question`, as the member reads it: the right
    /// choice or lesson, or the things in their order, or the lessons in
    /// the order they come in the set.
    pub fn right_answer<'a>(&'a self, question: &'a Question, language: Language) -> Vec<&'a str> {
        let lessons = |positions: &[usize]| -> Vec<&str> {
            let mut positions = positions.to_vec();
            positions.sort_unstable();
            positions
                .iter()
                .filter_map(|&position| self.lessons.get(position))
                .map(|lesson| lesson.title(language))
                .collect()
        };
        match &question.answer {
            Answer::Lesson(answer) => lessons(&[*answer]),
            Answer::Lessons { answers, .. } => lessons(answers),
            Answer::Choices(written) => written
                .first()
                .map(|right| right.get(language))
                .into_iter()
                .collect(),
            Answer::Order(order) => order.iter().map(|titles| titles.get(language)).collect(),
        }
    }

    /// Whether `values`, from `Choice`s, answer `question` right: one value,
    /// or for an order, one for each place, or for lessons in any order,
    /// one for each of them.
    pub fn is_right(&self, question: &Question, values: &[&str]) -> bool {
        if let Answer::Lessons { answers, .. } = &question.answer {
            let mut right: Vec<&str> = answers
                .iter()
                .filter_map(|&answer| self.lessons.get(answer))
                .map(|lesson| lesson.slug.as_str())
                .collect();
            let mut given = values.to_vec();
            right.sort_unstable();
            given.sort_unstable();
            return right.len() == answers.len() && right == given;
        }
        let right: Vec<&str> = match &question.answer {
            Answer::Lesson(answer) => self
                .lessons
                .get(*answer)
                .map(|lesson| lesson.slug.as_str())
                .into_iter()
                .collect(),
            Answer::Choices(written) => written
                .first()
                .map(|right| right.en.as_str())
                .into_iter()
                .collect(),
            Answer::Order(order) => order.iter().map(|titles| titles.en.as_str()).collect(),
            Answer::Lessons { .. } => Vec::new(),
        };
        !right.is_empty() && right == values
    }

    /// The lessons `answers`, then `offered`, then up to `others` more
    /// named otherwise, chosen from the lessons before the one at position
    /// `before`.
    fn lesson_choices(
        &self,
        answers: &[usize],
        offered: &[usize],
        before: usize,
        others: usize,
        random: &mut impl FnMut(usize) -> usize,
    ) -> Vec<&Lesson> {
        let Some(answers) = answers
            .iter()
            .chain(offered)
            .map(|&answer| self.lessons.get(answer))
            .collect::<Option<Vec<&Lesson>>>()
        else {
            return Vec::new();
        };
        let mut pool: Vec<&Lesson> = Vec::new();
        for lesson in self.lessons.iter().take(before) {
            // Lessons sharing a name would look like the same choice.
            if !lesson.reiteration
                && pool
                    .iter()
                    .chain(&answers)
                    .all(|seen| seen.titles.en != lesson.titles.en)
            {
                pool.push(lesson);
            }
        }
        let mut choices = answers;
        let all = choices.len() + others;
        while choices.len() < all && !pool.is_empty() {
            choices.push(pool.swap_remove(random(pool.len()) % pool.len()));
        }
        choices
    }

    /// The set's intro as HTML, empty if it has none: with its videos, or
    /// without them for visitors not logged in.
    pub fn intro(&self, language: Language, videos: bool) -> &str {
        self.intro.html(language, videos)
    }

    /// The set's text for passing the whole of it as HTML, empty if it has
    /// none.
    pub fn done_text(&self, language: Language) -> &str {
        self.done.html(language, true)
    }

    /// The file of the video `name`, if the set's intro shows it.
    pub fn video(&self, name: &str) -> Option<PathBuf> {
        self.intro.video(name)
    }

    /// The file of the video `name`, if the set's text for passing it
    /// shows it: for those who have passed the set only.
    pub fn done_video(&self, name: &str) -> Option<PathBuf> {
        self.done.video(name)
    }
}

/// The text above a list: the course's above its sets, from `en.md` and
/// `fi.md`, or a set's above its lessons, from `<set>/en.md` and `fi.md`.
#[derive(Default)]
struct Intro {
    /// In English and in Finnish, with the videos and, for visitors not
    /// logged in, with placeholders in their place.
    html: [String; 2],
    text_only: [String; 2],
    /// The directory of the text, which has its videos.
    dir: PathBuf,
    /// The videos the intro shows, by file name.
    videos: HashSet<String>,
}

impl Intro {
    fn html(&self, language: Language, videos: bool) -> &str {
        let texts = if videos { &self.html } else { &self.text_only };
        match language {
            Language::En => &texts[0],
            Language::Fi => &texts[1],
        }
    }

    fn video(&self, name: &str) -> Option<PathBuf> {
        self.videos.contains(name).then(|| self.dir.join(name))
    }
}

pub struct Lesson {
    pub slug: String,
    /// The name in Chinese characters and in pinyin, shown by the title.
    pub chinese: Option<(String, String)>,
    /// "set/lesson", as passed lessons are stored.
    pub key: String,
    pub movements: Vec<u8>,
    /// How a lesson of a form is passed; practices aren't.
    pub passing: Option<Passing>,
    pub free: bool,
    /// The next lesson opens on a later day than this one is passed.
    pub pause: bool,
    /// Goes over movements taught in earlier lessons of the form.
    pub reiteration: bool,
    /// The lessons teaching the movements this one's start after, by their
    /// positions in the set, each with that movement's number.
    pub after: Vec<(usize, u8)>,
    /// For a practice: the lesson to pass before it opens. For a form's
    /// lesson: an earlier lesson of the form whose passing opens it too.
    pub opens_after: Option<LessonId>,
    /// A quiz lesson's questions.
    pub questions: Vec<Question>,
    titles: Titles,
    /// The names its title is made of: for a reiteration without a title of
    /// its own, those of its movements, each with its name in Chinese
    /// characters and in pinyin, if it has one.
    names: Vec<Name>,
    /// The movements `names` are of, one for each, if they are its
    /// movements'; none for a title of its own.
    name_movements: Vec<u8>,
    /// Rendered from Markdown, in English and in Finnish.
    text: [Vec<Section>; 2],
    /// The lesson's directory, which has its videos.
    dir: PathBuf,
    /// The videos the texts show, by file name.
    videos: HashSet<String>,
    /// The videos of the places the lesson's movement comes in the form, in
    /// English and in Finnish: see `Lesson::video_groups`.
    video_groups: [Vec<VideoGroup>; 2],
}

/// One of the names heading a lesson's page, see `Lesson::headings`.
#[derive(Debug, PartialEq)]
pub struct Heading<'a> {
    pub title: &'a str,
    /// In Chinese characters and in pinyin, if it has one.
    pub chinese: Option<&'a (String, String)>,
    /// The movement it is the name of, in a reiteration named by its
    /// movements.
    pub movement: Option<u8>,
}

/// One of the names a lesson's title is made of, with its name in Chinese
/// characters and in pinyin, if it has one.
type Name = (Titles, Option<(String, String)>);

/// A question of a quiz.
pub struct Question {
    /// What members' answers to it are kept by: the lesson's key and the
    /// question's id, e.g. "slow-set/opening#0123456789ab".
    pub key: String,
    text: Titles,
    answer: Answer,
}

/// How a question is answered.
enum Answer {
    /// With the name of the lesson at this position in the set.
    Lesson(usize),
    /// With one of these, the first of them right.
    Choices(Vec<Titles>),
    /// By putting these in this order.
    Order(Vec<Titles>),
    /// With the names of the lessons at the positions `answers`, in any
    /// order, offered with the lessons `others` and more chosen among the
    /// lessons before the one at `before`.
    Lessons {
        answers: Vec<usize>,
        others: Vec<usize>,
        before: usize,
    },
}

/// One of the answers a question offers.
#[derive(Clone, Copy)]
pub struct Choice<'a> {
    /// What the form sends for it.
    pub value: &'a str,
    titles: &'a Titles,
}

impl<'a> Choice<'a> {
    fn of(lesson: &'a Lesson) -> Self {
        Choice {
            value: &lesson.slug,
            titles: &lesson.titles,
        }
    }

    pub fn title(&self, language: Language) -> &'a str {
        self.titles.get(language)
    }
}

impl Question {
    pub fn text(&self, language: Language) -> &str {
        self.text.get(language)
    }

    /// For a question answered with more than one thing, how many there
    /// are: places in an order, or lessons in any order. One earlier
    /// lesson is chosen like an answer of its own, among the others.
    pub fn places(&self) -> Option<usize> {
        match &self.answer {
            Answer::Order(order) => Some(order.len()),
            Answer::Lessons { answers, .. } if answers.len() > 1 => Some(answers.len()),
            Answer::Lessons { .. } | Answer::Lesson(_) | Answer::Choices(_) => None,
        }
    }

    /// Whether the answers' places are numbered: they are in an order.
    pub fn ordered(&self) -> bool {
        matches!(self.answer, Answer::Order(_))
    }
}

/// Videos of a movement at its places in the form, written one after
/// another in a lesson text, where `VideoGroup::marker` is in its HTML.
#[derive(Debug, Default, PartialEq)]
pub struct VideoGroup {
    pub videos: Vec<PlaceVideo>,
}

impl VideoGroup {
    /// What stands for the group number `index` in a section's HTML. Text
    /// written in the Markdown can't make it, as HTML there is escaped.
    #[must_use]
    pub fn marker(index: usize) -> String {
        format!("<!--videos:{index}-->")
    }
}

/// A movement at one place in the form, as its lesson shows it.
#[derive(Debug, PartialEq)]
pub struct PlaceVideo {
    pub movement: u8,
    /// The position in the set of the lesson that must be open for the
    /// place to count as reached; none for the lesson's first place.
    pub reached_with: Option<usize>,
    pub shown: Shown,
}

/// How a lesson shows a place of its movement.
#[derive(Debug, PartialEq)]
pub enum Shown {
    /// The lesson's own video of its first place: the player, as HTML.
    Video(String),
    /// A later place, by a link to the reiteration where the movement comes
    /// next: its address, title and movements. Its page has the video.
    Reiteration {
        href: String,
        /// The title's names, each with whether it is the name of a
        /// movement of the lesson linking to it; a title of the
        /// reiteration's own is one part, not the lesson's.
        title: Vec<(String, bool)>,
        movements: Vec<u8>,
    },
}

impl Lesson {
    pub fn title(&self, language: Language) -> &str {
        self.titles.get(language)
    }

    /// The names the title is made of, each as written for a title of its
    /// own: for a list of lessons with one name per line.
    pub fn names(&self, language: Language) -> Vec<&str> {
        self.names
            .iter()
            .map(|(names, _)| names.get(language))
            .collect()
    }

    /// The names to head the lesson's page with, one under another: the
    /// title, or a reiteration's movements without a title of its own,
    /// each with its number.
    pub fn headings(&self, language: Language) -> Vec<Heading<'_>> {
        if self.name_movements.is_empty() {
            vec![Heading {
                title: self.title(language),
                chinese: self.chinese.as_ref(),
                movement: None,
            }]
        } else {
            self.names
                .iter()
                .zip(&self.name_movements)
                .map(|((names, chinese), &movement)| Heading {
                    title: names.get(language),
                    chinese: chinese.as_ref(),
                    movement: Some(movement),
                })
                .collect()
        }
    }

    /// The lesson text in its sections.
    pub fn text(&self, language: Language) -> &[Section] {
        match language {
            Language::En => &self.text[0],
            Language::Fi => &self.text[1],
        }
    }

    /// The file of the video `name`, if a text of the lesson shows it.
    pub fn video(&self, name: &str) -> Option<PathBuf> {
        self.videos.contains(name).then(|| self.dir.join(name))
    }

    /// The groups of videos of the lesson's movement at its places in the
    /// form, each in its text where its `VideoGroup::marker` is.
    pub fn video_groups(&self, language: Language) -> &[VideoGroup] {
        match language {
            Language::En => &self.video_groups[0],
            Language::Fi => &self.video_groups[1],
        }
    }
}

/// A part of a lesson text, as HTML safe to include in a page as is.
#[derive(Debug, Default, PartialEq)]
pub struct Section {
    /// The heading that starts the section, if any.
    pub heading: String,
    pub body: String,
    /// On how the movement starts after another: shown before the rest of
    /// the text, its heading starting with "← ".
    pub starts_after: bool,
    /// The position in the set of a later lesson to pass before the section
    /// is shown: the one teaching the movement this section starts after.
    pub opens_after: Option<usize>,
    /// For a section on how movements start after another, the lesson's
    /// movements it is on.
    pub movements: Vec<u8>,
}

/// The names a lesson's title is made of: its own title, or for a
/// reiteration without one, the titles of its movements' lessons above
/// (`lessons`), with the movements they are of.
fn lesson_names(
    key: &str,
    lesson: &LessonEntry,
    lessons: &[Lesson],
) -> Result<(Vec<Name>, Vec<u8>), String> {
    match &lesson.title {
        Some(title) if title.any_empty() => Err(format!("lesson {key:?}: a title is empty")),
        Some(title) => Ok((vec![(title.clone(), None)], Vec::new())),
        None if lesson.reiteration => Ok((
            movement_lessons(lessons, &lesson.movements)
                .map(|lesson| (lesson.titles.clone(), lesson.chinese.clone()))
                .collect(),
            lesson.movements.clone(),
        )),
        None => Err(format!("lesson {key:?} has no title")),
    }
}

/// The titles of the lessons above teaching `movements`: those of a
/// reiteration, which `check_lesson` has checked are taught there.
fn movement_names(lessons: &[Lesson], movements: &[u8]) -> Vec<Titles> {
    movement_lessons(lessons, movements)
        .map(|lesson| lesson.titles.clone())
        .collect()
}

/// The lessons above teaching `movements`, one for each, in their order.
fn movement_lessons<'a>(
    lessons: &'a [Lesson],
    movements: &'a [u8],
) -> impl Iterator<Item = &'a Lesson> {
    movements.iter().filter_map(|movement| {
        lessons
            .iter()
            .find(|lesson| !lesson.reiteration && lesson.movements.contains(movement))
    })
}

/// Names one after another as one title, separated by commas. Finnish
/// writes a title's first word only with a capital.
fn joined_names(names: &[Name]) -> Titles {
    Titles {
        en: title_parts(names, Language::En).join(", "),
        fi: title_parts(names, Language::Fi).join(", "),
    }
}

/// The names as written one after another in a title, see `joined_names`.
fn title_parts(names: &[Name], language: Language) -> Vec<String> {
    names
        .iter()
        .enumerate()
        .map(|(index, (names, _))| {
            let name = names.get(language);
            let mut chars = name.chars();
            match chars.next() {
                Some(first) if index > 0 && language == Language::Fi => {
                    first.to_lowercase().chain(chars).collect()
                }
                _ => name.to_string(),
            }
        })
        .collect()
}

fn check_slug(slug: &str, what: &str) -> Result<(), String> {
    // /courses/videos/ has the course intro's videos, <set>/videos/ the set
    // intro's (<set> being the set's path), <set>/buy and /welcome buy the
    // set's course
    if matches!(slug, "videos" | "buy" | "welcome") {
        return Err(format!(
            "{what} \"{slug}\": \"{slug}\" is taken, name the {what} otherwise"
        ));
    }
    if slug.is_empty()
        || !slug
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return Err(format!(
            "{what} {slug:?}: a slug may only have a-z, 0-9 and -"
        ));
    }
    Ok(())
}

fn read_toml<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, String> {
    let text =
        std::fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
    toml::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))
}

/// Checks a lesson of a set with `form_movements` movements, or of
/// practices with None. `taught` and `paid_seen` carry what the set's
/// lessons before it have: the movements they teach, and whether any isn't
/// free.
fn check_lesson(
    key: &str,
    lesson: &LessonEntry,
    form_movements: Option<u8>,
    taught: &mut HashSet<u8>,
    paid_seen: &mut bool,
) -> Result<(), String> {
    let Some(count) = form_movements else {
        if !lesson.movements.is_empty()
            || lesson.passing.is_some()
            || lesson.reiteration
            || !lesson.questions.is_empty()
            || lesson.pause
        {
            return Err(format!(
                "lesson {key:?}: practices have no movements, passing, reiteration, questions or pause"
            ));
        }
        if lesson.free && lesson.opens_after.is_some() {
            return Err(format!(
                "lesson {key:?}: a free practice can't wait for opens_after"
            ));
        }
        return Ok(());
    };
    if lesson.movements.is_empty() {
        return Err(format!("lesson {key:?}: no movements"));
    }
    for &movement in &lesson.movements {
        if !(1..=count).contains(&movement) {
            return Err(format!(
                "lesson {key:?}: movement {movement} is not between 1 and {count}"
            ));
        }
        if lesson.reiteration {
            if !taught.contains(&movement) {
                return Err(format!(
                    "lesson {key:?}: movement {movement} isn't taught in a lesson above this reiteration"
                ));
            }
        } else if !taught.insert(movement) {
            return Err(format!(
                "lesson {key:?}: movement {movement} is already in another lesson"
            ));
        }
    }
    match (lesson.passing, lesson.questions.is_empty()) {
        (None, _) => {
            return Err(format!(
                "lesson {key:?}: say how it is passed, e.g. passing = \"practice\""
            ));
        }
        (Some(Passing::Quiz), true) => {
            return Err(format!(
                "lesson {key:?}: a quiz needs questions, [[lesson.question]]"
            ));
        }
        (Some(Passing::Practice), false) => {
            return Err(format!(
                "lesson {key:?}: questions are for passing = \"quiz\""
            ));
        }
        _ => {}
    }
    if lesson.free && *paid_seen {
        return Err(format!(
            "lesson {key:?} is free but comes after a paid lesson; free lessons come first"
        ));
    }
    *paid_seen |= !lesson.free;
    Ok(())
}

/// Gives each of a set's `lessons` its `questions`, checking that every
/// answer names a lesson of the set with a title of its own, that the
/// question's own choices are at least two, all written and all different,
/// or that an order has two different things or more, each always written
/// the same.
fn resolve_answers(
    lessons: &mut [Lesson],
    questions: Vec<Vec<QuestionEntry>>,
) -> Result<(), String> {
    for (position, entries) in questions.into_iter().enumerate() {
        let mut resolved = Vec::with_capacity(entries.len());
        for entry in entries {
            let key = &lessons[position].key;
            if entry.text.any_empty() {
                return Err(format!("lesson {key:?}: a question has no text"));
            }
            if entry.others.is_some() && entry.answers.is_none() {
                return Err(format!("lesson {key:?}: others go with answers"));
            }
            let answer = match (entry.answer, entry.choices, entry.order, entry.answers) {
                (Some(slug), None, None, None) => {
                    let answer = lessons
                        .iter()
                        .position(|lesson| lesson.slug == slug)
                        .ok_or_else(|| {
                            format!("lesson {key:?}: the answer {slug:?} isn't a lesson of the set")
                        })?;
                    if lessons[answer].reiteration {
                        return Err(format!(
                            "lesson {key:?}: the answer {slug:?} is a reiteration, which has no name of its own"
                        ));
                    }
                    Answer::Lesson(answer)
                }
                (None, Some(choices), None, None) => {
                    if choices.len() < 2 {
                        return Err(format!(
                            "lesson {key:?}: a question needs two choices or more"
                        ));
                    }
                    if choices.iter().any(Titles::any_empty) {
                        return Err(format!("lesson {key:?}: a choice has no text"));
                    }
                    for (index, choice) in choices.iter().enumerate() {
                        if choices[..index]
                            .iter()
                            .any(|other| other.en == choice.en || other.fi == choice.fi)
                        {
                            return Err(format!(
                                "lesson {key:?}: the choice {:?} is there twice",
                                choice.en
                            ));
                        }
                    }
                    Answer::Choices(choices)
                }
                (None, None, Some(order), None) => {
                    Answer::Order(resolve_order(key, order, &lessons[position], lessons)?)
                }
                (None, None, None, Some(answers)) => {
                    let others = entry.others.unwrap_or_default();
                    let (answers, others) =
                        resolve_lessons(key, (&answers, &others), lessons, position)?;
                    Answer::Lessons {
                        answers,
                        others,
                        before: position,
                    }
                }
                _ => {
                    return Err(format!(
                        "lesson {key:?}: a question needs one of answer, choices, order and answers"
                    ));
                }
            };
            let id = entry.id.unwrap_or_else(|| question_id(&entry.text.en));
            let question_key = format!("{key}#{id}");
            if resolved
                .iter()
                .any(|question: &Question| question.key == question_key)
            {
                return Err(format!(
                    "lesson {key:?}: two questions are known as {id:?}, give one an id of its own"
                ));
            }
            resolved.push(Question {
                key: question_key,
                text: entry.text,
                answer,
            });
        }
        lessons[position].questions = resolved;
    }
    Ok(())
}

/// A lesson's name in Chinese characters and in pinyin, which go together.
fn chinese_name(
    key: &str,
    chinese: Option<String>,
    pinyin: Option<String>,
) -> Result<Option<(String, String)>, String> {
    match (chinese, pinyin) {
        (Some(chinese), Some(pinyin))
            if !chinese.trim().is_empty() && !pinyin.trim().is_empty() =>
        {
            Ok(Some((chinese, pinyin)))
        }
        (None, None) => Ok(None),
        _ => Err(format!(
            "lesson {key:?}: chinese and pinyin go together, both written"
        )),
    }
}

/// What a question is known by without an `id` of its own: the first 12
/// hexadecimal digits of the SHA-256 of its English text.
fn question_id(text: &str) -> String {
    use sha2::{Digest, Sha256};
    crate::accounts::hex(&Sha256::digest(text.as_bytes())[..6])
}

/// The positions of the lessons `answers` and `others` name: two answers
/// or more, each lesson with a name of its own, so that no two look alike in
/// the lists, and each before the lesson at `position` asking about them, as
/// familiar movements.
fn resolve_lessons(
    key: &str,
    (answers, others): (&[String], &[String]),
    lessons: &[Lesson],
    position: usize,
) -> Result<(Vec<usize>, Vec<usize>), String> {
    if answers.is_empty() {
        return Err(format!("lesson {key:?}: answers needs a lesson or more"));
    }
    let mut resolved: Vec<usize> = Vec::with_capacity(answers.len() + others.len());
    for slug in answers.iter().chain(others) {
        let answer = lessons
            .iter()
            .position(|lesson| lesson.slug == *slug)
            .ok_or_else(|| {
                format!("lesson {key:?}: the answer {slug:?} isn't a lesson of the set")
            })?;
        if lessons[answer].reiteration {
            return Err(format!(
                "lesson {key:?}: the answer {slug:?} is a reiteration, which has no name of its own"
            ));
        }
        if answer >= position {
            return Err(format!(
                "lesson {key:?}: the answer {slug:?} doesn't come before the lesson"
            ));
        }
        if resolved
            .iter()
            .any(|&other| lessons[other].titles.en == lessons[answer].titles.en)
        {
            return Err(format!(
                "lesson {key:?}: the answer {slug:?} has the same name as another answer"
            ));
        }
        resolved.push(answer);
    }
    let others = resolved.split_off(answers.len());
    Ok((resolved, others))
}

/// Puts `items` in a random order, `random(n)` giving a number below n.
fn shuffle<T>(items: &mut [T], random: &mut impl FnMut(usize) -> usize) {
    for end in (1..items.len()).rev() {
        items.swap(end, random(end + 1) % (end + 1));
    }
}

/// The things a question has put in order, checked: `lesson` asks it,
/// among the set's `lessons`.
fn resolve_order(
    key: &str,
    order: OrderEntry,
    lesson: &Lesson,
    lessons: &[Lesson],
) -> Result<Vec<Titles>, String> {
    let order = match order {
        OrderEntry::Movements(word) if word == "movements" => {
            if !lesson.reiteration {
                return Err(format!(
                    "lesson {key:?}: order = \"movements\" is for reiterations"
                ));
            }
            movement_names(lessons, &lesson.movements)
        }
        OrderEntry::Movements(word) => {
            return Err(format!(
                "lesson {key:?}: order is a list or \"movements\", not {word:?}"
            ));
        }
        OrderEntry::Written(order) => order,
    };
    if order.iter().any(Titles::any_empty) {
        return Err(format!("lesson {key:?}: a thing to order has no text"));
    }
    for (index, item) in order.iter().enumerate() {
        if let Some(other) = order[..index]
            .iter()
            .find(|other| (other.en == item.en) != (other.fi == item.fi))
        {
            return Err(format!(
                "lesson {key:?}: {:?} and {:?} are the same in one language only",
                other.en, item.en
            ));
        }
    }
    if order.iter().all(|item| item.en == order[0].en) {
        return Err(format!(
            "lesson {key:?}: an order needs two different things or more"
        ));
    }
    Ok(order)
}

/// Checks the set of `entry`, coming after `sets`, and gives its kind and
/// the positions of the sets it requires.
fn check_set(entry: &SetEntry, sets: &[Set]) -> Result<(Kind, Vec<usize>), String> {
    let set = &entry.slug;
    check_slug(set, "set")?;
    if sets.iter().any(|other| other.slug == *set) {
        return Err(format!("set {set:?} is listed twice"));
    }
    if let Some(search) = &entry.search
        && (search.title.any_empty() || search.description.any_empty())
    {
        return Err(format!(
            "set {:?}: a title or description for search engines is empty",
            entry.slug
        ));
    }
    if entry.title.any_empty() {
        return Err(format!("set {set:?}: a title is empty"));
    }
    Ok((set_kind(entry)?, required_sets(entry, sets)?))
}

/// The path of the set `slug` of `kind`: forms are under /courses,
/// practices at the top level.
fn set_path(kind: Kind, slug: &str) -> String {
    match kind {
        Kind::Form => format!("/courses/{slug}"),
        Kind::Practices => format!("/{slug}"),
    }
}

/// The site's pages at the top level, besides practices.
const TOP_LEVEL_PAGES: [&str; 12] = [
    "account",
    "courses",
    "favicon.ico",
    "lessons",
    "login",
    "logout",
    "privacy",
    "register",
    "reminders",
    "static",
    "stripe",
    "terms",
];

fn set_kind(entry: &SetEntry) -> Result<Kind, String> {
    let set = &entry.slug;
    match (entry.practices, entry.movements) {
        (false, Some(count)) if count > 0 => Ok(Kind::Form),
        (false, _) => Err(format!(
            "set {set:?}: give the number of movements, or practices = true"
        )),
        (true, None) if TOP_LEVEL_PAGES.contains(&set.as_str()) => Err(format!(
            "set {set:?}: practices are at /{set}, which is another page"
        )),
        (true, None) => Ok(Kind::Practices),
        (true, Some(_)) => Err(format!("set {set:?}: practices have no movements")),
    }
}

/// Positions of the sets that the set in `entry` requires, among `sets`
/// listed above it.
fn required_sets(entry: &SetEntry, sets: &[Set]) -> Result<Vec<usize>, String> {
    let set = &entry.slug;
    entry
        .requires
        .iter()
        .map(
            |required| match sets.iter().position(|other| other.slug == *required) {
                Some(position) if sets[position].kind == Kind::Form => Ok(position),
                Some(_) => Err(format!(
                    "set {set:?} requires {required:?}, which is practices and can't be finished"
                )),
                None => Err(format!(
                    "set {set:?} requires {required:?}, which isn't listed above it"
                )),
            },
        )
        .collect()
}

pub struct Course {
    sets: Vec<Set>,
    intro: Intro,
}

impl Course {
    /// Reads and checks the whole course in `dir`, so mistakes in the content
    /// show up when the server starts rather than when a page is opened.
    pub fn load(dir: &Path) -> Result<Self, String> {
        let course: CourseFile = read_toml(&dir.join("course.toml"))?;
        let mut sets: Vec<Set> = Vec::with_capacity(course.sets.len());
        // Each practice's opens_after, resolved once every set is read.
        let mut opens_after = Vec::new();
        for entry in course.sets {
            let set = &entry.slug;
            let (kind, requires) = check_set(&entry, &sets)?;

            let lessons_file: LessonsFile = read_toml(&dir.join(set).join("lessons.toml"))?;
            if lessons_file.lessons.is_empty() {
                return Err(format!("set {set:?} has no lessons"));
            }
            let teaching = teaching_lessons(&lessons_file.lessons);
            let path = set_path(kind, set);
            let intro = set_intro(&dir.join(set), set, &path, &teaching, "")?;
            let done = set_intro(&dir.join(set), set, &path, &teaching, "done.")?;
            let mut lessons: Vec<Lesson> = Vec::with_capacity(lessons_file.lessons.len());
            let mut movements = HashSet::new();
            let mut paid_seen = false;
            // Each lesson's questions, resolved once every lesson is read.
            let mut questions = Vec::new();
            for mut lesson in lessons_file.lessons {
                let key = format!("{set}/{}", lesson.slug);
                check_slug(&lesson.slug, "lesson")?;
                if lessons.iter().any(|other| other.slug == lesson.slug) {
                    return Err(format!("lesson {key:?} is listed twice"));
                }
                let (names, name_movements) = lesson_names(&key, &lesson, &lessons)?;
                if lesson.free && !requires.is_empty() {
                    return Err(format!(
                        "lesson {key:?} is free, but its set requires another set"
                    ));
                }
                check_lesson(
                    &key,
                    &lesson,
                    entry.movements,
                    &mut movements,
                    &mut paid_seen,
                )?;
                if let Some(after) = &lesson.opens_after {
                    opens_after.push((
                        LessonId {
                            set: sets.len(),
                            lesson: lessons.len(),
                        },
                        after.clone(),
                    ));
                }

                let lesson_dir = dir.join(set).join(&lesson.slug);
                let links = MovementLinks {
                    set: &path,
                    teaching: &teaching,
                    own: &lesson.movements,
                };
                let (mut text, videos, video_groups) =
                    lesson_texts(&lesson_dir, &key, &links, &lesson)?;
                // Sections after lessons passed before this one are open anyway
                let position = lessons.len();
                for section in text.iter_mut().flatten() {
                    section.opens_after = section.opens_after.filter(|&after| after > position);
                }
                let after =
                    after_lessons(&teaching, &lesson.movements, lesson.reiteration, position);
                questions.push(std::mem::take(&mut lesson.questions));
                lessons.push(Lesson {
                    chinese: chinese_name(&key, lesson.chinese, lesson.pinyin)?,
                    slug: lesson.slug,
                    key,
                    movements: lesson.movements,
                    passing: lesson.passing,
                    free: lesson.free,
                    pause: lesson.pause,
                    reiteration: lesson.reiteration,
                    after,
                    opens_after: None,
                    questions: Vec::new(),
                    name_movements,
                    titles: lesson.title.unwrap_or_else(|| joined_names(&names)),
                    names,
                    text,
                    dir: lesson_dir,
                    videos,
                    video_groups,
                });
            }
            resolve_answers(&mut lessons, questions)?;
            add_reiteration_places(set, &mut lessons);
            sets.push(Set {
                slug: entry.slug,
                kind,
                titles: entry.title,
                search: entry.search,
                requires,
                lessons,
                intro,
                done,
            });
        }

        let intro = course_intro(dir)?;
        let mut course = Self { sets, intro };
        course.resolve_opens_after(opens_after)?;
        Ok(course)
    }

    /// Sets each lesson's `opens_after` from its "set/lesson", checking that
    /// it names a lesson of a form: for a practice any, for a form's lesson
    /// an earlier one of the same form.
    fn resolve_opens_after(&mut self, opens_after: Vec<(LessonId, String)>) -> Result<(), String> {
        for (id, after) in opens_after {
            let found = after
                .split_once('/')
                .and_then(|(set, lesson)| self.find(set, lesson))
                .map(|(after_id, _)| after_id);
            let key = self.sets[id.set].lessons[id.lesson].key.clone();
            if self.sets[id.set].kind == Kind::Form {
                match found {
                    Some(after_id) if after_id.set == id.set && after_id.lesson < id.lesson => {
                        self.sets[id.set].lessons[id.lesson].opens_after = Some(after_id);
                    }
                    _ => {
                        return Err(format!(
                            "lesson {key:?} opens after {after:?}, which isn't an earlier lesson of its form (set/lesson)"
                        ));
                    }
                }
                continue;
            }
            match found {
                Some(after_id) if self.sets[after_id.set].kind == Kind::Form => {
                    self.sets[id.set].lessons[id.lesson].opens_after = Some(after_id);
                }
                Some(_) => {
                    return Err(format!(
                        "practice {key:?} opens after {after:?}, which is a practice and is never passed"
                    ));
                }
                None => {
                    return Err(format!(
                        "practice {key:?} opens after {after:?}, which isn't a lesson (set/lesson)"
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn sets(&self) -> &[Set] {
        &self.sets
    }

    /// The videos the texts show that aren't in their directories, as paths
    /// under `dir`, the course's, sorted: before publishing, where the copy
    /// replaces the server's videos too.
    pub fn missing_videos(&self, dir: &Path) -> Vec<String> {
        let intros = std::iter::once(&self.intro)
            .chain(self.sets.iter().flat_map(|set| [&set.intro, &set.done]))
            .map(|intro| (&intro.dir, &intro.videos));
        let lessons = self
            .sets
            .iter()
            .flat_map(|set| &set.lessons)
            .map(|lesson| (&lesson.dir, &lesson.videos));
        let mut missing: Vec<String> = intros
            .chain(lessons)
            .flat_map(|(text_dir, videos)| videos.iter().map(move |name| text_dir.join(name)))
            .filter(|path| !path.is_file())
            .map(|path| {
                path.strip_prefix(dir)
                    .unwrap_or(&path)
                    .display()
                    .to_string()
            })
            .collect();
        missing.sort();
        missing.dedup();
        missing
    }

    /// The course's intro as HTML, empty if it has none: with its videos,
    /// or without them for visitors not logged in.
    pub fn intro(&self, language: Language, videos: bool) -> &str {
        self.intro.html(language, videos)
    }

    /// The file of the video `name`, if the course's intro shows it.
    pub fn video(&self, name: &str) -> Option<PathBuf> {
        self.intro.video(name)
    }

    pub fn find_set(&self, slug: &str) -> Option<(usize, &Set)> {
        self.sets
            .iter()
            .enumerate()
            .find(|(_, set)| set.slug == slug)
    }

    pub fn find(&self, set: &str, lesson: &str) -> Option<(LessonId, &Lesson)> {
        let (set_position, found) = self.find_set(set)?;
        found
            .lessons
            .iter()
            .enumerate()
            .find(|(_, candidate)| candidate.slug == lesson)
            .map(|(position, lesson)| {
                (
                    LessonId {
                        set: set_position,
                        lesson: position,
                    },
                    lesson,
                )
            })
    }

    pub fn lesson(&self, id: LessonId) -> Option<&Lesson> {
        self.sets.get(id.set)?.lessons.get(id.lesson)
    }

    /// How many of the set's lessons are passed.
    #[must_use]
    pub fn passed(&self, set: usize, completed: &HashSet<String>) -> usize {
        self.sets.get(set).map_or(0, |set| {
            set.lessons
                .iter()
                .filter(|lesson| completed.contains(&lesson.key))
                .count()
        })
    }

    /// Whether every lesson of the set at position `set` is among
    /// `completed`, keys of the lessons passed.
    #[must_use]
    pub fn finished(&self, set: usize, completed: &HashSet<String>) -> bool {
        self.sets
            .get(set)
            .is_some_and(|found| self.passed(set, completed) == found.lessons.len())
    }

    /// The sets that require the set at position `set` and that
    /// `completed`, keys of the lessons passed, has opened: every set they
    /// require finished.
    #[must_use]
    pub fn opened_by(&self, set: usize, completed: &HashSet<String>) -> Vec<usize> {
        (0..self.sets.len())
            .filter(|&other| {
                self.sets[other].requires.contains(&set)
                    && self.missing_set(other, completed).is_none()
            })
            .collect()
    }

    /// The first set that `set` requires and that isn't finished, if any.
    #[must_use]
    pub fn missing_set(&self, set: usize, completed: &HashSet<String>) -> Option<usize> {
        self.sets
            .get(set)?
            .requires
            .iter()
            .copied()
            .find(|&required| !self.finished(required, completed))
    }

    /// Whether `learner` may open the lesson `id`. Free lessons are open to
    /// everyone logged in, and so are practices; the others of a form to
    /// those who own it as a course. The lessons of a form go in order
    /// once the sets it requires are finished, free ones too: a lesson opens
    /// when the one before it is passed, the next day if that one pauses,
    /// and passed lessons stay open. Practices open at once, or when the
    /// lesson they wait for is passed.
    #[must_use]
    pub fn access(&self, id: LessonId, learner: Option<&Learner>) -> Access {
        let (Some(set), Some(lesson)) = (self.sets.get(id.set), self.lesson(id)) else {
            return Access::NeedsPrevious;
        };
        let Some(learner) = learner else {
            return Access::NeedsLogin;
        };
        let done = learner.completed.contains(&lesson.key);
        // A free practice can't wait for another lesson.
        if lesson.free && set.kind == Kind::Practices {
            return if done { Access::Done } else { Access::Open };
        }
        if !lesson.free && set.kind == Kind::Form && !learner.courses.contains(&set.slug) {
            return Access::NeedsCourse(id.set);
        }
        if let Some(required) = self.missing_set(id.set, learner.completed) {
            return Access::NeedsSet(required);
        }
        match set.kind {
            Kind::Practices => match lesson.opens_after {
                Some(after)
                    if !self
                        .lesson(after)
                        .is_some_and(|after| learner.completed.contains(&after.key)) =>
                {
                    Access::NeedsLesson(after)
                }
                _ => Access::Open,
            },
            Kind::Form => {
                let previous = id
                    .lesson
                    .checked_sub(1)
                    .and_then(|previous| set.lessons.get(previous));
                let previous_done =
                    previous.is_none_or(|previous| learner.completed.contains(&previous.key));
                // Opened early by an earlier lesson: no pause holds it back.
                let opened_early = lesson.opens_after.is_some_and(|after| {
                    self.lesson(after)
                        .is_some_and(|after| learner.completed.contains(&after.key))
                });
                let paused = previous.is_some_and(|previous| {
                    previous.pause && learner.passed_today.contains(&previous.key)
                });
                match (done, previous_done, paused) {
                    (true, _, _) => Access::Done,
                    _ if opened_early => Access::Open,
                    (false, true, false) => Access::Open,
                    (false, true, true) => Access::NeedsTomorrow,
                    (false, false, _) => Access::NeedsPrevious,
                }
            }
        }
    }
}

/// Who is opening a lesson, as far as access to it goes.
pub struct Learner<'a> {
    /// Slugs of the forms owned as courses, bought.
    pub courses: &'a HashSet<String>,
    /// Keys ("set/lesson") of the lessons passed.
    pub completed: &'a HashSet<String>,
    /// Those of them passed today, since `day_start`.
    pub passed_today: &'a HashSet<String>,
}

/// When the day of `now` began for pauses between lessons: at 4:00 Finnish
/// time, so that practicing past midnight doesn't make it the next day.
#[must_use]
pub fn day_start(now: DateTime<Utc>) -> DateTime<Utc> {
    let local = now.naive_utc() + finnish_offset(now);
    let day = (local - TimeDelta::hours(4)).date();
    let start = day.and_hms_opt(4, 0, 0).unwrap_or(local);
    // In UTC by the offset at the start itself, which differs from now's
    // on the morning summer time ends. Read two hours before 4:00 local,
    // the offset is that of the start, as the clocks change at 1:00 UTC.
    let offset = finnish_offset((start - TimeDelta::hours(2)).and_utc());
    (start - offset).and_utc()
}

/// How far Finnish time is ahead of UTC at `now`: three hours in summer
/// time, which runs from 1:00 UTC on the last Sunday of March to 1:00 UTC
/// on the last Sunday of October, as everywhere in the EU, else two.
fn finnish_offset(now: DateTime<Utc>) -> TimeDelta {
    let last_sunday = |month| {
        NaiveDate::from_ymd_opt(now.year(), month, 31).map(|last| {
            let back = last.weekday().num_days_from_sunday();
            (last - Days::new(u64::from(back)))
                .and_hms_opt(1, 0, 0)
                .map(|time| time.and_utc())
        })
    };
    match (last_sunday(3).flatten(), last_sunday(10).flatten()) {
        (Some(start), Some(end)) if start <= now && now < end => TimeDelta::hours(3),
        _ => TimeDelta::hours(2),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Access {
    Open,
    /// Open, and passed already.
    Done,
    NeedsLogin,
    /// A lesson of the form at this position, whose course isn't owned.
    NeedsCourse(usize),
    /// The lesson before it in the form isn't passed yet.
    NeedsPrevious,
    /// The lesson before it pauses, and was passed today.
    NeedsTomorrow,
    /// The set at this position is to be finished first.
    NeedsSet(usize),
    /// A practice waiting for this lesson to be passed.
    NeedsLesson(LessonId),
}

impl Access {
    #[must_use]
    pub fn is_open(self) -> bool {
        matches!(self, Self::Open | Self::Done)
    }
}

/// Markdown to HTML. HTML written in the Markdown is shown as text, so the
/// lesson texts can't add scripts, styles or anything else the pages'
/// Content-Security-Policy would block.
pub fn render_markdown(source: &str) -> String {
    let mut html = String::new();
    pulldown_cmark::html::push_html(&mut html, markdown_events(source).into_iter());
    html
}

fn markdown_events(source: &str) -> Vec<Event<'_>> {
    Parser::new_ext(
        source,
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH,
    )
    .map(|event| match event {
        Event::Html(text) | Event::InlineHtml(text) => Event::Text(text),
        other => other,
    })
    .collect()
}

/// The lesson that teaches each movement of a form, by its position in the
/// set and its slug.
fn teaching_lessons(lessons: &[LessonEntry]) -> HashMap<u8, (usize, String)> {
    let mut teaching = HashMap::new();
    for (position, lesson) in lessons.iter().enumerate() {
        if lesson.reiteration {
            continue;
        }
        for &movement in &lesson.movements {
            teaching
                .entry(movement)
                .or_insert_with(|| (position, lesson.slug.clone()));
        }
    }
    teaching
}

/// The lessons, other than the one at `own`, teaching the movements that
/// `movements` start after, by their positions in the set and with the
/// movement's number, in the order of `movements`. A reiteration starts
/// after the one before its first movement only.
fn after_lessons(
    teaching: &HashMap<u8, (usize, String)>,
    movements: &[u8],
    reiteration: bool,
    own: usize,
) -> Vec<(usize, u8)> {
    let starts = if reiteration {
        movements.get(..1).unwrap_or_default()
    } else {
        movements
    };
    let mut after: Vec<(usize, u8)> = Vec::new();
    for movement in starts {
        let Some(previous) = movement.checked_sub(1) else {
            continue;
        };
        if let Some(&(position, _)) = teaching.get(&previous)
            && position != own
            && !after.iter().any(|&(seen, _)| seen == position)
        {
            after.push((position, previous));
        }
    }
    after
}

/// A lesson's texts as HTML, in English and in Finnish; the videos they
/// show; and in each language, the groups of videos of its movement's
/// places, see `lesson_texts`.
type LessonTexts = ([Vec<Section>; 2], HashSet<String>, [Vec<VideoGroup>; 2]);

/// The lesson `key`'s texts in `lesson_dir` as HTML, in English and in
/// Finnish, the videos they show, warning about the missing ones, and the
/// groups of videos of the movement's `places`, if it is taught at several.
fn lesson_texts(
    lesson_dir: &Path,
    key: &str,
    links: &MovementLinks,
    entry: &LessonEntry,
) -> Result<LessonTexts, String> {
    // Videos of the movement's places, for a lesson teaching it at several
    let places =
        (!entry.reiteration && entry.movements.len() > 1).then_some(entry.movements.as_slice());
    let lesson = key.split_once('/').map_or("", |(_, lesson)| lesson);
    let videos_url = format!("{}/{lesson}/videos/", links.set);
    let mut videos = HashSet::new();
    let mut text = |language: Language| {
        let path = lesson_dir.join(format!("{}.md", language.code()));
        let source = std::fs::read_to_string(&path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        let rendered = render_text(&source, Some(&videos_url), links, language, places)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        videos.extend(rendered.names);
        Ok::<_, String>((rendered.sections, rendered.groups))
    };
    let (en, en_groups) = text(Language::En)?;
    let (fi, fi_groups) = text(Language::Fi)?;
    warn_missing_videos(lesson_dir, &videos, key);
    Ok(([en, fi], videos, [en_groups, fi_groups]))
}

/// Adds the later places of the movement of each of a set's `lessons`
/// teaching one at several places to the group of its first place: a link
/// to the lesson where each next comes in the form, a reiteration with a
/// video, reached with it, and each such lesson once.
fn add_reiteration_places(set: &str, lessons: &mut [Lesson]) {
    for index in 0..lessons.len() {
        let mut later: Vec<(u8, usize)> = Vec::new();
        for &movement in lessons[index].movements.iter().skip(1) {
            let next = lessons
                .iter()
                .enumerate()
                .position(|(other, lesson)| other != index && lesson.movements.contains(&movement));
            if let Some(position) = next
                && lessons[position].reiteration
                && lessons[position].videos.contains("video.mp4")
                && !later.iter().any(|&(_, seen)| seen == position)
            {
                later.push((movement, position));
            }
        }
        for (slot, language) in [Language::En, Language::Fi].into_iter().enumerate() {
            let places: Vec<PlaceVideo> = later
                .iter()
                .map(|&(movement, position)| {
                    let reiteration = &lessons[position];
                    let title = if reiteration.name_movements.is_empty() {
                        vec![(reiteration.title(language).to_string(), false)]
                    } else {
                        title_parts(&reiteration.names, language)
                            .into_iter()
                            .zip(&reiteration.name_movements)
                            .map(|(name, other)| (name, lessons[index].movements.contains(other)))
                            .collect()
                    };
                    PlaceVideo {
                        movement,
                        reached_with: Some(position),
                        shown: Shown::Reiteration {
                            href: format!(
                                "/courses/{set}/{}?lang={}",
                                reiteration.slug,
                                language.code()
                            ),
                            title,
                            movements: reiteration.movements.clone(),
                        },
                    }
                })
                .collect();
            if let Some(group) = lessons[index].video_groups[slot].first_mut() {
                group.videos.extend(places);
            }
        }
    }
}

/// A text rendered by `render_text`.
struct Rendered {
    sections: Vec<Section>,
    /// The videos it shows, by file name.
    names: Vec<String>,
    groups: Vec<VideoGroup>,
}

/// The course's intro in `dir`, which has no links to movements.
fn course_intro(dir: &Path) -> Result<Intro, String> {
    let links = MovementLinks {
        set: "",
        teaching: &HashMap::new(),
        own: &[],
    };
    read_intro(dir, "", "the course", "/courses/videos/", &links)
}

/// The set `set`'s intro in `set_dir`, or with `prefix` "done.", its text
/// for passing the whole set; its links to movements go to the lessons
/// `teaching` them, under the set's `path`. Warnings about its missing
/// videos name which it is.
fn set_intro(
    set_dir: &Path,
    set: &str,
    path: &str,
    teaching: &HashMap<u8, (usize, String)>,
    prefix: &str,
) -> Result<Intro, String> {
    let links = MovementLinks {
        set: path,
        teaching,
        own: &[],
    };
    let what = if prefix.is_empty() {
        format!("set {set:?}")
    } else {
        format!("set {set:?} {prefix}en.md/fi.md")
    };
    read_intro(set_dir, prefix, &what, &format!("{path}/videos/"), &links)
}

/// The intro of `what` in `dir`, from `<prefix>en.md` and `<prefix>fi.md`,
/// written in both languages or neither; its videos are served under
/// `videos_url`, its links to movements go where `links` says.
fn read_intro(
    dir: &Path,
    prefix: &str,
    what: &str,
    videos_url: &str,
    links: &MovementLinks,
) -> Result<Intro, String> {
    let mut intro = Intro {
        dir: dir.to_path_buf(),
        ..Intro::default()
    };
    let languages = [Language::En, Language::Fi];
    let paths = languages.map(|language| dir.join(format!("{prefix}{}.md", language.code())));
    match paths.each_ref().map(|path| path.is_file()) {
        [false, false] => return Ok(intro),
        [true, true] => {}
        _ => {
            return Err(format!(
                "{what}: write {prefix}en.md and {prefix}fi.md both, or neither"
            ));
        }
    }
    for (index, (path, language)) in paths.iter().zip(languages).enumerate() {
        let source = std::fs::read_to_string(path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        let in_file = |error: String| format!("{}: {error}", path.display());
        let rendered =
            render_text(&source, Some(videos_url), links, language, None).map_err(in_file)?;
        let text_only = render_text(&source, None, links, language, None).map_err(in_file)?;
        intro.html[index] = joined(&rendered.sections);
        intro.text_only[index] = joined(&text_only.sections);
        intro.videos.extend(rendered.names);
    }
    warn_missing_videos(dir, &intro.videos, what);
    Ok(intro)
}

/// Sections' HTML one after another.
fn joined(sections: &[Section]) -> String {
    sections
        .iter()
        .flat_map(|section| [section.heading.as_str(), section.body.as_str()])
        .collect()
}

/// Warns about the `videos` that `of` (a set or "set/lesson") shows but
/// `dir` doesn't have: they are copied to the server separately.
fn warn_missing_videos(dir: &Path, videos: &HashSet<String>, of: &str) {
    for name in videos {
        if !dir.join(name).is_file() {
            tracing::warn!(
                lesson = of,
                video = name,
                "A video the text shows is missing"
            );
        }
    }
}

/// What a lesson text's `movement:` links go to: the lesson of the set
/// that teaches each movement.
struct MovementLinks<'a> {
    /// The path of the set, e.g. /courses/slow-set; empty outside a set.
    set: &'a str,
    teaching: &'a HashMap<u8, (usize, String)>,
    /// The movements of the lesson whose text it is.
    own: &'a [u8],
}

impl MovementLinks<'_> {
    /// The address of `movement:<number>`, at the movement's heading in the
    /// lesson that teaches it, and that lesson's position in the set.
    fn url(&self, number: &str, language: Language) -> Result<(String, usize), String> {
        if self.set.is_empty() {
            return Err(format!(
                "movement:{number}: links to movements belong in the texts of a set"
            ));
        }
        let (position, lesson) = number
            .parse::<u8>()
            .ok()
            .and_then(|movement| self.teaching.get(&movement))
            .ok_or_else(|| {
                format!("movement:{number}: no lesson of the set teaches that movement")
            })?;
        let url = format!(
            "{}/{lesson}?lang={}#movement-{number}",
            self.set,
            language.code()
        );
        Ok((url, *position))
    }

    /// The lesson's own movements that start after a movement taught in the
    /// lesson at `position`.
    fn starting_after(&self, position: usize) -> Vec<u8> {
        self.own
            .iter()
            .copied()
            .filter(|movement| {
                movement
                    .checked_sub(1)
                    .and_then(|previous| self.teaching.get(&previous))
                    .is_some_and(|(teacher, _)| *teacher == position)
            })
            .collect()
    }
}

/// The movements a heading names, like "After ..., movement 12",
/// "After ..., movements 17 and 50" or "Liikkeen ... jälkeen, liikkeet 4, 29
/// ja 54", given its text outside its links.
fn heading_movements(heading: &str) -> Vec<&str> {
    const WORDS: [&str; 4] = ["movements ", "movement ", "liikkeet ", "liike "];
    // In ASCII lower case only, so its positions are the heading's
    let lower = heading.to_ascii_lowercase();
    for (start, _) in lower.char_indices() {
        let after_word = lower[..start].ends_with(|c: char| c.is_alphanumeric());
        let Some(word) = WORDS.iter().find(|word| lower[start..].starts_with(*word)) else {
            continue;
        };
        if after_word {
            continue;
        }
        let numbers = numbers_from(&heading[start + word.len()..]);
        if !numbers.is_empty() {
            return numbers;
        }
    }
    Vec::new()
}

/// The numbers `text` starts with, like "17 and 50" or "4, 29 ja 54".
fn numbers_from(mut text: &str) -> Vec<&str> {
    let mut numbers = Vec::new();
    loop {
        let digits = text.len() - text.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        if digits == 0 {
            break;
        }
        numbers.push(&text[..digits]);
        text = &text[digits..];
        // On to the next number, if one follows
        let Some(next) = [", ", " and ", " ja "]
            .iter()
            .find_map(|separator| text.strip_prefix(separator))
            .filter(|next| next.starts_with(|c: char| c.is_ascii_digit()))
        else {
            break;
        };
        text = next;
    }
    numbers
}

/// Gives each heading of movements their anchors, where the links to them
/// land: the heading's anchor is the first's, and the others get their own at
/// its start. The movements are `starts[n]` for the n-th heading, if any, or
/// else the ones it names.
fn anchor_movement_headings(events: &mut Vec<Event>, starts: &[Vec<u8>]) {
    let mut ordinal = 0;
    let mut position = 0;
    while position < events.len() {
        if !matches!(
            events[position],
            Event::Start(Tag::Heading { id: None, .. })
        ) {
            position += 1;
            continue;
        }
        let start = position;
        let mut text = String::new();
        let mut in_link = 0;
        while let Some(event) = events.get(position) {
            match event {
                Event::End(TagEnd::Heading(_)) => break,
                Event::Start(Tag::Link { .. }) => in_link += 1,
                Event::End(TagEnd::Link) => in_link -= 1,
                Event::Text(part) if in_link == 0 => text.push_str(part),
                _ => {}
            }
            position += 1;
        }
        let numbers: Vec<String> = match starts.get(ordinal) {
            Some(starts) if !starts.is_empty() => starts.iter().map(u8::to_string).collect(),
            _ => heading_movements(&text)
                .into_iter()
                .map(String::from)
                .collect(),
        };
        ordinal += 1;
        if let Some((first, rest)) = numbers.split_first() {
            if let Event::Start(Tag::Heading { id, .. }) = &mut events[start] {
                *id = Some(format!("movement-{first}").into());
            }
            for (offset, number) in rest.iter().enumerate() {
                let span = format!(r#"<span id="movement-{number}"></span>"#);
                events.insert(start + 1 + offset, Event::InlineHtml(span.into()));
            }
            position += rest.len();
        }
        position += 1;
    }
}

/// Splits a lesson text into sections at the headings that start a section
/// after a movement, by `after`, for each heading in order the position of
/// the lesson teaching the movement it starts after, if it is one. Such a
/// section
/// goes on to the next heading of its level or higher, outside other blocks.
/// Its `opens_after` is that lesson, until `Course::load` keeps later ones
/// only.
fn split_sections(events: Vec<Event>, after: &[Option<usize>], starts: &[Vec<u8>]) -> Vec<Section> {
    struct Part<'a> {
        heading: Vec<Event<'a>>,
        body: Vec<Event<'a>>,
        opens_after: Option<usize>,
        movements: Vec<u8>,
        level: Option<HeadingLevel>,
    }
    let new_part = |opens_after, movements, level| Part {
        heading: Vec::new(),
        body: Vec::new(),
        opens_after,
        movements,
        level,
    };
    let mut parts = vec![new_part(None, Vec::new(), None)];
    let mut depth = 0usize;
    let mut ordinal = 0;
    let mut in_heading = false;
    for event in events {
        if let &Event::Start(Tag::Heading { level, .. }) = &event {
            let after = after.get(ordinal).copied().flatten();
            let movements = starts.get(ordinal).cloned().unwrap_or_default();
            ordinal += 1;
            let current = parts.last().and_then(|part| part.level);
            if depth == 0 && after.is_some() {
                let mut part = new_part(after, movements, Some(level));
                part.heading.push(event);
                part.heading.push(Event::Text("← ".into()));
                parts.push(part);
                in_heading = true;
                depth += 1;
                continue;
            } else if depth == 0 && current.is_some_and(|current| level <= current) {
                parts.push(new_part(None, Vec::new(), None));
            }
        }
        match &event {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth = depth.saturating_sub(1),
            _ => {}
        }
        let ends_heading =
            in_heading && depth == 0 && matches!(event, Event::End(TagEnd::Heading(_)));
        if let Some(part) = parts.last_mut() {
            if in_heading {
                part.heading.push(event);
            } else {
                part.body.push(event);
            }
        }
        if ends_heading {
            in_heading = false;
        }
    }
    let to_html = |events: Vec<Event>| {
        let mut html = String::new();
        pulldown_cmark::html::push_html(&mut html, events.into_iter());
        html
    };
    parts
        .into_iter()
        .filter(|part| !part.heading.is_empty() || !part.body.is_empty())
        .map(|part| Section {
            heading: to_html(part.heading),
            body: to_html(part.body),
            starts_after: part.opens_after.is_some(),
            opens_after: part.opens_after,
            movements: part.movements,
        })
        .collect()
}

#[cfg(test)]
/// A lesson text to HTML, as `render_markdown`, with its videos in their
/// places and its links to movements made: an image of an .mp4 file on a
/// line of its own becomes a player of the file at `videos_url` + its name,
/// with the brackets' text as its caption; a link to
/// `movement:<number>` goes to the movement in the lesson that teaches it,
/// see `MovementLinks`, and a heading of a movement gets its anchor. In
/// sections, see `split_sections`. Also gives the videos' file names.
fn render_lesson_text(
    source: &str,
    videos_url: &str,
    links: &MovementLinks,
    language: Language,
) -> Result<(Vec<Section>, Vec<String>), String> {
    let rendered = render_text(source, Some(videos_url), links, language, None)?;
    Ok((rendered.sections, rendered.names))
}

/// As `render_lesson_text`, without `videos_url` showing placeholders
/// asking to log in in place of the videos.
/// With `places`, the movements of a lesson teaching one at several places,
/// videos of the places written one after another make a `VideoGroup`, see
/// `place_of`.
fn render_text(
    source: &str,
    videos_url: Option<&str>,
    links: &MovementLinks,
    language: Language,
    places: Option<&[u8]>,
) -> Result<Rendered, String> {
    let mut groups: Vec<VideoGroup> = Vec::new();
    let events = markdown_events(source);
    let mut out: Vec<Event> = Vec::with_capacity(events.len());
    let mut names = Vec::new();
    // The lesson teaching the first movement each heading links to
    let mut heading_links: Vec<Option<usize>> = Vec::new();
    let mut in_heading = false;
    let mut rest = events.into_iter();
    while let Some(event) = rest.next() {
        match &event {
            Event::Start(Tag::Heading { .. }) => {
                heading_links.push(None);
                in_heading = true;
            }
            Event::End(TagEnd::Heading(_)) => in_heading = false,
            _ => {}
        }
        let event = match event {
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                title,
                id,
            }) if dest_url.starts_with("movement:") => {
                let (url, position) = links.url(&dest_url["movement:".len()..], language)?;
                if in_heading && let Some(first @ None) = heading_links.last_mut() {
                    *first = Some(position);
                }
                Event::Start(Tag::Link {
                    link_type,
                    dest_url: url.into(),
                    title,
                    id,
                })
            }
            other => other,
        };
        let Event::Start(Tag::Image { dest_url, .. }) = &event else {
            out.push(event);
            continue;
        };
        if !dest_url.to_ascii_lowercase().ends_with(".mp4") {
            out.push(event);
            continue;
        }
        let name = dest_url.to_string();
        check_video_name(&name)?;
        let mut caption = String::new();
        for inner in rest.by_ref() {
            match inner {
                Event::End(TagEnd::Image) => break,
                Event::Text(text) | Event::Code(text) => caption.push_str(&text),
                _ => {}
            }
        }
        // Alone in its paragraph, which the player takes the place of
        let alone = matches!(out.last(), Some(Event::Start(Tag::Paragraph)))
            && matches!(rest.next(), Some(Event::End(TagEnd::Paragraph)));
        if !alone {
            return Err(format!("put the video {name} on a line of its own"));
        }
        out.pop();
        if let Some(videos_url) = videos_url {
            let src = format!("{videos_url}{name}?lang={}", language.code());
            if let Some(movement) = places.and_then(|places| place_of(&name, places)) {
                let video = PlaceVideo {
                    movement,
                    reached_with: None,
                    shown: Shown::Video(video_player(&src, &caption, language)),
                };
                add_place_video(&mut out, &mut groups, video);
            } else {
                let player = video_player(&src, &caption, language);
                out.push(Event::Html(player.into()));
            }
        } else {
            out.push(Event::Html(video_placeholder(&caption, language).into()));
        }
        names.push(name);
    }
    // A heading linking to a movement that some of the lesson's own start
    // after is on those.
    let starts: Vec<Vec<u8>> = heading_links
        .iter()
        .map(|link| {
            link.map(|position| links.starting_after(position))
                .unwrap_or_default()
        })
        .collect();
    anchor_movement_headings(&mut out, &starts);
    let after: Vec<Option<usize>> = heading_links
        .iter()
        .zip(&starts)
        .map(|(link, starts)| link.filter(|_| !starts.is_empty()))
        .collect();
    Ok(Rendered {
        sections: split_sections(out, &after, &starts),
        names,
        groups,
    })
}

/// Adds `video` to the group of the videos just before it in `out`, or to a
/// new group whose marker it puts there.
fn add_place_video(out: &mut Vec<Event>, groups: &mut Vec<VideoGroup>, video: PlaceVideo) {
    let last_marker = groups.len().checked_sub(1).map(VideoGroup::marker);
    let continues = matches!(
        (out.last(), &last_marker),
        (Some(Event::Html(last)), Some(marker)) if last.as_ref() == marker
    );
    if !continues {
        groups.push(VideoGroup::default());
        out.push(Event::Html(VideoGroup::marker(groups.len() - 1).into()));
    }
    if let Some(group) = groups.last_mut() {
        group.videos.push(video);
    }
}

/// The movement whose place in the form the video `name` is of, among a
/// lesson's `places`: `video.mp4` of the first; the later ones' videos are
/// the reiterations', see `add_reiteration_places`.
fn place_of(name: &str, places: &[u8]) -> Option<u8> {
    if name == "video.mp4" {
        places.first().copied()
    } else {
        None
    }
}

/// A video's file name must be a plain one in the lesson's directory.
fn check_video_name(name: &str) -> Result<(), String> {
    // .mp4 in lower case only: an .MP4 is taken for a video too, and refused here
    let plain = name.strip_suffix(".mp4").is_some_and(|stem| {
        !stem.is_empty()
            && stem
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    });
    if plain {
        Ok(())
    } else {
        Err(format!(
            "the video {name}: name it with letters, digits, - and _, ending .mp4, in the lesson's directory"
        ))
    }
}

/// A video's place for visitors not logged in: a still box the size of the
/// player, asking them to log in or register, with the video's caption.
fn video_placeholder(caption: &str, language: Language) -> String {
    let t = crate::Translations::for_language(language);
    let login = format!("/login?lang={}", language.code());
    let register = format!("/register?lang={}", language.code());
    html! {
        figure.lesson-video {
            div.video-placeholder {
                (PreEscaped(ICON_PLAY))
                p {
                    (crate::linked_markup(t.video_placeholder, &[
                        ("login", login.as_str(), t.login_inline),
                        ("register", register.as_str(), t.register_inline),
                    ]))
                }
            }
            @if !caption.is_empty() {
                figcaption { (caption) }
            }
        }
    }
    .into_string()
        + "\n"
}

const ICON_PLAY: &str = r#"<svg viewBox="0 0 48 48" aria-hidden="true"><circle cx="24" cy="24" r="22" fill="none" stroke="currentColor" stroke-width="2"/><path d="M19 15v18l15-9z" fill="currentColor"/></svg>"#;

/// A lesson's video player, with its buttons and caption.
fn video_player(src: &str, caption: &str, language: Language) -> String {
    let t = crate::Translations::for_language(language);
    html! {
        figure.lesson-video {
            // Named by its caption, so that screen readers tell videos apart
            video controls preload="metadata" controlslist="nodownload" src=(src)
                aria-label=[(!caption.is_empty()).then_some(caption)] {
                (t.video_unsupported)
            }
            @if !caption.is_empty() {
                figcaption { (caption) }
            }
            // For practicing along, see dist/video-tools.js. Hidden without
            // scripts.
            div.video-tools {
                span role="group" aria-label=(t.video_speed) {
                    @for (speed, label) in [("1", "1×"), ("0.75", t.video_speed_slower), ("0.5", t.video_speed_half)] {
                        button type="button" data-speed=(speed) aria-pressed=(if speed == "1" { "true" } else { "false" }) { (label) }
                    }
                }
                button type="button" data-repeat aria-pressed="false" { (t.video_repeat) }
            }
        }
    }
    .into_string()
        + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// `render_lesson_text` with the sections joined into one HTML.
    fn joined_text(
        source: &str,
        videos_url: &str,
        links: &MovementLinks,
        language: Language,
    ) -> Result<(String, Vec<String>), String> {
        let (sections, names) = render_lesson_text(source, videos_url, links, language)?;
        Ok((joined(&sections), names))
    }

    #[test]
    fn lessons_start_after_the_lessons_teaching_the_movements_before() {
        let teaching = HashMap::from([
            (1, (0, "a".to_string())),
            (2, (1, "b".to_string())),
            (3, (2, "c".to_string())),
            (4, (1, "b".to_string())),
            (5, (2, "c".to_string())),
        ]);
        assert_eq!(after_lessons(&teaching, &[1], false, 0), []);
        assert_eq!(
            after_lessons(&teaching, &[2, 4], false, 1),
            [(0, 1), (2, 3)]
        );
        // Once per lesson, never itself
        assert_eq!(after_lessons(&teaching, &[3, 5], false, 2), [(1, 2)]);
        assert_eq!(after_lessons(&teaching, &[4, 5], false, 1), [(2, 3)]);
        // A reiteration by its first movement
        assert_eq!(after_lessons(&teaching, &[3, 4, 5], true, 3), [(1, 2)]);
        assert_eq!(after_lessons(&teaching, &[], true, 3), []);
    }

    #[test]
    fn sections_after_movements_tell_the_lesson_teaching_the_linked_one() -> TestResult {
        let teaching = HashMap::from([
            (3, (2, "embrace".to_string())),
            (30, (20, "cloud-hands".to_string())),
            (58, (20, "cloud-hands".to_string())),
        ]);
        let links = MovementLinks {
            set: "/courses/s",
            teaching: &teaching,
            own: &[4, 31, 59],
        };
        // A heading linking to the movement others start after is on those,
        // whatever it names
        let source = "Intro, see [Cloud Hands](movement:30).\n\n\
            ### After [Embrace](movement:3)\n\nFrom embrace.\n\n\
            #### Details\n\nMore.\n\n\
            ### After [Cloud Hands](movement:30), movement 5\n\nFrom clouds.\n\n\
            > ### After [Cloud Hands](movement:30)\n\n\
            ### Compare\n\nLast.\n";
        let (sections, _) = render_lesson_text(source, "/v/", &links, Language::En)?;
        let summary: Vec<(bool, Option<usize>, &str)> = sections
            .iter()
            .map(|section| {
                let start = section.body.find('<').map_or("", |at| &section.body[at..]);
                (
                    section.heading.is_empty(),
                    section.opens_after,
                    &start[..start.len().min(12)],
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                (true, None, "<p>Intro, se"),
                (false, Some(2), "<p>From embr"),
                (false, Some(20), "<p>From clou"),
                (true, None, "<h3>Compare<"),
            ],
            "{sections:#?}"
        );
        assert!(
            sections[1]
                .heading
                .starts_with(r#"<h3 id="movement-4">← After "#),
            "{}",
            sections[1].heading
        );
        assert!(
            sections[2]
                .heading
                .starts_with(r#"<h3 id="movement-31">← <span id="movement-59"></span>After "#),
            "{}",
            sections[2].heading
        );
        let starts: Vec<bool> = sections
            .iter()
            .map(|section| section.starts_after)
            .collect();
        assert_eq!(starts, [false, true, true, false]);
        assert!(sections[1].body.contains("<h4>Details</h4>\n<p>More.</p>"));
        // In a quote, the heading starts no section of its own
        assert!(sections[2].body.contains("<blockquote>"));
        Ok(())
    }

    /// A content directory with `course` as course.toml and, for each set,
    /// its lessons.toml and texts for the lessons named, removed when dropped.
    struct TempContent(PathBuf);

    impl TempContent {
        fn new(
            name: &str,
            course: &str,
            sets: &[(&str, &str, &[&str])],
        ) -> Result<Self, std::io::Error> {
            let dir = std::env::temp_dir().join(format!(
                "taichichuan-mobi-course-{}-{name}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir)?;
            std::fs::write(dir.join("course.toml"), course)?;
            for (set, lessons, slugs) in sets {
                std::fs::create_dir_all(dir.join(set))?;
                std::fs::write(dir.join(set).join("lessons.toml"), lessons)?;
                for slug in *slugs {
                    let lesson_dir = dir.join(set).join(slug);
                    std::fs::create_dir_all(&lesson_dir)?;
                    std::fs::write(lesson_dir.join("en.md"), "Text")?;
                    std::fs::write(lesson_dir.join("fi.md"), "Teksti")?;
                }
            }
            Ok(Self(dir))
        }
    }

    impl Drop for TempContent {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn set(slug: &str, extra: &str) -> String {
        format!("[[set]]\nslug = \"{slug}\"\ntitle = {{ en = \"E\", fi = \"F\" }}\n{extra}\n")
    }

    fn lesson(slug: &str, extra: &str) -> String {
        format!("[[lesson]]\nslug = \"{slug}\"\ntitle = {{ en = \"E\", fi = \"F\" }}\n{extra}\n")
    }

    /// A quiz lesson teaching `movements`, with a question answered by the
    /// lesson `answer`.
    fn quiz_lesson(slug: &str, movements: &str, answer: &str) -> String {
        lesson(
            slug,
            &format!(
                "movements = {movements}\npassing = \"quiz\"\n{}",
                question(answer)
            ),
        )
    }

    fn question(answer: &str) -> String {
        format!("[[lesson.question]]\ntext = {{ en = \"Q\", fi = \"K\" }}\nanswer = \"{answer}\"\n")
    }

    /// A quiz lesson with a question offering `choices`, a TOML array.
    fn choices_lesson(slug: &str, choices: &str) -> String {
        lesson(
            slug,
            &format!(
                "movements = [1]\npassing = \"quiz\"\n[[lesson.question]]\ntext = {{ en = \"Q\", fi = \"K\" }}\nchoices = {choices}\n"
            ),
        )
    }

    /// A quiz question putting `order` in order: a TOML array or string.
    fn order_question(order: &str) -> String {
        format!("[[lesson.question]]\ntext = {{ en = \"Q\", fi = \"K\" }}\norder = {order}\n")
    }

    /// A quiz lesson asking `order_question(order)`.
    fn order_lesson(slug: &str, order: &str) -> String {
        lesson(
            slug,
            &format!(
                "movements = [1]\npassing = \"quiz\"\n{}",
                order_question(order)
            ),
        )
    }

    fn form_lesson(slug: &str, movements: &str, extra: &str) -> String {
        lesson(
            slug,
            &format!("movements = {movements}\npassing = \"practice\"\n{extra}"),
        )
    }

    #[test]
    fn loads_test_content() -> TestResult {
        let course = Course::load(Path::new("tests/lessons"))?;
        let sets: Vec<(&str, Kind, usize)> = course
            .sets()
            .iter()
            .map(|set| (set.slug.as_str(), set.kind, set.lessons.len()))
            .collect();
        assert_eq!(
            sets,
            [
                ("practices", Kind::Practices, 3),
                ("slow-set", Kind::Form, 3),
                ("fast-set", Kind::Form, 1)
            ]
        );
        let (id, whip) = course
            .find("slow-set", "single-whip")
            .ok_or("single-whip")?;
        assert_eq!(id, LessonId { set: 1, lesson: 2 });
        assert_eq!(whip.key, "slow-set/single-whip");
        assert_eq!(whip.movements, [5, 30]);
        assert_eq!(whip.passing, Some(Passing::Quiz));
        assert!(!whip.free);
        assert_eq!(whip.title(Language::Fi), "Yksittäinen ruoska");
        assert_eq!(course.sets()[1].title(Language::Fi), "Hidas sarja");
        assert!(course.find("slow-set", "missing").is_none());
        assert!(course.find("missing", "single-whip").is_none());
        let (_, push_hands) = course.find("practices", "push-hands").ok_or("push-hands")?;
        assert_eq!(push_hands.passing, None);
        assert_eq!(push_hands.opens_after, Some(LessonId { set: 1, lesson: 1 }));

        let (_, preparation) = course
            .find("slow-set", "preparation")
            .ok_or("preparation")?;
        assert_eq!(preparation.video("video.mp4"), None);
        let (_, opening) = course.find("slow-set", "opening").ok_or("opening")?;
        let video = Path::new("tests/lessons/slow-set/opening/video.mp4");
        assert_eq!(opening.video("video.mp4").as_deref(), Some(video));
        // Only the videos the texts show
        assert_eq!(opening.video("other.mp4"), None);
        assert_eq!(opening.video("en.md"), None);
        // single-whip's texts both show its one video.
        let video = Path::new("tests/lessons/slow-set/single-whip/video-fi.mp4");
        assert_eq!(whip.video("video-fi.mp4").as_deref(), Some(video));
        Ok(())
    }

    #[test]
    fn lessons_open_by_course_order_sets_and_practices() -> TestResult {
        use Access::{Done, NeedsCourse, NeedsLesson, NeedsPrevious, NeedsSet, Open};
        let course = Course::load(Path::new("tests/lessons"))?;
        // practices: standing (free), silk-reeling, push-hands (after
        // slow-set/opening); slow-set: preparation and opening (free),
        // single-whip; fast-set (requires slow-set): fast-opening.
        let access = |completed: &[&str], courses: &[&str]| {
            let completed: HashSet<String> =
                completed.iter().map(|key| (*key).to_string()).collect();
            let courses: HashSet<String> = courses.iter().map(|slug| (*slug).to_string()).collect();
            let learner = Learner {
                courses: &courses,
                completed: &completed,
                passed_today: &HashSet::new(),
            };
            course
                .sets()
                .iter()
                .enumerate()
                .flat_map(|(set, found)| {
                    (0..found.lessons.len()).map(move |lesson| LessonId { set, lesson })
                })
                .map(|id| course.access(id, Some(&learner)))
                .collect::<Vec<_>>()
        };
        let opening = NeedsLesson(LessonId { set: 1, lesson: 1 });
        let (c, fast) = (NeedsCourse(1), NeedsCourse(2));
        // The practices are open without a course.
        assert_eq!(
            access(&[], &[]),
            [Open, Open, opening, Open, NeedsPrevious, c, fast]
        );
        // A free lesson of a form waits for the one before it.
        assert_eq!(
            access(&["slow-set/preparation"], &[]),
            [Open, Open, opening, Done, Open, c, fast]
        );
        assert_eq!(
            access(&["slow-set/opening"], &[]),
            [Open, Open, Open, Open, Done, c, fast]
        );
        let slow = &["slow-set"];
        assert_eq!(
            access(&[], slow),
            [
                Open,
                Open,
                opening,
                Open,
                NeedsPrevious,
                NeedsPrevious,
                fast
            ]
        );
        assert_eq!(
            access(&["slow-set/opening"], slow),
            [Open, Open, Open, Open, Done, Open, fast]
        );
        // Passed lessons stay open even if an earlier one isn't passed.
        assert_eq!(
            access(&["slow-set/single-whip"], slow),
            [Open, Open, opening, Open, NeedsPrevious, Done, fast]
        );
        // A form's lessons need its own course.
        assert_eq!(
            access(&[], &["fast-set"]),
            [Open, Open, opening, Open, NeedsPrevious, c, NeedsSet(1)]
        );
        // Finishing the slow set opens the fast set.
        let all = [
            "slow-set/preparation",
            "slow-set/opening",
            "slow-set/single-whip",
        ];
        assert_eq!(access(&all, slow)[6], fast);
        assert_eq!(access(&all, &["slow-set", "fast-set"])[6], Open);
        let all: HashSet<String> = all.iter().map(|key| (*key).to_string()).collect();
        assert_eq!(course.passed(1, &all), 3);
        assert_eq!(course.missing_set(2, &all), None);
        assert_eq!(course.missing_set(2, &HashSet::new()), Some(1));
        assert_eq!(
            course.access(LessonId { set: 1, lesson: 0 }, None),
            Access::NeedsLogin
        );
        assert!(Open.is_open() && Done.is_open() && !NeedsPrevious.is_open());
        Ok(())
    }

    #[test]
    fn videos_are_shown_where_the_text_puts_them() -> TestResult {
        let source = "Before.\n\n![Swing <hands> *front*](front.mp4)\n\nBetween.\n\n![](steps.mp4)\n\n![A picture](p.png)\n";
        let teaching = HashMap::new();
        let links = MovementLinks {
            set: "/courses/a",
            teaching: &teaching,
            own: &[],
        };
        let (html, names) = joined_text(source, "/courses/a/b/videos/", &links, Language::En)?;
        assert_eq!(names, ["front.mp4", "steps.mp4"]);
        assert!(html.starts_with("<p>Before.</p>\n<figure class=\"lesson-video\"><video controls preload=\"metadata\" controlslist=\"nodownload\" src=\"/courses/a/b/videos/front.mp4?lang=en\" aria-label=\"Swing &lt;hands&gt; front\">Your browser can't play this video.</video><figcaption>Swing &lt;hands&gt; front</figcaption><div class=\"video-tools\">"), "{html}");
        assert!(
            html.contains("</button></div></figure>\n<p>Between.</p>\n"),
            "{html}"
        );
        // Each has the buttons for practicing along
        for button in [
            r#"<button type="button" data-speed="0.5" aria-pressed="false">0.5×</button>"#,
            r#"<button type="button" data-repeat aria-pressed="false">Repeat</button>"#,
        ] {
            assert_eq!(html.matches(button).count(), 2, "{html}");
        }
        assert!(html.contains("<p>Between.</p>\n<figure class=\"lesson-video\"><video controls preload=\"metadata\" controlslist=\"nodownload\" src=\"/courses/a/b/videos/steps.mp4?lang=en\">Your browser can't play this video.</video><div class=\"video-tools\">"), "{html}");
        // Other images stay images
        assert!(
            html.contains(r#"<img src="p.png" alt="A picture" />"#),
            "{html}"
        );
        let (html, _) = joined_text("![Edestä](front.mp4)", "/v/", &links, Language::Fi)?;
        assert!(
            html.contains("src=\"/v/front.mp4?lang=fi\" aria-label=\"Edestä\">Selaimesi ei pysty"),
            "{html}"
        );
        Ok(())
    }

    #[test]
    fn movements_are_linked_at_their_headings_in_the_lessons_teaching_them() -> TestResult {
        let teaching = HashMap::from([(12, (7, "play-the-guitar".to_string()))]);
        let links = MovementLinks {
            set: "/courses/slow-set",
            teaching: &teaching,
            own: &[],
        };
        let source = "12. [Play the Guitar](movement:12)\n\n### After [Brush](movement:12), movement 12\n\n### Liike 7\n\n### Movements\n\n### After Cross, movements 17 and 50\n\n### Liikkeen [X](movement:12) jälkeen, liikkeet 4, 29, 54 ja 57\n\n### After [Tai Chi Starting Movement 2](movement:12), movement 3\n";
        let (html, _) = joined_text(source, "/v/", &links, Language::Fi)?;
        assert!(html.contains(r#"<a href="/courses/slow-set/play-the-guitar?lang=fi#movement-12">Play the Guitar</a>"#), "{html}");
        assert!(
            html.contains(r#"<h3 id="movement-12">After <a href="/courses/slow-set/play-the-guitar?lang=fi#movement-12">Brush</a>, movement 12</h3>"#),
            "{html}"
        );
        assert!(
            html.contains(r#"<h3 id="movement-7">Liike 7</h3>"#),
            "{html}"
        );
        assert!(html.contains("<h3>Movements</h3>"), "{html}");
        assert!(html.contains(r#"<h3 id="movement-17"><span id="movement-50"></span>After Cross, movements 17 and 50</h3>"#), "{html}");
        assert!(html.contains(r#"<h3 id="movement-4"><span id="movement-29"></span><span id="movement-54"></span><span id="movement-57"></span>Liikkeen <a href="/courses/slow-set/play-the-guitar?lang=fi#movement-12">X</a> jälkeen, liikkeet 4, 29, 54 ja 57</h3>"#), "{html}");
        // The names in the links don't count
        assert!(html.contains(r#"<h3 id="movement-3">After "#), "{html}");
        for source in ["[x](movement:13)", "[x](movement:twelve)", "[x](movement:)"] {
            let Err(message) = render_lesson_text(source, "/v/", &links, Language::En) else {
                return Err(format!("{source}: accepted").into());
            };
            assert!(
                message.ends_with("no lesson of the set teaches that movement"),
                "{message}"
            );
        }
        Ok(())
    }

    #[test]
    fn videos_are_refused_inline_or_outside_the_lesson() -> TestResult {
        let teaching = HashMap::new();
        let links = MovementLinks {
            set: "/courses/a",
            teaching: &teaching,
            own: &[],
        };
        for (source, error) in [
            (
                "Look: ![x](a.mp4)",
                "put the video a.mp4 on a line of its own",
            ),
            (
                "![x](a.mp4) and more",
                "put the video a.mp4 on a line of its own",
            ),
            ("![x](../b/a.mp4)", "the video ../b/a.mp4: name it"),
            ("![x](.mp4)", "the video .mp4: name it"),
            ("![x](A.MP4)", "the video A.MP4: name it"),
        ] {
            let Err(message) = render_lesson_text(source, "/v/", &links, Language::En) else {
                return Err(format!("{source}: accepted").into());
            };
            assert!(message.starts_with(error), "{source}: {message}");
        }
        Ok(())
    }

    #[test]
    fn markdown_is_rendered_and_html_in_it_escaped() {
        assert_eq!(
            render_markdown("### Feet\n\n*Slowly* <script>x</script>\n\n<div>y</div>"),
            "<h3>Feet</h3>\n<p><em>Slowly</em> &lt;script&gt;x&lt;/script&gt;</p>\n&lt;div&gt;y&lt;/div&gt;"
        );
    }

    /// A set's slug, its lessons.toml, and the lessons to write texts for.
    type SetFiles<'a> = (&'a str, String, &'a [&'a str]);

    #[test]
    fn reiterations_without_a_title_are_named_after_their_movements() -> TestResult {
        let named = |slug: &str, movements: &str, en: &str, fi: &str| {
            format!(
                "[[lesson]]\nslug = \"{slug}\"\ntitle = {{ en = \"{en}\", fi = \"{fi}\" }}\n\
                 movements = {movements}\npassing = \"practice\"\n"
            )
        };
        let untitled = "[[lesson]]\nslug = \"r\"\nmovements = [1, 2, 3]\n\
                        passing = \"practice\"\nreiteration = true\n";
        let lessons = named("x", "[1]", "Single Whip", "Piiska")
            + "chinese = \"单鞭\"\npinyin = \"Dān biān\"\n"
            + &named("y", "[2]", "Cloud Hands", "Pilvikädet")
            + &named("z", "[3]", "Ärjy", "Örjy")
            + untitled
            + &form_lesson("s", "[2]", "reiteration = true");
        let content = TempContent::new(
            "reiteration-names",
            &set("a", "movements = 89"),
            &[("a", &lessons, &["x", "y", "z", "r", "s"])],
        )?;
        let course = Course::load(&content.0)?;
        let (_, r) = course.find("a", "r").ok_or("r")?;
        assert_eq!(r.title(Language::En), "Single Whip, Cloud Hands, Ärjy");
        assert_eq!(r.title(Language::Fi), "Piiska, pilvikädet, örjy");
        assert_eq!(r.names(Language::Fi), ["Piiska", "Pilvikädet", "Örjy"]);
        // Its page is headed by each, with its Chinese name if it has one
        let chinese = ("单鞭".to_string(), "Dān biān".to_string());
        let heading = |title, chinese, movement| Heading {
            title,
            chinese,
            movement,
        };
        assert_eq!(
            r.headings(Language::En),
            [
                heading("Single Whip", Some(&chinese), Some(1)),
                heading("Cloud Hands", None, Some(2)),
                heading("Ärjy", None, Some(3))
            ]
        );
        // A title written out is kept
        let (_, s) = course.find("a", "s").ok_or("s")?;
        assert_eq!(s.title(Language::En), "E");
        assert_eq!(s.names(Language::En), ["E"]);
        assert_eq!(s.headings(Language::En), [heading("E", None, None)]);

        // Other lessons need one
        let lessons = untitled.replace("reiteration = true\n", "");
        let content = TempContent::new(
            "untitled",
            &set("a", "movements = 89"),
            &[("a", &lessons, &["r"])],
        )?;
        let error = Course::load(&content.0).err().ok_or("loaded")?;
        assert!(error.contains("has no title"), "{error}");
        Ok(())
    }

    #[test]
    fn reiterations_go_over_taught_movements_in_order() -> TestResult {
        let lessons = form_lesson("x", "[1]", "")
            + &form_lesson("y", "[2]", "")
            + &form_lesson("r", "[1, 2]", "reiteration = true")
            + &form_lesson("z", "[3]", "");
        let content = TempContent::new(
            "reiteration",
            &set("a", "movements = 89"),
            &[("a", &lessons, &["x", "y", "r", "z"])],
        )?;
        let course = Course::load(&content.0)?;
        let (id, reiteration) = course.find("a", "r").ok_or("r")?;
        assert_eq!(reiteration.movements, [1, 2]);

        // It is passed in its place like any lesson.
        let completed: HashSet<String> = ["a/x", "a/y"]
            .iter()
            .map(|key| (*key).to_string())
            .collect();
        let learner = Learner {
            courses: &HashSet::from(["a".to_string()]),
            completed: &completed,
            passed_today: &HashSet::new(),
        };
        assert_eq!(course.access(id, Some(&learner)), Access::Open);
        let z = LessonId { set: 0, lesson: 3 };
        assert_eq!(course.access(z, Some(&learner)), Access::NeedsPrevious);
        Ok(())
    }

    #[test]
    fn a_lesson_opens_early_after_an_earlier_one() -> TestResult {
        let lessons = form_lesson("x", "[1]", "pause = true")
            + &form_lesson("y", "[2]", "")
            + &form_lesson("z", "[3]", "")
            + &form_lesson("end", "[4]", "opens_after = \"a/x\"");
        let content = TempContent::new(
            "opens-early",
            &set("a", "movements = 89"),
            &[("a", &lessons, &["x", "y", "z", "end"])],
        )?;
        let course = Course::load(&content.0)?;
        let (end, lesson) = course.find("a", "end").ok_or("end")?;
        assert_eq!(lesson.opens_after, Some(LessonId { set: 0, lesson: 0 }));
        let (y, _) = course.find("a", "y").ok_or("y")?;
        let courses = HashSet::from(["a".to_string()]);
        let keys = |keys: &[&str]| -> HashSet<String> {
            keys.iter().map(|key| (*key).to_string()).collect()
        };
        let access = |id, completed: &[&str], today: &[&str]| {
            let (completed, passed_today) = (keys(completed), keys(today));
            let learner = Learner {
                courses: &courses,
                completed: &completed,
                passed_today: &passed_today,
            };
            course.access(id, Some(&learner))
        };
        assert_eq!(access(end, &[], &[]), Access::NeedsPrevious);
        // Opened by x, past y and z, and x's pause holds back only y.
        assert_eq!(access(end, &["a/x"], &["a/x"]), Access::Open);
        assert_eq!(access(y, &["a/x"], &["a/x"]), Access::NeedsTomorrow);
        assert_eq!(access(end, &["a/x", "a/end"], &[]), Access::Done);
        // In its place it opens as usual.
        assert_eq!(access(end, &["a/y", "a/z"], &[]), Access::Open);

        // Only an earlier lesson of the same form can open it.
        let later = form_lesson("x", "[1]", "opens_after = \"a/y\"") + &form_lesson("y", "[2]", "");
        let content = TempContent::new(
            "opens-later",
            &set("a", "movements = 89"),
            &[("a", &later, &["x", "y"])],
        )?;
        let error = Course::load(&content.0).err().ok_or("loaded")?;
        assert!(
            error.contains("isn't an earlier lesson of its form"),
            "{error}"
        );
        Ok(())
    }

    #[test]
    #[expect(clippy::too_many_lines, reason = "one case per mistake")]
    fn rejects_mistakes_in_the_content() -> TestResult {
        let form = set("a", "movements = 89");
        let practices = set("p", "practices = true");
        let x: &[&str] = &["x"];
        let cases: Vec<(&str, String, Vec<SetFiles>, &str)> = vec![
            (
                "set-slug",
                set("Bad Set", "movements = 89"),
                vec![],
                "a slug may only",
            ),
            (
                "set-twice",
                form.clone() + &form,
                vec![("a", form_lesson("x", "[1]", ""), x)],
                "set \"a\" is listed twice",
            ),
            (
                "no-kind",
                set("a", ""),
                vec![],
                "give the number of movements",
            ),
            (
                "practice-movements",
                set("p", "practices = true\nmovements = 3"),
                vec![],
                "practices have no movements",
            ),
            (
                "practices-at-another-page",
                set("login", "practices = true"),
                vec![],
                "which is another page",
            ),
            (
                "requires-later",
                set("a", "movements = 89\nrequires = [\"b\"]") + &set("b", "movements = 3"),
                vec![],
                "isn't listed above it",
            ),
            (
                "requires-practices",
                practices.clone() + &set("a", "movements = 89\nrequires = [\"p\"]"),
                vec![("p", lesson("x", ""), x)],
                "can't be finished",
            ),
            (
                "no-lessons",
                form.clone(),
                vec![("a", String::new(), &[])],
                "has no lessons",
            ),
            ("no-lessons-file", form.clone(), vec![], "lessons.toml"),
            (
                "lesson-slug",
                form.clone(),
                vec![("a", form_lesson("Bad", "[1]", ""), &["Bad"])],
                "a slug may only",
            ),
            (
                "lesson-twice",
                form.clone(),
                vec![(
                    "a",
                    form_lesson("x", "[1]", "") + &form_lesson("x", "[2]", ""),
                    x,
                )],
                "\"a/x\" is listed twice",
            ),
            (
                "range",
                set("a", "movements = 3"),
                vec![("a", form_lesson("x", "[4]", ""), x)],
                "not between 1 and 3",
            ),
            (
                "zero",
                form.clone(),
                vec![("a", form_lesson("x", "[0]", ""), x)],
                "not between 1 and 89",
            ),
            (
                "no-movements",
                form.clone(),
                vec![("a", form_lesson("x", "[]", ""), x)],
                "no movements",
            ),
            (
                "shared",
                form.clone(),
                vec![(
                    "a",
                    form_lesson("x", "[1, 2]", "") + &form_lesson("y", "[2]", ""),
                    &["x", "y"],
                )],
                "movement 2 is already",
            ),
            (
                "reiteration-ahead",
                form.clone(),
                vec![(
                    "a",
                    form_lesson("x", "[1]", "") + &form_lesson("r", "[1, 2]", "reiteration = true"),
                    &["x", "r"],
                )],
                "movement 2 isn't taught in a lesson above",
            ),
            (
                "reiteration-practice",
                practices.clone(),
                vec![("p", lesson("x", "reiteration = true"), x)],
                "practices have no movements, passing, reiteration, questions or pause",
            ),
            (
                "no-passing",
                form.clone(),
                vec![("a", lesson("x", "movements = [1]"), x)],
                "say how it is passed",
            ),
            (
                "passing",
                form.clone(),
                vec![(
                    "a",
                    form_lesson("x", "[1]", "").replace("practice", "exam"),
                    x,
                )],
                "exam",
            ),
            (
                "free-later",
                form.clone(),
                vec![(
                    "a",
                    form_lesson("x", "[1]", "") + &form_lesson("y", "[2]", "free = true"),
                    &["x", "y"],
                )],
                "free lessons come first",
            ),
            (
                "free-required",
                form.clone() + &set("b", "movements = 3\nrequires = [\"a\"]"),
                vec![
                    ("a", form_lesson("x", "[1]", ""), x),
                    ("b", form_lesson("y", "[1]", "free = true"), &["y"]),
                ],
                "its set requires another set",
            ),
            (
                "form-opens-after",
                form.clone(),
                vec![("a", form_lesson("x", "[1]", "opens_after = \"a/x\""), x)],
                "isn't an earlier lesson of its form",
            ),
            (
                "practice-passing",
                practices.clone(),
                vec![("p", lesson("x", "passing = \"quiz\""), x)],
                "practices have no movements, passing, reiteration, questions or pause",
            ),
            (
                "free-waiting",
                practices.clone() + &form,
                vec![
                    ("p", lesson("x", "free = true\nopens_after = \"a/y\""), x),
                    ("a", form_lesson("y", "[1]", ""), &["y"]),
                ],
                "can't wait",
            ),
            (
                "opens-after-missing",
                practices.clone(),
                vec![("p", lesson("x", "opens_after = \"a/y\""), x)],
                "isn't a lesson",
            ),
            (
                "opens-after-practice",
                practices.clone(),
                vec![(
                    "p",
                    lesson("x", "") + &lesson("y", "opens_after = \"p/x\""),
                    &["x", "y"],
                )],
                "is a practice",
            ),
            (
                "videos-slug",
                form.clone(),
                vec![("a", form_lesson("videos", "[1]", ""), &["videos"])],
                "\"videos\" is taken",
            ),
            (
                "welcome-slug",
                form.clone(),
                vec![("a", form_lesson("welcome", "[1]", ""), &["welcome"])],
                "\"welcome\" is taken",
            ),
            (
                "missing-text",
                form.clone(),
                vec![("a", form_lesson("x", "[1]", ""), &[])],
                "en.md",
            ),
            (
                "unknown-field",
                form.clone(),
                vec![("a", form_lesson("x", "[1]", "vidoe = \"x\""), x)],
                "vidoe",
            ),
            (
                "empty-title",
                form.clone(),
                vec![(
                    "a",
                    form_lesson("x", "[1]", "").replace("en = \"E\"", "en = \" \""),
                    x,
                )],
                "a title is empty",
            ),
            (
                "quiz-without-questions",
                form.clone(),
                vec![("a", lesson("x", "movements = [1]\npassing = \"quiz\""), x)],
                "a quiz needs questions",
            ),
            (
                "questions-without-quiz",
                form.clone(),
                vec![("a", form_lesson("x", "[1]", &question("x")), x)],
                "questions are for passing = \"quiz\"",
            ),
            (
                "practice-pause",
                practices.clone(),
                vec![("p", lesson("x", "pause = true"), x)],
                "practices have no movements, passing, reiteration, questions or pause",
            ),
            (
                "practice-questions",
                practices.clone(),
                vec![("p", lesson("x", &question("x")), x)],
                "practices have no movements, passing, reiteration, questions or pause",
            ),
            (
                "answer-missing",
                form.clone(),
                vec![("a", quiz_lesson("x", "[1]", "y"), x)],
                "the answer \"y\" isn't a lesson of the set",
            ),
            (
                "answer-reiteration",
                form.clone(),
                vec![(
                    "a",
                    quiz_lesson("x", "[1]", "r")
                        + "[[lesson]]\nslug = \"r\"\nmovements = [1]\npassing = \"practice\"\nreiteration = true\n",
                    &["x", "r"],
                )],
                "is a reiteration",
            ),
            (
                "question-empty",
                form.clone(),
                vec![(
                    "a",
                    quiz_lesson("x", "[1]", "x").replace("en = \"Q\"", "en = \"\""),
                    x,
                )],
                "a question has no text",
            ),
            (
                "answer-and-choices",
                form.clone(),
                vec![(
                    "a",
                    quiz_lesson("x", "[1]", "x")
                        + "choices = [{ en = \"A\", fi = \"A\" }, { en = \"B\", fi = \"B\" }]\n",
                    x,
                )],
                "one of answer, choices, order and answers",
            ),
            (
                "neither-answer-nor-choices",
                form.clone(),
                vec![(
                    "a",
                    quiz_lesson("x", "[1]", "x").replace("answer = \"x\"\n", ""),
                    x,
                )],
                "one of answer, choices, order and answers",
            ),
            (
                "order-and-choices",
                form.clone(),
                vec![(
                    "a",
                    choices_lesson(
                        "x",
                        "[{ en = \"A\", fi = \"A\" }, { en = \"B\", fi = \"B\" }]",
                    ) + "order = \"movements\"\n",
                    x,
                )],
                "one of answer, choices, order and answers",
            ),
            (
                "answers-one",
                form.clone(),
                vec![(
                    "a",
                    quiz_lesson("x", "[1]", "x").replace("answer = \"x\"", "answers = []"),
                    x,
                )],
                "answers needs a lesson or more",
            ),
            (
                "others-alone",
                form.clone(),
                vec![("a", quiz_lesson("x", "[1]", "x") + "others = [\"x\"]\n", x)],
                "others go with answers",
            ),
            (
                "answers-unknown",
                form.clone(),
                vec![(
                    "a",
                    quiz_lesson("x", "[1]", "x")
                        .replace("answer = \"x\"", "answers = [\"nowhere\", \"x\"]"),
                    x,
                )],
                "the answer \"nowhere\" isn't a lesson of the set",
            ),
            (
                "order-word",
                form.clone(),
                vec![("a", order_lesson("x", "\"moves\""), x)],
                "not \"moves\"",
            ),
            (
                "order-movements-not-reiteration",
                form.clone(),
                vec![("a", order_lesson("x", "\"movements\""), x)],
                "order = \"movements\" is for reiterations",
            ),
            (
                "order-empty",
                form.clone(),
                vec![(
                    "a",
                    order_lesson(
                        "x",
                        "[{ en = \"A\", fi = \"A\" }, { en = \"\", fi = \"B\" }]",
                    ),
                    x,
                )],
                "a thing to order has no text",
            ),
            (
                "order-one-language",
                form.clone(),
                vec![(
                    "a",
                    order_lesson(
                        "x",
                        "[{ en = \"A\", fi = \"A\" }, { en = \"B\", fi = \"A\" }]",
                    ),
                    x,
                )],
                "\"A\" and \"B\" are the same in one language only",
            ),
            (
                "order-one-thing",
                form.clone(),
                vec![(
                    "a",
                    order_lesson(
                        "x",
                        "[{ en = \"A\", fi = \"A\" }, { en = \"A\", fi = \"A\" }]",
                    ),
                    x,
                )],
                "two different things or more",
            ),
            (
                "one-choice",
                form.clone(),
                vec![("a", choices_lesson("x", "[{ en = \"A\", fi = \"A\" }]"), x)],
                "two choices or more",
            ),
            (
                "choice-empty",
                form.clone(),
                vec![(
                    "a",
                    choices_lesson(
                        "x",
                        "[{ en = \"A\", fi = \"A\" }, { en = \"B\", fi = \" \" }]",
                    ),
                    x,
                )],
                "a choice has no text",
            ),
            (
                "choice-twice",
                form.clone(),
                vec![(
                    "a",
                    choices_lesson(
                        "x",
                        "[{ en = \"A\", fi = \"A\" }, { en = \"B\", fi = \"A\" }]",
                    ),
                    x,
                )],
                "the choice \"B\" is there twice",
            ),
            (
                "chinese-alone",
                form.clone(),
                vec![(
                    "a",
                    lesson(
                        "x",
                        "movements = [1]\npassing = \"practice\"\nchinese = \"单鞭\"\n",
                    ),
                    x,
                )],
                "chinese and pinyin go together",
            ),
            (
                "question-twice",
                form.clone(),
                vec![(
                    "a",
                    choices_lesson(
                        "x",
                        "[{ en = \"A\", fi = \"A\" }, { en = \"B\", fi = \"B\" }]",
                    ) + &order_question("[{ en = \"A\", fi = \"A\" }, { en = \"B\", fi = \"B\" }]"),
                    x,
                )],
                "two questions are known as",
            ),
        ];
        for (name, course, sets, expected) in &cases {
            let sets: Vec<(&str, &str, &[&str])> = sets
                .iter()
                .map(|(set, lessons, slugs)| (*set, lessons.as_str(), *slugs))
                .collect();
            let content = TempContent::new(name, course, &sets)?;
            let Err(error) = Course::load(&content.0) else {
                return Err(format!("{name}: loaded").into());
            };
            assert!(error.contains(expected), "{name}: {error}");
        }
        Ok(())
    }

    #[test]
    fn quiz_choices_are_the_answer_and_others_named_otherwise() -> TestResult {
        let lessons = quiz_lesson("a", "[1]", "c")
            + &form_lesson("b", "[2]", "")
            + &lesson("c", "movements = [3]\npassing = \"practice\"\n")
                .replace("en = \"E\"", "en = \"C\"")
            + "[[lesson]]\nslug = \"r\"\nmovements = [1, 2]\npassing = \"practice\"\nreiteration = true\n"
            + &lesson("d", "movements = [4]\npassing = \"practice\"\n")
                .replace("en = \"E\"", "en = \"D\"");
        let content = TempContent::new(
            "quiz-choices",
            &set("s", "movements = 89"),
            &[("s", &lessons, &["a", "b", "c", "r", "d"])],
        )?;
        let course = Course::load(&content.0)?;
        let set = &course.sets()[0];
        let question = &set.lessons[0].questions[0];
        assert!(set.is_right(question, &["c"]));
        assert!(!set.is_right(question, &["d"]));
        let slugs = |others, random: fn(usize) -> usize| -> Vec<&str> {
            set.choices(question, others, random)
                .iter()
                .map(|choice| choice.value)
                .collect()
        };
        // a and b share a name, so only one of them is offered; the
        // reiteration is never.
        let mut all = slugs(3, |_| 0);
        all.sort_unstable();
        assert_eq!(all, ["a", "c", "d"]);
        assert_eq!(slugs(1, |_| 0).len(), 2);
        assert_eq!(slugs(0, |_| 0), ["c"]);
        // An out-of-range number from `random` is no harm.
        assert_eq!(slugs(3, |n| n + 5).len(), 3);
        Ok(())
    }

    /// Lessons b, c, d, g and h, a asking with `answers`, and e after it:
    /// b and g share a name.
    fn familiar_lessons(answers: &str) -> String {
        let named = |slug: &str, movement: u8, name: &str| {
            form_lesson(slug, &format!("[{movement}]"), "")
                .replace("en = \"E\"", &format!("en = \"{name}\""))
        };
        named("b", 1, "E")
            + &named("c", 2, "C")
            + &named("d", 3, "D")
            + &named("g", 4, "E")
            + &named("h", 5, "H")
            + &quiz_lesson("a", "[6]", "c")
                .replace("answer = \"c\"", &format!("answers = {answers}"))
            + &named("e", 7, "Later")
    }

    #[test]
    fn a_question_with_one_answer_offers_earlier_lessons() -> TestResult {
        let set_toml = set("s", "movements = 89");
        let dirs = ["a", "b", "c", "d", "e", "g", "h"];
        // One answer: chosen among the earlier lessons, without places.
        let content = TempContent::new(
            "quiz-answers-one",
            &set_toml,
            &[("s", &familiar_lessons("[\"c\"]"), &dirs)],
        )?;
        let course = Course::load(&content.0)?;
        let set = &course.sets()[0];
        let question = &set.lessons[5].questions[0];
        assert_eq!(question.places(), None);
        assert!(set.is_right(question, &["c"]));
        assert!(!set.is_right(question, &["d"]));
        let mut all: Vec<&str> = set
            .choices(question, 5, |_| 0)
            .iter()
            .map(|choice| choice.value)
            .collect();
        all.sort_unstable();
        assert_eq!(all, ["b", "c", "d", "h"]);

        Ok(())
    }

    #[test]
    fn questions_with_answers_take_earlier_lessons_in_any_order() -> TestResult {
        let lessons = familiar_lessons;
        let set_toml = set("s", "movements = 89");
        let dirs = ["a", "b", "c", "d", "e", "g", "h"];
        let content = TempContent::new(
            "quiz-answers",
            &set_toml,
            &[("s", &lessons("[\"c\", \"d\"]"), &dirs)],
        )?;
        let course = Course::load(&content.0)?;
        let set = &course.sets()[0];
        let question = &set.lessons[5].questions[0];
        assert_eq!(question.places(), Some(2));
        assert!(!question.ordered());
        // Each list has a name of its own for screen readers.
        let t = crate::Translations::for_language(Language::En);
        let lesson = &set.lessons[5];
        let quiz =
            crate::members::quiz_form(&t, set, lesson, &[(0, question)], Language::En, None).0;
        for number in 1..=2 {
            let list = format!(r#"<select name="q0" required aria-label="Answer {number}">"#);
            assert!(quiz.contains(&list), "{quiz}");
        }
        assert!(set.is_right(question, &["c", "d"]));
        assert!(set.is_right(question, &["d", "c"]));
        assert!(!set.is_right(question, &["c", "c"]));
        assert!(!set.is_right(question, &["c"]));
        assert!(!set.is_right(question, &["c", "d", "b"]));
        // Both answers and the others before the lesson, b and g sharing a
        // name offered once, neither the asking lesson nor e after it
        let mut all: Vec<&str> = set
            .choices(question, 5, |_| 0)
            .iter()
            .map(|choice| choice.value)
            .collect();
        all.sort_unstable();
        assert_eq!(all, ["b", "c", "d", "h"]);
        assert_eq!(set.choices(question, 0, |_| 0).len(), 2);

        // A lesson offered always, g sharing its name left out; each list
        // has one answer and its share of the others, none in two lists.
        let content = TempContent::new(
            "quiz-answers-others",
            &set_toml,
            &[("s", &lessons("[\"c\", \"d\"]\nothers = [\"b\"]"), &dirs)],
        )?;
        let course = Course::load(&content.0)?;
        let set = &course.sets()[0];
        let question = &set.lessons[5].questions[0];
        for seed in 0..6 {
            let mut next = seed;
            let places = set.place_choices(question, 3, |n| {
                next += 1;
                next % n.max(1)
            });
            assert_eq!(places.len(), 2);
            let mut all: Vec<&str> = Vec::new();
            for place in &places {
                let values: Vec<&str> = place.iter().map(|choice| choice.value).collect();
                assert_eq!(
                    values
                        .iter()
                        .filter(|value| ["c", "d"].contains(value))
                        .count(),
                    1,
                    "{values:?}"
                );
                assert_eq!(values.len(), 2, "{values:?}");
                all.extend(values);
            }
            all.sort_unstable();
            assert_eq!(all, ["b", "c", "d", "h"]);
        }

        // Answers named alike would look the same in the lists, and a later
        // lesson isn't familiar yet.
        for (answers, mistake) in [
            ("[\"b\", \"g\"]", "the same name as another answer"),
            (
                "[\"c\", \"d\"]\nothers = [\"g\", \"b\"]",
                "the same name as another answer",
            ),
            (
                "[\"c\", \"e\"]",
                "the answer \"e\" doesn't come before the lesson",
            ),
        ] {
            let content = TempContent::new(
                "quiz-answers-wrong",
                &set_toml,
                &[("s", &lessons(answers), &dirs)],
            )?;
            let error = Course::load(&content.0).err().ok_or("loaded")?;
            assert!(error.contains(mistake), "{error}");
        }
        Ok(())
    }

    #[test]
    fn quiz_choices_of_its_own_are_all_offered_the_first_right() -> TestResult {
        let lessons = choices_lesson(
            "a",
            "[{ en = \"High\", fi = \"Korkea\" }, { en = \"Low\", fi = \"Matala\" }, { en = \"Mid\", fi = \"Keski\" }]",
        );
        let content = TempContent::new(
            "own-choices",
            &set("s", "movements = 89"),
            &[("s", &lessons, &["a"])],
        )?;
        let course = Course::load(&content.0)?;
        let set = &course.sets()[0];
        let question = &set.lessons[0].questions[0];
        let mut offered: Vec<(&str, &str)> = set
            .choices(question, 1, |_| 0)
            .iter()
            .map(|choice| (choice.value, choice.title(Language::Fi)))
            .collect();
        offered.sort_unstable();
        assert_eq!(
            offered,
            [("High", "Korkea"), ("Low", "Matala"), ("Mid", "Keski")]
        );
        assert!(set.is_right(question, &["High"]));
        assert!(!set.is_right(question, &["Low"]));
        assert!(!set.is_right(question, &["a"]));
        Ok(())
    }

    #[test]
    fn order_questions_offer_each_thing_once_and_check_every_place() -> TestResult {
        // b teaches movements 2 and 4, so the reiteration's names repeat.
        let lessons = order_lesson(
            "a",
            "[{ en = \"Péng\", fi = \"Péng\" }, { en = \"Lǚ\", fi = \"Lǚ\" }, { en = \"Péng\", fi = \"Péng\" }]",
        ) + &form_lesson("b", "[2, 4]", "")
            .replace("en = \"E\", fi = \"F\"", "en = \"B\", fi = \"Bf\"")
            + &form_lesson("c", "[3]", "")
                .replace("en = \"E\", fi = \"F\"", "en = \"C\", fi = \"Cf\"")
            + "[[lesson]]\nslug = \"r\"\nmovements = [2, 3, 4]\npassing = \"quiz\"\nreiteration = true\n"
            + &order_question("\"movements\"");
        let content = TempContent::new(
            "order",
            &set("s", "movements = 89"),
            &[("s", &lessons, &["a", "b", "c", "r"])],
        )?;
        let course = Course::load(&content.0)?;
        let set = &course.sets()[0];
        let offered = |question| -> Vec<&str> {
            let mut values: Vec<&str> = set
                .choices(question, 0, |_| 0)
                .iter()
                .map(|choice| choice.value)
                .collect();
            values.sort_unstable();
            values
        };

        let question = &set.lessons[0].questions[0];
        assert_eq!(question.places(), Some(3));
        assert_eq!(offered(question), ["Lǚ", "Péng"]);
        assert!(set.is_right(question, &["Péng", "Lǚ", "Péng"]));
        assert!(!set.is_right(question, &["Péng", "Péng", "Lǚ"]));
        assert!(!set.is_right(question, &["Péng", "Lǚ"]));
        assert!(!set.is_right(question, &[]));

        let question = &set.lessons[3].questions[0];
        assert_eq!(question.places(), Some(3));
        assert_eq!(offered(question), ["B", "C"]);
        assert!(set.is_right(question, &["B", "C", "B"]));
        assert!(!set.is_right(question, &["C", "B", "B"]));
        assert_eq!(set.lessons[3].title(Language::En), "B, C, B");
        Ok(())
    }

    #[test]
    fn days_start_at_four_in_finnish_time() -> TestResult {
        let start = |now: &str| -> Result<String, chrono::ParseError> {
            Ok(day_start(now.parse()?)
                .format("%Y-%m-%dT%H:%MZ")
                .to_string())
        };
        // Winter, UTC+2: 5:00 is today, 3:00 still yesterday.
        assert_eq!(start("2026-01-15T03:00:00Z")?, "2026-01-15T02:00Z");
        assert_eq!(start("2026-01-15T01:59:00Z")?, "2026-01-14T02:00Z");
        // Summer, UTC+3.
        assert_eq!(start("2026-07-01T12:00:00Z")?, "2026-07-01T01:00Z");
        assert_eq!(start("2026-07-01T00:30:00Z")?, "2026-06-30T01:00Z");
        // Summer time begins at 1:00 UTC on 29 March 2026 and ends at 1:00
        // UTC on 25 October.
        assert_eq!(start("2026-03-29T00:30:00Z")?, "2026-03-28T02:00Z");
        assert_eq!(start("2026-03-29T01:30:00Z")?, "2026-03-29T01:00Z");
        assert_eq!(start("2026-10-25T00:30:00Z")?, "2026-10-24T01:00Z");
        // After the change, but before 4:00 EET: still the day begun at
        // 4:00 EEST on Saturday.
        assert_eq!(start("2026-10-25T01:30:00Z")?, "2026-10-24T01:00Z");
        assert_eq!(start("2026-10-25T02:30:00Z")?, "2026-10-25T02:00Z");
        assert_eq!(start("2026-03-29T00:59:00Z")?, "2026-03-28T02:00Z");
        assert_eq!(start("2026-03-29T01:00:00Z")?, "2026-03-29T01:00Z");
        Ok(())
    }

    #[test]
    fn a_pause_keeps_the_next_lesson_until_another_day() -> TestResult {
        let lessons = form_lesson("a", "[1]", "pause = true") + &form_lesson("b", "[2]", "");
        let content = TempContent::new(
            "pause",
            &set("s", "movements = 89"),
            &[("s", &lessons, &["a", "b"])],
        )?;
        let course = Course::load(&content.0)?;
        assert!(course.sets()[0].lessons[0].pause);
        let completed = HashSet::from(["s/a".to_string()]);
        let b = LessonId { set: 0, lesson: 1 };
        let access = |passed_today: &HashSet<String>| {
            course.access(
                b,
                Some(&Learner {
                    courses: &HashSet::from(["s".to_string()]),
                    completed: &completed,
                    passed_today,
                }),
            )
        };
        assert_eq!(access(&completed), Access::NeedsTomorrow);
        assert_eq!(access(&HashSet::new()), Access::Open);
        assert!(!Access::NeedsTomorrow.is_open());
        Ok(())
    }

    #[test]
    fn set_intros_are_written_in_both_languages_or_neither() -> TestResult {
        let course = set("a", "movements = 89");
        let lessons = form_lesson("x", "[1]", "");
        let x: &[&str] = &["x"];
        let content = TempContent::new("intro", &course, &[("a", &lessons, x)])?;
        let set_dir = content.0.join("a");
        let loaded = Course::load(&content.0)?;
        let (_, set) = loaded.find_set("a").ok_or("no set")?;
        assert_eq!(set.intro(Language::En, true), "");
        assert_eq!(set.video("intro.mp4"), None);

        std::fs::write(
            set_dir.join("en.md"),
            "Start from [x](movement:1).\n\n![Whole](intro.mp4)\n",
        )?;
        let error = Course::load(&content.0).err().ok_or("loaded")?;
        assert!(
            error.contains("write en.md and fi.md both, or neither"),
            "{error}"
        );

        std::fs::write(set_dir.join("fi.md"), "Aluksi.\n\n![Koko](intro-fi.mp4)\n")?;
        let loaded = Course::load(&content.0)?;
        let (_, set) = loaded.find_set("a").ok_or("no set")?;
        let html = set.intro(Language::En, true);
        assert!(
            html.contains(r#"<a href="/courses/a/x?lang=en#movement-1">x</a>"#),
            "{html}"
        );
        assert!(
            html.contains(r#"src="/courses/a/videos/intro.mp4?lang=en""#),
            "{html}"
        );
        let html = set.intro(Language::En, false);
        assert!(
            html.starts_with(
                "<p>Start from <a href=\"/courses/a/x?lang=en#movement-1\">x</a>.</p>\n"
            ),
            "{html}"
        );
        assert!(html.contains("video-placeholder"), "{html}");
        assert!(html.contains("<figcaption>Whole</figcaption>"), "{html}");
        assert!(!html.contains("intro.mp4"), "{html}");
        assert!(
            set.intro(Language::Fi, true)
                .contains("intro-fi.mp4?lang=fi")
        );
        assert_eq!(set.video("intro.mp4"), Some(set_dir.join("intro.mp4")));
        assert_eq!(set.video("en.md"), None);

        std::fs::write(
            set_dir.join("done.en.md"),
            "Well done.\n\n![Whole](whole.mp4)\n",
        )?;
        let error = Course::load(&content.0).err().ok_or("loaded")?;
        assert!(
            error.contains("write done.en.md and done.fi.md both, or neither"),
            "{error}"
        );
        std::fs::write(set_dir.join("done.fi.md"), "Hienoa.\n")?;
        let loaded = Course::load(&content.0)?;
        let (_, set) = loaded.find_set("a").ok_or("no set")?;
        assert!(set.done_text(Language::En).starts_with("<p>Well done.</p>"));
        assert_eq!(set.done_text(Language::Fi), "<p>Hienoa.</p>\n");
        assert_eq!(set.video("whole.mp4"), None);
        assert_eq!(set.done_video("whole.mp4"), Some(set_dir.join("whole.mp4")));
        std::fs::remove_file(set_dir.join("done.en.md"))?;
        std::fs::remove_file(set_dir.join("done.fi.md"))?;

        std::fs::write(set_dir.join("fi.md"), "[y](movement:7)")?;
        let error = Course::load(&content.0).err().ok_or("loaded")?;
        assert!(error.contains("fi.md: movement:7"), "{error}");
        Ok(())
    }

    #[test]
    fn the_course_intro_has_videos_but_no_links_to_movements() -> TestResult {
        let course = set("a", "movements = 89");
        let lessons = form_lesson("x", "[1]", "");
        let x: &[&str] = &["x"];
        let content = TempContent::new("course-intro", &course, &[("a", &lessons, x)])?;
        let loaded = Course::load(&content.0)?;
        assert_eq!(loaded.intro(Language::En, true), "");

        std::fs::write(content.0.join("fi.md"), "Tervetuloa.\n")?;
        let error = Course::load(&content.0).err().ok_or("loaded")?;
        assert!(
            error.contains("the course: write en.md and fi.md both, or neither"),
            "{error}"
        );

        std::fs::write(content.0.join("en.md"), "Welcome.\n\n![Hello](hello.mp4)\n")?;
        let loaded = Course::load(&content.0)?;
        let html = loaded.intro(Language::En, true);
        assert!(html.starts_with("<p>Welcome.</p>"), "{html}");
        assert!(
            html.contains(r#"src="/courses/videos/hello.mp4?lang=en""#),
            "{html}"
        );
        let html = loaded.intro(Language::En, false);
        assert!(html.starts_with("<p>Welcome.</p>"), "{html}");
        assert!(html.contains(r#"href="/login?lang=en""#), "{html}");
        assert!(!html.contains("hello.mp4"), "{html}");
        assert_eq!(loaded.intro(Language::Fi, true), "<p>Tervetuloa.</p>\n");
        assert_eq!(loaded.video("hello.mp4"), Some(content.0.join("hello.mp4")));
        assert_eq!(loaded.video("en.md"), None);

        std::fs::write(content.0.join("fi.md"), "[x](movement:1)")?;
        let error = Course::load(&content.0).err().ok_or("loaded")?;
        assert!(
            error.contains("fi.md: movement:1: links to movements"),
            "{error}"
        );
        Ok(())
    }

    #[test]
    fn no_set_is_named_videos() -> TestResult {
        let course = set("videos", "movements = 89");
        let lessons = form_lesson("x", "[1]", "");
        let x: &[&str] = &["x"];
        let content = TempContent::new("videos-set", &course, &[("videos", &lessons, x)])?;
        let error = Course::load(&content.0).err().ok_or("loaded")?;
        assert!(error.contains("\"videos\" is taken"), "{error}");
        Ok(())
    }

    #[test]
    fn videos_of_a_movements_places_are_grouped_and_reached_in_order() -> TestResult {
        let course = Course::load(Path::new("tests/places"))?;
        let (_, a) = course.find("form", "a").ok_or("no lesson a")?;
        let groups = a.video_groups(Language::En);
        assert_eq!(groups.len(), 1);
        let places: Vec<(u8, Option<usize>)> = groups[0]
            .videos
            .iter()
            .map(|video| (video.movement, video.reached_with))
            .collect();
        // Movements 3 and 5 are reached with the reiterations, each once
        // though s goes over 3 too
        assert_eq!(places, [(1, None), (3, Some(2)), (5, Some(4))]);
        // The later places are links to the reiterations, by their titles,
        // the lesson's own movements marked
        let part = |name: &str, own| (name.to_string(), own);
        assert_eq!(
            groups[0].videos[2].shown,
            Shown::Reiteration {
                href: "/courses/form/s?lang=en".to_string(),
                title: vec![part("A", true), part("C", false), part("A", true)],
                movements: vec![3, 4, 5],
            }
        );
        // In the text the group's marker, and other videos as they were
        let body: String = a
            .text(Language::En)
            .iter()
            .map(|section| section.body.as_str())
            .collect();
        assert_eq!(body.matches(&VideoGroup::marker(0)).count(), 1, "{body}");
        assert!(body.contains("other.mp4"), "{body}");
        // Not in lessons teaching a movement at one place, nor in reiterations
        let starts: Vec<&[u8]> = a
            .text(Language::En)
            .iter()
            .filter(|section| section.starts_after)
            .map(|section| section.movements.as_slice())
            .collect();
        assert_eq!(starts, [[3], [5]]);
        for lesson in ["b", "r"] {
            let (_, found) = course.find("form", lesson).ok_or("no lesson")?;
            assert_eq!(found.video_groups(Language::Fi), []);
        }
        assert_eq!(place_of("video.mp4", &[1, 3]), Some(1));
        assert_eq!(place_of("movement-3.mp4", &[1, 3]), None);
        Ok(())
    }

    #[test]
    fn missing_videos_are_listed_for_publishing() -> TestResult {
        let course = set("a", "movements = 1");
        let lessons = form_lesson("x", "[1]", "");
        let content = TempContent::new("missing-videos", &course, &[("a", &lessons, &["x"])])?;
        assert_eq!(
            Course::load(&content.0)?.missing_videos(&content.0),
            [] as [String; 0]
        );

        std::fs::write(
            content.0.join("en.md"),
            "Hi.

![Hello](hello.mp4)
",
        )?;
        std::fs::write(
            content.0.join("fi.md"),
            "Hei.

![Hei](hello.mp4)
",
        )?;
        let lesson_dir = content.0.join("a").join("x");
        std::fs::write(
            lesson_dir.join("en.md"),
            "![Front](front.mp4)

![Side](side.mp4)
",
        )?;
        std::fs::write(
            lesson_dir.join("fi.md"),
            "![Edestä](front.mp4)
",
        )?;
        std::fs::write(lesson_dir.join("side.mp4"), "")?;
        let loaded = Course::load(&content.0)?;
        assert_eq!(
            loaded.missing_videos(&content.0),
            ["a/x/front.mp4", "hello.mp4"]
        );
        Ok(())
    }

    #[test]
    fn missing_course_file_names_it() -> TestResult {
        let error = Course::load(Path::new("tests/no-such-dir"))
            .err()
            .ok_or("loaded")?;
        assert!(error.contains("course.toml"), "{error}");
        Ok(())
    }
}
