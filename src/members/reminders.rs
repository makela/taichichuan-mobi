//! Reminders by email that the next lesson is waiting, for the members who
//! have asked for them: see `Accounts::to_remind` for when.

use axum::{
    Form,
    extract::{Query, State, rejection::QueryRejection},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use chrono::{DateTime, Duration, Utc};
use maud::{Markup, html};
use serde::Deserialize;
use std::sync::Arc;

use super::{
    Failure, Members, Page, TokenQuery, Visit, href, next_day, page, page_headers, redirect,
    set_href,
};
use crate::accounts::{Reminder, User};
use crate::lessons::{Kind, day_start};
use crate::{Language, LanguageQuery, Translations, linked_markup, mail};

/// Where in a page the reminders are, to come back to after a button.
const ANCHOR: &str = "reminders";

/// When the next round of reminders goes out after `now`: at 10:00 Finnish
/// time, six hours after the day begins for pauses.
pub fn next_round(now: DateTime<Utc>) -> DateTime<Utc> {
    let round = |day: DateTime<Utc>| day + Duration::hours(6);
    let today = round(day_start(now));
    if now < today {
        today
    } else {
        round(next_day(now))
    }
}

impl Members {
    /// Emails the members due a reminder at `now` whose next lesson is open.
    /// One that fails is logged, and the others go on.
    pub async fn send_reminders(&self, now: DateTime<Utc>) -> Result<(), String> {
        let due = self
            .accounts
            .to_remind(now)
            .await
            .map_err(|error| error.to_string())?;
        for reminder in due {
            let user = reminder.user.id;
            match self.remind(&reminder, now).await {
                Ok(true) => tracing::info!(user, "Reminded of the next lesson"),
                Ok(false) => {}
                Err(error) => {
                    tracing::error!(user, %error, "Failed to remind of the next lesson");
                    self.notify_admin(
                        "reminder not sent",
                        "a reminder couldn't be sent",
                        &format!(
                            "The email reminding the account {user} of its next lesson couldn't \
                             be sent: {error}. It isn't tried again. Others may have failed \
                             too: this note goes once a day for them all."
                        ),
                    )
                    .await;
                }
            }
        }
        Ok(())
    }

    /// Sends `reminder` if its user's next lesson is open and they haven't
    /// come back since it was found due. Whether it was sent. It's noted
    /// first, so that no fault can send it over and over.
    async fn remind(&self, reminder: &Reminder, now: DateTime<Utc>) -> Result<bool, String> {
        let Some(message) = self.reminder_email(reminder, now).await? else {
            return Ok(false);
        };
        let noted = self.accounts.mark_reminded(reminder, now).await;
        if !noted.map_err(|error| error.to_string())? {
            return Ok(false);
        }
        self.mailer.send(message).await.map(|()| true)
    }

    /// The email of `reminder`; none when no course is under way with its
    /// next lesson open: all passed, or the next one to be bought, say.
    async fn reminder_email(
        &self,
        reminder: &Reminder,
        now: DateTime<Utc>,
    ) -> Result<Option<lettre::Message>, String> {
        let user = &reminder.user;
        let language = user.language;
        let progress = self
            .progress_of(user, now)
            .await
            .map_err(|Failure(error)| error)?;
        let next = self
            .course
            .sets()
            .iter()
            .enumerate()
            .filter(|(_, set)| set.kind == Kind::Form)
            .find_map(|(position, set)| {
                let passed = self.course.passed(position, &progress.completed);
                let (lesson, waiting) = self.next_up(position, Some(&progress))?;
                (passed > 0 && !waiting).then_some((set, passed, lesson))
            });
        let Some((set, passed, lesson)) = next else {
            return Ok(None);
        };
        let link = format!("{}{}", self.site_url, set_href(set, Some(lesson), language));
        let off = format!(
            "{}{}&token={}",
            self.site_url,
            href("/reminders/off", language),
            reminder.token
        );
        mail::reminder(
            &self.from,
            &user.email,
            language,
            &mail::NextLesson {
                set: set.title(language),
                passed,
                lessons: set.lessons.len(),
                title: lesson.title(language),
                link: &link,
            },
            &off,
        )
        .map(Some)
    }
}

/// In the note on a pause after a lesson: the button to turn the reminders
/// on, or when they were `just_turned_on` by it, that they are.
pub(super) fn offer(visit: &Visit, lesson: &str, just_turned_on: bool) -> Option<Markup> {
    let (t, user) = (&visit.t, visit.user.as_ref()?);
    let account = format!("{}#{ANCHOR}", href("/account", visit.language));
    if user.reminders {
        return just_turned_on.then(|| {
            html! {
                p.lesson-reminders #(ANCHOR) role="status" {
                    (linked_markup(t.reminders_turned_on, &[("account", &account, t.account_inline)]))
                }
            }
        });
    }
    Some(html! {
        form.email-form.lesson-reminders #(ANCHOR) method="post" action=(href("/reminders", visit.language)) {
            input type="hidden" name="on" value="yes";
            input type="hidden" name="lesson" value=(lesson);
            button type="submit" { (t.reminders_offer) }
        }
    })
}

/// The reminders on the account page: whether they are on, and the button
/// to change it.
pub(super) fn account_section(
    members: &Members,
    t: &Translations,
    user: &User,
    language: Language,
) -> Markup {
    let (state, value, button) = if user.reminders {
        (t.reminders_are_on, "no", t.reminders_turn_off)
    } else {
        (t.reminders_are_off, "yes", t.reminders_turn_on)
    };
    html! {
        h2 #(ANCHOR) { (t.reminders_title) }
        p { (t.reminders_info) " " strong { (state) } }
        form.email-form method="post" action=(href("/reminders", language)) {
            input type="hidden" name="on" value=(value);
            button type="submit" { (button) }
        }
        @if user.reminders && members.develops(Some(user)) {
            form.email-form.dev-tools method="post" action=(href("/reminders/try", language)) {
                button type="submit" { "Development: email me the reminder now" }
            }
        }
    }
}

