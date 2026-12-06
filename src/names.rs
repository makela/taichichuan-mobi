//! Practice of the names of the movements a member has passed: a round of
//! questions, each showing a movement's name in one form (its name in the
//! member's language, its Chinese characters or its pinyin) and asking for
//! another, the others to choose from among the movements passed too.
//!
//! Nothing is stored: a round's questions travel in its form, and the
//! answers are checked against the course.

use crate::Language;
use crate::lessons::Lesson;

/// How many questions a round asks, and how many answers each offers.
pub const ROUND: usize = 5;
pub const OPTIONS: usize = 4;
/// The movements with names to practice that a member needs to have
/// passed: fewer couldn't give each question its options.
pub const ENOUGH: usize = OPTIONS;

/// One of the forms of a movement's name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    /// In the member's language
    Name,
    Chinese,
    Pinyin,
}

/// What a question shows, and what it asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    ChineseToName,
    PinyinToName,
    NameToChinese,
    NameToPinyin,
}

impl Direction {
    const ALL: [Self; 4] = [
        Self::ChineseToName,
        Self::PinyinToName,
        Self::NameToChinese,
        Self::NameToPinyin,
    ];

    /// What the form sends for it.
    pub fn code(self) -> &'static str {
        match self {
            Self::ChineseToName => "cn",
            Self::PinyinToName => "pn",
            Self::NameToChinese => "nc",
            Self::NameToPinyin => "np",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|direction| direction.code() == code)
    }

    pub fn shown(self) -> Form {
        match self {
            Self::ChineseToName => Form::Chinese,
            Self::PinyinToName => Form::Pinyin,
            Self::NameToChinese | Self::NameToPinyin => Form::Name,
        }
    }

    pub fn asked(self) -> Form {
        match self {
            Self::ChineseToName | Self::PinyinToName => Form::Name,
            Self::NameToChinese => Form::Chinese,
            Self::NameToPinyin => Form::Pinyin,
        }
    }
}

/// A movement's name in `form`, if it has one.
pub fn name(lesson: &Lesson, form: Form, language: Language) -> Option<&str> {
    match form {
        Form::Name => Some(lesson.title(language)),
        Form::Chinese => lesson.chinese.as_ref().map(|(chinese, _)| chinese.as_str()),
        Form::Pinyin => lesson.chinese.as_ref().map(|(_, pinyin)| pinyin.as_str()),
    }
}

/// Whether a lesson's name can be practiced: a movement's own lesson, with
/// its name in Chinese too.
pub fn practiced(lesson: &Lesson) -> bool {
    !lesson.reiteration && lesson.chinese.is_some()
}

pub struct Question<'a> {
    pub lesson: &'a Lesson,
    pub direction: Direction,
    /// The lesson and others, in a random order.
    pub options: Vec<&'a Lesson>,
}

/// A round of up to `ROUND` questions on the `passed` lessons' names, each
/// on a movement of its own and in a direction chosen at random. A
/// question's other options have names of their own in the form asked for,
/// and none has the same name as its movement in the form shown, so that
/// only one answer is right. `random(n)` gives a number below n.
pub fn round<'a>(
    passed: &[&'a Lesson],
    language: Language,
    mut random: impl FnMut(usize) -> usize,
) -> Vec<Question<'a>> {
    let mut lessons: Vec<&Lesson> = passed
        .iter()
        .copied()
        .filter(|lesson| practiced(lesson))
        .collect();
    shuffle(&mut lessons, &mut random);
    let mut questions: Vec<Question<'a>> = Vec::new();
    for &lesson in &lessons {
        if questions.len() == ROUND {
            break;
        }
        // Movements of the same name (Single Whip at its places) once
        if questions
            .iter()
            .any(|question| question.lesson.title(language) == lesson.title(language))
        {
            continue;
        }
        let direction = Direction::ALL[random(Direction::ALL.len()) % Direction::ALL.len()];
        let options = options(lesson, direction, &lessons, language, &mut random);
        if options.len() > 1 {
            questions.push(Question {
                lesson,
                direction,
                options,
            });
        }
    }
    questions
}

