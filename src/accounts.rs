//! Members' accounts in the site's database (see `db.rs`): logging in by a
//! link sent by email, the sessions of logged in browsers, and the lessons
//! each member has passed.
//!
//! The secrets in login links and cookies are only stored as their SHA-256,
//! so the database alone doesn't let anyone log in.

use jiff::{SignedDuration, Timestamp};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqlitePool};
use std::collections::HashSet;
use std::fmt::Write;

use crate::Language;

/// How long an emailed link works.
pub const LINK_LIFETIME: SignedDuration = SignedDuration::from_mins(30);
/// Links at most this often to one address, so the forms can't be used to
/// flood someone's inbox.
const LINK_INTERVAL: SignedDuration = SignedDuration::from_mins(1);
/// Links of a kind at most this many a day to one address: apart, so that
/// nobody can use up someone's links to log in by registering their address.
const LINKS_PER_ADDRESS_PER_DAY: i64 = 5;
/// Links to log in at most this many an hour in all, so that a script can't
/// use up the email service's quota, after which nobody would get a link.
/// Far more than people log in.
const LOGIN_LINKS_PER_HOUR: i64 = 50;
/// Links to register at most this many an hour and a day in all, not counting
/// those already used. They go to any address typed in, so bots use the form
/// to email strangers (some 70 a day in December 2026, through Tor, each
/// address of theirs sending only a few), who don't use the links.
const REGISTER_LINKS_PER_HOUR: i64 = 10;
const REGISTER_LINKS_PER_DAY: i64 = 20;
/// Links to register at most this many a day, the used ones too: a bot can
/// use links sent to addresses of its own.
const REGISTER_LINKS_PER_DAY_WITH_USED: i64 = 100;
/// Links to register not used at most this many a day from one network, so
/// that one sender can't use up everyone's.
const REGISTER_LINKS_PER_NETWORK_PER_DAY: i64 = 5;
/// How long a browser stays logged in.
pub const SESSION_LIFETIME: SignedDuration = days(30);
/// An account nobody has used for this long is deleted, unless it owns a
/// course: no need to keep the data any longer (the privacy notice says so).
pub const INACTIVE_AFTER: SignedDuration = days(730);
/// The warning email goes this long before.
pub const WARNING_AHEAD: SignedDuration = days(30);
/// Those who have asked for reminders get one when they've been away this
/// long,
pub const FIRST_REMINDER_AFTER: SignedDuration = days(7);
/// and a second and last one when this long.
pub const SECOND_REMINDER_AFTER: SignedDuration = days(30);
/// The second never comes sooner than this after the first, however late
/// that was.
const REMINDERS_APART: SignedDuration = days(20);
/// When the site was last used is written at most this often, not on every
/// page.
const SEEN_EVERY: SignedDuration = days(1);

/// `count` days of 24 hours.
#[must_use]
pub const fn days(count: i64) -> SignedDuration {
    SignedDuration::from_hours(24 * count)
}

pub type Result<T> = std::result::Result<T, sqlx::Error>;

/// A time as stored: UTC to the second, as text that sorts by time.
#[must_use]
pub fn timestamp(time: Timestamp) -> String {
    time.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()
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
    /// The Stripe customer of their payments, if they have bought a course.
    pub stripe_customer_id: Option<String>,
    /// Whether they have asked to be reminded of the next lesson by email.
    pub reminders: bool,
}

/// A reminder to send.
#[derive(Debug, Clone, PartialEq)]
pub struct Reminder {
    pub user: User,
    /// The secret in its link to turn the reminders off.
    pub token: String,
    /// How many went before it since the last visit.
    sent: i64,
}

fn reminder_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<Reminder> {
    Ok(Reminder {
        user: user_from_row(row)?,
        token: row.try_get("reminder_token")?,
        sent: row.try_get("reminders_sent")?,
    })
}

fn user_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<User> {
    let language: String = row.try_get("language")?;
    Ok(User {
        id: row.try_get("id")?,
        email: row.try_get("email")?,
        language: Language::from_code(&language).unwrap_or(Language::En),
        stripe_customer_id: row.try_get("stripe_customer_id")?,
        reminders: row
            .try_get::<Option<String>, _>("reminders_since")?
            .is_some(),
    })
}

/// The conditions of an unused account to delete, see `Accounts::to_delete`,
/// its times bound by `Accounts::bind_due`. A macro, as queries are literal.
macro_rules! due {
    () => {
        "last_seen_at < ?
         AND (inactivity_warned_at <= ?
             OR (inactivity_warned_at IS NULL AND inactivity_warning_tried_at <= ?))
         AND NOT EXISTS (SELECT 1 FROM purchases
             WHERE purchases.user_id = users.id AND refunded_at IS NULL)"
    };
}

/// A course bought, or given by hand.
#[derive(Debug, Clone, PartialEq)]
pub struct Purchase {
    /// The slug of the form set.
    pub set: String,
    /// When, as stored.
    pub purchased_at: String,
    /// The price paid in the currency's smallest unit, and the currency
    /// (lowercase, as Stripe gives it); None for one given by hand.
    pub paid: Option<(i64, String)>,
    /// When it was refunded, as stored; a refunded course isn't owned.
    pub refunded_at: Option<String>,
}