#[derive(Deserialize)]
pub(super) struct ReminderForm {
    /// "yes" to turn them on; anything else turns them off.
    on: String,
    /// The key of the lesson whose page the button is on, to go back to.
    lesson: Option<String>,
}

/// Turns the member's reminders on or off, from a lesson or the account page.
pub(super) async fn change(
    State(members): State<Arc<Members>>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
    Form(form): Form<ReminderForm>,
) -> Page {
    let visit = members.visit(query, &headers).await?;
    let language = visit.language;
    let Some(user) = &visit.user else {
        return Ok(redirect("/login", language));
    };
    let on = form.on == "yes";
    members
        .accounts
        .set_reminders(user.id, on, Utc::now())
        .await?;
    if on {
        // To be written in the language they are asked for in.
        members.accounts.set_language(user.id, language).await?;
    }
    tracing::info!(user = user.id, on, "Changed their reminders");
    let lesson = form
        .lesson
        .as_deref()
        .and_then(|key| key.split_once('/'))
        .and_then(|(set, lesson)| members.course.find(set, lesson));
    let back = match lesson {
        Some((id, lesson)) => format!(
            "{}&reminders=on#{ANCHOR}",
            set_href(&members.course.sets()[id.set], Some(lesson), language)
        ),
        None => format!("{}#{ANCHOR}", href("/account", language)),
    };
    Ok(axum::response::Redirect::to(&back).into_response())
}

/// Emails a developer the reminder they'd get now, without waiting for it
/// to be due nor counting it as sent: to see it in a real inbox.
pub(super) async fn send_now(
    State(members): State<Arc<Members>>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Page {
    let visit = members.visit(query, &headers).await?;
    let Some(user) = visit
        .user
        .as_ref()
        .filter(|user| members.develops(Some(user)))
    else {
        return Ok(crate::not_found(visit.language));
    };
    let reminder = members.accounts.reminder_of(user.id).await?;
    let message = match &reminder {
        Some(reminder) => members
            .reminder_email(reminder, Utc::now())
            .await
            .map_err(Failure)?,
        None => None,
    };
    let Some(message) = message else {
        return Ok((
            StatusCode::CONFLICT,
            "No reminder to send: they are off, no class is passed yet, or the next one isn't open.",
        )
            .into_response());
    };
    members.mailer.send(message).await.map_err(Failure)?;
    Ok(redirect("/account", visit.language))
}

/// The page the link in a reminder opens, logged in or not. Turning them
/// off takes a press of a button, as some mail services open the links in
/// emails to check them.
pub(super) async fn off_page(
    State(members): State<Arc<Members>>,
    token: Result<Query<TokenQuery>, QueryRejection>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Page {
    let visit = members.visit(query, &headers).await?;
    let (language, t) = (visit.language, &visit.t);
    let token = token.map(|Query(query)| query.token).unwrap_or_default();
    let action = match members.accounts.reminders_by_token(&token).await? {
        None => return Ok(unknown_link(&visit)),
        Some(false) => return Ok(turned_off(&visit)),
        // Looked up, so it's only letters and digits.
        Some(true) => format!("{}&token={token}", href("/reminders/off", language)),
    };
    Ok((
        page_headers(),
        page(
            &visit,
            "/reminders/off",
            t.reminders_title,
            &html! {
                h2 { (t.reminders_title) }
                p { (t.reminders_off_intro) }
                form.email-form method="post" action=(action) {
                    button type="submit" { (t.reminders_turn_off) }
                }
            },
        ),
    )
        .into_response())
}

/// Turns the reminders off by the secret in the email's link: from
/// `off_page`, or straight from the reader's mail service when they press
/// its "Unsubscribe" (RFC 8058).
pub(super) async fn turn_off(
    State(members): State<Arc<Members>>,
    token: Result<Query<TokenQuery>, QueryRejection>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Page {
    let visit = members.visit(query, &headers).await?;
    let token = token.map(|Query(query)| query.token).unwrap_or_default();
    if members.accounts.reminders_off_by_token(&token).await? {
        tracing::info!("Reminders turned off by the link in one");
        Ok(turned_off(&visit))
    } else {
        Ok(unknown_link(&visit))
    }
}

fn turned_off(visit: &Visit) -> axum::response::Response {
    let t = &visit.t;
    let account = format!("{}#{ANCHOR}", href("/account", visit.language));
    (
        page_headers(),
        page(
            visit,
            "/reminders/off",
            t.reminders_title,
            &html! {
                h2 { (t.reminders_title) }
                p { (linked_markup(t.reminders_turned_off, &[("account", &account, t.account_inline)])) }
            },
        ),
    )
        .into_response()
}

fn unknown_link(visit: &Visit) -> axum::response::Response {
    let t = &visit.t;
    let account = format!("{}#{ANCHOR}", href("/account", visit.language));
    (
        StatusCode::NOT_FOUND,
        page_headers(),
        page(
            visit,
            "/reminders/off",
            t.reminders_title,
            &html! {
                h2 { (t.reminders_title) }
                p { (linked_markup(t.reminders_unknown, &[("account", &account, t.account_inline)])) }
            },
        ),
    )
        .into_response()
}