fn options<'a>(
    lesson: &'a Lesson,
    direction: Direction,
    lessons: &[&'a Lesson],
    language: Language,
    random: &mut impl FnMut(usize) -> usize,
) -> Vec<&'a Lesson> {
    let shown = |other: &'a Lesson| name(other, direction.shown(), language);
    let asked = |other: &'a Lesson| name(other, direction.asked(), language);
    let mut options = vec![lesson];
    // In the shuffled order, so the others differ from round to round
    for &other in lessons {
        if options.len() == OPTIONS {
            break;
        }
        if shown(other) != shown(lesson)
            && options.iter().all(|option| asked(option) != asked(other))
        {
            options.push(other);
        }
    }
    shuffle(&mut options, random);
    options
}

/// Whether `chosen` answers the question on `lesson` right: its name in the
/// form asked for is the same.
pub fn is_right(
    lesson: &Lesson,
    chosen: &Lesson,
    direction: Direction,
    language: Language,
) -> bool {
    let asked = direction.asked();
    name(lesson, asked, language).is_some()
        && name(lesson, asked, language) == name(chosen, asked, language)
}

fn shuffle<T>(items: &mut [T], random: &mut impl FnMut(usize) -> usize) {
    for end in (1..items.len()).rev() {
        items.swap(end, random(end + 1) % (end + 1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lessons::Course;
    use std::path::Path;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn rounds_ask_once_each_with_one_right_answer() -> TestResult {
        let course = Course::load(Path::new("tests/names"))?;
        let lessons: Vec<&Lesson> = course.sets()[0].lessons.iter().collect();
        let slug = |lesson: &Lesson| lesson.slug.clone();
        for seed in 0..40_usize {
            let mut next = seed;
            let round = round(&lessons, Language::En, |n| {
                next = next.wrapping_mul(31).wrapping_add(7);
                next % n.max(1)
            });
            assert_eq!(round.len(), ROUND);
            let mut titles: Vec<&str> = round
                .iter()
                .map(|question| question.lesson.title(Language::En))
                .collect();
            titles.sort_unstable();
            titles.dedup();
            assert_eq!(titles.len(), ROUND, "a movement asked twice");
            for question in &round {
                // The reiteration and the movement without a Chinese name
                // are never asked or offered.
                for lesson in std::iter::once(&question.lesson).chain(&question.options) {
                    assert!(
                        !["r", "x"].contains(&lesson.slug.as_str()),
                        "{}",
                        lesson.slug
                    );
                }
                assert!(
                    question
                        .options
                        .iter()
                        .any(|option| option.slug == question.lesson.slug)
                );
                assert_eq!(question.options.len(), OPTIONS);
                let right: Vec<String> = question
                    .options
                    .iter()
                    .filter(|option| {
                        is_right(question.lesson, option, question.direction, Language::En)
                    })
                    .map(|option| slug(option))
                    .collect();
                assert_eq!(right, [slug(question.lesson)], "{:?}", question.direction);
            }
        }
        Ok(())
    }

    #[test]
    fn answers_are_right_by_the_name_asked_for() -> TestResult {
        let course = Course::load(Path::new("tests/names"))?;
        let set = &course.sets()[0];
        let lesson = |slug: &str| {
            set.lessons
                .iter()
                .find(|lesson| lesson.slug == slug)
                .ok_or("no lesson")
        };
        let (p, q, a) = (lesson("p")?, lesson("q")?, lesson("a")?);
        // p and q share their name, so either names the other's characters
        assert!(is_right(p, q, Direction::ChineseToName, Language::En));
        assert!(!is_right(p, q, Direction::NameToChinese, Language::En));
        assert!(!is_right(p, a, Direction::PinyinToName, Language::Fi));
        assert!(is_right(a, a, Direction::NameToPinyin, Language::Fi));
        assert_eq!(name(a, Form::Name, Language::Fi), Some("Alfa"));
        for direction in Direction::ALL {
            assert_eq!(Direction::from_code(direction.code()), Some(direction));
        }
        assert_eq!(Direction::from_code("xx"), None);
        Ok(())
    }

    #[test]
    fn too_few_movements_make_a_short_round() -> TestResult {
        let course = Course::load(Path::new("tests/names"))?;
        let lessons: Vec<&Lesson> = course.sets()[0].lessons.iter().take(2).collect();
        let round = round(&lessons, Language::En, |_| 0);
        assert_eq!(round.len(), 2);
        assert!(round.iter().all(|question| question.options.len() == 2));
        let one: Vec<&Lesson> = lessons.into_iter().take(1).collect();
        assert!(super::round(&one, Language::En, |_| 0).is_empty());
        Ok(())
    }
}