/// A paid checkout, as [`Accounts::record_purchase`] records it.
pub struct Payment<'a> {
    pub session: &'a str,
    /// Stripe's payment intent, by which a refund is found.
    pub intent: Option<&'a str>,
    pub amount: i64,
    pub currency: &'a str,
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

    /// The most links of this kind sent in all.
    #[must_use]
    pub fn limits(self) -> Limits {
        match self {
            Self::Login => Limits {
                hour: LOGIN_LINKS_PER_HOUR,
                day: 24 * LOGIN_LINKS_PER_HOUR,
                day_with_used: 24 * LOGIN_LINKS_PER_HOUR,
            },
            Self::Register => Limits {
                hour: REGISTER_LINKS_PER_HOUR,
                day: REGISTER_LINKS_PER_DAY,
                day_with_used: REGISTER_LINKS_PER_DAY_WITH_USED,
            },
        }
    }
}

/// The most links sent in all: not used yet in an hour and in a day, and
/// the used ones too in a day.
pub struct Limits {
    pub hour: i64,
    pub day: i64,
    pub day_with_used: i64,
}

/// Why no link goes out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Refused {
    /// Nothing more to this address now: a login without an account, or a
    /// link was sent to it moments ago or too many today.
    Address,
    /// Too many from the same network today.
    Network,
    /// As many in all as [`LinkKind::limits`] lets.
    Limit,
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

    /// A new link for `email`, as the secret to put in it, or why no email
    /// should go out. For a login the page says the same either way, so it
    /// doesn't tell who has an account. `network` is where a form to
    /// register came from, if known, see `FormGuard::network`.
    pub async fn new_link(
        &self,
        email: &str,
        language: Language,
        kind: LinkKind,
        network: Option<&str>,
        now: Timestamp,
    ) -> Result<std::result::Result<String, Refused>> {
        if kind == LinkKind::Login && self.user_by_email(email).await?.is_none() {
            return Ok(Err(Refused::Address));
        }
        // Locked for writing from the start, so that of requests at the same
        // moment each counts the links of those before it.
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let recent: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM login_links WHERE email = ? AND created_at > ?)",
        )
        .bind(email)
        .bind(timestamp(now - LINK_INTERVAL))
        .fetch_one(&mut *transaction)
        .await?;
        let address = hash(&email.to_lowercase());
        let (to_address, from_network, last_hour, last_day, with_used): (i64, i64, i64, i64, i64) =
            sqlx::query_as(
                "SELECT count(CASE WHEN email_hash = ? THEN 1 END),
                     count(CASE WHEN network = ? AND NOT used THEN 1 END),
                     count(CASE WHEN sent_at > ? AND NOT used THEN 1 END),
                     count(CASE WHEN NOT used THEN 1 END),
                     count(*)
                 FROM link_sends WHERE kind = ? AND sent_at > ?",
            )
            .bind(&address)
            .bind(network)
            .bind(timestamp(now - SignedDuration::from_hours(1)))
            .bind(kind.code())
            .bind(timestamp(now - days(1)))
            .fetch_one(&mut *transaction)
            .await?;
        let limits = kind.limits();
        if recent || to_address >= LINKS_PER_ADDRESS_PER_DAY {
            return Ok(Err(Refused::Address));
        }
        if from_network >= REGISTER_LINKS_PER_NETWORK_PER_DAY {
            return Ok(Err(Refused::Network));
        }
        if last_hour >= limits.hour || last_day >= limits.day || with_used >= limits.day_with_used {
            return Ok(Err(Refused::Limit));
        }
        let token = new_token()?;
        sqlx::query(
            "INSERT INTO login_links (token_hash, email, language, created_at, expires_at, kind)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(hash(&token))
        .bind(email)
        .bind(language.code())
        .bind(timestamp(now))
        .bind(timestamp(now + LINK_LIFETIME))
        .bind(kind.code())
        .execute(&mut *transaction)
        .await?;
        sqlx::query(
            "INSERT INTO link_sends (email_hash, sent_at, kind, token_hash, network)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(&address)
        .bind(timestamp(now))
        .bind(kind.code())
        .bind(hash(&token))
        .bind(network)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(Ok(token))
    }

    /// Forgets a link whose email could not be sent, so another can be asked
    /// for at once, and it doesn't count in the limits.
    pub async fn forget_link(&self, token: &str) -> Result<()> {
        let token = hash(token);
        let mut transaction = self.pool.begin().await?;
        sqlx::query("DELETE FROM login_links WHERE token_hash = ?")
            .bind(&token)
            .execute(&mut *transaction)
            .await?;
        sqlx::query("DELETE FROM link_sends WHERE token_hash = ?")
            .bind(&token)
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await
    }

    /// Uses up the link with `token`, a registration link making the account
    /// if there is none. None if the link is unknown, used or expired, or a
    /// login link to an account since deleted.
    pub async fn use_link(&self, token: &str, now: Timestamp) -> Result<Option<User>> {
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
        sqlx::query("UPDATE link_sends SET used = 1 WHERE token_hash = ?")
            .bind(hash(token))
            .execute(&mut *transaction)
            .await?;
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
             inactivity_warning_tried_at = NULL, reminders_sent = 0 WHERE email = ?",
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
    pub async fn new_session(&self, user_id: i64, now: Timestamp) -> Result<String> {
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
    /// site counts as being seen, lifts a warning that the account is to be
    /// deleted, and starts the count of reminders again.
    pub async fn session_user(&self, token: &str, now: Timestamp) -> Result<Option<User>> {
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
                 inactivity_warning_tried_at = NULL, reminders_sent = 0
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

    /// Has the emails of `user_id` written in `language` from now on.
    pub async fn set_language(&self, user_id: i64, language: Language) -> Result<()> {
        sqlx::query("UPDATE users SET language = ? WHERE id = ?")
            .bind(language.code())
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Turns the reminders of `user_id` on or off.
    pub async fn set_reminders(&self, user_id: i64, on: bool, now: Timestamp) -> Result<()> {
        if on {
            sqlx::query(
                "UPDATE users SET reminders_since = COALESCE(reminders_since, ?),
                 reminder_token = COALESCE(reminder_token, ?) WHERE id = ?",
            )
            .bind(timestamp(now))
            .bind(new_token()?)
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        } else {
            sqlx::query("UPDATE users SET reminders_since = NULL WHERE id = ?")
                .bind(user_id)
                .execute(&self.pool)
                .await?;
        }
        Ok(())
    }

    /// Whether the reminders with the secret `token` are on; None if it's
    /// nobody's.
    pub async fn reminders_by_token(&self, token: &str) -> Result<Option<bool>> {
        sqlx::query_scalar("SELECT reminders_since IS NOT NULL FROM users WHERE reminder_token = ?")
            .bind(token)
            .fetch_optional(&self.pool)
            .await
    }

    /// Turns off the reminders with the secret `token`. Whether it was
    /// anyone's.
    pub async fn reminders_off_by_token(&self, token: &str) -> Result<bool> {
        let found = sqlx::query("UPDATE users SET reminders_since = NULL WHERE reminder_token = ?")
            .bind(token)
            .execute(&self.pool)
            .await?;
        Ok(found.rows_affected() > 0)
    }

    /// The reminders due at `now`: on, and their users away for
    /// [`FIRST_REMINDER_AFTER`], or after the first one, for
    /// [`SECOND_REMINDER_AFTER`]. No more than those two until they're back.
    pub async fn to_remind(&self, now: Timestamp) -> Result<Vec<Reminder>> {
        sqlx::query(
            "SELECT * FROM users WHERE reminders_since IS NOT NULL
             AND ((reminders_sent = 0 AND last_seen_at < ?)
                 OR (reminders_sent = 1 AND last_seen_at < ? AND reminded_at < ?))
             ORDER BY id",
        )
        .bind(timestamp(now - FIRST_REMINDER_AFTER))
        .bind(timestamp(now - SECOND_REMINDER_AFTER))
        .bind(timestamp(now - REMINDERS_APART))
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(reminder_from_row)
        .collect()
    }

    /// The reminder of `user_id`, due or not, if they are on.
    pub async fn reminder_of(&self, user_id: i64) -> Result<Option<Reminder>> {
        sqlx::query("SELECT * FROM users WHERE id = ? AND reminders_since IS NOT NULL")
            .bind(user_id)
            .fetch_optional(&self.pool)
            .await?
            .as_ref()
            .map(reminder_from_row)
            .transpose()
    }

    /// Notes `reminder` sent, unless its user has come back or turned them
    /// off since it was found due. Whether it was noted, and is to be sent.
    pub async fn mark_reminded(&self, reminder: &Reminder, now: Timestamp) -> Result<bool> {
        let marked = sqlx::query(
            "UPDATE users SET reminders_sent = reminders_sent + 1, reminded_at = ?
             WHERE id = ? AND reminders_since IS NOT NULL AND reminders_sent = ?
             AND last_seen_at < ?",
        )
        .bind(timestamp(now))
        .bind(reminder.user.id)
        .bind(reminder.sent)
        .bind(timestamp(now - FIRST_REMINDER_AFTER))
        .execute(&self.pool)
        .await?;
        Ok(marked.rows_affected() > 0)
    }

    /// The accounts to warn now that they'll be deleted: unused for nearly
    /// [`INACTIVE_AFTER`], not warned yet, and without a course: the
    /// courses are bought for good.
    pub async fn to_warn(&self, now: Timestamp) -> Result<Vec<User>> {
        sqlx::query(
            "SELECT * FROM users WHERE last_seen_at < ? AND inactivity_warned_at IS NULL
             AND NOT EXISTS (SELECT 1 FROM purchases
                 WHERE purchases.user_id = users.id AND refunded_at IS NULL)",
        )
        .bind(timestamp(now - INACTIVE_AFTER + WARNING_AHEAD))
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(user_from_row)
        .collect()
    }

    /// Notes that the warning was tried, the first time only, if the
    /// account is still unused as in `to_warn`. Whether it is: one used
    /// since it was found isn't warned.
    pub async fn mark_warning_tried(&self, user_id: i64, now: Timestamp) -> Result<bool> {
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
    pub async fn mark_warned(&self, user_id: i64, now: Timestamp) -> Result<()> {
        sqlx::query("UPDATE users SET inactivity_warned_at = ? WHERE id = ? AND last_seen_at < ?")
            .bind(timestamp(now))
            .bind(user_id)
            .bind(timestamp(now - INACTIVE_AFTER + WARNING_AHEAD))
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Deletes the login links and sessions that have expired, and the
    /// record of links sent a day ago, as the privacy notice promises.
    pub async fn purge_expired(&self, now: Timestamp) -> Result<()> {
        sqlx::query("DELETE FROM login_links WHERE expires_at <= ?")
            .bind(timestamp(now))
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM link_sends WHERE sent_at <= ?")
            .bind(timestamp(now - days(1)))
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
    /// long ago, and without a course.
    pub async fn to_delete(&self, now: Timestamp) -> Result<Vec<User>> {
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
    pub async fn is_due(&self, user_id: i64, now: Timestamp) -> Result<bool> {
        let query = sqlx::query(concat!("SELECT * FROM users WHERE id = ? AND ", due!()));
        let found = Self::bind_due(query.bind(user_id), now)
            .fetch_optional(&self.pool)
            .await?;
        Ok(found.is_some())
    }

    /// Deletes the unused account as `delete_user` does, if it is still to
    /// be deleted, checked in the same statement, so that a login a moment
    /// before keeps it. Whether it was deleted.
    pub async fn delete_unused(&self, user_id: i64, now: Timestamp) -> Result<bool> {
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
        now: Timestamp,
    ) -> sqlx::query::Query<'_, sqlx::Sqlite, sqlx::sqlite::SqliteArguments> {
        query
            .bind(timestamp(now - INACTIVE_AFTER))
            .bind(timestamp(now - WARNING_AHEAD))
            .bind(timestamp(now - WARNING_AHEAD))
    }

    /// For tests: as if `user_id` was last seen at `time`.
    #[cfg(test)]
    pub async fn set_last_seen(&self, user_id: i64, time: Timestamp) -> Result<()> {
        sqlx::query("UPDATE users SET last_seen_at = ? WHERE id = ?")
            .bind(timestamp(time))
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// When the user's other live sessions, besides the one of `token`,
    /// were started, oldest first: the browsers they are also logged in on.
    pub async fn other_sessions(
        &self,
        user_id: i64,
        token: &str,
        now: Timestamp,
    ) -> Result<Vec<String>> {
        sqlx::query_scalar(
            "SELECT created_at FROM sessions
             WHERE user_id = ? AND token_hash <> ? AND expires_at > ?
             ORDER BY created_at",
        )
        .bind(user_id)
        .bind(hash(token))
        .bind(timestamp(now))
        .fetch_all(&self.pool)
        .await
    }

    /// Logs the user out everywhere but in the browser of `token`, returning
    /// how many sessions ended.
    pub async fn end_other_sessions(&self, user_id: i64, token: &str) -> Result<u64> {
        Ok(
            sqlx::query("DELETE FROM sessions WHERE user_id = ? AND token_hash <> ?")
                .bind(user_id)
                .bind(hash(token))
                .execute(&self.pool)
                .await?
                .rows_affected(),
        )
    }

    pub async fn end_session(&self, token: &str) -> Result<()> {
        sqlx::query("DELETE FROM sessions WHERE token_hash = ?")
            .bind(hash(token))
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Deletes the account, with its sessions, progress and courses, and the links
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
        sqlx::query("UPDATE users SET stripe_customer_id = NULL WHERE id = ?")
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Everything stored about `user_id`, for them to download (their right
    /// of access and to data portability): the account, the courses
    /// bought, the lessons passed and the browsers logged in. None if there's no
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
        let watched: Vec<(String, String)> = sqlx::query_as(
            "SELECT lesson, watched_at FROM watched_videos WHERE user_id = ?
             ORDER BY watched_at, lesson",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        let purchases = self.purchases(user_id).await?;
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
                "reminders_on_since": user.try_get::<Option<String>, _>("reminders_since")?,
                "last_reminder": user.try_get::<Option<String>, _>("reminded_at")?,
                "reminders_since_last_visit": user.try_get::<i64, _>("reminders_sent")?,
            },
            "stripe_customer": user.try_get::<Option<String>, _>("stripe_customer_id")?,
            "courses": purchases
                .into_iter()
                .map(|purchase| serde_json::json!({
                    "course": purchase.set,
                    "bought": purchase.purchased_at,
                    "amount": purchase.paid.as_ref().map(|(amount, _)| amount),
                    "currency": purchase.paid.as_ref().map(|(_, currency)| currency),
                    "refunded": purchase.refunded_at,
                }))
                .collect::<Vec<_>>(),
            "lessons_passed": lessons
                .into_iter()
                .map(|(lesson, passed)| serde_json::json!({ "lesson": lesson, "passed": passed }))
                .collect::<Vec<_>>(),
            "videos_watched": watched
                .into_iter()
                .map(|(lesson, watched)| serde_json::json!({ "lesson": lesson, "watched": watched }))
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

    /// Records a paid checkout of the course `set` for `user_id`, once: one
    /// recorded already, by both the return from the checkout and Stripe's
    /// webhook, isn't recorded again. Whether it was new.
    pub async fn record_purchase(
        &self,
        user_id: i64,
        set: &str,
        payment: &Payment<'_>,
        now: Timestamp,
    ) -> Result<bool> {
        let inserted = sqlx::query(
            "INSERT INTO purchases (user_id, set_slug, stripe_session_id, stripe_payment_intent,
             amount, currency, purchased_at) VALUES (?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (stripe_session_id) DO NOTHING",
        )
        .bind(user_id)
        .bind(set)
        .bind(payment.session)
        .bind(payment.intent)
        .bind(payment.amount)
        .bind(payment.currency)
        .bind(timestamp(now))
        .execute(&self.pool)
        .await?;
        Ok(inserted.rows_affected() > 0)
    }

    /// For tests: gives `user_id` the course `set` without a payment, unless
    /// they own it, the same as an `INSERT` by hand.
    #[cfg(test)]
    pub async fn give_course(&self, user_id: i64, set: &str, now: Timestamp) -> Result<()> {
        if !self.courses(user_id).await?.contains(set) {
            sqlx::query("INSERT INTO purchases (user_id, set_slug, purchased_at) VALUES (?, ?, ?)")
                .bind(user_id)
                .bind(set)
                .bind(timestamp(now))
                .execute(&self.pool)
                .await?;
        }
        Ok(())
    }

    /// For tests: takes the course `set` from `user_id`, every purchase of it.
    #[cfg(test)]
    pub async fn take_course(&self, user_id: i64, set: &str) -> Result<()> {
        sqlx::query("DELETE FROM purchases WHERE user_id = ? AND set_slug = ?")
            .bind(user_id)
            .bind(set)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Marks the purchases paid by `payment_intent` refunded, so their
    /// course isn't owned any more. The users and courses refunded now.
    pub async fn refund(&self, payment_intent: &str, now: Timestamp) -> Result<Vec<(i64, String)>> {
        sqlx::query_as(
            "UPDATE purchases SET refunded_at = ?
             WHERE stripe_payment_intent = ? AND refunded_at IS NULL
             RETURNING user_id, set_slug",
        )
        .bind(timestamp(now))
        .bind(payment_intent)
        .fetch_all(&self.pool)
        .await
    }

    /// For tests: gives `user_id` the courses of the forms in
    /// `tests/lessons`, as a buyer of them all.
    #[cfg(test)]
    pub async fn give_courses(&self, user_id: i64) -> Result<()> {
        for set in ["slow-set", "fast-set"] {
            self.give_course(user_id, set, Timestamp::now()).await?;
        }
        Ok(())
    }

    /// The slugs of the courses `user_id` owns: bought and not refunded.
    pub async fn courses(&self, user_id: i64) -> Result<HashSet<String>> {
        let slugs: Vec<String> = sqlx::query_scalar(
            "SELECT set_slug FROM purchases WHERE user_id = ? AND refunded_at IS NULL",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(slugs.into_iter().collect())
    }

    /// The courses `user_id` has bought, refunded ones too, oldest first.
    pub async fn purchases(&self, user_id: i64) -> Result<Vec<Purchase>> {
        sqlx::query(
            "SELECT set_slug, purchased_at, amount, currency, refunded_at FROM purchases
             WHERE user_id = ? ORDER BY purchased_at, id",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?
        .iter()
        .map(|row| {
            let amount: Option<i64> = row.try_get("amount")?;
            let currency: Option<String> = row.try_get("currency")?;
            Ok(Purchase {
                set: row.try_get("set_slug")?,
                purchased_at: row.try_get("purchased_at")?,
                paid: amount.zip(currency),
                refunded_at: row.try_get("refunded_at")?,
            })
        })
        .collect()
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
    pub async fn completed_since(&self, user_id: i64, since: Timestamp) -> Result<HashSet<String>> {
        let slugs: Vec<String> = sqlx::query_scalar(
            "SELECT slug FROM completed_lessons WHERE user_id = ? AND completed_at >= ?",
        )
        .bind(user_id)
        .bind(timestamp(since))
        .fetch_all(&self.pool)
        .await?;
        Ok(slugs.into_iter().collect())
    }

    pub async fn complete(&self, user_id: i64, slug: &str, now: Timestamp) -> Result<()> {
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
    pub async fn note_questions(&self, questions: &[(&str, &str)], now: Timestamp) -> Result<()> {
        let mut transaction = self.pool.begin().await?;
        let known: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM known_questions")
            .fetch_one(&mut *transaction)
            .await?;
        let added_at = if known == 0 {
            timestamp(Timestamp::UNIX_EPOCH)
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
        now: Timestamp,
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

    /// Records that `user_id` watched the video of the lesson `lesson` to
    /// the end, the first time only.
    pub async fn watch(&self, user_id: i64, lesson: &str, now: Timestamp) -> Result<()> {
        sqlx::query(
            "INSERT INTO watched_videos (user_id, lesson, watched_at) VALUES (?, ?, ?)
             ON CONFLICT DO NOTHING",
        )
        .bind(user_id)
        .bind(lesson)
        .bind(timestamp(now))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Whether `user_id` has watched the video of the lesson `lesson` to the end.
    pub async fn watched(&self, user_id: i64, lesson: &str) -> Result<bool> {
        let found: Option<i64> =
            sqlx::query_scalar("SELECT 1 FROM watched_videos WHERE user_id = ? AND lesson = ?")
                .bind(user_id)
                .bind(lesson)
                .fetch_optional(&self.pool)
                .await?;
        Ok(found.is_some())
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

    /// Development: `slug` passed by `at` at the latest, an earlier time
    /// kept; one passed later, today say, moved back to `at`, so that a
    /// pause after it no longer holds back the next lesson.
    pub async fn complete_by(&self, user_id: i64, slug: &str, at: Timestamp) -> Result<()> {
        sqlx::query(
            "INSERT INTO completed_lessons (user_id, slug, completed_at) VALUES (?, ?, ?)
             ON CONFLICT (user_id, slug) DO UPDATE SET completed_at = excluded.completed_at
             WHERE completed_lessons.completed_at > excluded.completed_at",
        )
        .bind(user_id)
        .bind(slug)
        .bind(timestamp(at))
        .execute(&self.pool)
        .await?;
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

    type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

    fn time(hour: u32, minute: u32) -> Timestamp {
        format!("2026-11-24T{hour:02}:{minute:02}:00Z")
            .parse()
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
            .new_link(
                "Ann@Example.fi",
                Language::Fi,
                LinkKind::Register,
                None,
                now,
            )
            .await?
            .map_err(|_| "no link")?;
        assert_eq!(token.len(), 64);
        assert!(accounts.user_by_email("ann@example.fi").await?.is_none());

        let user = accounts
            .use_link(&token, now)
            .await?
            .ok_or("link refused")?;
        assert_eq!(user.email, "Ann@Example.fi");
        assert_eq!(user.language, Language::Fi);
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
                .new_link("ann@example.fi", Language::En, LinkKind::Login, None, now)
                .await?
                .is_err()
        );
        let token = accounts
            .new_link(
                "ann@example.fi",
                Language::En,
                LinkKind::Register,
                None,
                now,
            )
            .await?
            .map_err(|_| "no link")?;
        accounts.use_link(&token, now).await?;
        let later = time(12, 5);
        let token = accounts
            .new_link("ANN@example.fi", Language::En, LinkKind::Login, None, later)
            .await?
            .map_err(|_| "no login link")?;
        // Registering again just logs in to the same account.
        let user = accounts.use_link(&token, later).await?.ok_or("refused")?;
        assert_eq!(user.email, "ann@example.fi");
        Ok(())
    }

    #[tokio::test]
    async fn links_expire_and_are_not_sent_too_often() -> TestResult {
        let accounts = accounts().await?;
        let token = accounts
            .new_link(
                "a@b.fi",
                Language::En,
                LinkKind::Register,
                None,
                time(12, 0),
            )
            .await?
            .map_err(|_| "no link")?;
        assert!(
            accounts
                .new_link(
                    "a@b.fi",
                    Language::En,
                    LinkKind::Register,
                    None,
                    time(12, 0)
                )
                .await?
                .is_err(),
            "a second link at once"
        );
        let second = accounts
            .new_link(
                "a@b.fi",
                Language::En,
                LinkKind::Register,
                None,
                time(12, 2),
            )
            .await?
            .map_err(|_| "no second link")?;
        assert!(
            accounts.use_link(&token, time(12, 30)).await?.is_none(),
            "expired"
        );
        assert!(accounts.use_link(&second, time(12, 31)).await?.is_some());

        let failed = accounts
            .new_link(
                "c@d.fi",
                Language::En,
                LinkKind::Register,
                None,
                time(13, 0),
            )
            .await?
            .map_err(|_| "no link")?;
        accounts.forget_link(&failed).await?;
        assert!(accounts.use_link(&failed, time(13, 0)).await?.is_none());
        assert!(
            accounts
                .new_link(
                    "c@d.fi",
                    Language::En,
                    LinkKind::Register,
                    None,
                    time(13, 0)
                )
                .await?
                .is_ok(),
            "a new link at once after a failed email"
        );
        Ok(())
    }

    #[tokio::test]
    async fn links_to_one_address_are_limited_by_the_day() -> TestResult {
        let accounts = accounts().await?;
        let link = |minute| {
            accounts.new_link(
                "a@b.fi",
                Language::En,
                LinkKind::Register,
                None,
                time(12, minute),
            )
        };
        for minute in 0..5 {
            assert!(link(minute * 2).await?.is_ok(), "link {minute}");
        }
        assert!(link(20).await?.is_err(), "a sixth the same day");
        // In other case it's the same address.
        assert!(
            accounts
                .new_link(
                    "A@B.fi",
                    Language::En,
                    LinkKind::Register,
                    None,
                    time(12, 30)
                )
                .await?
                .is_err()
        );
        // Others still get theirs.
        assert!(
            accounts
                .new_link(
                    "c@d.fi",
                    Language::En,
                    LinkKind::Register,
                    None,
                    time(12, 30)
                )
                .await?
                .is_ok()
        );
        // A day after the first, one more goes.
        let next_day = time(12, 1) + days(1);
        assert!(
            accounts
                .new_link("a@b.fi", Language::En, LinkKind::Register, None, next_day)
                .await?
                .is_ok()
        );
        // The record is kept only a day.
        accounts.purge_expired(next_day + days(1)).await?;
        let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM link_sends")
            .fetch_one(&accounts.pool)
            .await?;
        assert_eq!(kept, 0);
        Ok(())
    }

    /// Registers `count` new addresses at `at`, all of which get a link.
    async fn registrations(accounts: &Accounts, count: i64, at: Timestamp) -> TestResult {
        for n in 0..count {
            let email = format!("person{n}.{}@example.fi", at.as_second());
            let link = accounts.new_link(&email, Language::En, LinkKind::Register, None, at);
            assert!(link.await?.is_ok(), "{email}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn links_to_register_are_limited_by_the_hour_and_the_day() -> TestResult {
        let accounts = accounts().await?;
        let late = |at| accounts.new_link("late@b.fi", Language::En, LinkKind::Register, None, at);
        // The member's own is used: it doesn't count.
        new_user(&accounts, "member@b.fi").await?;

        registrations(&accounts, REGISTER_LINKS_PER_HOUR, time(12, 0)).await?;
        assert_eq!(late(time(12, 30)).await?, Err(Refused::Limit), "the hour's");
        // Someone just sent a link isn't told that none was.
        let again = format!("person0.{}@example.fi", time(12, 0).as_second());
        assert_eq!(
            accounts
                .new_link(&again, Language::En, LinkKind::Register, None, time(12, 0))
                .await?,
            Err(Refused::Address)
        );
        // Members still log in.
        assert!(
            accounts
                .new_link(
                    "member@b.fi",
                    Language::En,
                    LinkKind::Login,
                    None,
                    time(12, 30)
                )
                .await?
                .is_ok()
        );

        // An hour later links go again, until the day's limit.
        let rest = REGISTER_LINKS_PER_DAY - REGISTER_LINKS_PER_HOUR;
        registrations(&accounts, rest, time(13, 1)).await?;
        assert_eq!(late(time(15, 0)).await?, Err(Refused::Limit), "the day's");
        assert!(late(time(12, 1) + days(1)).await?.is_ok());
        Ok(())
    }

    #[tokio::test]
    async fn used_and_failed_links_leave_room_for_others() -> TestResult {
        let accounts = accounts().await?;
        for n in 0..REGISTER_LINKS_PER_DAY_WITH_USED {
            let token = accounts
                .new_link(
                    &format!("person{n}@b.fi"),
                    Language::En,
                    LinkKind::Register,
                    Some("class"),
                    time(12, 0),
                )
                .await?
                .map_err(|refused| format!("{n}: {refused:?}"))?;
            // Each other one fails to go, and is asked again.
            if n % 2 == 0 {
                accounts.forget_link(&token).await?;
                let token = accounts
                    .new_link(
                        &format!("person{n}@b.fi"),
                        Language::En,
                        LinkKind::Register,
                        Some("class"),
                        time(12, 0),
                    )
                    .await?
                    .map_err(|refused| format!("{n} again: {refused:?}"))?;
                accounts.use_link(&token, time(12, 1)).await?;
            } else {
                accounts.use_link(&token, time(12, 1)).await?;
            }
        }
        // Even used, there's a limit.
        assert_eq!(
            accounts
                .new_link(
                    "late@b.fi",
                    Language::En,
                    LinkKind::Register,
                    None,
                    time(12, 2)
                )
                .await?,
            Err(Refused::Limit)
        );
        Ok(())
    }

    #[tokio::test]
    async fn one_network_cant_use_up_the_links_to_register() -> TestResult {
        let accounts = accounts().await?;
        let ask = async |n: i64, network: Option<&str>| {
            let email = format!("person{n}@b.fi");
            accounts
                .new_link(
                    &email,
                    Language::En,
                    LinkKind::Register,
                    network,
                    time(12, 0),
                )
                .await
        };
        for n in 0..REGISTER_LINKS_PER_NETWORK_PER_DAY {
            assert!(ask(n, Some("one")).await?.is_ok(), "{n}");
        }
        assert_eq!(ask(10, Some("one")).await?, Err(Refused::Network));
        assert!(ask(10, Some("other")).await?.is_ok());
        assert!(ask(11, None).await?.is_ok(), "an unknown network");
        Ok(())
    }

    #[tokio::test]
    async fn registering_an_address_doesnt_use_up_its_logins() -> TestResult {
        let accounts = accounts().await?;
        new_user(&accounts, "a@b.fi").await?;
        let ask =
            |kind, minute| accounts.new_link("a@b.fi", Language::En, kind, None, time(13, minute));
        // The first was the member's own.
        for minute in [0, 2, 4, 6] {
            assert!(ask(LinkKind::Register, minute).await?.is_ok(), "{minute}");
        }
        assert_eq!(ask(LinkKind::Register, 20).await?, Err(Refused::Address));
        assert!(ask(LinkKind::Login, 20).await?.is_ok());
        Ok(())
    }

    #[tokio::test]
    async fn links_to_log_in_are_limited_by_the_hour() -> TestResult {
        let accounts = accounts().await?;
        new_user(&accounts, "a@b.fi").await?;
        sqlx::query(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?)
             INSERT INTO link_sends (email_hash, sent_at, kind) SELECT i, ?, 'login' FROM n",
        )
        .bind(LOGIN_LINKS_PER_HOUR)
        .bind(timestamp(time(12, 0)))
        .execute(&accounts.pool)
        .await?;
        let ask = |at| accounts.new_link("a@b.fi", Language::En, LinkKind::Login, None, at);
        assert_eq!(ask(time(12, 30)).await?, Err(Refused::Limit));
        assert!(ask(time(13, 1)).await?.is_ok());
        Ok(())
    }

    #[tokio::test]
    async fn registrations_at_the_same_moment_stay_within_the_limit() -> TestResult {
        // A file, so that there are several connections as on the server
        let path = std::env::temp_dir().join(format!("links-{}.db", new_token()?));
        let pool = crate::db::open(&format!("sqlite://{}", path.display())).await?;
        let mut asks = tokio::task::JoinSet::new();
        for n in 0..50 {
            let accounts = Accounts::new(pool.clone());
            asks.spawn(async move {
                let email = format!("person{n}@b.fi");
                accounts
                    .new_link(&email, Language::En, LinkKind::Register, None, time(12, 0))
                    .await
            });
        }
        let mut sent = 0;
        while let Some(link) = asks.join_next().await {
            sent += i64::from(link??.is_ok());
        }
        pool.close().await;
        for end in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{end}", path.display()));
        }
        assert_eq!(sent, REGISTER_LINKS_PER_HOUR);
        Ok(())
    }

    async fn new_user(
        accounts: &Accounts,
        email: &str,
    ) -> std::result::Result<User, Box<dyn std::error::Error>> {
        let token = accounts
            .new_link(email, Language::En, LinkKind::Register, None, time(12, 0))
            .await?
            .map_err(|_| "no link")?;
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
    async fn links_dont_bring_back_a_deleted_account() -> TestResult {
        let accounts = accounts().await?;
        let user = new_user(&accounts, "a@b.fi").await?;
        let now = time(12, 0);
        let login = accounts
            .new_link("a@b.fi", Language::En, LinkKind::Login, None, now)
            .await?
            .map_err(|_| "no link")?;
        accounts.delete_user(user.id).await?;
        assert!(accounts.use_link(&login, now).await?.is_none());
        assert!(accounts.user_by_email("a@b.fi").await?.is_none());

        // Nor does a login link left after the deletion somehow.
        let user = new_user(&accounts, "c@d.fi").await?;
        let later = now + LINK_INTERVAL;
        let login = accounts
            .new_link("c@d.fi", Language::En, LinkKind::Login, None, later)
            .await?
            .map_err(|_| "no link")?;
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
            .new_link("stranger@b.fi", Language::En, LinkKind::Register, None, now)
            .await?
            .map_err(|_| "no link")?;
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
        accounts.mark_warning_tried(user.id, now - days(10)).await?;
        accounts.mark_warning_tried(user.id, now).await?;
        assert_eq!(accounts.to_delete(now).await?.len(), 0);
        let later = now - days(10) + WARNING_AHEAD;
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
            .new_link("a@b.fi", Language::En, LinkKind::Login, None, now)
            .await?
            .map_err(|_| "no link")?;
        accounts.use_link(&token, now).await?.ok_or("refused")?;
        assert!(!accounts.delete_unused(user.id, now).await?);
        assert!(accounts.user_by_id(user.id).await?.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn purchases_are_recorded_once_and_refunds_take_the_course_back() -> TestResult {
        let accounts = accounts().await?;
        let user = new_user(&accounts, "a@b.fi").await?;
        let payment = Payment {
            session: "cs_1",
            intent: Some("pi_1"),
            amount: 8900,
            currency: "eur",
        };
        assert!(accounts.courses(user.id).await?.is_empty());
        assert!(
            accounts
                .record_purchase(user.id, "slow-set", &payment, time(12, 0))
                .await?
        );
        // The webhook after the return from the checkout records nothing.
        assert!(
            !accounts
                .record_purchase(user.id, "slow-set", &payment, time(12, 1))
                .await?
        );
        assert_eq!(
            accounts.courses(user.id).await?,
            HashSet::from(["slow-set".to_string()])
        );
        assert_eq!(
            accounts.purchases(user.id).await?,
            [Purchase {
                set: "slow-set".to_string(),
                purchased_at: timestamp(time(12, 0)),
                paid: Some((8900, "eur".to_string())),
                refunded_at: None,
            }]
        );
        let data = accounts.personal_data(user.id).await?.ok_or("no user")?;
        assert_eq!(data["courses"][0]["course"], "slow-set");
        assert_eq!(data["courses"][0]["amount"], 8900);

        assert_eq!(accounts.refund("pi_other", time(13, 0)).await?.len(), 0);
        assert_eq!(
            accounts.refund("pi_1", time(13, 0)).await?,
            [(user.id, "slow-set".to_string())]
        );
        assert_eq!(accounts.refund("pi_1", time(13, 1)).await?.len(), 0);
        assert!(accounts.courses(user.id).await?.is_empty());
        let refunded = accounts.purchases(user.id).await?;
        assert_eq!(refunded[0].refunded_at, Some(timestamp(time(13, 0))));

        // Given by hand once, however often asked, and taken back.
        accounts
            .give_course(user.id, "slow-set", time(14, 0))
            .await?;
        accounts
            .give_course(user.id, "slow-set", time(14, 1))
            .await?;
        assert_eq!(accounts.purchases(user.id).await?.len(), 2);
        assert_eq!(accounts.purchases(user.id).await?[1].paid, None);
        assert_eq!(accounts.courses(user.id).await?.len(), 1);
        accounts.take_course(user.id, "slow-set").await?;
        assert_eq!(accounts.purchases(user.id).await?.len(), 0);
        Ok(())
    }

    #[tokio::test]
    async fn an_unused_account_with_a_course_is_kept() -> TestResult {
        let accounts = accounts().await?;
        let user = new_user(&accounts, "a@b.fi").await?;
        accounts
            .give_course(user.id, "slow-set", time(12, 0))
            .await?;
        accounts.set_last_seen(user.id, time(12, 0)).await?;
        let now = time(12, 0) + INACTIVE_AFTER;
        assert_eq!(accounts.to_warn(now).await?.len(), 0);
        // Even if it was warned before the course was bought.
        accounts.mark_warned(user.id, now).await?;
        let later = now + WARNING_AHEAD;
        assert_eq!(accounts.to_delete(later).await?.len(), 0);
        assert!(!accounts.delete_unused(user.id, later).await?);
        // Without the course, it goes.
        accounts.take_course(user.id, "slow-set").await?;
        assert_eq!(accounts.to_delete(later).await?.len(), 1);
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
                    .new_link(
                        "ann@example.fi",
                        Language::En,
                        LinkKind::Register,
                        None,
                        now,
                    )
                    .await
            });
        }
        let mut sent = 0;
        while let Some(token) = asks.join_next().await {
            sent += usize::from(token??.is_ok());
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
        accounts
            .give_course(user.id, "slow-set", time(12, 0))
            .await?;

        accounts.delete_user(user.id).await?;
        assert!(accounts.user_by_email("a@b.fi").await?.is_none());
        assert!(
            accounts
                .session_user(&session, time(12, 1))
                .await?
                .is_none()
        );
        assert!(accounts.completed(user.id).await?.is_empty());
        assert_eq!(accounts.purchases(user.id).await?.len(), 0);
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
                .completed_since(user.id, today - days(1))
                .await?
                .len(),
            1
        );
        assert_eq!(accounts.completed_since(other.id, today).await?.len(), 1);
        Ok(())
    }
}
