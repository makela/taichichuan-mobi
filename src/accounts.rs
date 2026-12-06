//! Members' accounts in the site's database (see `db.rs`): logging in by a
//! link sent by email, the sessions of logged in browsers, and the lessons
//! each member has passed.
//!
//! The secrets in links and cookies are only stored as their SHA-256, so the
//! database alone doesn't let anyone log in.

use chrono::{DateTime, Duration, Utc};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqlitePool};
use std::collections::HashSet;
use std::fmt::Write;

use crate::Language;

/// How long an emailed link works.
pub const LINK_LIFETIME: Duration = Duration::minutes(30);
/// Links at most this often to one address, so the forms can't be used to
/// flood someone's inbox.
const LINK_INTERVAL: Duration = Duration::minutes(1);
/// How long a browser stays logged in.
pub const SESSION_LIFETIME: Duration = Duration::days(30);
/// An account nobody has used for this long is deleted, unless a membership
/// is paid: no need to keep the data any longer (the privacy notice says so).
pub const INACTIVE_AFTER: Duration = Duration::days(730);
/// The warning email goes this long before.
pub const WARNING_AHEAD: Duration = Duration::days(30);
/// The lessons stay open this long after the paid time, so that a renewal
/// arriving late doesn't lock them. The paid time itself is stored and
/// shown.
pub const MEMBERSHIP_GRACE: Duration = Duration::days(1);
/// When the site was last used is written at most this often, not on every
/// page.
const SEEN_EVERY: Duration = Duration::days(1);

pub type Result<T> = std::result::Result<T, sqlx::Error>;

/// A time as stored: UTC to the second, as text that sorts by time.
#[must_use]
pub fn timestamp(time: DateTime<Utc>) -> String {
    time.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// A new secret for a link or a cookie.
fn new_token() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|error| sqlx::Error::Protocol(error.to_string()))?;
    Ok(hex(&bytes))
}

/// `bytes` in lowercase hexadecimal.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

fn hash(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()))
}

/// An email address as typed, trimmed, if it is one.
#[must_use]
pub fn parse_email(text: &str) -> Option<String> {
    let email = text.trim();
    (email.len() <= 254 && email.parse::<lettre::Address>().is_ok()).then(|| email.to_string())
}

#[derive(Debug, Clone, PartialEq)]
pub struct User {
    pub id: i64,
    pub email: String,
    pub language: Language,
    /// Until when the membership is paid, as stored.
    pub member_until: Option<String>,
    /// The Stripe customer of their membership payments, if they have paid.
    pub stripe_customer_id: Option<String>,
}

impl User {
    /// Whether the membership is paid, or ended less than
    /// [`MEMBERSHIP_GRACE`] ago.
    #[must_use]
    pub fn is_member(&self, now: DateTime<Utc>) -> bool {
        self.is_paid(now - MEMBERSHIP_GRACE)
    }

    /// Whether the membership is paid at `now`, without the grace: what the
    /// account page shows, and whether joining again is offered.
    #[must_use]
    pub fn is_paid(&self, now: DateTime<Utc>) -> bool {
        self.member_until
            .as_ref()
            .is_some_and(|until| *until > timestamp(now))
    }
}

fn user_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<User> {
    let language: String = row.try_get("language")?;
    Ok(User {
        id: row.try_get("id")?,
        email: row.try_get("email")?,
        language: Language::from_code(&language).unwrap_or(Language::En),
        member_until: row.try_get("member_until")?,
        stripe_customer_id: row.try_get("stripe_customer_id")?,
    })
}

/// The conditions of an unused account to delete, see `Accounts::to_delete`,
/// its times bound by `Accounts::bind_due`. A macro, as queries are literal.
macro_rules! due {
    () => {
        "last_seen_at < ?
         AND (inactivity_warned_at <= ?
             OR (inactivity_warned_at IS NULL AND inactivity_warning_tried_at <= ?))
         AND (member_until IS NULL OR member_until <= ?)"
    };
}

/// What an emailed link is for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LinkKind {
    /// Only sent to addresses with an account.
    Login,
    /// Sent to any address; the account is made when the link is used, and
    /// to an address with an account, it logs in.
    Register,
}

impl LinkKind {
    /// As stored with the link.
    fn code(self) -> &'static str {
        match self {
            Self::Login => "login",
            Self::Register => "register",
        }
    }
}

#[derive(Clone)]
pub struct Accounts {
    pool: SqlitePool,
}

impl Accounts {
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// A new link for `email`, as the secret to put in it. None when no email
    /// should go out: a login for an address without an account, or another
    /// link sent to it moments ago. The page says the same either way, so it
    /// doesn't tell who has an account.
    pub async fn new_link(
        &self,
        email: &str,
        language: Language,
        kind: LinkKind,
        now: DateTime<Utc>,
    ) -> Result<Option<String>> {
        sqlx::query("DELETE FROM login_links WHERE expires_at <= ?")
            .bind(timestamp(now))
            .execute(&self.pool)
            .await?;
        if kind == LinkKind::Login && self.user_by_email(email).await?.is_none() {
            return Ok(None);
        }
        // One statement, so that requests at the same moment can't all find
        // no recent link and each send one.
        let token = new_token()?;
        let inserted = sqlx::query(
            "INSERT INTO login_links (token_hash, email, language, created_at, expires_at, kind)
             SELECT ?, ?, ?, ?, ?, ?
             WHERE NOT EXISTS
                 (SELECT 1 FROM login_links WHERE email = ? AND created_at > ?)",
        )
        .bind(hash(&token))
        .bind(email)
        .bind(language.code())
        .bind(timestamp(now))
        .bind(timestamp(now + LINK_LIFETIME))
        .bind(kind.code())
        .bind(email)
        .bind(timestamp(now - LINK_INTERVAL))
        .execute(&self.pool)
        .await?;
        Ok((inserted.rows_affected() > 0).then_some(token))
    }

    /// Forgets a link whose email could not be sent, so another can be asked
    /// for at once.
    pub async fn forget_link(&self, token: &str) -> Result<()> {
        sqlx::query("DELETE FROM login_links WHERE token_hash = ?")
            .bind(hash(token))
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Uses up the link with `token`, a registration link making the account
    /// if there is none. None if the link is unknown, used or expired, or a
    /// login link to an account since deleted.
    pub async fn use_link(&self, token: &str, now: DateTime<Utc>) -> Result<Option<User>> {
        let mut transaction = self.pool.begin().await?;
        let Some(row) = sqlx::query(
            "DELETE FROM login_links WHERE token_hash = ? AND expires_at > ?
             RETURNING email, language, kind",
        )
        .bind(hash(token))
        .bind(timestamp(now))
        .fetch_optional(&mut *transaction)
        .await?
        else {
            return Ok(None);
        };
        let email: String = row.try_get("email")?;
        let language: String = row.try_get("language")?;
        let kind: String = row.try_get("kind")?;
        if kind == LinkKind::Login.code() {
            let exists: Option<i64> = sqlx::query_scalar("SELECT id FROM users WHERE email = ?")
                .bind(&email)
                .fetch_optional(&mut *transaction)
                .await?;
            if exists.is_none() {
                transaction.commit().await?;
                return Ok(None);
            }
        }
        sqlx::query(
            "INSERT INTO users (email, language, created_at) VALUES (?, ?, ?)
             ON CONFLICT (email) DO NOTHING",
        )
        .bind(&email)
        .bind(&language)
        .bind(timestamp(now))
        .execute(&mut *transaction)
        .await?;
        sqlx::query(
            "UPDATE users SET last_seen_at = ?, inactivity_warned_at = NULL,
             inactivity_warning_tried_at = NULL WHERE email = ?",
        )
        .bind(timestamp(now))
        .bind(&email)
        .execute(&mut *transaction)
        .await?;
        let user = sqlx::query("SELECT * FROM users WHERE email = ?")
            .bind(&email)
            .fetch_one(&mut *transaction)
            .await?;
        transaction.commit().await?;
        user_from_row(&user).map(Some)
    }

    pub async fn user_by_email(&self, email: &str) -> Result<Option<User>> {
        sqlx::query("SELECT * FROM users WHERE email = ?")
            .bind(email)
            .fetch_optional(&self.pool)
            .await?
            .as_ref()
            .map(user_from_row)
            .transpose()
    }

    /// Logs a browser in as `user_id`, returning the secret for its cookie.
    pub async fn new_session(&self, user_id: i64, now: DateTime<Utc>) -> Result<String> {
        sqlx::query("DELETE FROM sessions WHERE expires_at <= ?")
            .bind(timestamp(now))
            .execute(&self.pool)
            .await?;
        let token = new_token()?;
        sqlx::query(
            "INSERT INTO sessions (token_hash, user_id, created_at, expires_at)
             VALUES (?, ?, ?, ?)",
        )
        .bind(hash(&token))
        .bind(user_id)
        .bind(timestamp(now))
        .bind(timestamp(now + SESSION_LIFETIME))
        .execute(&self.pool)
        .await?;
        Ok(token)
    }

    /// Who is logged in with the cookie secret `token`, if anyone. Using the
    /// site counts as being seen, and lifts a warning that the account is to
    /// be deleted.
    pub async fn session_user(&self, token: &str, now: DateTime<Utc>) -> Result<Option<User>> {
        let user = sqlx::query(
            "SELECT users.* FROM sessions JOIN users ON users.id = sessions.user_id
             WHERE sessions.token_hash = ? AND sessions.expires_at > ?",
        )
        .bind(hash(token))
        .bind(timestamp(now))
        .fetch_optional(&self.pool)
        .await?
        .as_ref()
        .map(user_from_row)
        .transpose()?;
        if let Some(user) = &user {
            sqlx::query(
                "UPDATE users SET last_seen_at = ?, inactivity_warned_at = NULL,
                 inactivity_warning_tried_at = NULL
                 WHERE id = ? AND (last_seen_at IS NULL OR last_seen_at < ?)",
            )
            .bind(timestamp(now))
            .bind(user.id)
            .bind(timestamp(now - SEEN_EVERY))
            .execute(&self.pool)
            .await?;
        }
        Ok(user)
    }

    /// The accounts to warn now that they'll be deleted: unused for nearly
    /// [`INACTIVE_AFTER`], not warned yet, and without a paid membership.
    pub async fn to_warn(&self, now: DateTime<Utc>) -> Result<Vec<User>> {
        sqlx::query(
            "SELECT * FROM users WHERE last_seen_at < ? AND inactivity_warned_at IS NULL
             AND (member_until IS NULL OR member_until <= ?)",
        )
        .bind(timestamp(now - INACTIVE_AFTER + WARNING_AHEAD))
        .bind(timestamp(now - MEMBERSHIP_GRACE))
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(user_from_row)
        .collect()
    }

    /// Notes that the warning was tried, the first time only, if the
    /// account is still unused as in `to_warn`. Whether it is: one used
    /// since it was found isn't warned.
    pub async fn mark_warning_tried(&self, user_id: i64, now: DateTime<Utc>) -> Result<bool> {
        let marked = sqlx::query(
            "UPDATE users SET inactivity_warning_tried_at = COALESCE(inactivity_warning_tried_at, ?)
             WHERE id = ? AND last_seen_at < ?",
        )
        .bind(timestamp(now))
        .bind(user_id)
        .bind(timestamp(now - INACTIVE_AFTER + WARNING_AHEAD))
        .execute(&self.pool)
        .await?;
        Ok(marked.rows_affected() > 0)
    }

    /// Notes the warning sent, if the account is still unused: a login
    /// while it was sent cleared the notes, and they stay cleared.
    pub async fn mark_warned(&self, user_id: i64, now: DateTime<Utc>) -> Result<()> {
        sqlx::query("UPDATE users SET inactivity_warned_at = ? WHERE id = ? AND last_seen_at < ?")
            .bind(timestamp(now))
            .bind(user_id)
            .bind(timestamp(now - INACTIVE_AFTER + WARNING_AHEAD))
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Deletes the login links and sessions that have expired, as the
    /// privacy notice promises.
    pub async fn purge_expired(&self, now: DateTime<Utc>) -> Result<()> {
        sqlx::query("DELETE FROM login_links WHERE expires_at <= ?")
            .bind(timestamp(now))
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM sessions WHERE expires_at <= ?")
            .bind(timestamp(now))
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// The accounts to delete now: unused for [`INACTIVE_AFTER`], warned at
    /// least [`WARNING_AHEAD`] ago (so a warning sent late still gives its
    /// full month), or if the warning couldn't be sent, first tried that
    /// long ago, and without a paid membership.
    pub async fn to_delete(&self, now: DateTime<Utc>) -> Result<Vec<User>> {
        Self::bind_due(
            sqlx::query(concat!("SELECT * FROM users WHERE ", due!())),
            now,
        )
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(user_from_row)
        .collect()
    }

    /// Whether the account is still to be deleted, as in `to_delete`: not
    /// used again since.
    pub async fn is_due(&self, user_id: i64, now: DateTime<Utc>) -> Result<bool> {
        let query = sqlx::query(concat!("SELECT * FROM users WHERE id = ? AND ", due!()));
        let found = Self::bind_due(query.bind(user_id), now)
            .fetch_optional(&self.pool)
            .await?;
        Ok(found.is_some())
    }

    /// Deletes the unused account as `delete_user` does, if it is still to
    /// be deleted, checked in the same statement, so that a login a moment
    /// before keeps it. Whether it was deleted.
    pub async fn delete_unused(&self, user_id: i64, now: DateTime<Utc>) -> Result<bool> {
        let mut transaction = self.pool.begin().await?;
        let links = sqlx::query(concat!(
            "DELETE FROM login_links WHERE email = (SELECT email FROM users WHERE id = ? AND ",
            due!(),
            ")"
        ));
        Self::bind_due(links.bind(user_id), now)
            .execute(&mut *transaction)
            .await?;
        let user = sqlx::query(concat!("DELETE FROM users WHERE id = ? AND ", due!()));
        let deleted = Self::bind_due(user.bind(user_id), now)
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;
        Ok(deleted.rows_affected() > 0)
    }

    /// Binds the times in `due!`.
    fn bind_due(
        query: sqlx::query::Query<'_, sqlx::Sqlite, sqlx::sqlite::SqliteArguments>,
        now: DateTime<Utc>,
    ) -> sqlx::query::Query<'_, sqlx::Sqlite, sqlx::sqlite::SqliteArguments> {
        query
            .bind(timestamp(now - INACTIVE_AFTER))
            .bind(timestamp(now - WARNING_AHEAD))
            .bind(timestamp(now - WARNING_AHEAD))
            .bind(timestamp(now - MEMBERSHIP_GRACE))
    }

    /// For tests: as if `user_id` was last seen at `time`.
    #[cfg(test)]
    pub async fn set_last_seen(&self, user_id: i64, time: DateTime<Utc>) -> Result<()> {
        sqlx::query("UPDATE users SET last_seen_at = ? WHERE id = ?")
            .bind(timestamp(time))
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn end_session(&self, token: &str) -> Result<()> {
        sqlx::query("DELETE FROM sessions WHERE token_hash = ?")
            .bind(hash(token))
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Deletes the account, with its sessions and progress, and the links
    /// emailed to its address and not used yet.
    pub async fn delete_user(&self, user_id: i64) -> Result<()> {
        let mut transaction = self.pool.begin().await?;
        sqlx::query("DELETE FROM login_links WHERE email = (SELECT email FROM users WHERE id = ?)")
            .bind(user_id)
            .execute(&mut *transaction)
            .await?;
        sqlx::query("DELETE FROM users WHERE id = ?")
            .bind(user_id)
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await
    }

    pub async fn user_by_id(&self, id: i64) -> Result<Option<User>> {
        sqlx::query("SELECT * FROM users WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?
            .as_ref()
            .map(user_from_row)
            .transpose()
    }

    pub async fn user_by_stripe_customer(&self, customer: &str) -> Result<Option<User>> {
        sqlx::query("SELECT * FROM users WHERE stripe_customer_id = ?")
            .bind(customer)
            .fetch_optional(&self.pool)
            .await?
            .as_ref()
            .map(user_from_row)
            .transpose()
    }

    /// Gives the user the Stripe `customer` unless they have one already,
    /// returning the one they have now.
    pub async fn set_stripe_customer(
        &self,
        user_id: i64,
        customer: &str,
    ) -> Result<Option<String>> {
        sqlx::query(
            "UPDATE users SET stripe_customer_id = ? WHERE id = ? AND stripe_customer_id IS NULL",
        )
        .bind(customer)
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        sqlx::query_scalar("SELECT stripe_customer_id FROM users WHERE id = ?")
            .bind(user_id)
            .fetch_optional(&self.pool)
            .await
            .map(Option::flatten)
    }

    /// Forgets the user's Stripe customer, e.g. one deleted at Stripe.
    pub async fn forget_stripe_customer(&self, user_id: i64) -> Result<()> {
        sqlx::query(
            "UPDATE users SET stripe_customer_id = NULL, stripe_subscription_id = NULL WHERE id = ?",
        )
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Records the user's Stripe subscription: an active one makes them a
    /// member `until`, and an ended one ends the membership if it was the
    /// subscription that paid for it.
    pub async fn record_subscription(
        &self,
        user_id: i64,
        customer: &str,
        subscription: &str,
        until: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Result<()> {
        match until {
            Some(until) => {
                sqlx::query(
                    "UPDATE users SET member_until = ?, stripe_customer_id = ?,
                     stripe_subscription_id = ? WHERE id = ?",
                )
                .bind(timestamp(until))
                .bind(customer)
                .bind(subscription)
                .bind(user_id)
                .execute(&self.pool)
                .await?;
            }
            None => {
                // Ended now at the latest, the date kept, so the account
                // page can say when.
                sqlx::query(
                    "UPDATE users SET member_until = MIN(member_until, ?),
                     stripe_subscription_id = NULL
                     WHERE id = ? AND stripe_subscription_id = ?",
                )
                .bind(timestamp(now))
                .bind(user_id)
                .bind(subscription)
                .execute(&self.pool)
                .await?;
            }
        }
        Ok(())
    }

    /// Sets until when the membership is paid, or None to end it.
    pub async fn set_member_until(&self, user_id: i64, until: Option<DateTime<Utc>>) -> Result<()> {
        sqlx::query("UPDATE users SET member_until = ? WHERE id = ?")
            .bind(until.map(timestamp))
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Everything stored about `user_id`, for them to download (their right
    /// of access and to data portability): the account, the membership,
    /// the lessons passed and the browsers logged in. None if there's no
    /// such account. Times are UTC, as stored.
    pub async fn personal_data(&self, user_id: i64) -> Result<Option<serde_json::Value>> {
        let Some(user) = sqlx::query("SELECT * FROM users WHERE id = ?")
            .bind(user_id)
            .fetch_optional(&self.pool)
            .await?
        else {
            return Ok(None);
        };
        let lessons: Vec<(String, String)> = sqlx::query_as(
            "SELECT slug, completed_at FROM completed_lessons WHERE user_id = ?
             ORDER BY completed_at, slug",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        let questions: Vec<(String, String)> = sqlx::query_as(
            "SELECT question, answered_at FROM answered_questions WHERE user_id = ?
             ORDER BY answered_at, question",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        let logins: Vec<(String, String)> = sqlx::query_as(
            "SELECT created_at, expires_at FROM sessions WHERE user_id = ? ORDER BY created_at",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(Some(serde_json::json!({
            "account": {
                "email": user.try_get::<String, _>("email")?,
                "language": user.try_get::<String, _>("language")?,
                "registered": user.try_get::<String, _>("created_at")?,
                "last_seen": user.try_get::<Option<String>, _>("last_seen_at")?,
                "warned_of_deletion": user.try_get::<Option<String>, _>("inactivity_warned_at")?,
                "warning_of_deletion_first_tried": user.try_get::<Option<String>, _>("inactivity_warning_tried_at")?,
            },
            "membership": {
                "paid_until": user.try_get::<Option<String>, _>("member_until")?,
                "stripe_customer": user.try_get::<Option<String>, _>("stripe_customer_id")?,
                "stripe_subscription": user.try_get::<Option<String>, _>("stripe_subscription_id")?,
            },
            "lessons_passed": lessons
                .into_iter()
                .map(|(lesson, passed)| serde_json::json!({ "lesson": lesson, "passed": passed }))
                .collect::<Vec<_>>(),
            "new_questions_answered": questions
                .into_iter()
                .map(|(question, answered)| serde_json::json!({ "question": question, "answered": answered }))
                .collect::<Vec<_>>(),
            "logged_in_browsers": logins
                .into_iter()
                .map(|(since, until)| serde_json::json!({ "since": since, "until": until }))
                .collect::<Vec<_>>(),
        })))
    }

    /// The slugs of the lessons `user_id` has passed.
    pub async fn completed(&self, user_id: i64) -> Result<HashSet<String>> {
        let slugs: Vec<String> =
            sqlx::query_scalar("SELECT slug FROM completed_lessons WHERE user_id = ?")
                .bind(user_id)
                .fetch_all(&self.pool)
                .await?;
        Ok(slugs.into_iter().collect())
    }

    /// The lessons `user_id` has passed since `since`.
    pub async fn completed_since(
        &self,
        user_id: i64,
        since: DateTime<Utc>,
    ) -> Result<HashSet<String>> {
        let slugs: Vec<String> = sqlx::query_scalar(
            "SELECT slug FROM completed_lessons WHERE user_id = ? AND completed_at >= ?",
        )
        .bind(user_id)
        .bind(timestamp(since))
        .fetch_all(&self.pool)
        .await?;
        Ok(slugs.into_iter().collect())
    }

    pub async fn complete(&self, user_id: i64, slug: &str, now: DateTime<Utc>) -> Result<()> {
        sqlx::query(
            "INSERT INTO completed_lessons (user_id, slug, completed_at) VALUES (?, ?, ?)
             ON CONFLICT DO NOTHING",
        )
        .bind(user_id)
        .bind(slug)
        .bind(timestamp(now))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Records the quiz questions the course has, as `(question, lesson)`
    /// keys, those not known yet as coming at `now`; the first time, as
    /// coming at the time 0, so that none of them are new to anyone.
    pub async fn note_questions(
        &self,
        questions: &[(&str, &str)],
        now: DateTime<Utc>,
    ) -> Result<()> {
        let mut transaction = self.pool.begin().await?;
        let known: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM known_questions")
            .fetch_one(&mut *transaction)
            .await?;
        let added_at = if known == 0 {
            timestamp(DateTime::UNIX_EPOCH)
        } else {
            timestamp(now)
        };
        for (question, lesson) in questions {
            sqlx::query(
                "INSERT INTO known_questions (question, lesson, added_at) VALUES (?, ?, ?)
                 ON CONFLICT DO NOTHING",
            )
            .bind(question)
            .bind(lesson)
            .bind(&added_at)
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        Ok(())
    }

    /// The questions new to `user_id`: those that came after they passed
    /// their lesson and that they haven't answered since.
    pub async fn new_questions(&self, user_id: i64) -> Result<HashSet<String>> {
        let questions: Vec<String> = sqlx::query_scalar(
            "SELECT known.question FROM known_questions AS known
             JOIN completed_lessons AS passed
               ON passed.user_id = ? AND passed.slug = known.lesson
             WHERE known.added_at > passed.completed_at
               AND NOT EXISTS (
                 SELECT 1 FROM answered_questions AS answered
                 WHERE answered.user_id = passed.user_id AND answered.question = known.question
               )",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(questions.into_iter().collect())
    }

    /// Records that `user_id` answered the new `question` right.
    pub async fn answer_question(
        &self,
        user_id: i64,
        question: &str,
        now: DateTime<Utc>,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO answered_questions (user_id, question, answered_at) VALUES (?, ?, ?)
             ON CONFLICT DO NOTHING",
        )
        .bind(user_id)
        .bind(question)
        .bind(timestamp(now))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Development only: forgets that `user_id` passed the lessons `slugs`.
    pub async fn uncomplete(&self, user_id: i64, slugs: &[&str]) -> Result<()> {
        for slug in slugs {
            sqlx::query("DELETE FROM completed_lessons WHERE user_id = ? AND slug = ?")
                .bind(user_id)
                .bind(slug)
                .execute(&self.pool)
                .await?;
        }
        Ok(())
    }

    /// Development only: moves the times `user_id` passed lessons a day
    /// back, as if a day had gone by.
    pub async fn complete_a_day_earlier(&self, user_id: i64) -> Result<()> {
        sqlx::query(
            "UPDATE completed_lessons
             SET completed_at = strftime('%Y-%m-%dT%H:%M:%SZ', completed_at, '-1 day')
             WHERE user_id = ?",
        )
        .bind(user_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

    fn time(hour: u32, minute: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 24, hour, minute, 0)
            .single()
            .unwrap_or_default()
    }

    async fn accounts() -> Result<Accounts> {
        Ok(Accounts::new(crate::db::in_memory().await?))
    }

    #[test]
    fn parses_email_addresses() {
        assert_eq!(parse_email(" a@b.fi "), Some("a@b.fi".to_string()));
        assert_eq!(parse_email("a@"), None);
        assert_eq!(parse_email(""), None);
        assert_eq!(parse_email(&format!("{}@b.fi", "a".repeat(260))), None);
    }

    #[tokio::test]
    async fn registering_makes_the_account_when_the_link_is_used() -> TestResult {
        let accounts = accounts().await?;
        let now = time(12, 0);
        let token = accounts
            .new_link("Ann@Example.fi", Language::Fi, LinkKind::Register, now)
            .await?
            .ok_or("no link")?;
        assert_eq!(token.len(), 64);
        assert!(accounts.user_by_email("ann@example.fi").await?.is_none());

        let user = accounts
            .use_link(&token, now)
            .await?
            .ok_or("link refused")?;
        assert_eq!(user.email, "Ann@Example.fi");
        assert_eq!(user.language, Language::Fi);
        assert!(!user.is_member(now));
        // Each link works once.
        assert!(accounts.use_link(&token, now).await?.is_none());
        // The same address in other case is the same account.
        assert_eq!(
            accounts
                .user_by_email("ann@example.fi")
                .await?
                .map(|user| user.id),
            Some(user.id)
        );
        Ok(())
    }

    #[tokio::test]
    async fn login_links_only_go_to_accounts() -> TestResult {
        let accounts = accounts().await?;
        let now = time(12, 0);
        assert!(
            accounts
                .new_link("ann@example.fi", Language::En, LinkKind::Login, now)
                .await?
                .is_none()
        );
        let token = accounts
            .new_link("ann@example.fi", Language::En, LinkKind::Register, now)
            .await?
            .ok_or("no link")?;
        accounts.use_link(&token, now).await?;
        let later = time(12, 5);
        let token = accounts
            .new_link("ANN@example.fi", Language::En, LinkKind::Login, later)
            .await?
            .ok_or("no login link")?;
        // Registering again just logs in to the same account.
        let user = accounts.use_link(&token, later).await?.ok_or("refused")?;
        assert_eq!(user.email, "ann@example.fi");
        Ok(())
    }

    #[tokio::test]
    async fn links_expire_and_are_not_sent_too_often() -> TestResult {
        let accounts = accounts().await?;
        let token = accounts
            .new_link("a@b.fi", Language::En, LinkKind::Register, time(12, 0))
            .await?
            .ok_or("no link")?;
        assert!(
            accounts
                .new_link("a@b.fi", Language::En, LinkKind::Register, time(12, 0))
                .await?
                .is_none(),
            "a second link at once"
        );
        let second = accounts
            .new_link("a@b.fi", Language::En, LinkKind::Register, time(12, 2))
            .await?
            .ok_or("no second link")?;
        assert!(
            accounts.use_link(&token, time(12, 30)).await?.is_none(),
            "expired"
        );
        assert!(accounts.use_link(&second, time(12, 31)).await?.is_some());

        let failed = accounts
            .new_link("c@d.fi", Language::En, LinkKind::Register, time(13, 0))
            .await?
            .ok_or("no link")?;
        accounts.forget_link(&failed).await?;
        assert!(accounts.use_link(&failed, time(13, 0)).await?.is_none());
        assert!(
            accounts
                .new_link("c@d.fi", Language::En, LinkKind::Register, time(13, 0))
                .await?
                .is_some(),
            "a new link at once after a failed email"
        );
        Ok(())
    }

    async fn new_user(
        accounts: &Accounts,
        email: &str,
    ) -> std::result::Result<User, Box<dyn std::error::Error>> {
        let token = accounts
            .new_link(email, Language::En, LinkKind::Register, time(12, 0))
            .await?
            .ok_or("no link")?;
        Ok(accounts
            .use_link(&token, time(12, 0))
            .await?
            .ok_or("refused")?)
    }

    #[tokio::test]
    async fn sessions_log_in_until_they_end_or_expire() -> TestResult {
        let accounts = accounts().await?;
        let user = new_user(&accounts, "a@b.fi").await?;
        let token = accounts.new_session(user.id, time(12, 0)).await?;
        assert_eq!(
            accounts
                .session_user(&token, time(13, 0))
                .await?
                .map(|user| user.id),
            Some(user.id)
        );
        assert!(accounts.session_user("wrong", time(13, 0)).await?.is_none());
        let expired = time(12, 0) + SESSION_LIFETIME;
        assert!(accounts.session_user(&token, expired).await?.is_none());

        let token = accounts.new_session(user.id, time(12, 0)).await?;
        accounts.end_session(&token).await?;
        assert!(accounts.session_user(&token, time(12, 1)).await?.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn membership_lasts_until_its_end() -> TestResult {
        let accounts = accounts().await?;
        let user = new_user(&accounts, "a@b.fi").await?;
        accounts
            .set_member_until(user.id, Some(time(18, 0)))
            .await?;
        let user = accounts.user_by_email("a@b.fi").await?.ok_or("gone")?;
        assert!(user.is_member(time(17, 59)));
        // A day's grace after the paid time.
        assert!(user.is_member(time(17, 59) + MEMBERSHIP_GRACE));
        assert!(!user.is_member(time(18, 0) + MEMBERSHIP_GRACE));
        Ok(())
    }

    #[tokio::test]
    async fn subscriptions_set_the_membership_until_they_end() -> TestResult {
        let accounts = accounts().await?;
        let user = new_user(&accounts, "a@b.fi").await?;
        accounts
            .record_subscription(user.id, "cus_1", "sub_1", Some(time(18, 0)), time(12, 0))
            .await?;
        let found = accounts
            .user_by_stripe_customer("cus_1")
            .await?
            .ok_or("no customer")?;
        assert_eq!(found.id, user.id);
        assert!(found.is_member(time(17, 0)));

        // An old subscription ending leaves the current one alone.
        accounts
            .record_subscription(user.id, "cus_1", "sub_0", None, time(13, 0))
            .await?;
        assert!(
            accounts
                .user_by_id(user.id)
                .await?
                .ok_or("gone")?
                .is_member(time(17, 0))
        );
        accounts
            .record_subscription(user.id, "cus_1", "sub_1", None, time(14, 0))
            .await?;
        let ended = accounts.user_by_id(user.id).await?.ok_or("gone")?;
        // Ended when Stripe said so, the date kept.
        assert_eq!(ended.member_until.as_deref(), Some("2026-11-24T14:00:00Z"));
        assert!(!ended.is_member(time(14, 0) + MEMBERSHIP_GRACE));
        // The customer is kept, for receipts and joining again.
        assert_eq!(ended.stripe_customer_id.as_deref(), Some("cus_1"));
        Ok(())
    }

    #[tokio::test]
    async fn links_dont_bring_back_a_deleted_account() -> TestResult {
        let accounts = accounts().await?;
        let user = new_user(&accounts, "a@b.fi").await?;
        let now = time(12, 0);
        let login = accounts
            .new_link("a@b.fi", Language::En, LinkKind::Login, now)
            .await?
            .ok_or("no link")?;
        accounts.delete_user(user.id).await?;
        assert!(accounts.use_link(&login, now).await?.is_none());
        assert!(accounts.user_by_email("a@b.fi").await?.is_none());

        // Nor does a login link left after the deletion somehow.
        let user = new_user(&accounts, "c@d.fi").await?;
        let later = now + LINK_INTERVAL;
        let login = accounts
            .new_link("c@d.fi", Language::En, LinkKind::Login, later)
            .await?
            .ok_or("no link")?;
        sqlx::query("DELETE FROM users WHERE id = ?")
            .bind(user.id)
            .execute(&accounts.pool)
            .await?;
        assert!(accounts.use_link(&login, later).await?.is_none());
        assert!(accounts.user_by_email("c@d.fi").await?.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn a_login_while_warning_keeps_the_account_unwarned() -> TestResult {
        let accounts = accounts().await?;
        let user = new_user(&accounts, "a@b.fi").await?;
        let now = time(12, 0) + INACTIVE_AFTER;
        accounts.set_last_seen(user.id, time(12, 0)).await?;
        assert_eq!(accounts.to_warn(now).await?.len(), 1);
        // They come back after the sweep found them.
        accounts.set_last_seen(user.id, now).await?;
        assert!(!accounts.mark_warning_tried(user.id, now).await?);
        accounts.mark_warned(user.id, now).await?;
        // Unused again for the whole time, they are warned, not deleted.
        let later = now + INACTIVE_AFTER;
        assert_eq!(accounts.to_warn(later).await?.len(), 1);
        assert_eq!(accounts.to_delete(later).await?.len(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn expired_links_and_sessions_are_purged() -> TestResult {
        let accounts = accounts().await?;
        let user = new_user(&accounts, "a@b.fi").await?;
        let now = time(12, 0);
        accounts
            .new_link("stranger@b.fi", Language::En, LinkKind::Register, now)
            .await?
            .ok_or("no link")?;
        accounts.new_session(user.id, now).await?;
        accounts.purge_expired(now + LINK_LIFETIME).await?;
        let links: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM login_links")
            .fetch_one(&accounts.pool)
            .await?;
        assert_eq!(links, 0);
        let data = accounts.personal_data(user.id).await?.ok_or("no user")?;
        assert_ne!(data["logged_in_browsers"].as_array().map(Vec::len), Some(0));
        accounts.purge_expired(now + SESSION_LIFETIME).await?;
        let data = accounts.personal_data(user.id).await?.ok_or("no user")?;
        assert_eq!(data["logged_in_browsers"].as_array().map(Vec::len), Some(0));
        Ok(())
    }

    #[tokio::test]
    async fn unused_accounts_go_though_their_warning_cant_be_sent() -> TestResult {
        let accounts = accounts().await?;
        let user = new_user(&accounts, "a@b.fi").await?;
        let now = time(12, 0) + INACTIVE_AFTER;
        accounts.set_last_seen(user.id, time(12, 0)).await?;
        // Tried twice, sent never: the first try counts.
        accounts
            .mark_warning_tried(user.id, now - Duration::days(10))
            .await?;
        accounts.mark_warning_tried(user.id, now).await?;
        assert_eq!(accounts.to_delete(now).await?.len(), 0);
        let later = now - Duration::days(10) + WARNING_AHEAD;
        assert_eq!(accounts.to_delete(later).await?.len(), 1);
        assert!(accounts.is_due(user.id, later).await?);
        assert!(accounts.delete_unused(user.id, later).await?);
        assert!(accounts.user_by_id(user.id).await?.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn an_unused_account_coming_back_isnt_deleted() -> TestResult {
        let accounts = accounts().await?;
        let user = new_user(&accounts, "a@b.fi").await?;
        let now = time(12, 0) + INACTIVE_AFTER + WARNING_AHEAD;
        accounts.set_last_seen(user.id, time(12, 0)).await?;
        accounts
            .mark_warned(user.id, time(12, 0) + INACTIVE_AFTER)
            .await?;
        assert!(accounts.is_due(user.id, now).await?);
        // They log in between the sweep finding the account and deleting it.
        let token = accounts
            .new_link("a@b.fi", Language::En, LinkKind::Login, now)
            .await?
            .ok_or("no link")?;
        accounts.use_link(&token, now).await?.ok_or("refused")?;
        assert!(!accounts.delete_unused(user.id, now).await?);
        assert!(accounts.user_by_id(user.id).await?.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn links_asked_at_the_same_moment_go_out_once() -> TestResult {
        let pool = crate::db::in_memory().await?;
        let now = time(12, 0);
        let mut asks = tokio::task::JoinSet::new();
        for _ in 0..20 {
            let accounts = Accounts::new(pool.clone());
            asks.spawn(async move {
                accounts
                    .new_link("ann@example.fi", Language::En, LinkKind::Register, now)
                    .await
            });
        }
        let mut sent = 0;
        while let Some(token) = asks.join_next().await {
            sent += usize::from(token??.is_some());
        }
        assert_eq!(sent, 1);
        Ok(())
    }

    #[tokio::test]
    async fn deleting_an_account_removes_its_sessions_and_progress() -> TestResult {
        let accounts = accounts().await?;
        let user = new_user(&accounts, "a@b.fi").await?;
        let other = new_user(&accounts, "c@d.fi").await?;
        accounts.complete(user.id, "opening", time(12, 0)).await?;
        accounts.complete(user.id, "opening", time(12, 1)).await?;
        accounts
            .complete(other.id, "preparation", time(12, 0))
            .await?;
        assert_eq!(
            accounts.completed(user.id).await?,
            HashSet::from(["opening".to_string()])
        );
        let session = accounts.new_session(user.id, time(12, 0)).await?;

        accounts.delete_user(user.id).await?;
        assert!(accounts.user_by_email("a@b.fi").await?.is_none());
        assert!(
            accounts
                .session_user(&session, time(12, 1))
                .await?
                .is_none()
        );
        assert!(accounts.completed(user.id).await?.is_empty());
        assert_eq!(accounts.completed(other.id).await?.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn questions_that_come_after_a_lesson_is_passed_are_new_until_answered() -> TestResult {
        let accounts = accounts().await?;
        let user = new_user(&accounts, "a@b.fi").await?;
        let other = new_user(&accounts, "c@d.fi").await?;
        accounts.complete(user.id, "opening", time(12, 0)).await?;
        // The questions there are the first time aren't new to anyone.
        accounts
            .note_questions(&[("opening#a", "opening")], time(13, 0))
            .await?;
        assert!(accounts.new_questions(user.id).await?.is_empty());

        // One that comes later is new to those who passed its lesson before.
        let questions = [
            ("opening#a", "opening"),
            ("opening#b", "opening"),
            ("single-whip#c", "single-whip"),
        ];
        accounts.note_questions(&questions, time(14, 0)).await?;
        accounts.note_questions(&questions, time(16, 0)).await?;
        accounts.complete(other.id, "opening", time(15, 0)).await?;
        assert_eq!(
            accounts.new_questions(user.id).await?,
            HashSet::from(["opening#b".to_string()])
        );
        assert!(accounts.new_questions(other.id).await?.is_empty());

        accounts
            .answer_question(user.id, "opening#b", time(17, 0))
            .await?;
        assert!(accounts.new_questions(user.id).await?.is_empty());
        let data = accounts.personal_data(user.id).await?.ok_or("no data")?;
        assert_eq!(data["new_questions_answered"][0]["question"], "opening#b");

        accounts.delete_user(user.id).await?;
        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM answered_questions")
            .fetch_one(&accounts.pool)
            .await?;
        assert_eq!(left, 0);
        Ok(())
    }

    #[tokio::test]
    async fn development_unpasses_lessons_and_moves_passing_a_day_back() -> TestResult {
        let accounts = accounts().await?;
        let user = new_user(&accounts, "a@b.fi").await?;
        let other = new_user(&accounts, "c@d.fi").await?;
        for slug in ["preparation", "opening", "single-whip"] {
            accounts.complete(user.id, slug, time(12, 0)).await?;
        }
        accounts.complete(other.id, "opening", time(12, 0)).await?;

        accounts
            .uncomplete(user.id, &["opening", "single-whip", "never-passed"])
            .await?;
        assert_eq!(
            accounts.completed(user.id).await?,
            HashSet::from(["preparation".to_string()])
        );
        assert_eq!(accounts.completed(other.id).await?.len(), 1);

        let today = time(4, 0);
        assert_eq!(accounts.completed_since(user.id, today).await?.len(), 1);
        accounts.complete_a_day_earlier(user.id).await?;
        assert!(accounts.completed_since(user.id, today).await?.is_empty());
        assert_eq!(
            accounts
                .completed_since(user.id, today - Duration::days(1))
                .await?
                .len(),
            1
        );
        assert_eq!(accounts.completed_since(other.id, today).await?.len(), 1);
        Ok(())
    }
}
