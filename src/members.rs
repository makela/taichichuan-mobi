//! The members' area: registering and logging in with links sent by email,
//! the account page, and the lessons with each member's progress.
//!
//! The login and registration forms are made by `email_form`, so that they
//! can go on the front page too once the lessons are open to all.

use axum::{
    Form, Router,
    extract::{Path as UrlPath, Query, Request, State, rejection::QueryRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use chrono::{DateTime, Duration, Utc};
use lettre::message::Mailbox;
use maud::{Markup, PreEscaped, html};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tower::ServiceExt;
use tower_http::services::ServeFile;

use crate::accounts::{self, Accounts, LinkKind, SESSION_LIFETIME, User};
use crate::lessons::{
    Access, Course, Kind, Learner, Lesson, LessonId, Passing, PlaceVideo, Question, Section, Set,
    Shown, VideoGroup, day_start, render_markdown,
};
use crate::mail::{self, Encryption, Mailer};
use crate::names::{self, Direction, Form as NameForm};
use crate::stripe::{self, Stripe, Webhook};
use crate::{Language, LanguageQuery, Translations, layout, linked_markup, not_found};

const SESSION_COOKIE: &str = "session";

/// How many wrong choices a quiz question offers besides the answer.
const QUIZ_OTHER_CHOICES: usize = 3;

pub struct Members {
    course: Course,
    accounts: Accounts,
    mailer: Mailer,
    from: Mailbox,
    /// Public address of the site without a trailing slash, for links in emails.
    site_url: String,
    /// Development mode: cookies also over plain HTTP, and the development
    /// tools for everyone logged in, see `develops`.
    dev: bool,
    /// Payments; without them, memberships can't be bought.
    stripe: Option<Stripe>,
    /// Addresses whose accounts have every lesson open, free, as members.
    guests: HashSet<String>,
    /// Addresses whose accounts have the development tools, as in
    /// development mode, without its other changes.
    developers: HashSet<String>,
    /// Before the launch: only guests may register, and the lessons are
    /// shown only to those logged in.
    preview: bool,
    /// The sets in which pauses don't hold back these addresses' accounts.
    skip_pauses: HashMap<String, HashSet<String>>,
    /// Login links being emailed in the background, see `send_link`.
    sending: std::sync::atomic::AtomicUsize,
    /// Held while joining or recording a subscription, so that two at once
    /// can't both start a checkout page to pay, nor write Stripe's older
    /// state over its newer.
    subscribing: tokio::sync::Mutex<()>,
    /// Where notes about things to do by hand go, by `ADMIN_EMAIL`; none
    /// without it.
    admin: Option<Mailbox>,
    /// When each note last went out, so that one stuck goes once a day.
    notified: std::sync::Mutex<HashMap<String, std::time::Instant>>,
    /// Developers only, see `Members::develops`: the sets, by user id, in which skipping pauses is
    /// turned the other way than `skip_pauses` has it, until a restart.
    dev_skip_pauses: std::sync::Mutex<HashSet<(i64, String)>>,
}

impl Members {
    /// The lessons from `content_dir`, with the database in `DATABASE_URL`
    /// and the emails sent as set by `MAIL_FROM` and the `SMTP_` variables;
    /// without `SMTP_HOST` the emails are only logged. Notes about things
    /// to do by hand go to `ADMIN_EMAIL`, if set.
    pub async fn from_env(content_dir: &Path, site_url: &str, dev: bool) -> Result<Self, String> {
        let course = load_course(content_dir)?;
        let setting = |name: &str| {
            std::env::var(name)
                .ok()
                .filter(|value| !value.trim().is_empty())
        };
        let database_url = setting("DATABASE_URL").unwrap_or(crate::db::DEFAULT_URL.to_string());
        let pool = crate::db::open(&database_url)
            .await
            .map_err(|error| format!("database {database_url}: {error}"))?;
        let from: Mailbox = setting("MAIL_FROM")
            .unwrap_or(mail::DEFAULT_FROM.to_string())
            .parse()
            .map_err(|error| format!("MAIL_FROM isn't an address: {error}"))?;
        let mailer = mailer_from(&setting, dev)?;
        let stripe = match setting("STRIPE_SECRET_KEY_FILE") {
            None => {
                tracing::info!("STRIPE_SECRET_KEY_FILE isn't set: memberships can't be bought");
                None
            }
            Some(key_file) => {
                let read = |name: &str, file: &str| {
                    std::fs::read_to_string(file)
                        .map(|text| text.trim().to_string())
                        .map_err(|error| format!("{name} {file}: {error}"))
                };
                let required = |name: &str| setting(name).ok_or(format!("payments need {name}"));
                let settings = stripe::Settings {
                    api_url: setting("STRIPE_API_URL")
                        .unwrap_or("https://api.stripe.com".to_string()),
                    secret_key: read("STRIPE_SECRET_KEY_FILE", &key_file)?,
                    webhook_secret: read(
                        "STRIPE_WEBHOOK_SECRET_FILE",
                        &required("STRIPE_WEBHOOK_SECRET_FILE")?,
                    )?,
                    monthly_price: required("STRIPE_PRICE_MONTHLY")?,
                    yearly_price: required("STRIPE_PRICE_YEARLY")?,
                    automatic_tax: crate::flag_enabled(setting("STRIPE_AUTOMATIC_TAX").as_deref()),
                };
                let stripe = Stripe::connect(settings).await?;
                if let Some(prices) = stripe.prices() {
                    tracing::info!(
                        monthly = %prices.monthly.text(Language::En),
                        yearly = %prices.yearly.text(Language::En),
                        "Memberships are paid by Stripe"
                    );
                }
                Some(stripe)
            }
        };
        let admin = setting("ADMIN_EMAIL")
            .map(|address| {
                address
                    .parse::<Mailbox>()
                    .map_err(|error| format!("ADMIN_EMAIL isn't an address: {error}"))
            })
            .transpose()?;
        if admin.is_none() {
            tracing::info!("ADMIN_EMAIL isn't set: things to do by hand are only logged");
        }
        let guests = addresses_from("GUESTS_FILE", setting("GUESTS_FILE"))?;
        let preview = crate::flag_enabled(setting("PREVIEW").as_deref());
        tracing::info!(guests = guests.len(), preview, "Guests read");
        let developers = addresses_from("DEVELOPERS_FILE", setting("DEVELOPERS_FILE"))?;
        if !developers.is_empty() {
            tracing::info!(developers = developers.len(), "Developers read");
        }
        let members = Self {
            skip_pauses: skip_pauses_from(setting("SKIP_PAUSES_FILE"), &course)?,
            dev_skip_pauses: std::sync::Mutex::default(),
            sending: std::sync::atomic::AtomicUsize::new(0),
            subscribing: tokio::sync::Mutex::new(()),
            notified: std::sync::Mutex::default(),
            stripe,
            admin,
            guests,
            developers,
            preview,
            course,
            accounts: Accounts::new(pool),
            mailer,
            from,
            site_url: site_url.trim_end_matches('/').to_string(),
            dev,
        };
        members.note_questions(Utc::now()).await?;
        Ok(members)
    }

    /// Records the course's quiz questions, those not known yet as coming
    /// at `now`, see `Accounts::note_questions`.
    async fn note_questions(&self, now: DateTime<Utc>) -> Result<(), String> {
        let questions: Vec<(&str, &str)> = self
            .course
            .sets()
            .iter()
            .flat_map(|set| &set.lessons)
            .flat_map(|lesson| {
                lesson
                    .questions
                    .iter()
                    .map(|question| (question.key.as_str(), lesson.key.as_str()))
            })
            .collect();
        self.accounts
            .note_questions(&questions, now)
            .await
            .map_err(|error| format!("quiz questions: {error}"))
    }
}

/// The addresses in `file`, if set, as `read_addresses` reads them; `name`
/// is its setting, for the error.
fn addresses_from(name: &str, file: Option<String>) -> Result<HashSet<String>, String> {
    let Some(file) = file else {
        return Ok(HashSet::new());
    };
    std::fs::read_to_string(&file)
        .map_err(|error| error.to_string())
        .and_then(|text| read_addresses(&text))
        .map_err(|error| format!("{name} {file}: {error}"))
}

/// The email addresses in `text`, one per line, in lower case as they are
/// compared; empty lines and lines starting with # are skipped.
fn read_addresses(text: &str) -> Result<HashSet<String>, String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            accounts::parse_email(line)
                .map(|email| email.to_lowercase())
                .ok_or(format!("not an email address: {line}"))
        })
        .collect()
}

/// The course in `content_dir`, logging what it has.
fn load_course(content_dir: &Path) -> Result<Course, String> {
    let course = Course::load(content_dir)?;
    tracing::info!(
        content_dir = %content_dir.display(),
        sets = course.sets().len(),
        lessons = course.sets().iter().map(|set| set.lessons.len()).sum::<usize>(),
        "Loaded the course"
    );
    Ok(course)
}

/// The students in the file `SKIP_PAUSES_FILE`, if set, with the sets in
/// which pauses don't hold them back.
fn skip_pauses_from(
    file: Option<String>,
    course: &Course,
) -> Result<HashMap<String, HashSet<String>>, String> {
    let Some(file) = file else {
        return Ok(HashMap::new());
    };
    let students = std::fs::read_to_string(&file)
        .map_err(|error| error.to_string())
        .and_then(|text| read_skip_pauses(&text, course))
        .map_err(|error| format!("SKIP_PAUSES_FILE {file}: {error}"))?;
    tracing::info!(students = students.len(), "Students skipping pauses read");
    Ok(students)
}

/// Lines of an address and the slugs of the sets in which its pauses are
/// skipped, e.g. "ann@example.fi slow-set"; addresses in lower case as they
/// are compared, empty lines and lines starting with # skipped.
fn read_skip_pauses(
    text: &str,
    course: &Course,
) -> Result<HashMap<String, HashSet<String>>, String> {
    let mut students: HashMap<String, HashSet<String>> = HashMap::new();
    for line in text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        let mut words = line.split_whitespace();
        let email = words
            .next()
            .and_then(accounts::parse_email)
            .ok_or(format!("not an email address: {line}"))?
            .to_lowercase();
        let sets: Vec<&str> = words.collect();
        if sets.is_empty() {
            return Err(format!("no sets after the address: {line}"));
        }
        if let Some(missing) = sets.iter().find(|set| course.find_set(set).is_none()) {
            return Err(format!("no set {missing:?} in the course: {line}"));
        }
        students
            .entry(email)
            .or_default()
            .extend(sets.into_iter().map(String::from));
    }
    Ok(students)
}

pub fn router(members: Arc<Members>) -> Router {
    let router = Router::new()
        .route("/login", get(login_page).post(login))
        .route("/register", get(register_page).post(register))
        .route("/login/confirm", get(confirm_page).post(confirm))
        .route("/logout", post(logout))
        .route("/account", get(account_page))
        .route("/account/data", get(download_data))
        .route("/account/delete", post(delete_account))
        .route("/lessons", get(course_page))
        .route("/lessons/videos/{file}", get(course_video))
        .route("/lessons/{set}", get(set_page))
        .route("/lessons/{set}/videos/{file}", get(set_video))
        .route("/lessons/{set}/names", get(names_page))
        .route("/lessons/{set}/{lesson}", get(lesson_page))
        .route("/lessons/{set}/{lesson}/complete", post(complete_lesson))
        .route("/lessons/{set}/{lesson}/answer", post(answer_quiz))
        .route("/lessons/{set}/{lesson}/videos/{file}", get(lesson_video))
        .route("/membership/checkout", post(checkout))
        .route("/membership/welcome", get(welcome))
        .route("/membership/manage", post(manage_membership))
        .route("/stripe/webhook", post(stripe_webhook))
        .route("/terms", get(terms_page))
        .route("/privacy", get(privacy_page));
    // Each answers only developers, see `Members::develops`.
    let router = router
        .route("/account/dev-membership", post(dev_membership))
        .route("/lessons/{set}/dev-skip-pauses", post(dev_skip_pauses))
        .route("/lessons/{set}/{lesson}/dev", post(dev_progress));
    router.with_state(members)
}

/// A failure, such as of the database, shown as a server error.
struct Failure(String);

impl From<sqlx::Error> for Failure {
    fn from(error: sqlx::Error) -> Self {
        Self(error.to_string())
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        tracing::error!(error = %self.0, "Members' page failed");
        let en = Translations::for_language(Language::En);
        let fi = Translations::for_language(Language::Fi);
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            page_headers(),
            layout(
                Language::En,
                &en,
                "/",
                en.server_error_title,
                (&html! {}, false),
                &html! {
                    h2 { (en.server_error_title) }
                    p { (en.server_error) }
                    p lang="fi" { (fi.server_error_title) ". " (fi.server_error) }
                },
            ),
        )
            .into_response()
    }
}

type Page = Result<Response, Failure>;

/// Headers for the members' pages: browsers and proxies don't store them,
/// and search engines don't index them.
fn page_headers() -> [(header::HeaderName, HeaderValue); 3] {
    [
        (header::VARY, HeaderValue::from_static("Accept-Language")),
        (
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        ),
        (
            header::HeaderName::from_static("x-robots-tag"),
            HeaderValue::from_static("noindex"),
        ),
    ]
}

/// The language and who is logged in, for a request.
struct Visit {
    language: Language,
    t: Translations,
    user: Option<User>,
    /// The secret in the session cookie, if one was sent.
    session: Option<String>,
    /// Before the launch, see `Members::preview`.
    preview: bool,
    /// The sets of practices, as links between the classes and the account
    /// in the navigation: their address and title.
    practices: Vec<(String, String)>,
}

fn session_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .find_map(|cookie| {
            let (name, value) = cookie.trim().split_once('=')?;
            (name == SESSION_COOKIE && !value.is_empty()).then(|| value.to_string())
        })
}

impl Members {
    async fn visit(
        &self,
        query: Result<Query<LanguageQuery>, QueryRejection>,
        headers: &HeaderMap,
    ) -> Result<Visit, Failure> {
        let language = Language::from_request(&LanguageQuery::or_default(query), headers);
        let session = session_token(headers);
        let user = match &session {
            Some(token) => self.accounts.session_user(token, Utc::now()).await?,
            None => None,
        };
        Ok(Visit {
            language,
            t: Translations::for_language(language),
            user,
            session,
            preview: self.preview,
            practices: self
                .course
                .sets()
                .iter()
                .filter(|set| set.kind == Kind::Practices)
                .map(|set| {
                    (
                        set_href(set, None, language),
                        set.title(language).to_string(),
                    )
                })
                .collect(),
        })
    }

    fn session_cookie(&self, token: &str) -> String {
        format!(
            "{SESSION_COOKIE}={token}; Path=/; Max-Age={}; HttpOnly; SameSite=Lax{}",
            SESSION_LIFETIME.num_seconds(),
            if self.dev { "" } else { "; Secure" }
        )
    }

    fn removed_cookie(&self) -> String {
        format!(
            "{SESSION_COOKIE}=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax{}",
            if self.dev { "" } else { "; Secure" }
        )
    }
}

/// A path in the visitor's language, e.g. `/login?lang=fi`.
fn href(path: &str, language: Language) -> String {
    format!("{path}?lang={}", language.code())
}

fn redirect(path: &str, language: Language) -> Response {
    Redirect::to(&href(path, language)).into_response()
}

/// A members' page: links to the other members' pages above `content`.
fn page(visit: &Visit, path: &str, title: &str, content: &Markup) -> Markup {
    let (language, t) = (visit.language, &visit.t);
    layout(
        language,
        t,
        path,
        title,
        (&html! {}, false),
        &html! {
            p.member-nav {
                @if visit.user.is_some() {
                    a href=(href("/lessons", language)) { (t.lessons_title) }
                    @for (practices, title) in &visit.practices {
                        " · " a href=(practices) { (title) }
                    }
                    " · "
                    a href=(href("/account", language)) { (t.account_title) }
                } @else {
                    a href=(href("/login", language)) { (t.login_title) }
                    " · "
                    a href=(href("/register", language)) { (t.register_title) }
                }
            }
            (content)
            p.legal-links {
                a href=(href("/terms", language)) { (t.terms_title) }
                " · "
                a href=(href("/privacy", language)) { (t.privacy_title) }
            }
        },
    )
}

/// The form asking for a link to log in or to register. `email` is what was
/// typed before, if anything.
pub fn email_form(t: &Translations, language: Language, kind: LinkKind, email: &str) -> Markup {
    let action = match kind {
        LinkKind::Login => "/login",
        LinkKind::Register => "/register",
    };
    let terms = href("/terms", language);
    let privacy = href("/privacy", language);
    html! {
        form.email-form method="post" action=(href(action, language)) {
            label for="email" { (t.email_label) }
            input #email type="email" name="email" value=(email) required autocomplete="email";
            @if kind == LinkKind::Register {
                label.checkbox {
                    input type="checkbox" name="terms" value="yes" required;
                    " "
                    span {
                        (linked_markup(t.accept_terms, &[
                            ("terms", terms.as_str(), t.terms_link),
                            ("privacy", privacy.as_str(), t.privacy_link),
                        ]))
                    }
                }
            }
            button type="submit" { (t.send_link) }
        }
    }
}

/// The login or registration page, with `error` above the form.
fn email_page(visit: &Visit, kind: LinkKind, email: &str, error: Option<&str>) -> Markup {
    let (language, t) = (visit.language, &visit.t);
    let (path, title, intro) = match kind {
        LinkKind::Login => ("/login", t.login_title, t.login_intro),
        LinkKind::Register => ("/register", t.register_title, t.register_intro),
    };
    let other_href = match kind {
        LinkKind::Login => href("/register", language),
        LinkKind::Register => href("/login", language),
    };
    let other = match kind {
        LinkKind::Login => linked_markup(
            t.no_account,
            &[("register", other_href.as_str(), t.register_title)],
        ),
        LinkKind::Register => linked_markup(
            t.have_account,
            &[("login", other_href.as_str(), t.login_title)],
        ),
    };
    page(
        visit,
        path,
        title,
        &html! {
            h2 { (title) }
            p { (intro) }
            @if visit.preview && kind == LinkKind::Register {
                p { (t.preview_note) }
            }
            @if let Some(error) = error {
                p.error role="alert" { (error) }
            }
            (email_form(t, language, kind, email))
            p { (other) }
        },
    )
}

async fn login_page(
    State(members): State<Arc<Members>>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Page {
    show_email_page(&members, query, &headers, LinkKind::Login).await
}

async fn register_page(
    State(members): State<Arc<Members>>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Page {
    show_email_page(&members, query, &headers, LinkKind::Register).await
}

async fn show_email_page(
    members: &Members,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: &HeaderMap,
    kind: LinkKind,
) -> Page {
    let visit = members.visit(query, headers).await?;
    if visit.user.is_some() {
        return Ok(redirect("/lessons", visit.language));
    }
    Ok((page_headers(), email_page(&visit, kind, "", None)).into_response())
}

#[derive(Deserialize)]
struct EmailForm {
    email: String,
    /// "yes" when the terms of use are accepted, on registering.
    terms: Option<String>,
}

async fn login(
    State(members): State<Arc<Members>>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
    Form(form): Form<EmailForm>,
) -> Page {
    send_link(&members, query, &headers, LinkKind::Login, &form.email).await
}

async fn register(
    State(members): State<Arc<Members>>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
    Form(form): Form<EmailForm>,
) -> Page {
    if form.terms.as_deref() != Some("yes") {
        let visit = members.visit(query, &headers).await?;
        let error = visit.t.accept_terms_needed;
        return Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            page_headers(),
            email_page(&visit, LinkKind::Register, &form.email, Some(error)),
        )
            .into_response());
    }
    send_link(&members, query, &headers, LinkKind::Register, &form.email).await
}

/// Emails a link to log in or register, in the background: the page says
/// the same at once whether there is an account or not and whatever the
/// sending takes, so it doesn't tell who has one. A link that fails to go
/// is forgotten, so that another can be asked at once.
async fn send_link(
    members: &Arc<Members>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: &HeaderMap,
    kind: LinkKind,
    typed: &str,
) -> Page {
    let visit = members.visit(query, headers).await?;
    let (language, t) = (visit.language, &visit.t);
    let Some(email) = accounts::parse_email(typed) else {
        return Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            page_headers(),
            email_page(&visit, kind, typed, Some(t.invalid_email)),
        )
            .into_response());
    };
    // Before the launch, others are answered the same, but get no email,
    // so the answer tells nobody who is a guest.
    let invited = !members.preview || kind == LinkKind::Login || members.is_guest_email(&email);
    let token = if invited {
        members
            .accounts
            .new_link(&email, language, kind, Utc::now())
            .await?
    } else {
        tracing::info!("A registration before the launch, not by a guest");
        None
    };
    if let Some(token) = token {
        let link = format!(
            "{}/login/confirm?token={token}&lang={}",
            members.site_url,
            language.code()
        );
        if matches!(members.mailer, Mailer::Log) {
            // The email isn't sent in development, so the link is shown here.
            tracing::info!(%link, "Link in the email");
        }
        let members = Arc::clone(members);
        members
            .sending
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        tokio::spawn(async move {
            let sent = match mail::login_link(&members.from, &email, language, kind, &link) {
                Ok(message) => members.mailer.send(message).await,
                Err(error) => Err(error),
            };
            if let Err(error) = sent {
                tracing::error!(%error, ?kind, "Failed to send a login link");
                if let Err(error) = members.accounts.forget_link(&token).await {
                    tracing::error!(%error, "Failed to forget a login link not sent");
                }
            }
            members
                .sending
                .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        });
    }
    let (path, message) = match kind {
        LinkKind::Login => ("/login", t.link_sent_login),
        LinkKind::Register => ("/register", t.link_sent_register),
    };
    Ok((
        page_headers(),
        page(
            &visit,
            path,
            t.link_sent_title,
            &html! {
                h2 { (t.link_sent_title) }
                p { (message) }
            },
        ),
    )
        .into_response())
}

#[derive(Deserialize)]
struct TokenQuery {
    token: String,
}

/// The page a link in an email opens. Logging in takes a press of a button,
/// as some mail services open the links in emails to check them, which
/// would use the link up.
async fn confirm_page(
    State(members): State<Arc<Members>>,
    token: Result<Query<TokenQuery>, QueryRejection>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Page {
    let visit = members.visit(query, &headers).await?;
    let Ok(Query(TokenQuery { token })) = token else {
        return Ok(expired_link(&visit));
    };
    let (language, t) = (visit.language, &visit.t);
    Ok((
        page_headers(),
        page(
            &visit,
            "/login",
            t.login_title,
            &html! {
                h2 { (t.login_title) }
                p { (t.confirm_intro) }
                form.email-form method="post" action=(href("/login/confirm", language)) {
                    input type="hidden" name="token" value=(token);
                    button type="submit" { (t.login_title) }
                }
            },
        ),
    )
        .into_response())
}

fn expired_link(visit: &Visit) -> Response {
    let t = &visit.t;
    let login = href("/login", visit.language);
    (
        StatusCode::GONE,
        page_headers(),
        page(
            visit,
            "/login",
            t.login_title,
            &html! {
                h2 { (t.login_title) }
                p { (linked_markup(t.link_expired, &[("login", login.as_str(), t.new_link)])) }
            },
        ),
    )
        .into_response()
}

#[derive(Deserialize)]
struct TokenForm {
    token: String,
}

async fn confirm(
    State(members): State<Arc<Members>>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
    Form(form): Form<TokenForm>,
) -> Page {
    let visit = members.visit(query, &headers).await?;
    if from_elsewhere(&headers, &members.site_url) {
        // Another site's form, which could log the visitor in to someone
        // else's account: they confirm on this site's own page instead.
        tracing::warn!("A login confirmation from another site");
        let page = href("/login/confirm", visit.language);
        let token: String = form
            .token
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect();
        return Ok(Redirect::to(&format!("{page}&token={token}")).into_response());
    }
    let now = Utc::now();
    let Some(user) = members.accounts.use_link(&form.token, now).await? else {
        return Ok(expired_link(&visit));
    };
    if let Some(old) = &visit.session {
        members.accounts.end_session(old).await?;
    }
    let token = members.accounts.new_session(user.id, now).await?;
    tracing::info!(user = user.id, "Logged in");
    Ok((
        [(header::SET_COOKIE, members.session_cookie(&token))],
        redirect("/lessons", visit.language),
    )
        .into_response())
}

/// Whether the browser says the request comes from another site's page:
/// by `Sec-Fetch-Site`, or in older browsers, by an `Origin` other than
/// `site_url`'s. With neither, it can't be told, and counts as elsewhere.
fn from_elsewhere(headers: &HeaderMap, site_url: &str) -> bool {
    let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    match header("sec-fetch-site") {
        Some(site) => !matches!(site, "same-origin" | "none"),
        // Browsers send Origin with every POST; without it, it can't be
        // told where the request came from.
        None => header("origin").is_none_or(|origin| origin != site_url.trim_end_matches('/')),
    }
}

async fn logout(
    State(members): State<Arc<Members>>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Page {
    let visit = members.visit(query, &headers).await?;
    if let Some(token) = &visit.session {
        members.accounts.end_session(token).await?;
    }
    Ok((
        [(header::SET_COOKIE, members.removed_cookie())],
        redirect("/", visit.language),
    )
        .into_response())
}

async fn account_page(
    State(members): State<Arc<Members>>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Page {
    let visit = members.visit(query, &headers).await?;
    let Some(user) = &visit.user else {
        return Ok(redirect("/login", visit.language));
    };
    let (language, t) = (visit.language, &visit.t);
    let member = user.is_paid(Utc::now());
    let guest = members.is_guest(user);
    let membership = match (&user.member_until, member) {
        (Some(until), true) => t.member_until.replace("{date}", &date(until, language)),
        _ if guest => t.guest_member.to_string(),
        (Some(until), false) => t.member_ended_on.replace("{date}", &date(until, language)),
        (None, _) => t.not_member.to_string(),
    };
    Ok((
        page_headers(),
        page(
            &visit,
            "/account",
            t.account_title,
            &html! {
                h2 { (t.account_title) }
                p { (t.logged_in_as) " " strong { (user.email) } }
                form.email-form method="post" action=(href("/logout", language)) {
                    button type="submit" { (t.logout) }
                }
                h2 #membership { (t.membership_title) }
                p { (membership) }
                @if let Some(stripe) = &members.stripe {
                    // Also after the membership ended, for its receipts.
                    @if user.stripe_customer_id.is_some() && user.member_until.is_some() {
                        form.email-form method="post" action=(href("/membership/manage", language)) {
                            button type="submit" { (t.manage_membership) }
                        }
                    }
                    @if !member && !guest {
                        p { (t.membership_intro) }
                        @if let Some(prices) = stripe.prices() {
                        form.email-form method="post" action=(href("/membership/checkout", language)) {
                            label.checkbox {
                                input type="checkbox" name="withdrawal" value="yes" required;
                                " " span { (t.withdrawal_consent) }
                            }
                            button type="submit" name="plan" value="monthly" {
                                (t.join_monthly.replace("{price}", &prices.monthly.text(language)))
                            }
                            button type="submit" name="plan" value="yearly" {
                                (t.join_yearly.replace("{price}", &prices.yearly.text(language)))
                            }
                        }
                        } @else {
                            p.error role="alert" { (t.payment_unavailable) }
                        }
                    }
                }
                @if members.develops(Some(user)) {
                    form.email-form method="post" action=(href("/account/dev-membership", language)) {
                        button type="submit" {
                            @if member { "Development: end membership" } @else { "Development: start a month's membership" }
                        }
                        button type="submit" name="until" value=(DEV_ENDS_TOMORROW) {
                            "Development: membership ends tomorrow"
                        }
                        button type="submit" name="until" value=(DEV_ENDED_YESTERDAY) {
                            "Development: membership ended yesterday"
                        }
                    }
                }
                h2 { (t.data_title) }
                p { (t.data_info) }
                p { a href=(href("/account/data", language)) download { (t.data_download) } }
                h2 { (t.delete_title) }
                p { (t.delete_info) }
                form.email-form method="post" action=(href("/account/delete", language)) {
                    label.checkbox {
                        input type="checkbox" name="confirm" value="yes" required;
                        " " (t.delete_confirm)
                    }
                    button type="submit" { (t.delete_title) }
                }
            },
        ),
    )
        .into_response())
}

/// A stored time's date as written in `language`: 2026-12-24 or 24.12.2026.
fn date(time: &str, language: Language) -> String {
    let date = time.get(..10).unwrap_or(time);
    let parts: Vec<&str> = date.splitn(3, '-').collect();
    match (language, parts.as_slice()) {
        (Language::Fi, [year, month, day]) => format!(
            "{}.{}.{year}",
            day.trim_start_matches('0'),
            month.trim_start_matches('0')
        ),
        _ => date.to_string(),
    }
}

/// Everything stored about the member, as a JSON file to save: their right
/// of access and to data portability, without having to ask. Payments are
/// at Stripe, as the file says.
async fn download_data(
    State(members): State<Arc<Members>>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Page {
    let visit = members.visit(query, &headers).await?;
    let Some(user) = &visit.user else {
        return Ok(redirect("/login", visit.language));
    };
    let Some(mut data) = members.accounts.personal_data(user.id).await? else {
        return Ok(redirect("/login", visit.language));
    };
    if let Some(data) = data.as_object_mut() {
        data.insert(
            "payments".into(),
            serde_json::json!("Payments and invoices are kept by Stripe; see the privacy notice."),
        );
    }
    let json = serde_json::to_string_pretty(&data).map_err(|error| Failure(error.to_string()))?;
    tracing::info!(user = user.id, "Downloaded their data");
    Ok((
        [
            (header::CONTENT_TYPE, "application/json; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"taichichuan-mobi-data.json\"",
            ),
            (header::CACHE_CONTROL, "no-store"),
        ],
        json,
    )
        .into_response())
}

#[derive(Deserialize)]
struct DeleteForm {
    confirm: Option<String>,
}

async fn delete_account(
    State(members): State<Arc<Members>>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
    Form(form): Form<DeleteForm>,
) -> Page {
    let mut visit = members.visit(query, &headers).await?;
    let Some(user) = visit.user.take() else {
        return Ok(redirect("/login", visit.language));
    };
    if form.confirm.as_deref() != Some("yes") {
        return Ok(redirect("/account", visit.language));
    }
    // Deleting the Stripe customer ends the membership's payments too.
    match (&user.stripe_customer_id, &members.stripe) {
        (Some(customer), Some(stripe)) => {
            if let Err(error) = stripe.delete_customer(customer).await {
                tracing::error!(user = user.id, %error, "Failed to delete a Stripe customer");
                return Ok(Members::payment_unavailable(&visit));
            }
        }
        // Without Stripe set up, a paid membership's account waits, lest
        // the payments go on with no account; the admin is told. So does
        // one in its grace days, while Stripe may still be retrying.
        (Some(customer), None) if user.is_member(Utc::now()) => {
            tracing::error!(
                user = user.id,
                customer,
                "Can't delete a paying member's account without Stripe set up"
            );
            members
                .notify_admin(
                    &format!("paying {customer}"),
                    "a paying member asks to delete their account",
                    &format!(
                        "The member {} asked to delete their account, but Stripe isn't set up \
                         on the site, so their subscription can't be ended. Cancel it and \
                         delete the customer {customer} in Stripe's dashboard; the account can \
                         be deleted then.",
                        user.id
                    ),
                )
                .await;
            return Ok(Members::payment_unavailable(&visit));
        }
        // An ended membership's goes, its customer left to delete by hand.
        (Some(customer), None) => {
            tracing::warn!(
                user = user.id,
                customer,
                "Stripe isn't set up: delete this customer of a deleted account in Stripe's dashboard"
            );
            members
                .notify_admin(
                    &format!("customer {customer}"),
                    "a Stripe customer to delete by hand",
                    &format!(
                        "The account {} was deleted at its member's request, but Stripe isn't \
                         set up on the site, so its Stripe customer {customer} is left. Delete \
                         it in Stripe's dashboard.",
                        user.id
                    ),
                )
                .await;
        }
        (None, _) => {}
    }
    members.accounts.delete_user(user.id).await?;
    tracing::info!(user = user.id, "Deleted an account");
    let t = &visit.t;
    Ok((
        [(header::SET_COOKIE, members.removed_cookie())],
        page_headers(),
        page(
            &visit,
            "/",
            t.delete_title,
            &html! {
                h2 { (t.delete_title) }
                p { (t.account_deleted) }
            },
        ),
    )
        .into_response())
}

/// `until` on the development membership buttons: [`DEV_ENDS_TOMORROW`] or
/// [`DEV_ENDED_YESTERDAY`]; without it, the membership is toggled.
#[derive(Deserialize)]
struct DevMembershipForm {
    until: Option<String>,
}

const DEV_ENDS_TOMORROW: &str = "tomorrow";
const DEV_ENDED_YESTERDAY: &str = "yesterday";

/// Developers only, see `Members::develops`: starts a month's membership, or ends one, to try the
/// lessons as a member before payments are made; or sets it to end
/// tomorrow or to have ended yesterday, to see those states.
async fn dev_membership(
    State(members): State<Arc<Members>>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
    Form(form): Form<DevMembershipForm>,
) -> Page {
    let visit = members.visit(query, &headers).await?;
    let Some(user) = visit
        .user
        .as_ref()
        .filter(|user| members.develops(Some(user)))
    else {
        return Ok(not_found(visit.language));
    };
    let now = Utc::now();
    let until = match form.until.as_deref() {
        Some(DEV_ENDS_TOMORROW) => Some(now + Duration::days(1)),
        Some(DEV_ENDED_YESTERDAY) => Some(now - Duration::days(1)),
        _ => (!user.is_paid(now)).then(|| now + Duration::days(30)),
    };
    members.accounts.set_member_until(user.id, until).await?;
    Ok(redirect("/account", visit.language))
}

impl Members {
    /// Waits for the login links being emailed in the background, at most
    /// `within`, e.g. as the server stops.
    pub async fn finish_sending(&self, within: std::time::Duration) {
        let pending = || self.sending.load(std::sync::atomic::Ordering::SeqCst);
        let deadline = tokio::time::Instant::now() + within;
        while pending() > 0 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        if pending() > 0 {
            tracing::error!(
                pending = pending(),
                "Stopped with login emails still being sent"
            );
        }
    }
}

/// How often the prices are fetched again while Stripe can't be reached.
pub const PRICES_RETRY_EVERY: std::time::Duration = std::time::Duration::from_mins(1);

impl Members {
    /// Fetches the memberships' prices from Stripe until it can be reached,
    /// if it couldn't be when the server started.
    pub async fn fetch_missing_prices(&self) {
        let Some(stripe) = &self.stripe else {
            return;
        };
        // A refusal is told once, until the answer changes: it needs the
        // settings fixed, at Stripe or here, and trying again shows when.
        let mut refused = false;
        while stripe.prices().is_none() {
            tokio::time::sleep(PRICES_RETRY_EVERY).await;
            match stripe.fetch_prices().await {
                Ok(_) => tracing::info!("Stripe reached: memberships can be bought"),
                Err(error @ stripe::StripeError::Refused { .. }) => {
                    if !refused {
                        tracing::error!(%error, "Stripe refused the prices: check STRIPE_PRICE_MONTHLY, STRIPE_PRICE_YEARLY and the secret key");
                        self.notify_admin(
                            "prices refused",
                            "memberships can't be bought",
                            &format!(
                                "Stripe refused the membership prices: {error}. Check the \
                                 prices in Stripe's dashboard, and the site's settings \
                                 monthlyPrice, yearlyPrice and the secret key."
                            ),
                        )
                        .await;
                    }
                    refused = true;
                }
                Err(error) => {
                    tracing::warn!(%error, "Stripe still can't be reached");
                    refused = false;
                }
            }
        }
    }
}

/// How often unused accounts are looked for.
pub const SWEEP_EVERY: std::time::Duration = std::time::Duration::from_hours(24);
/// The mailer the `SMTP_` settings ask for; without `SMTP_HOST`, in
/// development, one that only logs.
fn mailer_from(setting: &impl Fn(&str) -> Option<String>, dev: bool) -> Result<Mailer, String> {
    Ok(match setting("SMTP_HOST") {
        // Logged login links would let anyone reading the logs log in.
        None if !dev => {
            return Err("SMTP_HOST is needed outside development mode".into());
        }
        None => {
            tracing::info!("SMTP_HOST isn't set: emails are only logged");
            Mailer::Log
        }
        Some(host) => {
            let encryption =
                Encryption::parse(&setting("SMTP_ENCRYPTION").unwrap_or("tls".into()))?;
            let port = match setting("SMTP_PORT") {
                Some(port) => port
                    .parse()
                    .map_err(|_| format!("SMTP_PORT isn't a port: {port}"))?,
                None if encryption == Encryption::Tls => 465,
                None => 587,
            };
            let login = match (setting("SMTP_USER"), setting("SMTP_PASSWORD_FILE")) {
                (None, _) => None,
                (Some(_), None) => return Err("SMTP_USER needs SMTP_PASSWORD_FILE".into()),
                (Some(user), Some(file)) => {
                    let password = std::fs::read_to_string(&file)
                        .map_err(|error| format!("SMTP_PASSWORD_FILE {file}: {error}"))?;
                    Some((user, password.trim().to_string()))
                }
            };
            tracing::info!(%host, port, ?encryption, "Sending emails by SMTP");
            Mailer::smtp(&host, port, encryption, login).map_err(|error| error.to_string())?
        }
    })
}

/// How often the same note goes to the admin at most.
const NOTIFY_EVERY: std::time::Duration = std::time::Duration::from_hours(24);

impl Members {
    /// Emails the admin, if `ADMIN_EMAIL` is set, about something to do by
    /// hand; it's logged anyway where it happens. A note with the same
    /// `key` goes at most once every [`NOTIFY_EVERY`], until a restart.
    async fn notify_admin(&self, key: &str, subject: &str, body: &str) {
        let Some(admin) = &self.admin else {
            return;
        };
        {
            let mut notified = self
                .notified
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            notified.retain(|_, at| at.elapsed() < NOTIFY_EVERY);
            if notified.contains_key(key) {
                return;
            }
            notified.insert(key.to_string(), std::time::Instant::now());
        }
        let subject = format!("taichichuan.mobi: {subject}");
        let body = format!(
            "{body}\n\nThe server's log tells more.\n{}\n",
            self.site_url
        );
        let sent = match mail::admin_notice(&self.from, admin, &subject, &body) {
            Ok(message) => self.mailer.send(message).await,
            Err(error) => Err(error),
        };
        if let Err(error) = sent {
            tracing::error!(%error, "Failed to email the admin");
        }
    }
}

/// How often expired login links and sessions are deleted.
pub const PURGE_EVERY: std::time::Duration = std::time::Duration::from_mins(5);

impl Members {
    /// Deletes the expired login links and sessions; run every
    /// [`PURGE_EVERY`].
    pub async fn purge_expired(&self, now: chrono::DateTime<Utc>) -> Result<(), String> {
        self.accounts
            .purge_expired(now)
            .await
            .map_err(|error| error.to_string())
    }

    /// Warns the members whose accounts nobody has used for nearly
    /// [`accounts::INACTIVE_AFTER`], and deletes those warned a month ago
    /// who haven't been back, as deleting on the account page does. Paid
    /// memberships are left alone. Run every [`SWEEP_EVERY`]; an email or
    /// a deletion that fails is logged and tried again the next time, and
    /// the others go on.
    pub async fn sweep_inactive(&self, now: chrono::DateTime<Utc>) -> Result<(), String> {
        for user in self
            .accounts
            .to_warn(now)
            .await
            .map_err(|e| e.to_string())?
        {
            self.warn_unused(&user, now).await;
        }
        for user in self
            .accounts
            .to_delete(now)
            .await
            .map_err(|e| e.to_string())?
        {
            self.delete_unused(&user, now).await;
        }
        Ok(())
    }

    /// Emails `user` that their unused account will be deleted. The first
    /// try is noted, so that an address the warning can't reach doesn't
    /// keep the account for good.
    async fn warn_unused(&self, user: &User, now: chrono::DateTime<Utc>) {
        match self.accounts.mark_warning_tried(user.id, now).await {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                tracing::error!(user = user.id, %error, "Failed to note a warning tried");
                return;
            }
        }
        let deletion = date(
            &accounts::timestamp(now + accounts::WARNING_AHEAD),
            user.language,
        );
        let login = format!("{}/login?lang={}", self.site_url, user.language.code());
        let sent = match mail::inactivity_warning(
            &self.from,
            &user.email,
            user.language,
            &deletion,
            &login,
        ) {
            Ok(message) => self.mailer.send(message).await,
            Err(error) => Err(error),
        };
        match sent {
            Ok(()) => match self.accounts.mark_warned(user.id, now).await {
                Ok(()) => {
                    tracing::info!(user = user.id, "Warned an unused account of its deletion");
                }
                Err(error) => {
                    tracing::error!(user = user.id, %error, "Failed to note an unused account warned");
                }
            },
            Err(error) => {
                tracing::error!(user = user.id, %error, "Failed to warn an unused account");
                self.notify_admin(
                    "warning not sent",
                    "a deletion warning couldn't be sent",
                    &format!(
                        "The email warning the unused account {} of its deletion couldn't be \
                         sent: {error}. It's tried again every day; the account is deleted a \
                         month after the first try all the same. Others may have failed too: \
                         this note goes once a day for them all.",
                        user.id
                    ),
                )
                .await;
            }
        }
    }

    /// Deletes `user`'s unused account and its Stripe customer, unless they
    /// have come back since it was found: checked before the customer is
    /// deleted, and again in the deleting statement.
    async fn delete_unused(&self, user: &User, now: chrono::DateTime<Utc>) {
        match self.accounts.is_due(user.id, now).await {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                tracing::error!(user = user.id, %error, "Failed to check an unused account");
                return;
            }
        }
        match (&user.stripe_customer_id, &self.stripe) {
            (Some(customer), Some(stripe)) => {
                if let Err(error) = stripe.delete_customer(customer).await {
                    tracing::error!(user = user.id, %error, "Failed to delete an unused account's Stripe customer");
                    self.notify_admin(
                        &format!("unused account not deleted {customer}"),
                        "an unused account couldn't be deleted",
                        &format!(
                            "The unused account {} is due to be deleted, but deleting its Stripe \
                             customer {customer} failed: {error}. It's tried again every day; \
                             if this keeps coming, delete the customer in Stripe's dashboard.",
                            user.id
                        ),
                    )
                    .await;
                    return;
                }
            }
            // Without Stripe, e.g. once payments were turned off, the account
            // still goes as promised, and its customer is left to delete by
            // hand in Stripe's dashboard.
            (Some(customer), None) => {
                tracing::warn!(
                    user = user.id,
                    customer,
                    "Stripe isn't set up: delete this customer of an unused account in Stripe's dashboard"
                );
                self.notify_admin(
                    &format!("customer {customer}"),
                    "a Stripe customer to delete by hand",
                    &format!(
                        "The unused account {} was deleted, but Stripe isn't set up on the site, \
                         so its Stripe customer {customer} is left. Delete it in Stripe's dashboard.",
                        user.id
                    ),
                )
                .await;
            }
            (None, _) => {}
        }
        match self.accounts.delete_unused(user.id, now).await {
            Ok(true) => tracing::info!(user = user.id, "Deleted an unused account"),
            Ok(false) => {
                tracing::info!(
                    user = user.id,
                    "An unused account came back before its deletion"
                );
                // Its Stripe customer may be deleted already: the account
                // goes on without it, as one that never paid.
                if user.stripe_customer_id.is_some()
                    && let Err(error) = self.accounts.forget_stripe_customer(user.id).await
                {
                    tracing::error!(user = user.id, %error, "Failed to forget a deleted Stripe customer");
                }
            }
            Err(error) => {
                tracing::error!(user = user.id, %error, "Failed to delete an unused account");
            }
        }
    }

    /// Fetches the subscription `id` from Stripe and updates its member. An
    /// ended one ends the membership only if its customer has no other
    /// active subscription, e.g. one paid in another tab.
    async fn sync_subscription(&self, stripe: &Stripe, id: &str) -> Result<(), Failure> {
        let _one_at_a_time = self.subscribing.lock().await;
        self.sync_subscription_held(stripe, id).await
    }

    /// `sync_subscription`, with `subscribing` already held.
    async fn sync_subscription_held(&self, stripe: &Stripe, id: &str) -> Result<(), Failure> {
        let mut subscription = stripe.subscription(id).await.map_err(Failure)?;
        // By the customer, stored before its checkout: the user id in the
        // metadata could be a deleted account's, given to someone since.
        let user = self
            .accounts
            .user_by_stripe_customer(&subscription.customer)
            .await?;
        let Some(user) = user else {
            tracing::warn!(subscription = %subscription.id, "Subscription of no account");
            return Ok(());
        };
        if subscription.user_id().is_some_and(|id| id != user.id) {
            tracing::warn!(subscription = %subscription.id, user = user.id, "A subscription's customer and user id differ");
        }
        // The membership is the customer's subscription paid furthest, which
        // may be another than the one told about, e.g. one paid in another
        // tab. A customer Stripe no longer has, e.g. deleted with its
        // account, has no other.
        let furthest = match stripe.active_subscription(&subscription.customer).await {
            Ok(furthest) => furthest,
            Err(error) if error.is_missing(Some("customer")) => None,
            Err(error) => return Err(Failure(error.to_string())),
        };
        if let Some(other) = furthest.filter(|other| {
            other.id != subscription.id
                && (!subscription.is_active() || other.period_end() > subscription.period_end())
        }) {
            tracing::warn!(told = %subscription.id, recorded = %other.id, "A customer has another active subscription, paid further");
            subscription = other;
        }
        let until = subscription
            .period_end()
            .filter(|_| subscription.is_active())
            .and_then(|end| chrono::DateTime::from_timestamp(end, 0));
        self.accounts
            .record_subscription(
                user.id,
                &subscription.customer,
                &subscription.id,
                until,
                Utc::now(),
            )
            .await?;
        tracing::info!(user = user.id, subscription = %subscription.id, status = %subscription.status, "Updated a membership");
        Ok(())
    }

    /// The user's Stripe customer, made now if they have none, or if theirs
    /// is gone at Stripe; with its active subscription, if any.
    async fn checkout_customer(
        &self,
        stripe: &Stripe,
        user: &User,
    ) -> Result<(String, Option<stripe::Subscription>), String> {
        let mut known = user.stripe_customer_id.clone();
        loop {
            let customer = if let Some(customer) = known.take() {
                customer
            } else {
                let created = stripe.create_customer(&user.email, user.id).await?;
                self.keep_customer(stripe, user, created).await?
            };
            match stripe.active_subscription(&customer).await {
                Ok(active) => return Ok((customer, active)),
                Err(error)
                    if error.is_missing(Some("customer"))
                        && user.stripe_customer_id.as_deref() == Some(customer.as_str()) =>
                {
                    tracing::warn!(user = user.id, %customer, "The Stripe customer was gone: making a new one");
                    self.accounts
                        .forget_stripe_customer(user.id)
                        .await
                        .map_err(|e| e.to_string())?;
                }
                Err(error) => return Err(error.into()),
            }
        }
    }

    /// Stores the customer `created` for the user, unless another request
    /// gave them one first: then that one is kept and `created` deleted.
    async fn keep_customer(
        &self,
        stripe: &Stripe,
        user: &User,
        created: String,
    ) -> Result<String, String> {
        let stored = self
            .accounts
            .set_stripe_customer(user.id, &created)
            .await
            .map_err(|e| e.to_string())?;
        match stored {
            Some(stored) if stored != created => {
                if let Err(error) = stripe.delete_customer(&created).await {
                    tracing::error!(%error, customer = %created, "Failed to delete an extra Stripe customer");
                }
                Ok(stored)
            }
            _ => Ok(created),
        }
    }

    /// A page saying the payment service can't be reached.
    fn payment_unavailable(visit: &Visit) -> Response {
        let t = &visit.t;
        (
            StatusCode::SERVICE_UNAVAILABLE,
            page_headers(),
            page(
                visit,
                "/account",
                t.membership_title,
                &html! {
                    h2 { (t.membership_title) }
                    p.error role="alert" { (t.payment_unavailable) }
                    p.lesson-nav { a href=(href("/account", visit.language)) { (t.account_title) } }
                },
            ),
        )
            .into_response()
    }
}

#[derive(Deserialize)]
struct PlanForm {
    plan: String,
    /// "yes" when the member asks the membership to start at once, giving up
    /// the right of withdrawal.
    withdrawal: Option<String>,
}

/// Starts buying a membership on Stripe's checkout page.
async fn checkout(
    State(members): State<Arc<Members>>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
    Form(form): Form<PlanForm>,
) -> Page {
    let visit = members.visit(query, &headers).await?;
    let language = visit.language;
    let Some(user) = &visit.user else {
        return Ok(redirect("/login", language));
    };
    let Some(stripe) = &members.stripe else {
        return Ok(not_found(language));
    };
    let Some(prices) = stripe.prices() else {
        return Ok(Members::payment_unavailable(&visit));
    };
    let price = match form.plan.as_str() {
        "monthly" => &prices.monthly,
        "yearly" => &prices.yearly,
        _ => return Ok(redirect("/account", language)),
    };
    // One subscription per member: an active one is recorded instead of
    // buying another, and a checkout page left open in another tab can't
    // be paid once this one is made. One join at a time, so that two
    // can't both find nothing open; the member is read again after waiting,
    // as one before may have changed them, e.g. given them a customer.
    let _one_at_a_time = members.subscribing.lock().await;
    let Some(user) = &members.accounts.user_by_id(user.id).await? else {
        return Ok(redirect("/login", language));
    };
    // Paid, without the grace: one whose membership just ended may join.
    if user.is_paid(Utc::now())
        || members.is_guest(user)
        || form.withdrawal.as_deref() != Some("yes")
    {
        return Ok(redirect("/account", language));
    }
    let started = match members.checkout_customer(stripe, user).await {
        Ok((_, Some(active))) => {
            if let Err(Failure(error)) = members.sync_subscription_held(stripe, &active.id).await {
                tracing::error!(%error, "Failed to record an active subscription");
                return Ok(Members::payment_unavailable(&visit));
            }
            return Ok(redirect("/account", language));
        }
        Ok((customer, None)) => match stripe.expire_open_checkouts(&customer).await {
            Ok(()) => {
                stripe
                    .checkout(price, user.id, &customer, language, &members.site_url)
                    .await
            }
            Err(error) => Err(error.into()),
        },
        Err(error) => Err(error),
    };
    match started {
        Ok(url) => Ok(Redirect::to(&url).into_response()),
        Err(error) => {
            tracing::error!(%error, "Failed to start a checkout");
            Ok(Members::payment_unavailable(&visit))
        }
    }
}

#[derive(Deserialize)]
struct WelcomeQuery {
    session: Option<String>,
}

/// Where Stripe's checkout returns after paying. The membership is updated
/// from the checkout at once, without waiting for Stripe's webhook.
async fn welcome(
    State(members): State<Arc<Members>>,
    welcome: Result<Query<WelcomeQuery>, QueryRejection>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Page {
    let visit = members.visit(query, &headers).await?;
    let language = visit.language;
    let Some(user) = &visit.user else {
        return Ok(redirect("/login", language));
    };
    let session = welcome.ok().and_then(|Query(welcome)| welcome.session);
    if let (Some(stripe), Some(session)) = (&members.stripe, session) {
        // On failure the page says the payment is being processed, and the
        // webhook still updates the membership.
        match stripe.checkout_subscription(&session).await {
            Ok(Some(subscription)) => {
                if let Err(Failure(error)) = members.sync_subscription(stripe, &subscription).await
                {
                    tracing::error!(%error, "Failed to update a membership after checkout");
                }
            }
            Ok(None) => {}
            Err(error) => tracing::error!(%error, "Failed to look up a checkout"),
        }
    }
    let member = members
        .accounts
        .user_by_id(user.id)
        .await?
        .is_some_and(|user| user.is_member(Utc::now()));
    let t = &visit.t;
    Ok((
        page_headers(),
        page(
            &visit,
            "/account",
            t.welcome_title,
            &html! {
                h2 { (t.welcome_title) }
                p { (if member { t.membership_active } else { t.membership_pending }) }
                p.lesson-nav { a href=(href("/lessons", language)) { (t.to_lessons) } }
            },
        ),
    )
        .into_response())
}

/// Opens Stripe's customer portal, to change or cancel the membership.
async fn manage_membership(
    State(members): State<Arc<Members>>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Page {
    let visit = members.visit(query, &headers).await?;
    let language = visit.language;
    let Some(user) = &visit.user else {
        return Ok(redirect("/login", language));
    };
    let (Some(stripe), Some(customer)) = (&members.stripe, &user.stripe_customer_id) else {
        return Ok(redirect("/account", language));
    };
    let return_url = format!("{}{}", members.site_url, href("/account", language));
    match stripe.portal(customer, &return_url).await {
        Ok(url) => Ok(Redirect::to(&url).into_response()),
        // Deleted at Stripe, e.g. in its dashboard: there's nothing to
        // manage, and the account can join again with a new customer.
        Err(error) if error.is_missing(Some("customer")) => {
            tracing::warn!(user = user.id, "The Stripe customer to manage was gone");
            members.accounts.forget_stripe_customer(user.id).await?;
            Ok(redirect("/account", language))
        }
        Err(error) => {
            tracing::error!(%error, "Failed to open the customer portal");
            Ok(Members::payment_unavailable(&visit))
        }
    }
}

/// Stripe telling about a change in a subscription. A failure answers with
/// an error, so that Stripe tries again later.
async fn stripe_webhook(
    State(members): State<Arc<Members>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let Some(stripe) = &members.stripe else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let signature = headers
        .get("stripe-signature")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    match stripe.webhook(&body, signature, Utc::now().timestamp()) {
        Err(error) => {
            tracing::warn!(%error, "Refused a Stripe webhook");
            StatusCode::BAD_REQUEST.into_response()
        }
        Ok(Webhook::Ignored(kind)) => {
            tracing::debug!(%kind, "Ignored a Stripe webhook");
            StatusCode::OK.into_response()
        }
        Ok(Webhook::Subscription(id)) => match members.sync_subscription(stripe, &id).await {
            Ok(()) => StatusCode::OK.into_response(),
            Err(failure) => failure.into_response(),
        },
    }
}

#[derive(Clone, Copy)]
enum Legal {
    Terms,
    Privacy,
}

/// The terms of use or the privacy notice, kept in `legal/` as Markdown.
fn legal_text(legal: Legal, language: Language) -> &'static str {
    match (legal, language) {
        (Legal::Terms, Language::En) => include_str!("../legal/terms.en.md"),
        (Legal::Terms, Language::Fi) => include_str!("../legal/terms.fi.md"),
        (Legal::Privacy, Language::En) => include_str!("../legal/privacy.en.md"),
        (Legal::Privacy, Language::Fi) => include_str!("../legal/privacy.fi.md"),
    }
}

async fn terms_page(
    State(members): State<Arc<Members>>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Page {
    legal_page(&members, query, &headers, Legal::Terms).await
}

async fn privacy_page(
    State(members): State<Arc<Members>>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Page {
    legal_page(&members, query, &headers, Legal::Privacy).await
}

async fn legal_page(
    members: &Members,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: &HeaderMap,
    legal: Legal,
) -> Page {
    let visit = members.visit(query, headers).await?;
    let t = &visit.t;
    let (path, title) = match legal {
        Legal::Terms => ("/terms", t.terms_title),
        Legal::Privacy => ("/privacy", t.privacy_title),
    };
    let text = render_markdown(legal_text(legal, visit.language));
    Ok((
        // Public pages, unlike the other members' pages, but the menu shows
        // whether one is logged in: not to be kept for others.
        [
            (header::VARY, "Accept-Language, Cookie"),
            (header::CACHE_CONTROL, "private, no-cache"),
        ],
        page(
            &visit,
            path,
            title,
            &html! {
                h2 { (title) }
                div.lesson-text { (PreEscaped(text)) }
            },
        ),
    )
        .into_response())
}

/// The address of a set's page, or of a lesson's page with `lesson`.
fn set_href(set: &Set, lesson: Option<&Lesson>, language: Language) -> String {
    match lesson {
        Some(lesson) => href(&format!("/lessons/{}/{}", set.slug, lesson.slug), language),
        None => href(&format!("/lessons/{}", set.slug), language),
    }
}

// Status icons in the lesson listing, drawn in the text color that the
// status's class sets.
const ICON_DONE: &str = r#"<svg viewBox="0 0 16 16" aria-hidden="true"><path d="M3 8.5l3.25 3.25L13 5" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/></svg>"#;
const ICON_OPEN: &str = r#"<svg viewBox="0 0 16 16" aria-hidden="true"><circle cx="8" cy="8" r="5" fill="none" stroke="currentColor" stroke-width="2"/></svg>"#;
const ICON_TOMORROW: &str = r#"<svg viewBox="0 0 16 16" aria-hidden="true"><path d="M13.5 10A6 6 0 0 1 6 2.5a6 6 0 1 0 7.5 7.5z" fill="currentColor"/></svg>"#;
const ICON_LOCKED: &str = r#"<svg viewBox="0 0 16 16" aria-hidden="true"><rect x="3" y="7" width="10" height="7" rx="1.5" fill="currentColor"/><path d="M5.5 7V5a2.5 2.5 0 0 1 5 0v2" fill="none" stroke="currentColor" stroke-width="1.75"/></svg>"#;

/// A lesson's status in the listing: its class, its name for screen
/// readers and as a tooltip, and its icon.
fn lesson_status(t: &Translations, access: Access) -> (&'static str, &'static str, &'static str) {
    match access {
        Access::Done => ("done", t.done, ICON_DONE),
        Access::Open => ("open", t.open, ICON_OPEN),
        // Locked until the visitor logs in, and the reiterations' further
        // rows line up after the icon.
        Access::NeedsLogin
        | Access::NeedsCourse(_)
        | Access::NeedsAnyCourse
        | Access::NeedsPrevious
        | Access::NeedsSet(_)
        | Access::NeedsLesson(_) => ("locked", t.locked, ICON_LOCKED),
        Access::NeedsTomorrow => ("tomorrow", t.opens_tomorrow, ICON_TOMORROW),
    }
}

/// The places of a lesson's movements a visitor has reached, as
/// [`Members::place_videos`] puts them on the page.
struct PlacedVideos<'a> {
    /// For each of the lesson's groups of videos, the places shown where it
    /// is in the text: the lesson's own video, and later places that have
    /// no section of their own.
    groups: Vec<Vec<&'a PlaceVideo>>,
    /// For each shown section on how a movement starts after another, the
    /// places of its movements shown at its end.
    in_starts: Vec<Vec<&'a PlaceVideo>>,
    /// The section that has a group's own video and its notice on sharing.
    notice_in: Option<usize>,
}

/// A section's HTML with the lesson's groups of videos of its movement's
/// places in place of their markers.
fn with_videos(
    t: &Translations,
    lesson: &Lesson,
    body: &str,
    placed: &[Vec<&PlaceVideo>],
    language: Language,
) -> String {
    let mut body = body.to_string();
    for (index, (group, places)) in lesson.video_groups(language).iter().zip(placed).enumerate() {
        let marker = VideoGroup::marker(index);
        if !body.contains(&marker) {
            continue;
        }
        let html = places_shown(t, places, group.notice);
        body = body.replace(&marker, &html.into_string());
    }
    body
}

/// Places of a movement: the lesson's own video, with the notice on sharing
/// if `notice`, or a line linking to the reiteration where it comes later
/// in the form, which has the video.
fn places_shown(t: &Translations, places: &[&PlaceVideo], notice: bool) -> Markup {
    html! {
        @for place in places {
            @match &place.shown {
                Shown::Video(player) => {
                    (PreEscaped(player))
                    @if notice {
                        p.video-notice { (t.video_notice) }
                    }
                },
                Shown::Reiteration { href, title, movements } => p.form-place {
                    (t.in_the_form) " "
                    a href=(href) { (movements_text(t, movements)) ": " (title) }
                },
            }
        }
    }
}

/// A lesson's rows in a list of lessons, each with its movement numbers
/// for a form's lesson. A form's lessons are numbered by the movements they
/// have, one teaching a movement by its first; a lesson named after its
/// movements has a row for each, its number by its name.
fn listing_rows<'a>(
    set: &Set,
    lesson: &'a Lesson,
    language: Language,
) -> Vec<(Option<String>, &'a str)> {
    let names = lesson.names(language);
    if set.kind == Kind::Form && names.len() > 1 && names.len() == lesson.movements.len() {
        lesson
            .movements
            .iter()
            .zip(names)
            .map(|(movement, name)| (Some(movement.to_string()), name))
            .collect()
    } else {
        // A lesson teaching a movement by its first place: the later ones
        // are in the reiterations' rows, in the form's order.
        let numbers = (set.kind == Kind::Form).then(|| {
            if lesson.reiteration {
                movement_numbers(&lesson.movements)
            } else {
                movement_numbers(&lesson.movements[..lesson.movements.len().min(1)])
            }
        });
        vec![(numbers, lesson.title(language))]
    }
}

/// "← After: X, Y": links to the lessons a lesson starts after, at the
/// movements it starts after, for a text without sections on them.
fn after_links(t: &Translations, set: &Set, after: &[(&Lesson, u8)], language: Language) -> Markup {
    html! {
        "← " (t.after_lessons) ": "
        @for (index, (previous, movement)) in after.iter().enumerate() {
            @if index > 0 { ", " }
            a href={ (set_href(set, Some(previous), language)) "#movement-" (movement) } rel="prev" {
                (previous.title(language))
            }
        }
    }
}

/// E.g. "Movement 1" or "Movements 5, 30".
fn movements_text(t: &Translations, movements: &[u8]) -> String {
    let label = if movements.len() == 1 {
        t.movement
    } else {
        t.movements
    };
    format!("{label} {}", movement_numbers(movements))
}

/// E.g. "3, 28, 53" or "11–13": consecutive movements as a range.
fn movement_numbers(movements: &[u8]) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut rest = movements;
    while let Some((&first, _)) = rest.split_first() {
        let run = rest
            .iter()
            .enumerate()
            .take_while(|&(index, &movement)| {
                u8::try_from(index)
                    .ok()
                    .and_then(|index| first.checked_add(index))
                    == Some(movement)
            })
            .count();
        let last = rest[run - 1];
        parts.push(if run > 1 {
            format!("{first}–{last}")
        } else {
            first.to_string()
        });
        rest = &rest[run..];
    }
    parts.join(", ")
}

/// A logged in user's courses and passed lessons.
struct Progress {
    /// The slugs of the forms owned as courses, see [`Learner::courses`].
    courses: HashSet<String>,
    completed: HashSet<String>,
    /// Those passed today, for the pauses between lessons.
    passed_today: HashSet<String>,
    /// The sets in which pauses don't hold the user back.
    skip_pauses: HashSet<String>,
    /// The questions new to the user, see `Accounts::new_questions`.
    new_questions: HashSet<String>,
}

impl Progress {
    fn learner(&self) -> Learner<'_> {
        Learner {
            courses: &self.courses,
            completed: &self.completed,
            passed_today: &self.passed_today,
            skip_pauses: &self.skip_pauses,
        }
    }
}

impl Members {
    /// The progress of `visit`'s user, if logged in.
    async fn progress(&self, visit: &Visit) -> Result<Option<Progress>, Failure> {
        let Some(user) = &visit.user else {
            return Ok(None);
        };
        Ok(Some(Progress {
            courses: self.courses(user),
            completed: self.accounts.completed(user.id).await?,
            passed_today: self
                .accounts
                .completed_since(user.id, day_start(Utc::now()))
                .await?,
            skip_pauses: self.skips_pauses(user),
            new_questions: self.accounts.new_questions(user.id).await?,
        }))
    }

    /// The sets in which pauses don't hold `user` back.
    fn skips_pauses(&self, user: &User) -> HashSet<String> {
        let listed = self
            .skip_pauses
            .get(&user.email.to_lowercase())
            .cloned()
            .unwrap_or_default();
        let turned = self
            .dev_skip_pauses
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let turned: HashSet<String> = turned
            .iter()
            .filter(|(id, _)| *id == user.id)
            .map(|(_, set)| set.clone())
            .collect();
        listed.symmetric_difference(&turned).cloned().collect()
    }

    fn is_guest(&self, user: &User) -> bool {
        self.is_guest_email(&user.email)
    }

    fn is_guest_email(&self, email: &str) -> bool {
        self.guests.contains(&email.to_lowercase())
    }

    /// Whether `user` may open the members' lessons: by a paid membership,
    /// or as a guest.
    fn is_member(&self, user: &User) -> bool {
        user.is_member(Utc::now()) || self.is_guest(user)
    }

    /// The slugs of the forms `user` owns as courses: for now every form
    /// for a member.
    fn courses(&self, user: &User) -> HashSet<String> {
        if !self.is_member(user) {
            return HashSet::new();
        }
        self.course
            .sets()
            .iter()
            .filter(|set| set.kind == Kind::Form)
            .map(|set| set.slug.clone())
            .collect()
    }

    /// Whether `user` has the development tools: everyone logged in, in
    /// development mode, and otherwise the developers.
    fn develops(&self, user: Option<&User>) -> bool {
        user.is_some_and(|user| self.dev || self.developers.contains(&user.email.to_lowercase()))
    }

    fn access(&self, id: LessonId, progress: Option<&Progress>) -> Access {
        self.course
            .access(id, progress.map(Progress::learner).as_ref())
    }

    /// Whether a lesson of the set at `position` opens tomorrow.
    fn waits_tomorrow(&self, position: usize, progress: Option<&Progress>) -> bool {
        let lessons = self.course.sets()[position].lessons.len();
        (0..lessons).any(|lesson| {
            let id = LessonId {
                set: position,
                lesson,
            };
            self.access(id, progress) == Access::NeedsTomorrow
        })
    }

    /// The set's lesson at `position` if the visitor may open it. Only such
    /// lessons are linked, so that walking past a locked lesson doesn't look
    /// like it is open.
    fn open_lesson(
        &self,
        set: usize,
        position: usize,
        progress: Option<&Progress>,
    ) -> Option<&Lesson> {
        let id = LessonId {
            set,
            lesson: position,
        };
        self.course
            .lesson(id)
            .filter(|_| self.access(id, progress).is_open())
    }

    /// The lessons teaching the movements `lesson` starts after, each with
    /// the movement, as far as the visitor may see them: earlier lessons that
    /// are open, and later ones passed.
    fn after_lessons(
        &self,
        id: LessonId,
        lesson: &Lesson,
        progress: Option<&Progress>,
    ) -> Vec<(&Lesson, u8)> {
        lesson
            .after
            .iter()
            .filter_map(|&(position, movement)| {
                let shown = if position < id.lesson {
                    self.open_lesson(id.set, position, progress)
                } else {
                    self.unpassed(id.set, Some(position), progress)
                        .is_none()
                        .then(|| self.open_lesson(id.set, position, progress))
                        .flatten()
                };
                shown.map(|shown| (shown, movement))
            })
            .collect()
    }

    /// A lesson's text, first the ways into its movement: the sections on
    /// how it starts after another, without those waiting for later lessons
    /// not passed yet, or if the text has none, links to the lessons it
    /// starts after. Then the rest of the text.
    fn lesson_text(
        &self,
        t: &Translations,
        id: LessonId,
        lesson: &Lesson,
        progress: Option<&Progress>,
        language: Language,
    ) -> Markup {
        let Some(set) = self.course.sets().get(id.set) else {
            return html! {};
        };
        let sections = lesson.text(language);
        let shown = |section: &&Section| {
            self.unpassed(id.set, section.opens_after, progress)
                .is_none()
        };
        let has_starts = sections.iter().any(|section| section.starts_after);
        let after = if has_starts {
            Vec::new()
        } else {
            self.after_lessons(id, lesson, progress)
        };
        let starts: Vec<&Section> = sections
            .iter()
            .filter(|section| section.starts_after)
            .filter(shown)
            .collect();
        let placed = self.place_videos(id, lesson, &starts, progress, language);
        html! {
            @if !after.is_empty() {
                p.lesson-after { (after_links(t, set, &after, language)) }
            }
            @for (index, (section, places)) in starts.iter().zip(&placed.in_starts).enumerate() {
                (PreEscaped(&section.heading))
                (PreEscaped(with_videos(t, lesson, &section.body, &placed.groups, language)))
                (places_shown(t, places, placed.notice_in == Some(index)))
            }
            @for section in sections.iter().filter(|section| !section.starts_after) {
                (PreEscaped(&section.heading))
                (PreEscaped(with_videos(t, lesson, &section.body, &placed.groups, language)))
            }
        }
    }

    /// Where the places of the lesson's movements that the visitor has
    /// reached go on the page: each in the shown section on how its
    /// movement starts after another (`starts`), or else where its group is
    /// in the text; the lesson's own video first, later places as links.
    fn place_videos<'a>(
        &self,
        id: LessonId,
        lesson: &'a Lesson,
        starts: &[&Section],
        progress: Option<&Progress>,
        language: Language,
    ) -> PlacedVideos<'a> {
        let mut placed = PlacedVideos {
            groups: Vec::new(),
            in_starts: vec![Vec::new(); starts.len()],
            notice_in: None,
        };
        for group in lesson.video_groups(language) {
            let reached: Vec<&PlaceVideo> = group
                .videos
                .iter()
                .filter(|video| {
                    video.reached_with.is_none_or(|position| {
                        self.access(
                            LessonId {
                                set: id.set,
                                lesson: position,
                            },
                            progress,
                        )
                        .is_open()
                    })
                })
                .collect();
            let mut kept = Vec::new();
            for video in reached {
                let home = starts
                    .iter()
                    .position(|section| section.movements.contains(&video.movement));
                match home {
                    Some(index) => {
                        if group.notice && matches!(video.shown, Shown::Video(_)) {
                            placed.notice_in = Some(index);
                        }
                        placed.in_starts[index].push(video);
                    }
                    None => kept.push(video),
                }
            }
            placed.groups.push(kept);
        }
        placed
    }

    /// The set's lesson at `position`, if any and not passed yet: a section
    /// of a lesson text waiting for it stays hidden.
    fn unpassed(
        &self,
        set: usize,
        position: Option<usize>,
        progress: Option<&Progress>,
    ) -> Option<&Lesson> {
        let lesson = self.course.lesson(LessonId {
            set,
            lesson: position?,
        })?;
        let passed = progress.is_some_and(|progress| progress.completed.contains(&lesson.key));
        (!passed).then_some(lesson)
    }

    /// Where a member waiting for an earlier lesson goes on from: the first
    /// lesson of the set that is open and not passed yet.
    fn resume_lesson(&self, set: usize, progress: Option<&Progress>) -> Option<&Lesson> {
        let count = self.course.sets().get(set)?.lessons.len();
        (0..count).find_map(|position| {
            let id = LessonId {
                set,
                lesson: position,
            };
            (self.access(id, progress) == Access::Open)
                .then(|| self.course.lesson(id))
                .flatten()
        })
    }

    /// Whether `user` can pass a lesson of a form by marking it practiced.
    fn can_mark_done(&self, lesson: &Lesson, user: &User) -> bool {
        match lesson.passing {
            Some(Passing::Practice) => true,
            Some(_) => self.develops(Some(user)),
            None => false,
        }
    }

    /// Why a locked lesson or set isn't open yet, with links to what opens it.
    fn lock_text(&self, t: &Translations, language: Language, access: Access) -> Markup {
        match access {
            Access::NeedsCourse(_) | Access::NeedsAnyCourse => {
                let join = format!("{}#membership", href("/account", language));
                linked_markup(t.needs_membership, &[("join", join.as_str(), t.join_link)])
            }
            Access::NeedsSet(set) => {
                let Some(set) = self.course.sets().get(set) else {
                    return html! {};
                };
                let link = set_href(set, None, language);
                linked_markup(t.needs_set, &[("set", link.as_str(), set.title(language))])
            }
            Access::NeedsLesson(id) => {
                let (Some(set), Some(lesson)) =
                    (self.course.sets().get(id.set), self.course.lesson(id))
                else {
                    return html! {};
                };
                let link = set_href(set, Some(lesson), language);
                linked_markup(
                    t.needs_lesson,
                    &[("lesson", link.as_str(), lesson.title(language))],
                )
            }
            Access::NeedsPrevious => html! { (t.needs_previous) },
            Access::NeedsTomorrow => html! { (t.needs_tomorrow) (next_day_reload(Utc::now())) },
            Access::Open | Access::Done | Access::NeedsLogin => html! {},
        }
    }
}

/// For a page that says a class opens tomorrow: a script that reloads it
/// once the next day for pauses has begun, at [`day_start`]'s time, so
/// that one left open overnight opens the class without a refresh.
fn next_day_reload(now: chrono::DateTime<Utc>) -> Markup {
    // A day from 4:00 to 4:00 is 23 to 25 hours long: 26 hours after one
    // begins is always in the next.
    let next = day_start(day_start(now) + Duration::hours(26));
    // A second late, so that the page reloaded is surely of the new day.
    let seconds = (next - now).num_seconds() + 1;
    html! { script src=(crate::assets::url("next-day.js")) data-in=(seconds) defer {} }
}

fn needs_login(t: &Translations, language: Language) -> Markup {
    let login = href("/login", language);
    let register = href("/register", language);
    html! {
        p {
            (linked_markup(t.needs_login, &[
                ("login", login.as_str(), t.login_inline),
                ("register", register.as_str(), t.register_inline),
            ]))
        }
    }
}

/// The sets with how far the visitor has got in each.
async fn course_page(
    State(members): State<Arc<Members>>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Page {
    let visit = members.visit(query, &headers).await?;
    if visit.preview && visit.user.is_none() {
        return Ok(redirect("/login", visit.language));
    }
    let progress = members.progress(&visit).await?;
    let (language, t) = (visit.language, &visit.t);
    let status = |position: usize, set: &Set| -> Markup {
        let total = set.lessons.len();
        let count = match set.kind {
            Kind::Form => t.lesson_count,
            Kind::Practices => t.practice_count,
        };
        let Some(progress) = &progress else {
            return html! { (count.replace("{count}", &total.to_string())) };
        };
        if let Some(required) = members.course.missing_set(position, &progress.completed) {
            return members.lock_text(t, language, Access::NeedsSet(required));
        }
        let passed = members.course.passed(position, &progress.completed);
        match set.kind {
            Kind::Practices => html! { (count.replace("{count}", &total.to_string())) },
            Kind::Form if passed == total => html! { (t.set_finished) },
            Kind::Form => html! {
                (t.set_progress
                    .replace("{passed}", &passed.to_string())
                    .replace("{total}", &total.to_string()))
            },
        }
    };
    Ok((
        page_headers(),
        page(
            &visit,
            "/lessons",
            t.lessons_title,
            &html! {
                h2 { (t.lessons_title) }
                @let intro = members.course.intro(language, visit.user.is_some());
                @if !intro.is_empty() {
                    div.lesson-text.course-intro { (PreEscaped(intro)) }
                }
                @if visit.user.is_none() {
                    (needs_login(t, language))
                }
                (new_questions_note(t, members.course.sets(), progress.as_ref(), language))
                // The practices are in the navigation.
                ul.lessons {
                    @for (position, set) in members.course.sets().iter().enumerate().filter(|(_, set)| set.kind == Kind::Form) {
                        li {
                            a href=(set_href(set, None, language)) { (set.title(language)) }
                            span.lesson-meta { " · " (status(position, set)) }
                        }
                    }
                }
                p.private-class {
                    (linked_markup(t.private_class, &[("class", &href("/", language), t.private_class_link)]))
                }
            },
        ),
    )
        .into_response())
}

/// A set's lessons, and which of them the visitor may open.
async fn set_page(
    State(members): State<Arc<Members>>,
    UrlPath(set_slug): UrlPath<String>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Page {
    let visit = members.visit(query, &headers).await?;
    let language = visit.language;
    if visit.preview && visit.user.is_none() {
        return Ok(redirect("/login", language));
    }
    let Some((position, set)) = members.course.find_set(&set_slug) else {
        return Ok(not_found(language));
    };
    let progress = members.progress(&visit).await?;
    let t = &visit.t;
    let missing = progress
        .as_ref()
        .and_then(|progress| members.course.missing_set(position, &progress.completed));
    let passed_note = set_passed_line(&members.course, position, progress.as_ref(), t);
    let developer = members.develops(visit.user.as_ref());
    let item = |lesson_position: usize, lesson: &Lesson| {
        let id = LessonId {
            set: position,
            lesson: lesson_position,
        };
        let access = members.access(id, progress.as_ref());
        let (class, label, icon) = lesson_status(t, access);
        // Locked lessons aren't linked, so that walking past them doesn't
        // look possible, except in development, for their progress tools.
        let linked = access.is_open() || developer;
        let href = linked.then(|| set_href(set, Some(lesson), language));
        let rows = listing_rows(set, lesson, language);
        html! {
            li class=(class) {
                @for (index, (numbers, name)) in rows.iter().enumerate() {
                    @if let Some(numbers) = numbers {
                        span.movement-numbers { (numbers) }
                    }
                    span.lesson-entry.continued[index > 0] {
                        @if index == 0 {
                            span.lesson-status.(class) role="img" aria-label=(label) title=(label) {
                                (PreEscaped(icon))
                            }
                        }
                        @if let Some(href) = &href {
                            a href=(href) { (name) }
                        } @else {
                            (name)
                        }
                        @if index == 0 {
                            (lesson_meta(t, lesson, access, developer, new_questions(lesson, progress.as_ref()).len()))
                        }
                    }
                }
            }
        }
    };
    Ok((
        page_headers(),
        page(
            &visit,
            &format!("/lessons/{}", set.slug),
            set.title(language),
            &html! {
                h2 { (set.title(language)) }
                @if members.waits_tomorrow(position, progress.as_ref()) { (next_day_reload(Utc::now())) }
                @let intro = set.intro(language, visit.user.is_some());
                @if !intro.is_empty() {
                    div.lesson-text.set-intro { (PreEscaped(intro)) }
                }
                @if visit.user.is_none() {
                    (needs_login(t, language))
                }
                @if let Some(required) = missing {
                    p { (members.lock_text(t, language, Access::NeedsSet(required))) }
                }
                @if let Some(note) = &passed_note { (note) }
                (new_questions_note(t, std::slice::from_ref(set), progress.as_ref(), language))
                (names_link(&members, position, progress.as_ref(), language, t))
                @if set.kind == Kind::Form {
                    ol.lessons.by-movement {
                        @for (lesson_position, lesson) in set.lessons.iter().enumerate() {
                            (item(lesson_position, lesson))
                        }
                    }
                } @else {
                    ul.lessons {
                        @for (lesson_position, lesson) in set.lessons.iter().enumerate() {
                            (item(lesson_position, lesson))
                        }
                    }
                }
                // Back to the forms; practices are in the navigation.
                @if set.kind == Kind::Form {
                    @if let Some(progress) = progress.as_ref().filter(|_| developer) {
                        (dev_skip_pauses_button(set, progress.skip_pauses.contains(&set.slug), language))
                    }
                    p.lesson-nav {
                        a href=(href("/lessons", language)) { (t.lessons_title) }
                    }
                }
            },
        ),
    )
        .into_response())
}

/// The blog's search, to which a movement's English name is added.
const BLOG_SEARCH: &str = "https://www.taichiwayfarer.com/search?q=";

/// Under a movement's own lesson in a form, or an exercise, a link to what
/// the blog has written about it: a search for its English name, the blog's
/// language.
fn blog_link(t: &Translations, set: &Set, lesson: &Lesson, language: Language) -> Markup {
    let name = lesson.title(Language::En);
    let text = if set.kind == Kind::Form {
        t.blog_posts
    } else {
        t.blog_posts_exercise
    };
    html! {
        @if !lesson.reiteration {
            p.blog-link {
                a href={ (BLOG_SEARCH) (urlencoding::encode(name)) } {
                    (text.replace("{name}", lesson.title(language)))
                }
            }
        }
    }
}

/// The lessons of the form at `position` whose names the visitor can
/// practice: passed, and with names in Chinese too.
fn passed_names<'a>(
    members: &'a Members,
    position: usize,
    progress: Option<&Progress>,
) -> Vec<&'a Lesson> {
    let set = &members.course.sets()[position];
    set.lessons
        .iter()
        .enumerate()
        .filter(|&(lesson, entry)| {
            names::practiced(entry)
                && members.access(
                    LessonId {
                        set: position,
                        lesson,
                    },
                    progress,
                ) == Access::Done
        })
        .map(|(_, lesson)| lesson)
        .collect()
}

/// On a form's page, the way to practice the names of its movements, once
/// there are enough passed to practice.
fn names_link(
    members: &Members,
    position: usize,
    progress: Option<&Progress>,
    language: Language,
    t: &Translations,
) -> Markup {
    let set = &members.course.sets()[position];
    let enough =
        set.kind == Kind::Form && passed_names(members, position, progress).len() >= names::ENOUGH;
    html! {
        @if enough {
            p.names-link {
                a href=(href(&format!("/lessons/{}/names", set.slug), language)) { (t.names_link) }
            }
        }
    }
}

/// A round of practice on the names of the movements passed in a form, or
/// with a round's answers given (`m0=<lesson>&d0=<direction>&a0=<lesson
/// chosen>`, and so on), how they went. The form is sent with GET: nothing
/// is stored.
async fn names_page(
    State(members): State<Arc<Members>>,
    UrlPath(set_slug): UrlPath<String>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    given: Result<Query<Vec<(String, String)>>, QueryRejection>,
    headers: HeaderMap,
) -> Page {
    let visit = members.visit(query, &headers).await?;
    let language = visit.language;
    if visit.user.is_none() {
        return Ok(redirect("/login", language));
    }
    let Some((position, set)) = members
        .course
        .find_set(&set_slug)
        .filter(|(_, set)| set.kind == Kind::Form)
    else {
        return Ok(not_found(language));
    };
    let progress = members.progress(&visit).await?;
    let passed = passed_names(&members, position, progress.as_ref());
    let t = &visit.t;
    let given = given.map(|Query(given)| given).unwrap_or_default();
    let answered = answered_names(&passed, &given);
    let path = format!("/lessons/{}/names", set.slug);
    let content = html! {
        p.lesson-meta {
            a href=(set_href(set, None, language)) { (set.title(language)) }
        }
        h2 { (t.names_title) }
        p { (t.names_intro) }
        @if passed.len() < names::ENOUGH {
            p { (t.names_too_few) }
        } @else if !answered.is_empty() {
            (names_results(t, &answered, language))
            p.names-again {
                a.button href=(href(&path, language)) { (t.names_again) }
            }
        } @else {
            (names_form(t, &path, &names::round(&passed, language, random_below), language))
        }
    };
    Ok((page_headers(), page(&visit, &path, t.names_title, &content)).into_response())
}

/// A round's answers, from `given`: each question's lesson, direction and
/// the lesson chosen, those among `passed` only.
fn answered_names<'a>(
    passed: &[&'a Lesson],
    given: &[(String, String)],
) -> Vec<(&'a Lesson, Direction, &'a Lesson)> {
    let value = |key: String| {
        given
            .iter()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| value.as_str())
    };
    let lesson = |slug: Option<&str>| {
        passed
            .iter()
            .copied()
            .find(|lesson| Some(lesson.slug.as_str()) == slug)
    };
    (0..names::ROUND)
        .filter_map(|index| {
            Some((
                lesson(value(format!("m{index}")))?,
                Direction::from_code(value(format!("d{index}"))?)?,
                lesson(value(format!("a{index}")))?,
            ))
        })
        .collect()
}

/// A movement's name in `form`: Chinese characters and pinyin marked as
/// such, for screen readers and fonts.
fn name_markup(lesson: &Lesson, form: NameForm, language: Language) -> Markup {
    let name = names::name(lesson, form, language).unwrap_or_default();
    html! {
        @match form {
            NameForm::Name => strong { (name) },
            NameForm::Chinese => span.name-chinese lang="zh" { (name) },
            NameForm::Pinyin => em lang="zh-Latn-pinyin" { (name) },
        }
    }
}

/// `template` with its `{name}` as `name`.
fn with_name(template: &str, name: &Markup) -> Markup {
    let (before, after) = template.split_once("{name}").unwrap_or((template, ""));
    html! { (before) (name) (after) }
}

/// What a question on `lesson`'s name asks.
fn names_prompt(
    t: &Translations,
    lesson: &Lesson,
    direction: Direction,
    language: Language,
) -> Markup {
    let template = match direction.asked() {
        NameForm::Name => t.names_which,
        NameForm::Chinese => t.names_characters,
        NameForm::Pinyin => t.names_pinyin,
    };
    with_name(template, &name_markup(lesson, direction.shown(), language))
}

fn names_form(
    t: &Translations,
    path: &str,
    round: &[names::Question<'_>],
    language: Language,
) -> Markup {
    html! {
        form.quiz.names method="get" action=(path) {
            input type="hidden" name="lang" value=(language.code());
            @for (index, question) in round.iter().enumerate() {
                input type="hidden" name={ "m" (index) } value=(question.lesson.slug);
                input type="hidden" name={ "d" (index) } value=(question.direction.code());
                fieldset {
                    legend { (names_prompt(t, question.lesson, question.direction, language)) }
                    @for option in &question.options {
                        label {
                            input type="radio" name={ "a" (index) } value=(option.slug) required;
                            " " (name_markup(option, question.direction.asked(), language))
                        }
                    }
                }
            }
            button type="submit" { (t.quiz_answer) }
        }
    }
}

fn names_results(
    t: &Translations,
    answered: &[(&Lesson, Direction, &Lesson)],
    language: Language,
) -> Markup {
    let right = answered
        .iter()
        .filter(|(lesson, direction, chosen)| names::is_right(lesson, chosen, *direction, language))
        .count();
    let score = t
        .names_score
        .replace("{right}", &right.to_string())
        .replace("{count}", &answered.len().to_string());
    html! {
        p.names-score role="status" { (score) }
        ol.names-results {
            @for &(lesson, direction, chosen) in answered {
                @let asked = direction.asked();
                li {
                    (names_prompt(t, lesson, direction, language))
                    br;
                    (name_markup(chosen, asked, language)) " "
                    @if names::is_right(lesson, chosen, direction, language) {
                        span.names-right { "✓ " (t.names_right) }
                    } @else {
                        span.names-wrong { "✗ " (with_name(t.names_wrong, &name_markup(lesson, asked, language))) }
                    }
                }
            }
        }
    }
}

/// `?quiz=wrong` or `?quiz=right` on a lesson page after an answer to its
/// quiz; after a wrong one, also the answers to the questions answered
/// right, as `answer_quiz` takes them, to choose them again in the form.
const QUIZ_WRONG: &str = "wrong";
const QUIZ_RIGHT: &str = "right";

async fn lesson_page(
    State(members): State<Arc<Members>>,
    UrlPath((set_slug, lesson_slug)): UrlPath<(String, String)>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    given: Result<Query<Vec<(String, String)>>, QueryRejection>,
    headers: HeaderMap,
) -> Page {
    let given = given.map(|Query(given)| given).unwrap_or_default();
    let quiz = |outcome: &str| given.contains(&("quiz".to_string(), outcome.to_string()));
    let (wrong_answer, right_answer) = (quiz(QUIZ_WRONG), quiz(QUIZ_RIGHT));
    let visit = members.visit(query, &headers).await?;
    let language = visit.language;
    let Some((id, lesson)) = members.course.find(&set_slug, &lesson_slug) else {
        return Ok(not_found(language));
    };
    let set = &members.course.sets()[id.set];
    let progress = members.progress(&visit).await?;
    let access = members.access(id, progress.as_ref());
    if access == Access::NeedsLogin {
        return Ok(redirect("/login", language));
    }
    let t = &visit.t;
    // A form's lessons go in order, on to the next once this one is passed,
    // linked even if it isn't open yet; practices are each on their own.
    let in_order = set.kind == Kind::Form && access == Access::Done;
    let next = set.lessons.get(id.lesson + 1).filter(|_| in_order);
    // Passed today, before a pause: the next lesson waits for tomorrow.
    let next_id = LessonId {
        lesson: id.lesson + 1,
        ..id
    };
    let paused =
        next.is_some() && members.access(next_id, progress.as_ref()) == Access::NeedsTomorrow;
    // The set's last lesson, passed with every other: the set is passed.
    let set_passed = id.lesson + 1 == set.lessons.len()
        && access == Access::Done
        && progress
            .as_ref()
            .is_some_and(|progress| members.course.finished(id.set, &progress.completed));
    let resume = (access == Access::NeedsPrevious)
        .then(|| members.resume_lesson(id.set, progress.as_ref()))
        .flatten();
    let content = html! {
        p.lesson-meta {
            a href=(set_href(set, None, language)) { (set.title(language)) }
            @if set.kind == Kind::Form {
                " · " (movements_text(t, &lesson.movements))
            }
            @if lesson.free { " · " (t.free) }
        }
        (lesson_heading(lesson, language))
        @if access.is_open() {
            div.lesson-text { (members.lesson_text(t, id, lesson, progress.as_ref(), language)) }
            (blog_link(t, set, lesson, language))
            @if let Some(passing) = lesson.passing {
                @if access == Access::Done {
                    (passed_lesson(t, set, lesson, progress.as_ref(), language, (right_answer, wrong_answer)))
                    @if paused {
                        (pause_note(&html! { (t.pause_today) (next_day_reload(Utc::now())) }))
                    }
                    @if set_passed {
                        (set_passed_note(&members.course, id.set, progress.as_ref(), t, language))
                    }
                } @else if passing == Passing::Quiz {
                    (quiz_form(t, set, lesson, &all_questions(lesson), language, wrong_answer.then_some(given.as_slice())))
                }
                @if access != Access::Done && passing == Passing::Practice {
                    form.email-form method="post" action=(href(&format!("/lessons/{}/{}/complete", set.slug, lesson.slug), language)) {
                        button type="submit" { (t.mark_done) }
                    }
                }
            }
        } @else {
            @if access == Access::NeedsTomorrow {
                (waiting_lesson(t, set, id, &members.lock_text(t, language, access), language))
            } @else {
                p { (members.lock_text(t, language, access)) }
            }
            @if let Some(resume) = resume {
                @let link = set_href(set, Some(resume), language);
                p { (linked_markup(t.continue_from, &[("lesson", link.as_str(), resume.title(language))])) }
            }
        }
        @if let Some(next) = next {
            (next_link(t, set, next, paused, language))
        }
        @if members.develops(visit.user.as_ref()) && lesson.passing.is_some() {
            (dev_progress_tools(set, lesson, access, language))
        }
    };
    let status = if access.is_open() {
        StatusCode::OK
    } else {
        StatusCode::FORBIDDEN
    };
    Ok((
        status,
        page_headers(),
        page(
            &visit,
            &format!("/lessons/{}/{}", set.slug, lesson.slug),
            lesson.title(language),
            &content,
        ),
    )
        .into_response())
}

/// Developers only, see `Members::develops`: buttons on a lesson of a form to change the progress
/// in its set, see `dev_progress`.
fn dev_progress_tools(set: &Set, lesson: &Lesson, access: Access, language: Language) -> Markup {
    let path = format!("/lessons/{}/{}", set.slug, lesson.slug);
    let action = href(&format!("{path}/dev"), language);
    let button = |value: &str, label: &str| {
        html! { button type="submit" name="action" value=(value) { (label) } }
    };
    // Passing a lesson as its quiz would, today, so that a pause after it
    // holds back the next one; a lesson passed by practice has its own
    // button for that.
    let today = access == Access::Open && lesson.passing != Some(Passing::Practice);
    html! {
        form.email-form.dev-tools method="post" action=(action) {
            @if today {
                button type="submit" formaction=(href(&format!("{path}/complete"), language)) {
                    "Development: mark practiced today"
                }
            }
            (button(DEV_START_HERE, "Development: start the set here"))
            (button(DEV_NEXT_DAY, "Development: pretend it's tomorrow"))
        }
    }
}

/// The `action` of a development button on a lesson, see `dev_progress`.
#[derive(Deserialize)]
struct DevProgressForm {
    action: String,
}

/// The lessons before this one practiced, this and the rest not: where a
/// student reaching it would be.
const DEV_START_HERE: &str = "start-here";
const DEV_NEXT_DAY: &str = "next-day";

/// Developers only, see `Members::develops`: changes the progress in a lesson's set, to try a far
/// place in the course without passing every lesson before it, and to try
/// one again. Lessons marked here count as passed yesterday, so that no
/// pause holds back the next one; "pretend it's tomorrow" moves all the
/// times lessons were passed a day back, as if a night had gone by.
async fn dev_progress(
    State(members): State<Arc<Members>>,
    UrlPath((set_slug, lesson_slug)): UrlPath<(String, String)>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
    Form(form): Form<DevProgressForm>,
) -> Page {
    let visit = members.visit(query, &headers).await?;
    let language = visit.language;
    let Some((id, lesson)) = members.course.find(&set_slug, &lesson_slug) else {
        return Ok(not_found(language));
    };
    let Some(user) = visit
        .user
        .as_ref()
        .filter(|user| members.develops(Some(user)))
    else {
        return Ok(not_found(language));
    };
    let set = &members.course.sets()[id.set];
    let keys = |lessons: &[Lesson]| -> Vec<String> {
        lessons
            .iter()
            .filter(|lesson| lesson.passing.is_some())
            .map(|lesson| lesson.key.clone())
            .collect()
    };
    let (to_pass, to_unpass) = match form.action.as_str() {
        DEV_START_HERE => (
            keys(&set.lessons[..id.lesson]),
            keys(&set.lessons[id.lesson..]),
        ),
        DEV_NEXT_DAY => {
            members.accounts.complete_a_day_earlier(user.id).await?;
            (vec![], vec![])
        }
        _ => return Ok(StatusCode::BAD_REQUEST.into_response()),
    };
    let yesterday = Utc::now() - Duration::days(1);
    for key in &to_pass {
        members.accounts.complete(user.id, key, yesterday).await?;
    }
    let to_unpass: Vec<&str> = to_unpass.iter().map(String::as_str).collect();
    members.accounts.uncomplete(user.id, &to_unpass).await?;
    Ok(Redirect::to(&set_href(set, Some(lesson), language)).into_response())
}

/// What follows a lesson's name in the list of lessons: whether it has
/// questions new to the member, whether it's free or opens tomorrow, and
/// for developers, how many questions its quiz has,
/// to see where quizzes are still missing.
fn lesson_meta(
    t: &Translations,
    lesson: &Lesson,
    access: Access,
    developer: bool,
    new: usize,
) -> Markup {
    let questions = lesson.questions.len();
    html! {
        @if new > 0 {
            span.lesson-meta.new-questions {
                " · " @if new == 1 { (t.new_question) } @else { (t.new_questions) }
            }
        }
        @if lesson.free {
            span.lesson-meta { " · " (t.free) }
        }
        @if access == Access::NeedsTomorrow {
            span.lesson-meta.tomorrow { " · " (t.opens_tomorrow) }
        }
        @if developer && questions > 0 {
            span.lesson-meta {
                " · " (questions) @if questions == 1 { " question" } @else { " questions" }
            }
        }
    }
}

/// Developers only, see `Members::develops`: the button on a form's page for `dev_skip_pauses`.
fn dev_skip_pauses_button(set: &Set, skipping: bool, language: Language) -> Markup {
    html! {
        form.email-form method="post" action=(href(&format!("/lessons/{}/dev-skip-pauses", set.slug), language)) {
            button type="submit" {
                @if skipping {
                    "Development: stop skipping this set's pauses"
                } @else {
                    "Development: skip this set's pauses"
                }
            }
        }
    }
}

/// Developers only, see `Members::develops`: turns skipping a set's pauses on or off for the user,
/// until a restart, as if `SKIP_PAUSES_FILE` listed them for it or didn't.
async fn dev_skip_pauses(
    State(members): State<Arc<Members>>,
    UrlPath(set_slug): UrlPath<String>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Page {
    let visit = members.visit(query, &headers).await?;
    let language = visit.language;
    let Some((_, set)) = members.course.find_set(&set_slug) else {
        return Ok(not_found(language));
    };
    let Some(user) = visit
        .user
        .as_ref()
        .filter(|user| members.develops(Some(user)))
    else {
        return Ok(not_found(language));
    };
    {
        let mut turned = members
            .dev_skip_pauses
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = (user.id, set.slug.clone());
        if !turned.remove(&entry) {
            turned.insert(entry);
        }
    }
    Ok(Redirect::to(&set_href(set, None, language)).into_response())
}

/// What a lesson waiting for tomorrow shows: a link back to the lesson
/// passed today, before the pause, and `note` on why it waits.
fn waiting_lesson(
    t: &Translations,
    set: &Set,
    id: LessonId,
    note: &Markup,
    language: Language,
) -> Markup {
    let previous = id
        .lesson
        .checked_sub(1)
        .and_then(|previous| set.lessons.get(previous));
    html! {
        @if let Some(previous) = previous {
            p.lesson-after {
                "← " (t.after_lessons) ": "
                a href=(set_href(set, Some(previous), language)) rel="prev" { (previous.title(language)) }
            }
        }
        (pause_note(note))
    }
}

/// "Next: X →" under a passed lesson; X isn't linked while it waits for
/// tomorrow, as in the list of lessons.
fn next_link(
    t: &Translations,
    set: &Set,
    next: &Lesson,
    paused: bool,
    language: Language,
) -> Markup {
    html! {
        @if paused {
            p.lesson-nav.lesson-next.waiting {
                (t.next_lesson) ": " (next.title(language))
            }
        } @else {
            p.lesson-nav.lesson-next {
                (t.next_lesson) ": "
                a href=(set_href(set, Some(next), language)) rel="next" { (next.title(language)) }
                " →"
            }
        }
    }
}

/// On a form's page once the whole set is passed, a line saying so.
fn set_passed_line(
    course: &Course,
    set: usize,
    progress: Option<&Progress>,
    t: &Translations,
) -> Option<Markup> {
    let form = course.sets()[set].kind == Kind::Form;
    progress
        .filter(|progress| form && course.finished(set, &progress.completed))
        .map(|_| {
            html! {
                p.lesson-passed {
                    span.lesson-status.done { (PreEscaped(ICON_DONE)) }
                    (t.set_passed_short)
                }
            }
        })
}

/// On a set's last lesson once the whole set is passed: the set's own text
/// for it, or a short congratulation, and links to the sets it opened.
fn set_passed_note(
    course: &Course,
    set: usize,
    progress: Option<&Progress>,
    t: &Translations,
    language: Language,
) -> Markup {
    let text = course.sets()[set].done_text(language);
    let opened = progress.map_or_else(Vec::new, |progress| {
        course.opened_by(set, &progress.completed)
    });
    html! {
        div.set-passed {
            @if text.is_empty() {
                p { (t.set_passed) }
            } @else {
                div.lesson-text { (PreEscaped(text)) }
            }
        }
        @for opened in opened {
            @let opened = &course.sets()[opened];
            p.lesson-nav.lesson-next {
                (t.next_lesson) ": "
                a href=(set_href(opened, None, language)) { (opened.title(language)) }
                " →"
            }
        }
    }
}

/// A note on a pause between lessons, with a moon.
fn pause_note(text: &Markup) -> Markup {
    html! {
        p.lesson-pause {
            span.lesson-status.tomorrow { (PreEscaped(ICON_TOMORROW)) }
            span { (text) }
        }
    }
}

/// All of a quiz lesson's questions, with their numbers in it.
fn all_questions(lesson: &Lesson) -> Vec<(usize, &Question)> {
    lesson.questions.iter().enumerate().collect()
}

/// The questions of `lesson` new to the member, with their numbers in its
/// quiz.
fn new_questions<'a>(
    lesson: &'a Lesson,
    progress: Option<&Progress>,
) -> Vec<(usize, &'a Question)> {
    lesson
        .questions
        .iter()
        .enumerate()
        .filter(|(_, question)| {
            progress.is_some_and(|progress| progress.new_questions.contains(&question.key))
        })
        .collect()
}

/// A lesson's title, and its name in Chinese characters and pinyin if it
/// has one.
fn lesson_heading(lesson: &Lesson, language: Language) -> Markup {
    html! {
        h2 {
            (lesson.title(language))
            // On a line of its own, kept whole
            @if let Some((chinese, pinyin)) = &lesson.chinese {
                " "
                span.lesson-chinese {
                    span lang="zh" { (chinese) }
                    " " em lang="zh-Latn-pinyin" { (pinyin) }
                }
            }
        }
    }
}

/// That a lesson is passed, "Right!" first after its quiz was answered
/// right, then the questions added to it since, to answer: only these are
/// asked, and they hold nothing back. `(right, wrong)`: whether the last
/// answers were right, or wrong.
fn passed_lesson(
    t: &Translations,
    set: &Set,
    lesson: &Lesson,
    progress: Option<&Progress>,
    language: Language,
    (right, wrong): (bool, bool),
) -> Markup {
    let new = new_questions(lesson, progress);
    html! {
        p.lesson-passed #passed {
            span.lesson-status.done { (PreEscaped(ICON_DONE)) }
            @if right { (t.quiz_right) " " }
            (t.lesson_done)
        }
        @if !new.is_empty() {
            h3 #new { @if new.len() == 1 { (t.new_question) } @else { (t.new_questions) } }
            (quiz_form(t, set, lesson, &new, language, wrong.then_some(&[])))
        }
    }
}

/// Where the member's new questions are among the lessons of `sets`, with
/// a link to the first lesson with one; nothing without them.
fn new_questions_note(
    t: &Translations,
    sets: &[Set],
    progress: Option<&Progress>,
    language: Language,
) -> Markup {
    let mut count = 0;
    let mut first = None;
    for set in sets {
        for lesson in &set.lessons {
            let new = new_questions(lesson, progress).len();
            if new > 0 && first.is_none() {
                first = Some((set, lesson));
            }
            count += new;
        }
    }
    let Some((set, lesson)) = first else {
        return html! {};
    };
    let link = format!("{}#new", set_href(set, Some(lesson), language));
    let text = if count == 1 {
        t.new_question_in.to_string()
    } else {
        t.new_questions_from.replace("{count}", &count.to_string())
    };
    html! {
        p.new-questions {
            (linked_markup(&text, &[("lesson", link.as_str(), lesson.title(language))]))
        }
    }
}

/// A quiz lesson's questions, each with its choices in a random order.
/// After a wrong answer, `kept` has the answers to choose again: those to
/// the questions answered right.
fn quiz_form(
    t: &Translations,
    set: &Set,
    lesson: &Lesson,
    questions: &[(usize, &Question)],
    language: Language,
    kept: Option<&[(String, String)]>,
) -> Markup {
    let kept_values = |name: &str| -> Vec<&str> {
        kept.unwrap_or_default()
            .iter()
            .filter(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
            .collect()
    };
    let action = href(
        &format!("/lessons/{}/{}/answer", set.slug, lesson.slug),
        language,
    );
    html! {
        form.quiz #quiz method="post" action=(action) {
            @if kept.is_some() {
                p.error role="alert" { (t.quiz_wrong) }
            }
            @for &(number, question) in questions {
                @let name = format!("q{number}");
                @let kept = kept_values(&name);
                fieldset {
                    legend { (question.text(language)) }
                    @if question.places().is_some() {
                        // One list per place, all of the same name: the
                        // form sends them in order. Numbered for an order;
                        // otherwise a kept answer goes to the list with it.
                        @for (index, choices) in set.place_choices(question, QUIZ_OTHER_CHOICES, random_below).iter().enumerate() {
                            @let chosen = if question.ordered() {
                                kept.get(index).copied()
                            } else {
                                kept.iter().copied().find(|value| choices.iter().any(|choice| choice.value == *value))
                            };
                            label.place {
                                @if question.ordered() { (index + 1) ". " }
                                select name=(name) required {
                                    option value="" { (t.quiz_choose) }
                                    @for choice in choices {
                                        option value=(choice.value) selected[chosen == Some(choice.value)] {
                                            (choice.title(language))
                                        }
                                    }
                                }
                            }
                        }
                    } @else {
                        @for choice in &set.choices(question, QUIZ_OTHER_CHOICES, random_below) {
                            label {
                                input type="radio" name=(name) value=(choice.value) required
                                    checked[kept.first() == Some(&choice.value)];
                                " " (choice.title(language))
                            }
                        }
                    }
                }
            }
            button type="submit" { (t.quiz_answer) }
        }
    }
}

/// A random number below `n`, or 0 if there's no randomness to be had.
fn random_below(n: usize) -> usize {
    let mut bytes = [0; 8];
    match getrandom::fill(&mut bytes) {
        Ok(()) => usize::try_from(u64::from_le_bytes(bytes) % n.max(1) as u64).unwrap_or(0),
        Err(_) => 0,
    }
}

/// A video a lesson's text shows, for those who may open the lesson. The
/// browser asks for it in parts (Range requests) as it plays and seeks.
async fn lesson_video(
    State(members): State<Arc<Members>>,
    UrlPath((set_slug, lesson_slug, file)): UrlPath<(String, String, String)>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    request: Request,
) -> Page {
    let visit = members.visit(query, request.headers()).await?;
    let language = visit.language;
    let Some((id, lesson)) = members.course.find(&set_slug, &lesson_slug) else {
        return Ok(not_found(language));
    };
    let progress = members.progress(&visit).await?;
    match members.access(id, progress.as_ref()) {
        access if access.is_open() => {}
        Access::NeedsLogin => return Ok(redirect("/login", language)),
        _ => return Ok(StatusCode::FORBIDDEN.into_response()),
    }
    let Some(path) = lesson.video(&file) else {
        return Ok(not_found(language));
    };
    Ok(serve_video(path, request).await)
}

/// A video the course's intro shows, for those logged in.
async fn course_video(
    State(members): State<Arc<Members>>,
    UrlPath(file): UrlPath<String>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    request: Request,
) -> Page {
    let visit = members.visit(query, request.headers()).await?;
    let language = visit.language;
    if visit.user.is_none() {
        return Ok(redirect("/login", language));
    }
    let Some(path) = members.course.video(&file) else {
        return Ok(not_found(language));
    };
    Ok(serve_video(path, request).await)
}

/// A video a set's intro shows, for those logged in.
async fn set_video(
    State(members): State<Arc<Members>>,
    UrlPath((set_slug, file)): UrlPath<(String, String)>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    request: Request,
) -> Page {
    let visit = members.visit(query, request.headers()).await?;
    let language = visit.language;
    let Some((position, set)) = members.course.find_set(&set_slug) else {
        return Ok(not_found(language));
    };
    if visit.user.is_none() {
        return Ok(redirect("/login", language));
    }
    if let Some(path) = set.video(&file) {
        return Ok(serve_video(path, request).await);
    }
    // The videos of the set's text for passing it, for those who have.
    let passed = members
        .progress(&visit)
        .await?
        .is_some_and(|progress| members.course.finished(position, &progress.completed));
    match set.done_video(&file).filter(|_| passed) {
        Some(path) => Ok(serve_video(path, request).await),
        None => Ok(not_found(language)),
    }
}

/// The video file at `path`, in the parts the browser asks for (Range
/// requests) as it plays and seeks. The browser may keep it, but asks each
/// time whether it may still use it, so the access to it is checked anew;
/// an unchanged file is answered "not modified", without sending it again.
async fn serve_video(path: PathBuf, request: Request) -> Response {
    let Ok(mut response) = ServeFile::new(path).oneshot(request).await;
    let response_headers = response.headers_mut();
    for (name, value) in page_headers() {
        response_headers.insert(name, value);
    }
    response_headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    response_headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("inline"),
    );
    response.into_response()
}

async fn complete_lesson(
    State(members): State<Arc<Members>>,
    UrlPath((set_slug, lesson_slug)): UrlPath<(String, String)>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Page {
    let visit = members.visit(query, &headers).await?;
    let language = visit.language;
    let Some((id, lesson)) = members.course.find(&set_slug, &lesson_slug) else {
        return Ok(not_found(language));
    };
    let Some(user) = &visit.user else {
        return Ok(redirect("/login", language));
    };
    let set = &members.course.sets()[id.set];
    let progress = members.progress(&visit).await?;
    if members.access(id, progress.as_ref()) != Access::Open || !members.can_mark_done(lesson, user)
    {
        // Passed already, locked, or passed some other way: back to the lesson.
        return Ok(Redirect::to(&set_href(set, Some(lesson), language)).into_response());
    }
    pass_lesson(&members, user, set, id, lesson, language).await
}

/// Marks `lesson` passed, and goes on to the next lesson, or after the last
/// one, back to it, which says when the whole set is passed and links to
/// the sets that opened.
async fn pass_lesson(
    members: &Members,
    user: &User,
    set: &Set,
    id: LessonId,
    lesson: &Lesson,
    language: Language,
) -> Page {
    members
        .accounts
        .complete(user.id, &lesson.key, Utc::now())
        .await?;
    if let Some(next) = set.lessons.get(id.lesson + 1) {
        return Ok(Redirect::to(&set_href(set, Some(next), language)).into_response());
    }
    // The last lesson: back to it, where passing the whole set shows.
    let link = set_href(set, Some(lesson), language);
    Ok(Redirect::to(&format!("{link}#passed")).into_response())
}

/// The answers to a quiz: the value of the choice made for each question,
/// as q0, q1 and so on, a question putting things in order sending its
/// name once for each place. On a lesson passed already, the answers to
/// its new questions: each answered right is recorded, the lesson staying
/// passed whatever the answers.
async fn answer_quiz(
    State(members): State<Arc<Members>>,
    UrlPath((set_slug, lesson_slug)): UrlPath<(String, String)>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
    Form(answers): Form<Vec<(String, String)>>,
) -> Page {
    let visit = members.visit(query, &headers).await?;
    let language = visit.language;
    let Some((id, lesson)) = members.course.find(&set_slug, &lesson_slug) else {
        return Ok(not_found(language));
    };
    let Some(user) = &visit.user else {
        return Ok(redirect("/login", language));
    };
    let set = &members.course.sets()[id.set];
    let progress = members.progress(&visit).await?;
    let access = members.access(id, progress.as_ref());
    let review = access == Access::Done;
    let asked = if review {
        new_questions(lesson, progress.as_ref())
    } else {
        all_questions(lesson)
    };
    if !(access == Access::Open || review) || asked.is_empty() {
        // Locked, no quiz, or passed with nothing new: back to the lesson.
        return Ok(Redirect::to(&set_href(set, Some(lesson), language)).into_response());
    }
    // The answers to the questions answered right, kept for the form.
    let mut kept = Vec::new();
    let mut right = true;
    for (number, question) in asked {
        let name = format!("q{number}");
        let values: Vec<&str> = answers
            .iter()
            .filter(|(key, _)| *key == name)
            .map(|(_, value)| value.as_str())
            .collect();
        if set.is_right(question, &values) {
            if review {
                members
                    .accounts
                    .answer_question(user.id, &question.key, Utc::now())
                    .await?;
            }
            for value in values {
                kept.push(format!("&{name}={}", urlencoding::encode(value)));
            }
        } else {
            right = false;
        }
    }
    if !right {
        let link = set_href(set, Some(lesson), language);
        return Ok(
            Redirect::to(&format!("{link}&quiz={QUIZ_WRONG}{}#quiz", kept.concat()))
                .into_response(),
        );
    }
    if !review {
        members
            .accounts
            .complete(user.id, &lesson.key, Utc::now())
            .await?;
    }
    // Back to the lesson, which says so and links to the next.
    let link = set_href(set, Some(lesson), language);
    Ok(Redirect::to(&format!("{link}&quiz={QUIZ_RIGHT}#passed")).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use lettre::transport::stub::AsyncStubTransport;
    use tower::ServiceExt;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    struct Site {
        app: Router,
        members: Arc<Members>,
        outbox: AsyncStubTransport,
    }

    async fn members(
        dev: bool,
        outbox: &AsyncStubTransport,
        stripe: Option<Stripe>,
    ) -> Result<Arc<Members>, Box<dyn std::error::Error>> {
        Ok(Arc::new(Members {
            course: Course::load(Path::new("tests/lessons"))?,
            accounts: Accounts::new(crate::db::in_memory().await?),
            mailer: Mailer::Stub(outbox.clone()),
            from: mail::DEFAULT_FROM.parse()?,
            site_url: "https://example.test".to_string(),
            dev,
            stripe,
            guests: HashSet::new(),
            developers: HashSet::new(),
            preview: false,
            skip_pauses: HashMap::new(),
            dev_skip_pauses: std::sync::Mutex::default(),
            sending: std::sync::atomic::AtomicUsize::new(0),
            subscribing: tokio::sync::Mutex::new(()),
            admin: Some("admin@example.test".parse()?),
            notified: std::sync::Mutex::default(),
        }))
    }

    async fn site(dev: bool) -> Result<Site, Box<dyn std::error::Error>> {
        site_with(dev, AsyncStubTransport::new_ok(), None).await
    }

    async fn site_with(
        dev: bool,
        outbox: AsyncStubTransport,
        stripe: Option<Stripe>,
    ) -> Result<Site, Box<dyn std::error::Error>> {
        let members = members(dev, &outbox, stripe).await?;
        let app = crate::app(
            Path::new("dist"),
            dev,
            "https://example.test",
            Some(members.clone()),
        );
        Ok(Site {
            app,
            members,
            outbox,
        })
    }

    struct Reply {
        status: StatusCode,
        headers: HeaderMap,
        body: String,
    }

    impl Reply {
        fn location(&self) -> &str {
            self.headers
                .get(header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
        }

        /// The session secret set by the reply, if any.
        fn session(&self) -> Option<String> {
            let cookie = self.headers.get(header::SET_COOKIE)?.to_str().ok()?;
            let value = cookie.strip_prefix("session=")?.split(';').next()?;
            (!value.is_empty()).then(|| value.to_string())
        }
    }

    impl Site {
        async fn request(
            &self,
            method: &str,
            uri: &str,
            session: Option<&str>,
            form: Option<&str>,
        ) -> Result<Reply, Box<dyn std::error::Error>> {
            let mut request = Request::builder().method(method).uri(uri);
            if let Some(session) = session {
                request = request.header(header::COOKIE, format!("theme=dark; session={session}"));
            }
            if form.is_some() {
                // As browsers send them with a form.
                request = request
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .header(header::ORIGIN, "https://example.test");
            }
            let body = form.map_or_else(Body::empty, |form| Body::from(form.to_string()));
            let response = self.app.clone().oneshot(request.body(body)?).await?;
            let status = response.status();
            let headers = response.headers().clone();
            let body = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
            Ok(Reply {
                status,
                headers,
                body: String::from_utf8_lossy(&body).into_owned(),
            })
        }

        async fn get(
            &self,
            uri: &str,
            session: Option<&str>,
        ) -> Result<Reply, Box<dyn std::error::Error>> {
            self.request("GET", uri, session, None).await
        }

        async fn post(
            &self,
            uri: &str,
            session: Option<&str>,
            form: &str,
        ) -> Result<Reply, Box<dyn std::error::Error>> {
            self.request("POST", uri, session, Some(form)).await
        }

        /// Waits for the emails being sent in the background.
        async fn emails_sent(&self) {
            self.members
                .finish_sending(std::time::Duration::from_secs(5))
                .await;
        }

        /// The secrets in the links of the emails sent so far.
        async fn sent_tokens(&self) -> Vec<String> {
            self.emails_sent().await;
            self.outbox
                .messages()
                .await
                .iter()
                .filter_map(|(_, raw)| {
                    // Undo quoted-printable line breaks and escapes.
                    let raw = raw.replace("=\r\n", "").replace("=3D", "=");
                    let start = raw.find("token=")? + "token=".len();
                    Some(raw[start..start + 64].to_string())
                })
                .collect()
        }

        /// Registers `email` and logs in, returning the session secret.
        async fn register(&self, email: &str) -> Result<String, Box<dyn std::error::Error>> {
            let before = self.sent_tokens().await.len();
            let reply = self
                .post(
                    "/register?lang=en",
                    None,
                    &format!("email={email}&terms=yes"),
                )
                .await?;
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
            let tokens = self.sent_tokens().await;
            assert_eq!(tokens.len(), before + 1);
            let token = tokens.last().ok_or("no email")?;
            let reply = self
                .post("/login/confirm?lang=en", None, &format!("token={token}"))
                .await?;
            assert_eq!(reply.status, StatusCode::SEE_OTHER);
            assert_eq!(reply.location(), "/lessons?lang=en");
            Ok(reply.session().ok_or("no session cookie")?)
        }
    }

    /// A site before the launch, with ann@example.fi as the only guest.
    async fn preview_site() -> Result<Site, Box<dyn std::error::Error>> {
        let outbox = AsyncStubTransport::new_ok();
        let mut members =
            Arc::try_unwrap(members(false, &outbox, None).await?).map_err(|_| "shared")?;
        members.guests = read_addresses("# Friends\n\nAnn@Example.fi\n")?;
        members.preview = true;
        let members = Arc::new(members);
        let app = crate::app(
            Path::new("dist"),
            false,
            "https://example.test",
            Some(members.clone()),
        );
        Ok(Site {
            app,
            members,
            outbox,
        })
    }

    #[test]
    fn students_skipping_pauses_are_read_with_their_sets() -> TestResult {
        let course = Course::load(Path::new("tests/lessons"))?;
        let read = |text| read_skip_pauses(text, &course);
        assert_eq!(
            read(
                "# Tung school\n\n Ann@Example.fi  slow-set fast-set\nbob@example.fi slow-set\nann@example.fi slow-set\n"
            )?,
            HashMap::from([
                (
                    "ann@example.fi".to_string(),
                    HashSet::from(["slow-set".to_string(), "fast-set".to_string()])
                ),
                (
                    "bob@example.fi".to_string(),
                    HashSet::from(["slow-set".to_string()])
                ),
            ])
        );
        let error = |text| read(text).err().unwrap_or_default();
        assert!(error("ann@example.fi\n").contains("no sets after the address"));
        assert!(error("ann@example.fi slow-sets\n").contains("no set \"slow-sets\" in the course"));
        assert!(error("ann slow-set\n").contains("not an email address"));
        Ok(())
    }

    #[tokio::test]
    async fn students_skipping_a_sets_pauses_go_on_at_once() -> TestResult {
        let outbox = AsyncStubTransport::new_ok();
        let mut members =
            Arc::try_unwrap(members(false, &outbox, None).await?).map_err(|_| "shared")?;
        members.skip_pauses = read_skip_pauses("ann@example.fi slow-set\n", &members.course)?;
        let members = Arc::new(members);
        let app = crate::app(
            Path::new("dist"),
            false,
            "https://example.test",
            Some(members.clone()),
        );
        let site = Site {
            app,
            members,
            outbox,
        };
        let session = site.register("ann@example.fi").await?;
        let user = site
            .members
            .accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        site.members
            .accounts
            .set_member_until(user.id, Some(Utc::now() + Duration::days(30)))
            .await?;
        for lesson in ["slow-set/preparation", "slow-set/opening"] {
            site.members
                .accounts
                .complete(user.id, lesson, Utc::now())
                .await?;
        }

        // Opening pauses, but not for Ann: no note, and Single Whip is open.
        let reply = site
            .get("/lessons/slow-set/opening?lang=en", Some(&session))
            .await?;
        assert!(!reply.body.contains("lesson-pause"));
        assert!(reply.body.contains(r#"rel="next">Single Whip</a>"#));
        let reply = site
            .get("/lessons/slow-set/single-whip?lang=en", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::OK);
        assert!(reply.body.contains("Hook the hand"));
        Ok(())
    }

    #[test]
    fn addresses_are_read_one_per_line() {
        assert_eq!(
            read_addresses("ann@example.fi\n  # a note\n\n BOB@example.fi \n"),
            Ok(HashSet::from([
                "ann@example.fi".to_string(),
                "bob@example.fi".to_string()
            ]))
        );
        assert!(read_addresses("ann@example.fi\nnot an address\n").is_err());
    }

    #[tokio::test]
    async fn before_the_launch_only_guests_register_and_see_the_lessons() -> TestResult {
        let site = preview_site().await?;

        // Visitors see nothing of the course. Logging in still points to
        // registering, as guests come to log in before they have an account.
        for uri in ["/lessons?lang=en", "/lessons/slow-set?lang=en"] {
            let reply = site.get(uri, None).await?;
            assert_eq!(reply.location(), "/login?lang=en", "{uri}");
        }
        let reply = site.get("/login?lang=en", None).await?;
        assert!(
            reply
                .body
                .contains(r#"No account yet? <a href="/register?lang=en">"#)
        );
        let reply = site.get("/register?lang=en", None).await?;
        assert!(
            reply
                .body
                .contains("The classes are open only to invited guests for now.")
        );

        // Others are told the same as guests, but get no email.
        let reply = site
            .post(
                "/register?lang=en",
                None,
                "email=bob%40example.fi&terms=yes",
            )
            .await?;
        assert_eq!(reply.status, StatusCode::OK);
        assert!(
            reply
                .body
                .contains("A link to finish registering is on its way")
        );
        assert_eq!(site.sent_tokens().await.len(), 0);

        // A guest registers, and has the members' lessons open, free.
        let session = site.register("ann@example.fi").await?;
        let user = site
            .members
            .accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        assert!(!user.is_member(Utc::now()));
        site.members
            .accounts
            .complete(user.id, "slow-set/opening", Utc::now() - Duration::days(1))
            .await?;
        let reply = site
            .get("/lessons/slow-set/single-whip?lang=en", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::OK);
        assert!(reply.body.contains("Hook the hand"));
        let reply = site.get("/account?lang=en", Some(&session)).await?;
        assert!(
            reply
                .body
                .contains("You are a guest: all the classes are open to you, free.")
        );
        Ok(())
    }

    /// An account unused for nearly two years gets one warning, and is
    /// deleted a month later; a paid membership keeps it, as does coming
    /// back after the warning
    #[tokio::test]
    async fn warns_then_deletes_an_unused_account() -> TestResult {
        let site = site(false).await?;
        let accounts = &site.members.accounts;
        let now = Utc::now();
        let long_ago = now - accounts::INACTIVE_AFTER + accounts::WARNING_AHEAD - Duration::days(1);
        let id = |email: &'static str| async move {
            accounts
                .user_by_email(email)
                .await
                .map(|user| user.map(|user| user.id))
        };

        site.register("gone@example.test").await?;
        let gone = id("gone@example.test").await?.ok_or("no user")?;
        accounts.set_last_seen(gone, long_ago).await?;
        site.register("paying@example.test").await?;
        let paying = id("paying@example.test").await?.ok_or("no user")?;
        accounts.set_last_seen(paying, long_ago).await?;
        accounts
            .set_member_until(paying, Some(now + Duration::days(300)))
            .await?;
        let back_session = site.register("back@example.test").await?;
        let back = id("back@example.test").await?.ok_or("no user")?;
        accounts.set_last_seen(back, long_ago).await?;

        let sent = site.outbox.messages().await.len();
        site.members.sweep_inactive(now).await?;
        let messages = site.outbox.messages().await;
        let warnings: Vec<_> = messages[sent..]
            .iter()
            .map(|(envelope, raw)| (envelope.to().to_vec(), raw))
            .collect();
        assert_eq!(warnings.len(), 2, "gone and back, not paying");
        assert!(
            warnings
                .iter()
                .all(|(_, raw)| raw.contains("will be deleted"))
        );
        // Once only
        site.members.sweep_inactive(now).await?;
        assert_eq!(site.outbox.messages().await.len(), sent + 2);

        // Back comes back, which keeps the account
        let page = site.get("/account?lang=en", Some(&back_session)).await?;
        assert_eq!(page.status, StatusCode::OK);

        // Not before the warning's month is out
        site.members
            .sweep_inactive(now + Duration::days(29))
            .await?;
        assert!(id("gone@example.test").await?.is_some());
        let later = now + accounts::WARNING_AHEAD + Duration::days(1);
        site.members.sweep_inactive(later).await?;
        assert!(id("gone@example.test").await?.is_none(), "deleted");
        assert!(
            id("paying@example.test").await?.is_some(),
            "a member's kept"
        );
        assert!(id("back@example.test").await?.is_some(), "came back");
        Ok(())
    }

    /// A member can download everything stored about them, and only they
    #[tokio::test]
    async fn downloads_a_members_own_data() -> TestResult {
        let site = site(false).await?;
        let reply = site.get("/account/data?lang=en", None).await?;
        assert_eq!(reply.status, StatusCode::SEE_OTHER);
        assert_eq!(reply.location(), "/login?lang=en");

        let session = site.register("anna@example.test").await?;
        let user = site
            .members
            .accounts
            .user_by_email("anna@example.test")
            .await?
            .ok_or("no user")?;
        site.members
            .accounts
            .complete(user.id, "slow-set/opening", Utc::now() - Duration::days(1))
            .await?;
        let page = site.get("/account?lang=en", Some(&session)).await?;
        assert!(page.body.contains("Download your data"), "{}", page.body);

        let reply = site.get("/account/data?lang=en", Some(&session)).await?;
        assert_eq!(reply.status, StatusCode::OK);
        let disposition = reply
            .headers
            .get(header::CONTENT_DISPOSITION)
            .ok_or("no disposition")?;
        assert!(disposition.to_str()?.starts_with("attachment"));
        assert_eq!(
            reply.headers.get(header::CACHE_CONTROL).ok_or("cached")?,
            "no-store"
        );
        let data: serde_json::Value = serde_json::from_str(&reply.body)?;
        assert_eq!(data["account"]["email"], "anna@example.test");
        assert_eq!(data["lessons_passed"][0]["lesson"], "slow-set/opening");
        assert_eq!(data["logged_in_browsers"].as_array().map(Vec::len), Some(1));
        assert!(data["membership"]["paid_until"].is_null());
        Ok(())
    }

    #[test]
    fn movement_numbers_join_consecutive_ones_into_ranges() {
        assert_eq!(movement_numbers(&[1]), "1");
        assert_eq!(movement_numbers(&[2, 3]), "2–3");
        assert_eq!(movement_numbers(&[3, 28, 53]), "3, 28, 53");
        assert_eq!(movement_numbers(&[7, 9, 10, 11, 13]), "7, 9–11, 13");
        assert_eq!(movement_numbers(&[62, 63, 64, 65, 66, 67, 68]), "62–68");
        assert_eq!(movement_numbers(&[]), "");
        assert_eq!(movement_numbers(&[254, 255]), "254–255");
        assert_eq!(movement_numbers(&[255]), "255");
    }

    #[test]
    fn dates_are_written_as_usual_in_each_language() {
        assert_eq!(date("2026-12-04T10:00:00Z", Language::Fi), "4.12.2026");
        assert_eq!(date("2026-12-04T10:00:00Z", Language::En), "2026-12-04");
    }

    #[tokio::test]
    async fn registering_sends_a_link_that_logs_in() -> TestResult {
        let site = site(false).await?;
        let reply = site.get("/register?lang=fi", None).await?;
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.headers[header::CACHE_CONTROL], "private, no-store");
        assert!(
            reply
                .body
                .contains(r#"<form class="email-form" method="post" action="/register?lang=fi">"#)
        );

        let reply = site
            .post(
                "/register?lang=fi",
                None,
                "email=ann%40example.fi&terms=yes",
            )
            .await?;
        assert!(
            reply
                .body
                .contains("Linkki rekisteröitymisen viimeistelyyn on matkalla")
        );
        site.emails_sent().await;
        let messages = site.outbox.messages().await;
        let (envelope, raw) = messages.first().ok_or("no email")?;
        assert_eq!(
            envelope
                .to()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["ann@example.fi"]
        );
        assert!(
            raw.contains("https://example.test/login/confirm?token="),
            "{raw}"
        );
        let token = site.sent_tokens().await.pop().ok_or("no token")?;

        // Opening the link only shows a button, so a mail service checking
        // the link doesn't use it up.
        let reply = site
            .get(&format!("/login/confirm?token={token}&lang=fi"), None)
            .await?;
        assert!(reply.body.contains(&format!(
            r#"<input type="hidden" name="token" value="{token}">"#
        )));
        let reply = site
            .post("/login/confirm?lang=fi", None, &format!("token={token}"))
            .await?;
        assert_eq!(reply.status, StatusCode::SEE_OTHER);
        assert_eq!(reply.location(), "/lessons?lang=fi");
        let cookie = reply.headers[header::SET_COOKIE].to_str()?;
        assert!(
            cookie.ends_with("; Path=/; Max-Age=2592000; HttpOnly; SameSite=Lax; Secure"),
            "{cookie}"
        );
        let session = reply.session().ok_or("no session")?;

        let reply = site.get("/account?lang=en", Some(&session)).await?;
        assert!(
            reply
                .body
                .contains("Logged in as <strong>ann@example.fi</strong>")
        );
        assert!(!reply.body.contains("Development"));

        // The link works once.
        let reply = site
            .post("/login/confirm?lang=en", None, &format!("token={token}"))
            .await?;
        assert_eq!(reply.status, StatusCode::GONE);
        assert!(
            reply
                .body
                .contains(r#"<a href="/login?lang=en">Ask for a new link</a>"#)
        );
        Ok(())
    }

    #[tokio::test]
    async fn login_tells_nothing_about_who_has_an_account() -> TestResult {
        let site = site(false).await?;
        let reply = site
            .post("/login?lang=en", None, "email=nobody%40example.fi")
            .await?;
        assert_eq!(reply.status, StatusCode::OK);
        assert!(
            reply
                .body
                .contains("If there is an account for this address")
        );
        assert_eq!(site.sent_tokens().await, [] as [std::string::String; 0]);

        site.register("ann@example.fi").await?;
        let reply = site
            .post("/login?lang=en", None, "email=ann%40example.fi")
            .await?;
        assert!(
            reply
                .body
                .contains("If there is an account for this address")
        );
        assert_eq!(site.sent_tokens().await.len(), 2);
        Ok(())
    }

    #[tokio::test]
    async fn invalid_addresses_are_asked_again() -> TestResult {
        let site = site(false).await?;
        let reply = site
            .post("/register?lang=en", None, "email=ann%40&terms=yes")
            .await?;
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(reply.body.contains("Please check the email address."));
        assert!(reply.body.contains(r#"value="ann@""#));
        assert_eq!(site.sent_tokens().await, [] as [std::string::String; 0]);
        Ok(())
    }

    #[tokio::test]
    async fn another_site_cant_confirm_a_login() -> TestResult {
        let site = site(false).await?;
        site.post(
            "/register?lang=en",
            None,
            "email=ann%40example.fi&terms=yes",
        )
        .await?;
        let token = site.sent_tokens().await.pop().ok_or("no email")?;
        let confirm = |headers: &[(&str, &str)]| {
            let mut request = Request::builder()
                .method("POST")
                .uri("/login/confirm?lang=en")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
            for (name, value) in headers {
                request = request.header(*name, *value);
            }
            let request = request.body(Body::from(format!("token={token}")));
            let app = site.app.clone();
            async move { Ok::<_, Box<dyn std::error::Error>>(app.oneshot(request?).await?) }
        };
        for headers in [
            &[("sec-fetch-site", "cross-site")][..],
            &[("sec-fetch-site", "same-site")],
            &[("origin", "https://evil.test")],
            // Neither: it can't be told where it came from.
            &[],
        ] {
            let response = confirm(headers).await?;
            assert_eq!(response.status(), StatusCode::SEE_OTHER);
            assert!(response.headers().get(header::SET_COOKIE).is_none());
            let location = response
                .headers()
                .get(header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default();
            assert_eq!(location, format!("/login/confirm?lang=en&token={token}"));
        }
        // The link still works from the site's own page.
        let response = confirm(&[
            ("sec-fetch-site", "same-origin"),
            ("origin", "https://example.test"),
        ])
        .await?;
        assert!(response.headers().get(header::SET_COOKIE).is_some());
        Ok(())
    }

    #[tokio::test]
    async fn failed_emails_can_be_asked_again_at_once() -> TestResult {
        let site = site_with(false, AsyncStubTransport::new_error(), None).await?;
        // Twice: the failed link doesn't count as sent moments ago.
        for _ in 0..2 {
            let reply = site
                .post(
                    "/register?lang=en",
                    None,
                    "email=ann%40example.fi&terms=yes",
                )
                .await?;
            // The same page as when it goes, telling nothing.
            assert_eq!(reply.status, StatusCode::OK);
            assert!(reply.body.contains("Check your email"), "{}", reply.body);
            site.emails_sent().await;
        }
        assert_eq!(site.outbox.messages().await.len(), 2);
        Ok(())
    }

    #[tokio::test]
    async fn visitors_see_the_lessons_but_must_log_in_to_open_them() -> TestResult {
        let site = site(false).await?;
        let reply = site.get("/lessons?lang=en", None).await?;
        assert!(reply.body.contains(r#"<li><a href="/lessons/slow-set?lang=en">Slow Set</a><span class="lesson-meta"> · 3 classes</span></li>"#));
        assert!(reply.body.contains(r#"<p class="private-class">There is also always the option of a <a href="/?lang=en">private online class</a> by video call.</p>"#), "{}", reply.body);
        assert_eq!(reply.status, StatusCode::OK);
        assert!(reply.body.contains(r#"<a href="/login?lang=en">Log in</a> or <a href="/register?lang=en">register</a> to start the classes."#));
        let reply = site.get("/lessons/slow-set?lang=en", None).await?;
        assert_eq!(reply.status, StatusCode::OK);
        // Locked, until they log in
        assert!(reply.body.contains(&format!(
            r#"<ol class="lessons by-movement"><li class="locked"><span class="movement-numbers">1</span><span class="lesson-entry"><span class="lesson-status locked" role="img" aria-label="Locked" title="Locked">{ICON_LOCKED}</span>Preparation<span class="lesson-meta"> · Free</span></span></li><li class="locked"><span class="movement-numbers">2</span>"#
        )));
        assert!(
            !reply
                .body
                .contains(r#"href="/lessons/slow-set/preparation"#)
        );

        for uri in ["/lessons/slow-set/preparation?lang=en", "/account?lang=en"] {
            let reply = site.get(uri, None).await?;
            assert_eq!(reply.status, StatusCode::SEE_OTHER, "{uri}");
            assert_eq!(reply.location(), "/login?lang=en", "{uri}");
        }
        let reply = site
            .post("/lessons/slow-set/preparation/complete?lang=en", None, "")
            .await?;
        assert_eq!(reply.location(), "/login?lang=en");
        let reply = site.get("/lessons/missing?lang=fi", None).await?;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        Ok(())
    }

    #[tokio::test]
    async fn free_lessons_are_open_and_paid_ones_wait_for_membership() -> TestResult {
        let site = site(false).await?;
        let session = site.register("ann@example.fi").await?;
        let reply = site
            .get("/lessons/slow-set?lang=en", Some(&session))
            .await?;
        assert!(
            reply
                .body
                .contains(r#"<a href="/lessons/slow-set/preparation?lang=en">Preparation</a>"#)
        );
        // Free, but in order: Opening waits for Preparation to be passed.
        assert!(
            !reply
                .body
                .contains(r#"<a href="/lessons/slow-set/opening?lang=en">"#)
        );
        let reply = site
            .get("/lessons/slow-set/opening?lang=en", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
        let ann = site
            .members
            .accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        site.members
            .accounts
            .complete(ann.id, "slow-set/preparation", Utc::now())
            .await?;
        let reply = site
            .get("/lessons/slow-set?lang=en", Some(&session))
            .await?;
        assert!(
            reply
                .body
                .contains(r#"<a href="/lessons/slow-set/opening?lang=en">Opening</a>"#)
        );
        assert!(reply.body.contains(
            &format!(r#"<li class="locked"><span class="movement-numbers">5</span><span class="lesson-entry"><span class="lesson-status locked" role="img" aria-label="Locked" title="Locked">{ICON_LOCKED}</span>Single Whip</span></li>"#)
        ));

        let reply = site
            .get("/lessons/slow-set/opening?lang=en", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::OK);
        assert!(reply.body.contains(
            r#"<p class="lesson-meta"><a href="/lessons/slow-set?lang=en">Slow Set</a> · Movements 2–3 · Free</p><h2>Opening</h2><div class="lesson-text"><p class="lesson-after">← After: <a href="/lessons/slow-set/preparation?lang=en#movement-1" rel="prev">Preparation</a></p>"#
        ));
        assert!(
            reply
                .body
                .contains("Preparation</a></p><p>Raise the arms.</p>")
        );
        assert!(reply.body.contains(r#"<form class="quiz""#));
        // Quizzes aren't made yet, so outside development there is no way to pass it.
        assert!(!reply.body.contains("Mark as practiced"));
        // Single Whip waits for this one to be passed, so it isn't linked.
        assert!(!reply.body.contains(r#"rel="next""#));
        assert!(
            reply
                .body
                .contains(r#"<a href="/lessons/slow-set/opening?lang=fi" lang="fi">"#)
        );

        let reply = site
            .get("/lessons/slow-set/single-whip?lang=en", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
        assert!(reply.body.contains("This class is for members."));
        assert!(!reply.body.contains("Hook the hand"));
        Ok(())
    }

    #[tokio::test]
    async fn members_pass_lessons_in_order() -> TestResult {
        let site = site(false).await?;
        let session = site.register("ann@example.fi").await?;
        let user = site
            .members
            .accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        site.members
            .accounts
            .set_member_until(user.id, Some(Utc::now() + Duration::days(30)))
            .await?;

        let reply = site
            .get("/lessons/slow-set/single-whip?lang=en", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
        assert!(
            reply
                .body
                .contains("opens when you have passed the one before it")
        );
        // It points to where to go on from.
        assert!(reply.body.contains(
            r#"<p>Continue from <a href="/lessons/slow-set/preparation?lang=en">Preparation</a>.</p>"#
        ));

        let reply = site
            .get("/lessons/slow-set/preparation?lang=fi", Some(&session))
            .await?;
        assert!(reply.body.contains("<h3>Jalat</h3>"));
        // What the blog has on the movement, searched by its English name
        assert!(reply.body.contains(r#"<p class="blog-link"><a href="https://www.taichiwayfarer.com/search?q=Preparation">Lue liikkeestä lisää Tai Chi Wayfarer -blogista (englanniksi)</a></p>"#), "{}", reply.body);
        // The name in Chinese characters and pinyin, by the title
        assert!(reply.body.contains(r#"<h2>Valmistautuminen <span class="lesson-chinese"><span lang="zh">预备式</span> <em lang="zh-Latn-pinyin">Yùbèi shì</em></span></h2>"#), "{}", reply.body);
        assert!(reply.body.contains(r#"<form class="email-form" method="post" action="/lessons/slow-set/preparation/complete?lang=fi"><button type="submit">Merkitse harjoitelluksi</button></form>"#));
        let reply = site
            .post(
                "/lessons/slow-set/preparation/complete?lang=fi",
                Some(&session),
                "",
            )
            .await?;
        assert_eq!(reply.location(), "/lessons/slow-set/opening?lang=fi");
        let reply = site
            .get("/lessons/slow-set/preparation?lang=en", Some(&session))
            .await?;
        assert!(reply.body.contains("You have passed this class."));
        assert!(
            reply
                .body
                .contains(r#"<a href="/lessons/slow-set/opening?lang=en" rel="next">"#)
        );

        // A quiz lesson can't be marked practiced outside development.
        let reply = site
            .post(
                "/lessons/slow-set/opening/complete?lang=en",
                Some(&session),
                "",
            )
            .await?;
        assert_eq!(reply.location(), "/lessons/slow-set/opening?lang=en");
        assert_eq!(site.members.accounts.completed(user.id).await?.len(), 1);

        site.members
            .accounts
            .complete(user.id, "slow-set/opening", Utc::now() - Duration::days(1))
            .await?;
        let reply = site
            .get("/lessons/slow-set/single-whip?lang=en", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::OK);
        assert!(reply.body.contains("Hook the hand"));
        let reply = site
            .get("/lessons/slow-set?lang=en", Some(&session))
            .await?;
        assert!(reply.body.contains(&format!(r#"<li class="done"><span class="movement-numbers">1</span><span class="lesson-entry"><span class="lesson-status done" role="img" aria-label="Passed" title="Passed">{ICON_DONE}</span><a href="/lessons/slow-set/preparation?lang=en">Preparation</a><span class="lesson-meta"> · Free</span></span></li>"#)));
        Ok(())
    }

    #[tokio::test]
    async fn quiz_lessons_pass_with_the_right_answer() -> TestResult {
        let site = site(false).await?;
        let session = site.register("ann@example.fi").await?;
        let user = site
            .members
            .accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        site.members
            .accounts
            .complete(user.id, "slow-set/preparation", Utc::now())
            .await?;

        // A quiz lesson asks its questions, its answer among other lessons.
        let reply = site
            .get("/lessons/slow-set/opening?lang=en", Some(&session))
            .await?;
        assert!(reply.body.contains(r#"<form class="quiz" id="quiz" method="post" action="/lessons/slow-set/opening/answer?lang=en"><fieldset><legend>What's the name of the next movement?</legend>"#), "{}", reply.body);
        assert!(reply.body.contains(
            r#"<input type="radio" name="q0" value="single-whip" required> Single Whip</label>"#
        ));
        assert!(
            reply
                .body
                .contains(r#"value="preparation" required> Preparation</label>"#)
        );
        assert!(!reply.body.contains("Not quite"));
        // A wrong answer leads back to the quiz, the lesson not passed.
        let reply = site
            .post(
                "/lessons/slow-set/opening/answer?lang=en",
                Some(&session),
                "q0=preparation&q1=To+shoulder+height",
            )
            .await?;
        // The question answered right is kept, chosen again in the form.
        assert_eq!(
            reply.location(),
            "/lessons/slow-set/opening?lang=en&quiz=wrong&q1=To%20shoulder%20height#quiz"
        );
        let reply = site
            .get(
                "/lessons/slow-set/opening?lang=fi&quiz=wrong&q1=To%20shoulder%20height",
                Some(&session),
            )
            .await?;
        assert!(
            reply
                .body
                .contains(r#"value="To shoulder height" required checked>"#),
            "{}",
            reply.body
        );
        assert_eq!(reply.body.matches(" checked>").count(), 1);
        assert!(
            reply
                .body
                .contains(r#"<p class="error" role="alert">Ei aivan. Yritä uudelleen.</p>"#)
        );
        assert!(
            reply
                .body
                .contains("<legend>Mikä on seuraavan liikkeen nimi?</legend>")
        );
        assert!(reply.body.contains("> Yksittäinen ruoska</label>"));
        let reply = site
            .post(
                "/lessons/slow-set/opening/answer?lang=en",
                Some(&session),
                "",
            )
            .await?;
        assert_eq!(
            reply.location(),
            "/lessons/slow-set/opening?lang=en&quiz=wrong#quiz"
        );
        assert_eq!(site.members.accounts.completed(user.id).await?.len(), 1);

        // The right answer passes it, and the lesson says so, linking on.
        let reply = site
            .post(
                "/lessons/slow-set/opening/answer?lang=en",
                Some(&session),
                "q0=single-whip&q1=To+shoulder+height",
            )
            .await?;
        assert_eq!(
            reply.location(),
            "/lessons/slow-set/opening?lang=en&quiz=right#passed"
        );
        assert_eq!(site.members.accounts.completed(user.id).await?.len(), 2);
        Ok(())
    }

    #[tokio::test]
    async fn a_passed_quiz_says_so_and_links_on() -> TestResult {
        let site = site(false).await?;
        let session = site.register("ann@example.fi").await?;
        let user = site
            .members
            .accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        for lesson in ["slow-set/preparation", "slow-set/opening"] {
            site.members
                .accounts
                .complete(user.id, lesson, Utc::now() - Duration::days(1))
                .await?;
        }
        let reply = site
            .get(
                "/lessons/slow-set/opening?lang=en&quiz=right",
                Some(&session),
            )
            .await?;
        assert!(reply.body.contains(&format!(r#"<p class="lesson-passed" id="passed"><span class="lesson-status done">{ICON_DONE}</span>Right! You have passed this class.</p>"#)));
        assert!(reply.body.contains(
            r#"Next: <a href="/lessons/slow-set/single-whip?lang=en" rel="next">Single Whip</a> →"#
        ));
        // Later visits leave "Right!" out.
        let reply = site
            .get("/lessons/slow-set/opening?lang=en", Some(&session))
            .await?;
        assert!(reply.body.contains(&format!(r#"<p class="lesson-passed" id="passed"><span class="lesson-status done">{ICON_DONE}</span>You have passed this class.</p>"#)));
        assert!(!reply.body.contains(r#"class="quiz""#));
        // Answering again changes nothing.
        let reply = site
            .post(
                "/lessons/slow-set/opening/answer?lang=en",
                Some(&session),
                "q0=preparation",
            )
            .await?;
        assert_eq!(reply.location(), "/lessons/slow-set/opening?lang=en");
        Ok(())
    }

    #[tokio::test]
    async fn a_pause_keeps_the_next_lesson_for_tomorrow() -> TestResult {
        let site = site(false).await?;
        let session = site.register("ann@example.fi").await?;
        let user = site
            .members
            .accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        site.members
            .accounts
            .set_member_until(user.id, Some(Utc::now() + Duration::days(30)))
            .await?;
        site.members
            .accounts
            .complete(user.id, "slow-set/preparation", Utc::now())
            .await?;

        // Opening pauses: passed today, it says so and links on all the same.
        let reply = site
            .post(
                "/lessons/slow-set/opening/answer?lang=en",
                Some(&session),
                "q0=single-whip&q1=To+shoulder+height",
            )
            .await?;
        assert_eq!(
            reply.location(),
            "/lessons/slow-set/opening?lang=en&quiz=right#passed"
        );
        let reply = site
            .get("/lessons/slow-set/opening?lang=en", Some(&session))
            .await?;
        assert!(reply.body.contains(&format!(r#"<p class="lesson-pause"><span class="lesson-status tomorrow">{ICON_TOMORROW}</span><span>That's all for today. Practice these movements; the next class opens tomorrow.<script"#)));
        assert!(
            reply
                .body
                .contains(r#"<p class="lesson-nav lesson-next waiting">Next: Single Whip</p>"#)
        );
        assert!(!reply.body.contains(r#"rel="next""#));
        // Left open, the page reloads itself the next day.
        assert!(reply.body.contains("/static/next-day.js"));

        // The next lesson waits, its quiz too.
        let reply = site
            .get("/lessons/slow-set/single-whip?lang=fi", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
        assert!(
            reply
                .body
                .contains("</span><span>Tämä oppitunti avautuu huomenna.")
        );
        assert!(reply.body.contains(r#"<p class="lesson-after">← Edeltävä liike: <a href="/lessons/slow-set/opening?lang=fi" rel="prev">Avaus</a></p>"#));
        assert!(!reply.body.contains("Hook the hand"));
        assert!(reply.body.contains("/static/next-day.js"));
        let reply = site
            .post(
                "/lessons/slow-set/single-whip/answer?lang=en",
                Some(&session),
                "q0=preparation&q1=P%C3%A9ng&q1=L%C7%9A&q1=P%C3%A9ng",
            )
            .await?;
        assert_eq!(reply.location(), "/lessons/slow-set/single-whip?lang=en");
        assert_eq!(site.members.accounts.completed(user.id).await?.len(), 2);
        let reply = site
            .get("/lessons/slow-set?lang=en", Some(&session))
            .await?;
        assert!(reply.body.contains(&format!(r#"<span class="lesson-status tomorrow" role="img" aria-label="Opens tomorrow" title="Opens tomorrow">{ICON_TOMORROW}</span>Single Whip<span class="lesson-meta tomorrow"> · Opens tomorrow</span>"#)));
        assert!(reply.body.contains("/static/next-day.js"));
        // A page with nothing waiting for tomorrow doesn't reload.
        let reply = site
            .get("/lessons/slow-set/preparation?lang=en", Some(&session))
            .await?;
        assert!(!reply.body.contains("next-day.js"));
        Ok(())
    }

    #[test]
    fn pages_waiting_for_tomorrow_reload_when_the_next_day_begins() -> TestResult {
        let data_in = |now: &str| -> Result<String, Box<dyn std::error::Error>> {
            let markup = next_day_reload(now.parse()?).into_string();
            let (_, rest) = markup.split_once(r#"data-in=""#).ok_or("no data-in")?;
            Ok(rest.split('"').next().unwrap_or_default().to_string())
        };
        // Noon in Finland: 4:00 tomorrow is 16 hours away, and a second.
        assert_eq!(data_in("2026-12-05T10:00:00Z")?, "57601");
        // 3:00 in Finland is still the day before: 4:00 is an hour away.
        assert_eq!(data_in("2026-12-05T01:00:00Z")?, "3601");
        // The night summer time begins, 4:00 comes an hour sooner.
        assert_eq!(data_in("2026-03-28T22:00:00Z")?, "10801");
        // The night it ends, an hour later: four hours from 1:00.
        assert_eq!(data_in("2026-10-24T22:00:00Z")?, "14401");
        Ok(())
    }

    #[tokio::test]
    async fn order_questions_ask_for_each_place() -> TestResult {
        let site = site(false).await?;
        let session = site.register("ann@example.fi").await?;
        let user = site
            .members
            .accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        site.members
            .accounts
            .set_member_until(user.id, Some(Utc::now() + Duration::days(30)))
            .await?;
        for lesson in ["slow-set/preparation", "slow-set/opening"] {
            site.members
                .accounts
                .complete(user.id, lesson, Utc::now() - Duration::days(1))
                .await?;
        }

        // A list for each place, each thing in it once.
        let reply = site
            .get("/lessons/slow-set/single-whip?lang=fi", Some(&session))
            .await?;
        assert!(
            reply
                .body
                .contains("<legend>Laita osat järjestykseen.</legend>")
        );
        assert_eq!(
            reply.body.matches(r#"<select name="q1" required>"#).count(),
            3
        );
        assert!(reply.body.contains(r#"<label class="place">3. <select name="q1" required><option value="">Valitse…</option>"#));
        assert_eq!(
            reply
                .body
                .matches(r#"<option value="Péng">Péng</option>"#)
                .count(),
            3
        );
        assert_eq!(
            reply
                .body
                .matches(r#"<option value="Lǚ">Lǚ</option>"#)
                .count(),
            3
        );

        // Every place must be right.
        let answer = |order: &'static str| {
            site.post(
                "/lessons/slow-set/single-whip/answer?lang=en",
                Some(&session),
                order,
            )
        };
        // The question answered right is kept for the form.
        let wrong = "/lessons/slow-set/single-whip?lang=en&quiz=wrong&q0=preparation#quiz";
        assert_eq!(
            answer("q0=preparation&q1=P%C3%A9ng&q1=P%C3%A9ng&q1=L%C7%9A")
                .await?
                .location(),
            wrong
        );
        assert_eq!(
            answer("q0=preparation&q1=P%C3%A9ng&q1=L%C7%9A")
                .await?
                .location(),
            wrong
        );
        assert_eq!(site.members.accounts.completed(user.id).await?.len(), 2);
        // An order answered right is kept place by place.
        let kept = answer("q0=opening&q1=P%C3%A9ng&q1=L%C7%9A&q1=P%C3%A9ng")
            .await?
            .location()
            .to_string();
        assert_eq!(
            kept,
            "/lessons/slow-set/single-whip?lang=en&quiz=wrong&q1=P%C3%A9ng&q1=L%C7%9A&q1=P%C3%A9ng#quiz"
        );
        let reply = site.get(&kept, Some(&session)).await?;
        let selected = reply.body.matches(" selected>").count();
        assert_eq!(selected, 3, "{}", reply.body);
        assert!(
            !reply
                .body
                .contains(r#"value="preparation" required checked"#)
        );
        assert_eq!(
            answer("q0=preparation&q1=P%C3%A9ng&q1=L%C7%9A&q1=P%C3%A9ng")
                .await?
                .location(),
            "/lessons/slow-set/single-whip?lang=en&quiz=right#passed"
        );
        assert_eq!(site.members.accounts.completed(user.id).await?.len(), 3);
        Ok(())
    }

    #[tokio::test]
    async fn questions_added_to_passed_lessons_are_asked_on_their_own() -> TestResult {
        let site = site(false).await?;
        let session = site.register("ann@example.fi").await?;
        let user = site
            .members
            .accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        let accounts = &site.members.accounts;
        let earlier = Utc::now() - Duration::hours(1);
        for lesson in ["slow-set/preparation", "slow-set/opening"] {
            accounts.complete(user.id, lesson, earlier).await?;
        }
        // The site has known other questions; Opening's two come now.
        accounts
            .note_questions(&[("slow-set/gone#0", "slow-set/gone")], earlier)
            .await?;
        site.members.note_questions(Utc::now()).await?;

        let note = r#"There are 2 new questions for you. Start from <a href="/lessons/slow-set/opening?lang=en#new">Opening</a>."#;
        let reply = site.get("/lessons?lang=en", Some(&session)).await?;
        assert!(reply.body.contains(note), "{}", reply.body);
        let reply = site
            .get("/lessons/slow-set?lang=en", Some(&session))
            .await?;
        assert!(reply.body.contains(note));
        assert!(
            reply
                .body
                .contains(r#"<span class="lesson-meta new-questions"> · New questions</span>"#)
        );
        let opening = "/lessons/slow-set/opening?lang=en";
        let reply = site.get(opening, Some(&session)).await?;
        assert!(
            reply.body.contains("You have passed this class"),
            "{}",
            reply.body
        );
        assert!(reply.body.contains(r#"<h3 id="new">New questions</h3>"#));
        assert!(reply.body.contains("What's the name of the next movement?"));
        assert!(reply.body.contains("How high do you raise your hands?"));

        // One answered right is kept, the lesson staying passed either way.
        let answer = |answers: &'static str| {
            site.post(
                "/lessons/slow-set/opening/answer?lang=en",
                Some(&session),
                answers,
            )
        };
        let reply = answer("q0=single-whip&q1=Above+the+head").await?;
        assert_eq!(
            reply.location(),
            "/lessons/slow-set/opening?lang=en&quiz=wrong&q0=single-whip#quiz"
        );
        let reply = site.get(reply.location(), Some(&session)).await?;
        assert!(reply.body.contains(r#"<h3 id="new">New question</h3>"#));
        assert!(reply.body.contains("Not quite"));
        assert!(!reply.body.contains("What's the name of the next movement?"));
        assert!(reply.body.contains("How high do you raise your hands?"));
        let reply = site
            .get("/lessons/slow-set?lang=en", Some(&session))
            .await?;
        assert!(reply.body.contains(
            r#"There's a new question for you in <a href="/lessons/slow-set/opening?lang=en#new">Opening</a>."#
        ));

        let reply = answer("q1=To+shoulder+height").await?;
        assert_eq!(
            reply.location(),
            "/lessons/slow-set/opening?lang=en&quiz=right#passed"
        );
        let reply = site.get(opening, Some(&session)).await?;
        assert!(!reply.body.contains("New question"));
        let reply = site
            .get("/lessons/slow-set?lang=en", Some(&session))
            .await?;
        assert!(!reply.body.contains("new question"));
        assert!(!reply.body.contains("New question"));
        // Nothing more to answer: back to the lesson.
        let reply = answer("q1=To+shoulder+height").await?;
        assert_eq!(reply.location(), opening);
        assert_eq!(accounts.completed(user.id).await?.len(), 2);
        Ok(())
    }

    #[tokio::test]
    async fn quiz_questions_offer_their_own_choices() -> TestResult {
        let site = site(false).await?;
        let session = site.register("ann@example.fi").await?;
        let user = site
            .members
            .accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        site.members
            .accounts
            .complete(user.id, "slow-set/preparation", Utc::now())
            .await?;

        let reply = site
            .get("/lessons/slow-set/opening?lang=en", Some(&session))
            .await?;
        assert!(
            reply
                .body
                .contains("<legend>How high do you raise your hands?</legend>")
        );
        assert!(reply.body.contains(
            r#"<input type="radio" name="q1" value="To shoulder height" required> To shoulder height</label>"#
        ));
        assert!(
            reply
                .body
                .contains(r#"value="Above the head" required> Above the head</label>"#)
        );
        let reply = site
            .get("/lessons/slow-set/opening?lang=fi", Some(&session))
            .await?;
        assert!(
            reply
                .body
                .contains(r#"value="To shoulder height" required> Olkapäiden korkeudelle</label>"#)
        );
        // Every question must be answered right.
        let reply = site
            .post(
                "/lessons/slow-set/opening/answer?lang=en",
                Some(&session),
                "q0=single-whip&q1=Above+the+head",
            )
            .await?;
        assert_eq!(
            reply.location(),
            "/lessons/slow-set/opening?lang=en&quiz=wrong&q0=single-whip#quiz"
        );
        assert_eq!(site.members.accounts.completed(user.id).await?.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn practices_are_in_the_navigation_not_among_the_classes() -> TestResult {
        let site = site(false).await?;
        let session = site.register("ann@example.fi").await?;
        let reply = site.get("/lessons?lang=en", Some(&session)).await?;
        assert!(
            reply
                .body
                .contains(r#"<li><a href="/lessons/slow-set?lang=en">Slow Set</a>"#),
            "{}",
            reply.body
        );
        assert!(
            !reply
                .body
                .contains(r#"<li><a href="/lessons/practices?lang=en">"#),
            "{}",
            reply.body
        );
        let nav = r#"<p class="member-nav"><a href="/lessons?lang=fi">Sarjat</a> · <a href="/lessons/practices?lang=fi">Harjoitukset</a> · <a href="/account?lang=fi">Tili</a></p>"#;
        for uri in [
            "/lessons?lang=fi",
            "/lessons/practices?lang=fi",
            "/account?lang=fi",
        ] {
            let reply = site.get(uri, Some(&session)).await?;
            assert!(reply.body.contains(nav), "{uri}: {}", reply.body);
        }
        // Visitors who aren't logged in see the way to log in instead.
        let reply = site.get("/lessons?lang=en", None).await?;
        assert!(
            !reply
                .body
                .contains(r#"<a href="/lessons/practices?lang=en">Practices</a> ·"#)
        );
        Ok(())
    }

    #[tokio::test]
    async fn finishing_a_set_opens_the_next_and_practices_open_on_their_own() -> TestResult {
        let site = site(false).await?;
        let session = site.register("ann@example.fi").await?;
        let user = site
            .members
            .accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;

        // Without membership only the free practice is open.
        let reply = site
            .get("/lessons/practices?lang=en", Some(&session))
            .await?;
        assert!(reply.body.contains(&format!(r#"<ul class="lessons"><li class="open"><span class="lesson-entry"><span class="lesson-status open" role="img" aria-label="Open" title="Open">{ICON_OPEN}</span><a href="/lessons/practices/standing?lang=en">Standing</a><span class="lesson-meta"> · Free</span></span></li><li class="locked"><span class="lesson-entry"><span class="lesson-status locked" role="img" aria-label="Locked" title="Locked">{ICON_LOCKED}</span>Silk Reeling</span></li>"#)));
        let reply = site
            .get("/lessons/practices/standing?lang=en", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::OK);
        assert!(!reply.body.contains(r#"<form class="quiz""#));
        assert!(!reply.body.contains("Mark as practiced"));

        site.members
            .accounts
            .set_member_until(user.id, Some(Utc::now() + Duration::days(30)))
            .await?;
        let reply = site
            .get("/lessons/practices/silk-reeling?lang=en", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::OK);
        // An exercise links to the blog too.
        assert!(reply.body.contains(r#"<p class="blog-link"><a href="https://www.taichiwayfarer.com/search?q=Silk%20Reeling">Read about Silk Reeling in the Tai Chi Wayfarer blog</a></p>"#), "{}", reply.body);
        let reply_fi = site
            .get("/lessons/practices/silk-reeling?lang=fi", Some(&session))
            .await?;
        assert!(
            reply_fi
                .body
                .contains(">Lue harjoituksesta lisää Tai Chi Wayfarer -blogista (englanniksi)</a>")
        );
        // Practices aren't in an order: no way on, though Standing before it
        // is open, only back to their set above.
        assert!(!reply.body.contains("lesson-nav"), "{}", reply.body);
        assert!(
            reply.body.contains(
                r#"<p class="lesson-meta"><a href="/lessons/practices?lang=en">Practices</a></p>"#
            ),
            "{}",
            reply.body
        );
        let reply = site
            .get("/lessons/practices/push-hands?lang=en", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
        assert!(reply.body.contains(
            r#"Opens when you have passed <a href="/lessons/slow-set/opening?lang=en">Opening</a>."#
        ));

        let reply = site.get("/lessons?lang=en", Some(&session)).await?;
        assert!(
            reply.body.contains(
                "Slow Set</a><span class=\"lesson-meta\"> · 0 of 3 classes passed</span>"
            )
        );
        assert!(reply.body.contains(r#"Fast Set</a><span class="lesson-meta"> · Opens when <a href="/lessons/slow-set?lang=en">Slow Set</a> is finished.</span>"#));
        let reply = site
            .get("/lessons/fast-set?lang=fi", Some(&session))
            .await?;
        assert!(reply.body.contains(
            r#"Avautuu, kun <a href="/lessons/slow-set?lang=fi">Hidas sarja</a> on suoritettu."#
        ));
        assert!(
            reply
                .body
                .contains(&format!(r#"<li class="locked"><span class="movement-numbers">1</span><span class="lesson-entry"><span class="lesson-status locked" role="img" aria-label="Lukittu" title="Lukittu">{ICON_LOCKED}</span>Nopea avaus</span></li>"#))
        );
        let reply = site
            .get("/lessons/fast-set/fast-opening?lang=en", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
        assert!(!reply.body.contains("Practice fast-opening"));

        for key in ["slow-set/preparation", "slow-set/opening"] {
            site.members
                .accounts
                .complete(user.id, key, Utc::now())
                .await?;
        }
        let reply = site
            .get("/lessons/practices/push-hands?lang=en", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::OK);
        // single-whip is passed by a quiz, so it is marked here directly.
        site.members
            .accounts
            .complete(user.id, "slow-set/single-whip", Utc::now())
            .await?;
        let reply = site.get("/lessons?lang=en", Some(&session)).await?;
        assert!(
            reply
                .body
                .contains("Slow Set</a><span class=\"lesson-meta\"> · Finished</span>")
        );
        assert!(
            reply.body.contains(
                "Fast Set</a><span class=\"lesson-meta\"> · 0 of 1 classes passed</span>"
            )
        );

        Ok(())
    }

    #[tokio::test]
    async fn passing_a_whole_set_congratulates() -> TestResult {
        let site = site(false).await?;
        let session = site.register("ann@example.fi").await?;
        let user = site
            .members
            .accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        let accounts = &site.members.accounts;
        accounts
            .set_member_until(user.id, Some(Utc::now() + Duration::days(30)))
            .await?;
        for lesson in ["preparation", "opening", "single-whip"] {
            let day_before = Utc::now() - Duration::days(1);
            accounts
                .complete(user.id, &format!("slow-set/{lesson}"), day_before)
                .await?;
        }
        // The last lesson of a passed set shows the set's own text for it,
        // and links to the set it opened.
        let reply = site
            .get("/lessons/slow-set/single-whip?lang=en", Some(&session))
            .await?;
        assert!(
            reply.body.contains(r#"<div class="set-passed"><div class="lesson-text"><p>Well done: now <a href="/lessons/slow-set/preparation?lang=en#movement-1">practice it</a> every day.</p>"#),
            "{}",
            reply.body
        );
        assert!(
            reply
                .body
                .contains(r#"src="/lessons/slow-set/videos/whole.mp4?lang=en""#)
        );
        assert!(
            reply
                .body
                .contains(r#"Next: <a href="/lessons/fast-set?lang=en">Fast Set</a> →"#)
        );
        // Its videos are for those who have passed the set only.
        let video = "/lessons/slow-set/videos/whole.mp4?lang=en";
        let reply = site.get(video, Some(&session)).await?;
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.body, "not a real video: whole\n");
        let other = site.register("bob@example.fi").await?;
        let reply = site.get(video, Some(&other)).await?;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        let reply = site
            .get("/lessons/slow-set/videos/intro.mp4?lang=en", Some(&other))
            .await?;
        assert_eq!(reply.status, StatusCode::OK);
        let reply = site
            .get("/lessons/slow-set?lang=en", Some(&session))
            .await?;
        assert!(reply.body.contains("You've passed the whole set."));
        // Its earlier lessons don't.
        let reply = site
            .get("/lessons/slow-set/opening?lang=en", Some(&session))
            .await?;
        assert!(!reply.body.contains("set-passed"));

        // Passing the last lesson of a set leads back to it, which says so.
        let reply = site
            .get("/lessons/fast-set?lang=en", Some(&session))
            .await?;
        assert!(!reply.body.contains("passed the whole set"));
        let reply = site
            .post(
                "/lessons/fast-set/fast-opening/complete?lang=en",
                Some(&session),
                "",
            )
            .await?;
        assert_eq!(
            reply.location(),
            "/lessons/fast-set/fast-opening?lang=en#passed"
        );
        let reply = site
            .get("/lessons/fast-set/fast-opening?lang=en", Some(&session))
            .await?;
        assert!(
            reply.body.contains(r#"<div class="set-passed"><p>Congratulations, you've passed the whole set!</p></div>"#),
            "{}",
            reply.body
        );
        assert!(!reply.body.contains("Next: <a"));
        Ok(())
    }

    #[tokio::test]
    async fn development_lets_any_lesson_be_marked_and_membership_toggled() -> TestResult {
        let site = site(true).await?;
        let session = site.register("ann@example.fi").await?;
        // A lesson passed by practicing is marked as members do it.
        let reply = site
            .get("/lessons/slow-set/preparation?lang=en", Some(&session))
            .await?;
        assert!(reply.body.contains("Mark as practiced"));
        assert!(!reply.body.contains("mark practiced today"));
        site.post(
            "/lessons/slow-set/preparation/complete?lang=en",
            Some(&session),
            "",
        )
        .await?;
        // A quiz, in development, can be marked too.
        let reply = site
            .get("/lessons/slow-set/opening?lang=en", Some(&session))
            .await?;
        assert!(reply.body.contains("Development: mark practiced today"));
        assert!(!reply.body.contains("Mark as practiced"));
        let reply = site
            .post(
                "/lessons/slow-set/opening/complete?lang=en",
                Some(&session),
                "",
            )
            .await?;
        assert_eq!(reply.location(), "/lessons/slow-set/single-whip?lang=en");
        let reply = site
            .get("/lessons/slow-set/opening?lang=en", Some(&session))
            .await?;
        assert!(!reply.body.contains("mark practiced today"));

        let reply = site.get("/account?lang=en", Some(&session)).await?;
        assert!(reply.body.contains("Development: start a month"));
        assert!(reply.body.contains("No membership yet"));
        site.post("/account/dev-membership?lang=en", Some(&session), "")
            .await?;
        let reply = site.get("/account?lang=en", Some(&session)).await?;
        assert!(
            reply.body.contains("Membership paid until 20"),
            "{}",
            reply.body
        );
        site.post("/account/dev-membership?lang=en", Some(&session), "")
            .await?;
        let reply = site.get("/account?lang=en", Some(&session)).await?;
        assert!(reply.body.contains("No membership yet"));

        let production = self::site(false).await?;
        let reply = production.post("/account/dev-membership", None, "").await?;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        Ok(())
    }

    #[tokio::test]
    async fn developers_have_the_development_tools_outside_development_mode() -> TestResult {
        let outbox = AsyncStubTransport::new_ok();
        let mut members =
            Arc::try_unwrap(members(false, &outbox, None).await?).map_err(|_| "shared")?;
        members.developers = read_addresses("# Helping\nAnn@Example.fi\n")?;
        let members = Arc::new(members);
        let app = crate::app(
            Path::new("dist"),
            false,
            "https://example.test",
            Some(members.clone()),
        );
        let site = Site {
            app,
            members,
            outbox,
        };
        let developer = site.register("ann@example.fi").await?;
        let student = site.register("bob@example.fi").await?;
        for session in [&developer, &student] {
            site.post(
                "/lessons/slow-set/preparation/complete?lang=en",
                Some(session),
                "",
            )
            .await?;
        }

        // Only the developer sees the tools, and only theirs answer.
        let opening = "/lessons/slow-set/opening?lang=en";
        let reply = site.get(opening, Some(&developer)).await?;
        assert!(reply.body.contains("Development: mark practiced today"));
        assert!(reply.body.contains("Development: start the set here"));
        let reply = site.get(opening, Some(&student)).await?;
        assert!(!reply.body.contains("Development:"), "{}", reply.body);
        let reply = site.get("/account?lang=en", Some(&developer)).await?;
        assert!(reply.body.contains("Development: start a month"));
        let reply = site.get("/account?lang=en", Some(&student)).await?;
        assert!(!reply.body.contains("Development:"));
        let reply = site
            .get("/lessons/slow-set?lang=en", Some(&developer))
            .await?;
        assert!(reply.body.contains("Development: skip this set"));
        // How many questions each quiz has, to see where they're missing.
        assert!(
            reply
                .body
                .contains("<span class=\"lesson-meta\"> · 2 questions</span>"),
            "{}",
            reply.body
        );
        let reply = site
            .get("/lessons/slow-set?lang=en", Some(&student))
            .await?;
        assert!(!reply.body.contains("Development:"));
        assert!(!reply.body.contains("questions"));

        let tools = [
            ("/account/dev-membership?lang=en", ""),
            ("/lessons/slow-set/dev-skip-pauses?lang=en", ""),
            (
                "/lessons/slow-set/single-whip/dev?lang=en",
                "action=start-here",
            ),
        ];
        for (path, form) in tools {
            for session in [Some(student.as_str()), None] {
                let reply = site.post(path, session, form).await?;
                assert_eq!(reply.status, StatusCode::NOT_FOUND, "{path}");
            }
        }
        // A quiz isn't passed by marking it, for others.
        let complete = "/lessons/slow-set/opening/complete?lang=en";
        let reply = site.post(complete, Some(&student), "").await?;
        assert_eq!(reply.location(), opening);
        let reply = site.get(opening, Some(&student)).await?;
        assert!(!reply.body.contains("lesson-passed"));

        let reply = site.post(complete, Some(&developer), "").await?;
        assert_eq!(reply.location(), "/lessons/slow-set/single-whip?lang=en");
        for (path, form) in tools {
            let reply = site.post(path, Some(&developer), form).await?;
            assert_eq!(reply.status, StatusCode::SEE_OTHER, "{path}");
        }
        let reply = site.get("/account?lang=en", Some(&developer)).await?;
        assert!(reply.body.contains("Membership paid until 20"));
        Ok(())
    }

    #[tokio::test]
    async fn development_changes_progress_pauses_and_membership_end() -> TestResult {
        let site = site(true).await?;
        let session = site.register("ann@example.fi").await?;
        let user = site
            .members
            .accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        site.post("/account/dev-membership?lang=en", Some(&session), "")
            .await?;
        let status = |uri: &'static str| {
            let site = &site;
            let session = &session;
            async move {
                Ok::<_, Box<dyn std::error::Error>>(site.get(uri, Some(session)).await?.status)
            }
        };
        let whip = "/lessons/slow-set/single-whip?lang=en";
        let dev = |lesson: &str, action: &str| {
            let (site, session) = (&site, &session);
            let uri = format!("/lessons/slow-set/{lesson}/dev?lang=en");
            let form = format!("action={action}");
            async move { site.post(&uri, Some(session), &form).await }
        };
        assert_eq!(status(whip).await?, StatusCode::FORBIDDEN);
        let reply = site
            .get("/lessons/slow-set?lang=en", Some(&session))
            .await?;
        assert!(
            reply
                .body
                .contains(r#"<a href="/lessons/slow-set/single-whip?lang=en">"#),
            "{}",
            reply.body
        );
        let reply = site.get(whip, Some(&session)).await?;
        assert!(reply.body.contains("start the set here"));

        // Starting at a lesson opens it, the earlier ones passed.
        let reply = dev("single-whip", DEV_START_HERE).await?;
        assert_eq!(reply.location(), whip);
        let completed = site.members.accounts.completed(user.id).await?;
        assert_eq!(completed.len(), 2);
        assert!(!completed.contains("slow-set/single-whip"));
        assert_eq!(status(whip).await?, StatusCode::OK);

        // Starting at an earlier one undoes the later ones.
        dev("opening", DEV_START_HERE).await?;
        assert_eq!(
            site.members.accounts.completed(user.id).await?,
            HashSet::from(["slow-set/preparation".to_string()])
        );
        // And at the first, the whole set.
        dev("preparation", DEV_START_HERE).await?;
        assert_eq!(site.members.accounts.completed(user.id).await?.len(), 0);

        let reply = dev("opening", "nonsense").await?;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST);
        Ok(())
    }

    #[tokio::test]
    async fn account_page_tells_an_ended_membership_from_none() -> TestResult {
        let site = site(true).await?;
        let session = site.register("ann@example.fi").await?;
        let whip = "/lessons/slow-set/single-whip?lang=en";
        site.post(
            "/account/dev-membership?lang=en",
            Some(&session),
            "until=yesterday",
        )
        .await?;
        let reply = site.get("/account?lang=en", Some(&session)).await?;
        assert!(
            reply.body.contains("Your membership ended on 20"),
            "{}",
            reply.body
        );
        assert_eq!(
            site.get(whip, Some(&session)).await?.status,
            StatusCode::FORBIDDEN
        );
        let reply = site.get("/account?lang=fi", Some(&session)).await?;
        assert!(
            reply.body.contains("Jäsenyytesi päättyi "),
            "{}",
            reply.body
        );

        // Stripe ending the subscription clears the date.
        let user = site
            .members
            .accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        let accounts = &site.members.accounts;
        accounts
            .record_subscription(
                user.id,
                "cus_1",
                "sub_1",
                Some(Utc::now() + Duration::days(30)),
                Utc::now() - Duration::days(3),
            )
            .await?;
        accounts
            .record_subscription(
                user.id,
                "cus_1",
                "sub_1",
                None,
                Utc::now() - Duration::days(2),
            )
            .await?;
        let reply = site.get("/account?lang=en", Some(&session)).await?;
        assert!(
            reply.body.contains("Your membership ended on 20"),
            "{}",
            reply.body
        );
        site.post(
            "/account/dev-membership?lang=en",
            Some(&session),
            "until=tomorrow",
        )
        .await?;
        let reply = site.get("/account?lang=en", Some(&session)).await?;
        assert!(
            reply.body.contains("Membership paid until 20"),
            "{}",
            reply.body
        );
        Ok(())
    }

    #[tokio::test]
    async fn development_skips_pauses_and_waits_a_day() -> TestResult {
        let site = site(true).await?;
        let session = site.register("ann@example.fi").await?;
        site.post("/account/dev-membership?lang=en", Some(&session), "")
            .await?;
        let status = |uri: &'static str| {
            let site = &site;
            let session = &session;
            async move {
                Ok::<_, Box<dyn std::error::Error>>(site.get(uri, Some(session)).await?.status)
            }
        };
        let whip = "/lessons/slow-set/single-whip?lang=en";
        let next_day = "/lessons/slow-set/opening/dev?lang=en";
        let skip = "/lessons/slow-set/dev-skip-pauses?lang=en";
        site.post(
            "/lessons/slow-set/preparation/complete?lang=en",
            Some(&session),
            "",
        )
        .await?;
        // Passing the opening today pauses the set until tomorrow.
        site.post(
            "/lessons/slow-set/opening/complete?lang=en",
            Some(&session),
            "",
        )
        .await?;
        assert_eq!(status(whip).await?, StatusCode::FORBIDDEN);
        site.post(skip, Some(&session), "").await?;
        assert_eq!(status(whip).await?, StatusCode::OK);
        let reply = site
            .get("/lessons/slow-set?lang=en", Some(&session))
            .await?;
        assert!(reply.body.contains("stop skipping this set's pauses"));
        site.post(skip, Some(&session), "").await?;
        assert_eq!(status(whip).await?, StatusCode::FORBIDDEN);
        site.post(next_day, Some(&session), "action=next-day")
            .await?;
        assert_eq!(status(whip).await?, StatusCode::OK);

        let production = self::site(false).await?;
        let session = production.register("bob@example.fi").await?;
        let reply = production.get(whip, Some(&session)).await?;
        assert!(!reply.body.contains("Development"));
        let reply = production
            .get("/lessons/slow-set?lang=en", Some(&session))
            .await?;
        assert!(
            !reply
                .body
                .contains(r#"href="/lessons/slow-set/single-whip"#)
        );
        let reply = production
            .post(
                "/lessons/slow-set/preparation/dev?lang=en",
                Some(&session),
                "action=start-here",
            )
            .await?;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        let reply = production
            .post(
                "/lessons/slow-set/dev-skip-pauses?lang=en",
                Some(&session),
                "",
            )
            .await?;
        assert_ne!(reply.status, StatusCode::SEE_OTHER);
        Ok(())
    }

    #[tokio::test]
    async fn videos_are_shown_to_those_who_may_open_the_lesson() -> TestResult {
        let site = site(false).await?;
        let reply = site
            .get("/lessons/slow-set/opening/videos/video.mp4?lang=en", None)
            .await?;
        assert_eq!(reply.location(), "/login?lang=en");

        let session = site.register("ann@example.fi").await?;
        // Opening is free, but waits for Preparation, its video too.
        let reply = site
            .get(
                "/lessons/slow-set/opening/videos/video.mp4?lang=en",
                Some(&session),
            )
            .await?;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
        let ann = site
            .members
            .accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        site.members
            .accounts
            .complete(ann.id, "slow-set/preparation", Utc::now())
            .await?;
        let reply = site
            .get("/lessons/slow-set/opening?lang=fi", Some(&session))
            .await?;
        assert!(reply.body.contains(r#"<figure class="lesson-video"><video controls preload="metadata" controlslist="nodownload" src="/lessons/slow-set/opening/videos/video.mp4?lang=fi">"#));
        assert!(reply.body.contains("<figcaption>Avaus edestä</figcaption>"));
        assert!(reply.body.contains("käyttöehtojen vastaista"));
        let reply = site
            .get("/lessons/slow-set/preparation?lang=en", Some(&session))
            .await?;
        assert!(!reply.body.contains("<video"));

        let reply = site
            .get(
                "/lessons/slow-set/opening/videos/video.mp4?lang=en",
                Some(&session),
            )
            .await?;
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.body, "not a real video: opening\n");
        assert_eq!(reply.headers[header::CONTENT_TYPE], "video/mp4");
        assert_eq!(reply.headers[header::CACHE_CONTROL], "private, no-cache");
        assert_eq!(reply.headers[header::CONTENT_DISPOSITION], "inline");

        let request = Request::builder()
            .uri("/lessons/slow-set/opening/videos/video.mp4?lang=en")
            .header(header::COOKIE, format!("session={session}"))
            .header(header::RANGE, "bytes=0-2")
            .header(header::ACCEPT_ENCODING, "gzip, br")
            .body(Body::empty())?;
        let response = site.app.clone().oneshot(request).await?;
        assert_eq!(response.status(), StatusCode::PARTIAL_CONTENT);
        assert!(!response.headers().contains_key(header::CONTENT_ENCODING));
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        assert_eq!(&body[..], b"not");

        let reply = site
            .get(
                "/lessons/slow-set/single-whip/videos/video-fi.mp4?lang=en",
                Some(&session),
            )
            .await?;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
        assert_eq!(reply.body, "");
        let reply = site
            .get(
                "/lessons/slow-set/preparation/videos/video.mp4?lang=en",
                Some(&session),
            )
            .await?;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        // Only videos a text shows, not the lesson's other files
        for file in ["en.md", "other.mp4", "..%2Fopening%2Fvideo.mp4"] {
            let uri = format!("/lessons/slow-set/opening/videos/{file}?lang=en");
            let reply = site.get(&uri, Some(&session)).await?;
            assert_eq!(reply.status, StatusCode::NOT_FOUND, "{file}");
        }
        Ok(())
    }

    /// A form's page links back to the forms, the list of them; the
    /// practices, in the navigation, don't.
    #[tokio::test]
    async fn form_pages_link_back_to_the_forms() -> TestResult {
        let site = site(false).await?;
        let session = site.register("ann@example.fi").await?;
        for (language, link) in [("en", "Forms"), ("fi", "Sarjat")] {
            let uri = format!("/lessons/slow-set?lang={language}");
            let reply = site.get(&uri, Some(&session)).await?;
            assert!(reply.body.contains(&format!(
                r#"<p class="lesson-nav"><a href="/lessons?lang={language}">{link}</a></p>"#
            )));
            let uri = format!("/lessons/practices?lang={language}");
            let reply = site.get(&uri, Some(&session)).await?;
            assert!(
                !reply.body.contains(r#"<p class="lesson-nav">"#),
                "{}",
                reply.body
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn set_intros_show_their_videos_to_those_logged_in() -> TestResult {
        let site = site(false).await?;
        let reply = site.get("/lessons/slow-set?lang=en", None).await?;
        assert!(reply.body.contains(r#"<h2>Slow Set</h2><div class="lesson-text set-intro"><p>The slow set, step by step"#), "{}", reply.body);
        assert!(!reply.body.contains("<video"));
        let reply = site
            .get("/lessons/slow-set/videos/intro.mp4?lang=en", None)
            .await?;
        assert_eq!(reply.location(), "/login?lang=en");

        let session = site.register("ann@example.fi").await?;
        let reply = site
            .get("/lessons/slow-set?lang=fi", Some(&session))
            .await?;
        assert!(reply.body.contains(r#"<video controls preload="metadata" controlslist="nodownload" src="/lessons/slow-set/videos/intro.mp4?lang=fi">"#));
        assert!(reply.body.contains("<figcaption>Koko sarja</figcaption>"));
        let reply = site
            .get("/lessons/slow-set/videos/intro.mp4?lang=en", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.body, "not a real video: intro\n");
        assert_eq!(reply.headers[header::CONTENT_TYPE], "video/mp4");
        assert_eq!(reply.headers[header::CACHE_CONTROL], "private, no-cache");
        // Asked again, an unchanged video isn't sent again.
        let modified = reply
            .headers
            .get(header::LAST_MODIFIED)
            .ok_or("no Last-Modified")?
            .to_str()?
            .to_string();
        let request = Request::builder()
            .uri("/lessons/slow-set/videos/intro.mp4?lang=en")
            .header(header::COOKIE, format!("session={session}"))
            .header(header::IF_MODIFIED_SINCE, modified)
            .body(Body::empty())?;
        let again = site.app.clone().oneshot(request).await?;
        assert_eq!(again.status(), StatusCode::NOT_MODIFIED);
        // Only the videos the intro shows, not the set's other files
        for uri in [
            "/lessons/slow-set/videos/en.md?lang=en",
            "/lessons/slow-set/videos/lessons.toml?lang=en",
            "/lessons/slow-set/videos/other.mp4?lang=en",
            "/lessons/practices/videos/intro.mp4?lang=en",
            "/lessons/no-such-set/videos/intro.mp4?lang=en",
        ] {
            let reply = site.get(uri, Some(&session)).await?;
            assert_eq!(reply.status, StatusCode::NOT_FOUND, "{uri}");
        }
        let reply = site
            .get("/lessons/practices?lang=en", Some(&session))
            .await?;
        assert!(!reply.body.contains("set-intro"));
        Ok(())
    }

    #[tokio::test]
    async fn the_course_intro_comes_above_the_sets() -> TestResult {
        let site = site(false).await?;
        let reply = site.get("/lessons?lang=en", None).await?;
        assert!(
            reply.body.contains(
                r#"<h2>Forms</h2><div class="lesson-text course-intro"><p>Welcome to the course."#
            ),
            "{}",
            reply.body
        );
        assert!(!reply.body.contains("<video"));
        let reply = site
            .get("/lessons/videos/welcome.mp4?lang=en", None)
            .await?;
        assert_eq!(reply.location(), "/login?lang=en");

        let session = site.register("ann@example.fi").await?;
        let reply = site.get("/lessons?lang=fi", Some(&session)).await?;
        assert!(
            reply.body.contains("<p>Tervetuloa kurssille."),
            "{}",
            reply.body
        );
        assert!(
            reply
                .body
                .contains(r#"src="/lessons/videos/welcome.mp4?lang=fi""#)
        );
        let reply = site
            .get("/lessons/videos/welcome.mp4?lang=en", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.body, "not a real video: welcome\n");
        for uri in [
            "/lessons/videos/en.md?lang=en",
            "/lessons/videos/course.toml?lang=en",
            "/lessons/videos/intro.mp4?lang=en",
        ] {
            let reply = site.get(uri, Some(&session)).await?;
            assert_eq!(reply.status, StatusCode::NOT_FOUND, "{uri}");
        }
        Ok(())
    }

    /// A site with the course of `tests/places`, and the session of a
    /// member there.
    async fn places_site() -> Result<(Site, String), Box<dyn std::error::Error>> {
        course_site("tests/places").await
    }

    /// A site with the course in `dir`, and a member's session.
    async fn course_site(dir: &str) -> Result<(Site, String), Box<dyn std::error::Error>> {
        let outbox = AsyncStubTransport::new_ok();
        let mut members =
            Arc::try_unwrap(members(false, &outbox, None).await?).map_err(|_| "shared")?;
        members.course = Course::load(Path::new(dir))?;
        let members = Arc::new(members);
        let app = crate::app(
            Path::new("dist"),
            false,
            "https://example.test",
            Some(members.clone()),
        );
        let site = Site {
            app,
            members,
            outbox,
        };
        let session = site.register("ann@example.fi").await?;
        let user = site
            .members
            .accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        site.members
            .accounts
            .set_member_until(user.id, Some(Utc::now() + Duration::days(30)))
            .await?;
        Ok((site, session))
    }

    #[tokio::test]
    async fn names_of_passed_movements_are_practiced_in_rounds() -> TestResult {
        let (site, session) = course_site("tests/names").await?;
        let pass = |lesson: &'static str| {
            let site = &site;
            let session = &session;
            async move {
                let uri = format!("/lessons/form/{lesson}/complete?lang=en");
                let reply = site.post(&uri, Some(session), "").await?;
                assert_eq!(reply.status, StatusCode::SEE_OTHER, "{lesson}");
                Ok::<_, Box<dyn std::error::Error>>(())
            }
        };
        // Not before a few movements are passed
        for lesson in ["a", "b"] {
            pass(lesson).await?;
        }
        let reply = site.get("/lessons/form?lang=en", Some(&session)).await?;
        assert!(!reply.body.contains("/lessons/form/names"));
        let reply = site
            .get("/lessons/form/names?lang=en", Some(&session))
            .await?;
        assert!(
            reply.body.contains("Pass a few more movements first"),
            "{}",
            reply.body
        );
        let reply = site.get("/lessons/form/names?lang=en", None).await?;
        assert_eq!(reply.location(), "/login?lang=en");

        // The reiteration r is passed along, but has no name of its own.
        for lesson in ["c", "p", "r"] {
            pass(lesson).await?;
        }
        let reply = site.get("/lessons/form?lang=en", Some(&session)).await?;
        assert!(reply.body.contains(r#"<p class="names-link"><a href="/lessons/form/names?lang=en">Practice the names of the movements you've learned</a></p>"#), "{}", reply.body);
        let reply = site
            .get("/lessons/form/names?lang=fi", Some(&session))
            .await?;
        let body = &reply.body;
        assert!(body.contains(r#"<form class="quiz names" method="get" action="/lessons/form/names"><input type="hidden" name="lang" value="fi">"#), "{body}");
        assert_eq!(body.matches("<fieldset>").count(), 4, "{body}");
        for slug in ["q", "r", "x", "d", "e"] {
            assert!(
                !body.contains(&format!(r#"value="{slug}""#)),
                "{slug}: {body}"
            );
        }

        // The answers: one right, one wrong, and one about a movement not
        // passed, left out
        let reply = site
            .get(
                "/lessons/form/names?lang=en&m0=a&d0=cn&a0=a&m1=b&d1=nc&a1=c&m2=d&d2=np&a2=d",
                Some(&session),
            )
            .await?;
        let body = &reply.body;
        assert!(
            body.contains(r#"<p class="names-score" role="status">1 of 2 right</p>"#),
            "{body}"
        );
        assert!(body.contains(r#"Which movement is <span class="name-chinese" lang="zh">甲</span>?<br><strong>Alpha</strong> <span class="names-right">✓ Right</span>"#), "{body}");
        assert!(body.contains(r#"<span class="name-chinese" lang="zh">丙</span> <span class="names-wrong">✗ Not quite: <span class="name-chinese" lang="zh">乙</span></span>"#), "{body}");
        assert!(!body.contains("Delta"));
        assert!(
            body.contains(r#"<a class="button" href="/lessons/form/names?lang=en">New round</a>"#)
        );
        let reply = site
            .get("/lessons/missing/names?lang=en", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        Ok(())
    }

    #[tokio::test]
    async fn lessons_show_their_video_and_link_to_later_places() -> TestResult {
        let (site, session) = places_site().await?;
        let first = r#"src="/lessons/form/a/videos/video.mp4?lang=en""#;
        let third = r#"<p class="form-place">In the form: <a href="/lessons/form/r?lang=en">Movement 3: Reiteration</a></p>"#;

        // At first, only the first place
        let reply = site.get("/lessons/form/a?lang=en", Some(&session)).await?;
        assert!(reply.body.contains(first), "{}", reply.body);
        assert!(!reply.body.contains("form-place"));
        assert_eq!(reply.body.matches("video-notice").count(), 1);
        assert!(reply.body.contains(
            "<figcaption>A, the first time</figcaption></figure>\n<p class=\"video-notice\">"
        ));
        assert!(reply.body.contains("other.mp4"));

        for lesson in ["a", "b"] {
            let uri = format!("/lessons/form/{lesson}/complete?lang=en");
            let reply = site.post(&uri, Some(&session), "").await?;
            assert_eq!(reply.status, StatusCode::SEE_OTHER, "{lesson}");
        }
        // The reiteration going over movement 3 is open: a link to it at
        // the end of the section on how movement 3 starts, not its video.
        let reply = site.get("/lessons/form/a?lang=en", Some(&session)).await?;
        let body = &reply.body;
        let from_b = body.find("From B.").ok_or("no section on B")?;
        let link = body.find(third).ok_or("no link to movement 3")?;
        assert!(from_b < link, "{body}");
        assert!(!body.contains("/lessons/form/r/videos/"), "{body}");
        assert_eq!(body.matches("<video").count(), 2, "{body}");
        assert_eq!(body.matches("video-notice").count(), 1);
        let reply = site.get("/lessons/form/a?lang=fi", Some(&session)).await?;
        assert!(
            reply
                .body
                .contains(r#"Sarjassa: <a href="/lessons/form/r?lang=fi">Liike 3: Toisto</a>"#),
            "{}",
            reply.body
        );

        // Movement 5 reached: its link goes at the end of its section, the
        // video stays where the text has it.
        for lesson in ["r", "c"] {
            let uri = format!("/lessons/form/{lesson}/complete?lang=en");
            let reply = site.post(&uri, Some(&session), "").await?;
            assert_eq!(reply.status, StatusCode::SEE_OTHER, "{lesson}");
        }
        let reply = site.get("/lessons/form/a?lang=en", Some(&session)).await?;
        let body = &reply.body;
        let fifth = r#"In the form: <a href="/lessons/form/s?lang=en">Movements 3–5: A, C, A</a>"#;
        let from_b = body.find("From B.").ok_or("no section on B")?;
        let from_c = body.find("From C.").ok_or("no section on C")?;
        let third_at = body.find(third).ok_or("movement 3 not shown")?;
        let fifth_at = body.find(fifth).ok_or("movement 5 not shown")?;
        let first_at = body.find(first).ok_or("first place not shown")?;
        assert!(
            from_b < third_at && third_at < from_c && from_c < fifth_at,
            "{body}"
        );
        assert!(fifth_at < first_at, "{body}");
        assert!(!body.contains("<details"), "{body}");
        // A reiteration has no blog link of its own; a movement's lesson
        // has, its name in the search encoded.
        let reply = site.get("/lessons/form/r?lang=en", Some(&session)).await?;
        assert!(!reply.body.contains("blog-link"), "{}", reply.body);
        let reply = site.get("/lessons/form/a?lang=en", Some(&session)).await?;
        assert!(reply.body.contains(r#"<a href="https://www.taichiwayfarer.com/search?q=A">Read about A in the Tai Chi Wayfarer blog</a>"#), "{}", reply.body);
        // The way on from a passed lesson to a reiteration, by its title
        let reply = site.get("/lessons/form/c?lang=en", Some(&session)).await?;
        assert!(
            reply.body.contains(r#"rel="next">A, C, A</a>"#),
            "{}",
            reply.body
        );

        // A reiteration without a title is listed by its movements' names
        let reply = site.get("/lessons/form?lang=fi", Some(&session)).await?;
        let rows = concat!(
            r#"<span class="movement-numbers">3</span><span class="lesson-entry">"#,
            r#"<span class="lesson-status open" role="img" aria-label="Avoinna" title="Avoinna">"#,
        );
        assert!(reply.body.contains(rows), "{}", reply.body);
        let rows = concat!(
            r#"<a href="/lessons/form/s?lang=fi">Aa</a></span>"#,
            r#"<span class="movement-numbers">4</span><span class="lesson-entry continued">"#,
            r#"<a href="/lessons/form/s?lang=fi">Cee</a></span>"#,
            r#"<span class="movement-numbers">5</span><span class="lesson-entry continued">"#,
            r#"<a href="/lessons/form/s?lang=fi">Aa</a></span></li>"#,
        );
        assert!(reply.body.contains(rows), "{}", reply.body);
        let reply = site.get("/lessons/form/s?lang=fi", Some(&session)).await?;
        assert!(
            reply.body.contains("<h2>Aa, cee, aa</h2>"),
            "{}",
            reply.body
        );
        Ok(())
    }

    #[tokio::test]
    async fn logging_out_ends_the_session() -> TestResult {
        let site = site(false).await?;
        let session = site.register("ann@example.fi").await?;
        let reply = site.post("/logout?lang=fi", Some(&session), "").await?;
        assert_eq!(reply.location(), "/?lang=fi");
        assert!(
            reply.headers[header::SET_COOKIE]
                .to_str()?
                .starts_with("session=; Path=/; Max-Age=0")
        );
        let reply = site.get("/account?lang=en", Some(&session)).await?;
        assert_eq!(reply.location(), "/login?lang=en");
        Ok(())
    }

    #[tokio::test]
    async fn deleting_the_account_needs_the_box_ticked() -> TestResult {
        let site = site(false).await?;
        let session = site.register("ann@example.fi").await?;
        let reply = site
            .post("/account/delete?lang=en", Some(&session), "")
            .await?;
        assert_eq!(reply.location(), "/account?lang=en");
        assert!(
            site.members
                .accounts
                .user_by_email("ann@example.fi")
                .await?
                .is_some()
        );

        let reply = site
            .post("/account/delete?lang=en", Some(&session), "confirm=yes")
            .await?;
        assert!(reply.body.contains("Your account has been deleted."));
        assert!(
            reply.headers[header::SET_COOKIE]
                .to_str()?
                .contains("Max-Age=0")
        );
        assert!(
            site.members
                .accounts
                .user_by_email("ann@example.fi")
                .await?
                .is_none()
        );
        Ok(())
    }

    #[tokio::test]
    async fn members_pages_need_nothing_the_policy_blocks() -> TestResult {
        let site = site(false).await?;
        let session = site.register("ann@example.fi").await?;
        for uri in [
            "/login",
            "/register",
            "/lessons",
            "/lessons/slow-set",
            "/lessons/slow-set/preparation",
            "/account",
        ] {
            let reply = site.get(uri, Some(&session)).await?;
            let policy = reply.headers[header::CONTENT_SECURITY_POLICY].to_str()?;
            assert!(policy.contains("form-action 'self'"), "{policy}");
            for blocked in ["<style", " style=", "<iframe", "<base"] {
                assert!(!reply.body.contains(blocked), "{uri}: {blocked}");
            }
            // Scripts only from the site's own files, as the policy allows.
            for script in reply.body.split("<script").skip(1) {
                assert!(script.starts_with(r#" src="/static/"#), "{uri}: {script}");
            }
            for action in reply.body.split(r#" action=""#).skip(1) {
                assert!(action.starts_with('/'), "{uri}: {action}");
            }
        }
        Ok(())
    }

    /// A stand-in for Stripe's API: it answers what the site asks, keeps the
    /// requests, and has one subscription whose state the test sets.
    #[derive(Default)]
    struct FakeStripe {
        requests: std::sync::Mutex<Vec<String>>,
        subscription: std::sync::Mutex<serde_json::Value>,
        /// A second subscription of the same customer, `sub_2`, if set.
        other: std::sync::Mutex<serde_json::Value>,
        /// Whether every request is answered "too many requests".
        rate_limited: std::sync::atomic::AtomicBool,
        /// Whether the customer `cus_1` is deleted, so it has no list.
        customer_deleted: std::sync::atomic::AtomicBool,
        failing: std::sync::atomic::AtomicBool,
    }

    impl FakeStripe {
        fn requests(&self) -> Vec<String> {
            self.requests
                .lock()
                .map(|requests| requests.clone())
                .unwrap_or_default()
        }

        fn set_subscription(&self, user_id: i64, status: &str, period_end: i64) {
            Self::set(&self.subscription, "sub_1", user_id, status, period_end);
        }

        fn set_other(&self, user_id: i64, status: &str, period_end: i64) {
            Self::set(&self.other, "sub_2", user_id, status, period_end);
        }

        fn set(
            subscription: &std::sync::Mutex<serde_json::Value>,
            id: &str,
            user_id: i64,
            status: &str,
            period_end: i64,
        ) {
            if let Ok(mut subscription) = subscription.lock() {
                *subscription = serde_json::json!({
                    "id": id,
                    "customer": "cus_1",
                    "status": status,
                    "metadata": { "user_id": user_id.to_string() },
                    "items": { "data": [{ "current_period_end": period_end }] },
                });
            }
        }
    }

    async fn fake_stripe_api(
        State(fake): State<Arc<FakeStripe>>,
        method: axum::http::Method,
        uri: axum::http::Uri,
        body: String,
    ) -> Response {
        let path = uri.path().to_string();
        if let Ok(mut requests) = fake.requests.lock() {
            requests.push(format!("{method} {path} {body}"));
        }
        if fake.failing.load(std::sync::atomic::Ordering::Relaxed) {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        if fake.rate_limited.load(std::sync::atomic::Ordering::Relaxed) {
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        }
        let get = |subscription: &std::sync::Mutex<serde_json::Value>| {
            subscription
                .lock()
                .map(|subscription| subscription.clone())
                .unwrap_or_default()
        };
        let query = uri.query().unwrap_or_default();
        let deleted = fake
            .customer_deleted
            .load(std::sync::atomic::Ordering::Relaxed)
            && query.contains("customer=cus_1");
        let deleted = deleted
            || fake
                .customer_deleted
                .load(std::sync::atomic::Ordering::Relaxed)
                && body.contains("customer=cus_1");
        if (path == "/v1/subscriptions" || path == "/v1/billing_portal/sessions")
            && (deleted || query.contains("customer=cus_gone"))
        {
            let error = serde_json::json!({
                "error": { "code": "resource_missing", "param": "customer", "message": "No such customer" },
            });
            return (StatusCode::BAD_REQUEST, axum::Json(error)).into_response();
        }
        let json = match (method.as_str(), path.as_str()) {
            ("GET", "/v1/prices/price_month") => serde_json::json!({
                "id": "price_month", "unit_amount": 2500, "currency": "eur",
                "recurring": { "interval": "month" },
            }),
            ("GET", "/v1/prices/price_dollars") => serde_json::json!({
                "id": "price_dollars", "unit_amount": 2500, "currency": "usd",
                "recurring": { "interval": "month" },
            }),
            ("GET", "/v1/prices/price_year") => serde_json::json!({
                "id": "price_year", "unit_amount": 25000, "currency": "eur",
                "recurring": { "interval": "year" },
            }),
            ("POST", "/v1/checkout/sessions") => {
                serde_json::json!({ "url": "https://checkout.stripe.test/pay" })
            }
            ("GET", "/v1/checkout/sessions/cs_test_1") => {
                serde_json::json!({ "subscription": "sub_1" })
            }
            // A checkout whose subscription Stripe then fails to give.
            ("GET", "/v1/checkout/sessions/cs_test_2") => {
                serde_json::json!({ "subscription": "sub_unknown" })
            }
            ("GET", "/v1/subscriptions/sub_1") => get(&fake.subscription),
            ("GET", "/v1/subscriptions/sub_2") => get(&fake.other),
            ("GET", "/v1/subscriptions") => {
                let all = [get(&fake.subscription), get(&fake.other)];
                serde_json::json!({ "data": all.into_iter().filter(|s| !s.is_null()).collect::<Vec<_>>() })
            }
            ("POST", "/v1/customers") => serde_json::json!({ "id": "cus_1" }),
            ("GET", "/v1/checkout/sessions") => {
                serde_json::json!({ "data": [{ "id": "cs_open_1" }] })
            }
            ("POST", "/v1/checkout/sessions/cs_open_1/expire") => {
                serde_json::json!({ "id": "cs_open_1", "status": "expired" })
            }
            ("POST", "/v1/billing_portal/sessions") => {
                serde_json::json!({ "url": "https://billing.stripe.test/portal" })
            }
            ("DELETE", "/v1/customers/cus_1") => {
                serde_json::json!({ "id": "cus_1", "deleted": true })
            }
            // Anything else isn't there, as Stripe says it.
            _ => {
                let error = serde_json::json!({
                    "error": { "code": "resource_missing", "param": "id", "message": "No such object" },
                });
                return (StatusCode::NOT_FOUND, axum::Json(error)).into_response();
            }
        };
        axum::Json(json).into_response()
    }

    async fn site_with_stripe() -> Result<(Site, Arc<FakeStripe>), Box<dyn std::error::Error>> {
        site_with_stripe_failing(false).await
    }

    /// A site whose Stripe is `failing` already when the site starts.
    async fn site_with_stripe_failing(
        failing: bool,
    ) -> Result<(Site, Arc<FakeStripe>), Box<dyn std::error::Error>> {
        let fake = Arc::new(FakeStripe::default());
        fake.failing
            .store(failing, std::sync::atomic::Ordering::Relaxed);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let api = Router::new()
            .fallback(fake_stripe_api)
            .with_state(fake.clone());
        tokio::spawn(async move { axum::serve(listener, api).await });
        let stripe = Stripe::connect(stripe::Settings {
            api_url: format!("http://{address}"),
            secret_key: "sk_test".to_string(),
            webhook_secret: "whsec_test".to_string(),
            monthly_price: "price_month".to_string(),
            yearly_price: "price_year".to_string(),
            automatic_tax: false,
        })
        .await?;
        let site = site_with(false, AsyncStubTransport::new_ok(), Some(stripe)).await?;
        Ok((site, fake))
    }

    async fn webhook(
        site: &Site,
        payload: &str,
        signature: &str,
    ) -> Result<StatusCode, Box<dyn std::error::Error>> {
        let request = Request::builder()
            .method("POST")
            .uri("/stripe/webhook")
            .header("stripe-signature", signature)
            .body(Body::from(payload.to_string()))?;
        Ok(site.app.clone().oneshot(request).await?.status())
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines, reason = "one membership from start to end")]
    async fn memberships_are_bought_managed_and_ended_through_stripe() -> TestResult {
        let (site, fake) = site_with_stripe().await?;
        let session = site.register("ann@example.fi").await?;
        let user = site
            .members
            .accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;

        let reply = site.get("/account?lang=fi", Some(&session)).await?;
        assert!(reply.body.contains(
            r#"<button type="submit" name="plan" value="monthly">Liity: 25 € kuukaudessa</button>"#
        ));
        assert!(reply.body.contains(
            r#"<button type="submit" name="plan" value="yearly">Liity: 250 € vuodessa</button>"#
        ));
        let reply = site
            .get("/lessons/slow-set/single-whip?lang=en", Some(&session))
            .await?;
        assert!(reply.body.contains(r#"This class is for members. <a href="/account?lang=en#membership">Become a member</a>."#));

        let reply = site
            .post(
                "/membership/checkout?lang=en",
                Some(&session),
                "plan=monthly&withdrawal=yes",
            )
            .await?;
        assert_eq!(reply.status, StatusCode::SEE_OTHER);
        assert_eq!(reply.location(), "https://checkout.stripe.test/pay");
        let checkout = fake
            .requests()
            .into_iter()
            .find(|request| request.starts_with("POST /v1/checkout/sessions "))
            .ok_or("no checkout")?;
        let requests = fake.requests();
        let customer = requests
            .iter()
            .find(|request| request.starts_with("POST /v1/customers "))
            .ok_or("no customer made")?;
        assert!(customer.contains("email=ann%40example.fi"), "{customer}");
        assert!(
            customer.contains(&format!("metadata%5Buser_id%5D={}", user.id)),
            "{customer}"
        );
        // A checkout page left open in another tab can't be paid any more.
        let expired = requests
            .iter()
            .position(|request| request.starts_with("POST /v1/checkout/sessions/cs_open_1/expire"));
        let made = requests
            .iter()
            .position(|request| request.starts_with("POST /v1/checkout/sessions "));
        assert!(expired.is_some() && expired < made, "{requests:?}");
        for part in [
            "mode=subscription",
            "line_items%5B0%5D%5Bprice%5D=price_month",
            "customer=cus_1",
            &format!("subscription_data%5Bmetadata%5D%5Buser_id%5D={}", user.id),
            "success_url=https%3A%2F%2Fexample.test%2Fmembership%2Fwelcome%3Fsession%3D%7BCHECKOUT_SESSION_ID%7D%26lang%3Den",
            "locale=en",
            "allow_promotion_codes=true",
        ] {
            assert!(checkout.contains(part), "{part} not in {checkout}");
        }

        // Stripe failing to give the subscription bought still welcomes,
        // the payment being processed.
        let reply = site
            .get(
                "/membership/welcome?session=cs_test_2&lang=en",
                Some(&session),
            )
            .await?;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert!(!reply.body.contains("Your membership is active"));

        // Back from paying, the membership starts without waiting for Stripe's webhook.
        let period_end = Utc::now().timestamp() + 30 * 24 * 3600;
        fake.set_subscription(user.id, "active", period_end);
        let reply = site
            .get(
                "/membership/welcome?session=cs_test_1&lang=en",
                Some(&session),
            )
            .await?;
        assert!(reply.body.contains("Your membership is active. Welcome!"));
        let reply = site
            .get("/lessons/slow-set/single-whip?lang=en", Some(&session))
            .await?;
        assert!(
            reply
                .body
                .contains("opens when you have passed the one before it")
        );
        let reply = site.get("/account?lang=en", Some(&session)).await?;
        assert!(reply.body.contains("Manage membership and payments"));
        assert!(!reply.body.contains("Join for"));

        let reply = site
            .post("/membership/manage?lang=en", Some(&session), "")
            .await?;
        assert_eq!(reply.location(), "https://billing.stripe.test/portal");
        assert!(
            fake.requests()
                .iter()
                .any(|request| request.starts_with("POST /v1/billing_portal/sessions customer=cus_1&return_url=https%3A%2F%2Fexample.test%2Faccount%3Flang%3Den"))
        );

        // Canceling in the portal reaches the site by a webhook.
        fake.set_subscription(user.id, "canceled", period_end);
        let payload =
            r#"{"type":"customer.subscription.deleted","data":{"object":{"id":"sub_1"}}}"#;
        let now = Utc::now().timestamp();
        let wrong = stripe::sign("whsec_other", payload.as_bytes(), now);
        assert_eq!(
            webhook(&site, payload, &wrong).await?,
            StatusCode::BAD_REQUEST
        );
        assert!(
            site.members
                .accounts
                .user_by_id(user.id)
                .await?
                .ok_or("gone")?
                .is_member(Utc::now())
        );
        let signature = stripe::sign("whsec_test", payload.as_bytes(), now);
        assert_eq!(webhook(&site, payload, &signature).await?, StatusCode::OK);
        assert!(
            !site
                .members
                .accounts
                .user_by_id(user.id)
                .await?
                .ok_or("gone")?
                .is_member(Utc::now() + accounts::MEMBERSHIP_GRACE)
        );
        // Ended at once: the lessons stay open for the grace day, but the
        // account page says it ended and offers joining again.
        let reply = site.get("/account?lang=en", Some(&session)).await?;
        assert!(
            reply.body.contains("Your membership ended on"),
            "{}",
            reply.body
        );
        assert!(reply.body.contains("Join for 25 €"));
        let reply = site
            .post(
                "/membership/checkout?lang=en",
                Some(&session),
                "plan=yearly&withdrawal=yes",
            )
            .await?;
        assert_ne!(
            reply.location(),
            "/account?lang=en",
            "joining again is let through"
        );

        // Deleting the account deletes the Stripe customer too.
        site.post("/account/delete?lang=en", Some(&session), "confirm=yes")
            .await?;
        assert!(
            fake.requests()
                .iter()
                .any(|request| request.starts_with("DELETE /v1/customers/cus_1"))
        );
        Ok(())
    }

    #[tokio::test]
    async fn stripe_failures_are_told_and_webhooks_retried() -> TestResult {
        let (site, fake) = site_with_stripe().await?;
        let session = site.register("ann@example.fi").await?;
        fake.failing
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let reply = site
            .post(
                "/membership/checkout?lang=en",
                Some(&session),
                "plan=yearly&withdrawal=yes",
            )
            .await?;
        assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            reply
                .body
                .contains("The payment service can't be reached right now.")
        );

        // Stripe tries a webhook again later when the site answers with an error.
        let payload =
            r#"{"type":"customer.subscription.updated","data":{"object":{"id":"sub_1"}}}"#;
        let signature = stripe::sign("whsec_test", payload.as_bytes(), Utc::now().timestamp());
        assert_eq!(
            webhook(&site, payload, &signature).await?,
            StatusCode::INTERNAL_SERVER_ERROR
        );
        let ignored = r#"{"type":"invoice.paid","data":{"object":{"id":"in_1"}}}"#;
        let signature = stripe::sign("whsec_test", ignored.as_bytes(), Utc::now().timestamp());
        assert_eq!(webhook(&site, ignored, &signature).await?, StatusCode::OK);

        // Deleting an account waits for Stripe, saying so.
        let accounts = &site.members.accounts;
        let user = accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        let ended = Utc::now() - Duration::days(1);
        accounts
            .record_subscription(user.id, "cus_1", "sub_1", Some(ended), ended)
            .await?;
        let reply = site
            .post("/account/delete?lang=en", Some(&session), "confirm=yes")
            .await?;
        assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            reply
                .body
                .contains("The payment service can't be reached right now.")
        );
        assert!(accounts.user_by_id(user.id).await?.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn registering_needs_the_terms_accepted() -> TestResult {
        let site = site(false).await?;
        let reply = site.get("/register?lang=en", None).await?;
        assert!(reply.body.contains(r#"<input type="checkbox" name="terms" value="yes" required> <span>I accept the <a href="/terms?lang=en">terms of use</a> and have read the <a href="/privacy?lang=en">privacy notice</a>.</span>"#));
        let reply = site.get("/login?lang=en", None).await?;
        assert!(!reply.body.contains(r#"name="terms""#));

        let reply = site
            .post("/register?lang=fi", None, "email=ann%40example.fi")
            .await?;
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(reply.body.contains("Hyväksy käyttöehdot."));
        assert!(reply.body.contains(r#"value="ann@example.fi""#));
        assert_eq!(site.sent_tokens().await, [] as [std::string::String; 0]);
        Ok(())
    }

    #[tokio::test]
    async fn terms_and_privacy_notice_are_public_in_both_languages() -> TestResult {
        let site = site(false).await?;
        for (uri, title, text) in [
            ("/terms?lang=en", "Terms of use", "is not allowed."),
            ("/terms?lang=fi", "Käyttöehdot", "on kielletty."),
            (
                "/privacy?lang=en",
                "Privacy notice",
                "Taiji-Timo, business ID 2212553-3",
            ),
            (
                "/privacy?lang=fi",
                "Tietosuojaseloste",
                "Taiji-Timo, Y-tunnus 2212553-3",
            ),
        ] {
            let reply = site.get(uri, None).await?;
            assert_eq!(reply.status, StatusCode::OK, "{uri}");
            assert!(reply.body.contains(&format!("<h2>{title}</h2>")), "{uri}");
            assert!(reply.body.contains(text), "{uri}");
            assert_eq!(
                reply.headers[header::CACHE_CONTROL],
                "private, no-cache",
                "{uri}"
            );
        }
        // Every members' page links to both.
        let reply = site.get("/lessons?lang=fi", None).await?;
        assert!(reply.body.contains(r#"<p class="legal-links"><a href="/terms?lang=fi">Käyttöehdot</a> · <a href="/privacy?lang=fi">Tietosuojaseloste</a></p>"#));
        Ok(())
    }

    #[tokio::test]
    async fn accounts_are_deleted_though_their_stripe_customer_is_gone() -> TestResult {
        let (site, fake) = site_with_stripe().await?;
        let accounts = &site.members.accounts;
        let mut sessions = Vec::new();
        for (email, customer) in [
            ("ann@example.fi", "cus_gone"),
            ("bob@example.fi", "cus_gone_too"),
        ] {
            sessions.push(site.register(email).await?);
            let user = accounts.user_by_email(email).await?.ok_or("no user")?;
            // Paid once, its customer since deleted in Stripe's dashboard.
            let until = Utc::now() - Duration::days(1);
            accounts
                .record_subscription(user.id, customer, "sub_old", Some(until), until)
                .await?;
        }
        let reply = site
            .post("/account/delete?lang=en", Some(&sessions[0]), "confirm=yes")
            .await?;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert!(accounts.user_by_email("ann@example.fi").await?.is_none());
        assert!(
            fake.requests()
                .iter()
                .any(|request| request.starts_with("DELETE /v1/customers/cus_gone"))
        );

        // The sweep of unused accounts deletes such an account too.
        let later = Utc::now() + accounts::INACTIVE_AFTER + Duration::days(1);
        site.members.sweep_inactive(later).await?;
        site.members
            .sweep_inactive(later + accounts::WARNING_AHEAD + Duration::days(1))
            .await?;
        assert!(accounts.user_by_email("bob@example.fi").await?.is_none());
        assert!(
            fake.requests()
                .iter()
                .any(|request| request.starts_with("DELETE /v1/customers/cus_gone_too"))
        );
        Ok(())
    }

    #[tokio::test]
    async fn the_site_starts_while_stripe_limits_requests() -> TestResult {
        let fake = Arc::new(FakeStripe::default());
        fake.rate_limited
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let api = Router::new()
            .fallback(fake_stripe_api)
            .with_state(fake.clone());
        tokio::spawn(async move { axum::serve(listener, api).await });
        let stripe = Stripe::connect(stripe::Settings {
            api_url: format!("http://{address}"),
            secret_key: "sk_test".to_string(),
            webhook_secret: "whsec_test".to_string(),
            monthly_price: "price_month".to_string(),
            yearly_price: "price_year".to_string(),
            automatic_tax: false,
        })
        .await?;
        assert_eq!(stripe.prices(), None);
        Ok(())
    }

    #[tokio::test]
    async fn the_site_starts_while_stripe_cant_be_reached() -> TestResult {
        let (site, fake) = site_with_stripe_failing(true).await?;
        let session = site.register("ann@example.fi").await?;
        let reply = site.get("/account?lang=en", Some(&session)).await?;
        assert!(!reply.body.contains("Join for"), "{}", reply.body);
        assert!(reply.body.contains(r#"<p class="error" role="alert">"#));
        let reply = site
            .post(
                "/membership/checkout?lang=en",
                Some(&session),
                "plan=monthly&withdrawal=yes",
            )
            .await?;
        assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);

        fake.failing
            .store(false, std::sync::atomic::Ordering::Relaxed);
        let stripe = site.members.stripe.as_ref().ok_or("no Stripe")?;
        stripe.fetch_prices().await?;
        let reply = site.get("/account?lang=en", Some(&session)).await?;
        assert!(reply.body.contains("Join for 25 €"), "{}", reply.body);
        Ok(())
    }

    #[tokio::test]
    async fn a_price_unknown_or_not_in_euros_stops_the_start() -> TestResult {
        let fake = Arc::new(FakeStripe::default());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let api = Router::new()
            .fallback(fake_stripe_api)
            .with_state(fake.clone());
        tokio::spawn(async move { axum::serve(listener, api).await });
        for (price, said) in [
            ("price_mistyped", "price_mistyped"),
            ("price_dollars", "should be in euros, not usd"),
        ] {
            let connected = Stripe::connect(stripe::Settings {
                api_url: format!("http://{address}"),
                secret_key: "sk_test".to_string(),
                webhook_secret: "whsec_test".to_string(),
                monthly_price: price.to_string(),
                yearly_price: "price_year".to_string(),
                automatic_tax: false,
            })
            .await;
            let error = connected.err().ok_or("connected")?;
            assert!(error.contains(said), "{error}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_member_has_one_subscription_at_a_time() -> TestResult {
        let (site, fake) = site_with_stripe().await?;
        let session = site.register("ann@example.fi").await?;
        let accounts = &site.members.accounts;
        let user = accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        let join = "plan=monthly&withdrawal=yes";
        site.post("/membership/checkout?lang=en", Some(&session), join)
            .await?;

        // Paid in one tab, the site not told yet: joining again in another
        // records that subscription instead of selling a second.
        let period_end = Utc::now().timestamp() + 30 * 24 * 3600;
        fake.set_subscription(user.id, "active", period_end);
        let checkouts = |fake: &FakeStripe| {
            fake.requests()
                .iter()
                .filter(|request| request.starts_with("POST /v1/checkout/sessions "))
                .count()
        };
        assert_eq!(checkouts(&fake), 1);
        let reply = site
            .post("/membership/checkout?lang=en", Some(&session), join)
            .await?;
        assert_eq!(reply.location(), "/account?lang=en");
        assert_eq!(checkouts(&fake), 1);
        let reply = site.get("/account?lang=en", Some(&session)).await?;
        assert!(
            reply.body.contains("Membership paid until"),
            "{}",
            reply.body
        );

        // With two subscriptions after all, the one paid further is the
        // membership, whichever is told about.
        let year_end = period_end + 335 * 24 * 3600;
        fake.set_other(user.id, "active", year_end);
        let payload =
            r#"{"type":"customer.subscription.updated","data":{"object":{"id":"sub_1"}}}"#;
        let signature = stripe::sign("whsec_test", payload.as_bytes(), Utc::now().timestamp());
        assert_eq!(webhook(&site, payload, &signature).await?, StatusCode::OK);
        let user = accounts.user_by_id(user.id).await?.ok_or("no user")?;
        assert!(user.is_paid(Utc::now() + Duration::days(300)));

        // The one ending keeps the membership on the other.
        fake.set_other(user.id, "active", period_end);
        fake.set_subscription(user.id, "canceled", period_end);
        let payload =
            r#"{"type":"customer.subscription.deleted","data":{"object":{"id":"sub_1"}}}"#;
        let signature = stripe::sign("whsec_test", payload.as_bytes(), Utc::now().timestamp());
        assert_eq!(webhook(&site, payload, &signature).await?, StatusCode::OK);
        let user = accounts.user_by_id(user.id).await?.ok_or("no user")?;
        assert!(user.is_member(Utc::now()));
        fake.set_other(user.id, "canceled", period_end);
        let payload =
            r#"{"type":"customer.subscription.deleted","data":{"object":{"id":"sub_2"}}}"#;
        let signature = stripe::sign("whsec_test", payload.as_bytes(), Utc::now().timestamp());
        assert_eq!(webhook(&site, payload, &signature).await?, StatusCode::OK);
        let user = accounts.user_by_id(user.id).await?.ok_or("no user")?;
        assert!(!user.is_member(Utc::now() + accounts::MEMBERSHIP_GRACE));
        Ok(())
    }

    #[tokio::test]
    async fn joins_at_the_same_moment_go_one_at_a_time() -> TestResult {
        let (site, fake) = site_with_stripe().await?;
        let session = site.register("ann@example.fi").await?;
        let join = |plan: &'static str| {
            let (site, session) = (&site, &session);
            async move {
                site.post(
                    "/membership/checkout?lang=en",
                    Some(session),
                    &format!("plan={plan}&withdrawal=yes"),
                )
                .await
            }
        };
        let (monthly, yearly) = tokio::join!(join("monthly"), join("yearly"));
        assert_eq!(monthly?.status, StatusCode::SEE_OTHER);
        assert_eq!(yearly?.status, StatusCode::SEE_OTHER);
        // The second looks for open checkout pages only after the first
        // made its own, so that it can close it.
        let requests = fake.requests();
        let at = |prefix: &str| -> Vec<usize> {
            requests
                .iter()
                .enumerate()
                .filter(|(_, request)| request.starts_with(prefix))
                .map(|(index, _)| index)
                .collect()
        };
        let looked = at("GET /v1/checkout/sessions ");
        let made = at("POST /v1/checkout/sessions ");
        assert_eq!((looked.len(), made.len()), (2, 2), "{requests:?}");
        assert!(made[0] < looked[1], "{requests:?}");
        // The second finds the customer the first made, and makes none.
        assert_eq!(at("POST /v1/customers ").len(), 1, "{requests:?}");
        assert_eq!(at("DELETE /v1/customers/").len(), 0, "{requests:?}");
        Ok(())
    }

    #[tokio::test]
    async fn joining_again_replaces_a_stripe_customer_since_deleted() -> TestResult {
        let (site, fake) = site_with_stripe().await?;
        let session = site.register("ann@example.fi").await?;
        let accounts = &site.members.accounts;
        let user = accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        let ended = Utc::now() - Duration::days(1);
        accounts
            .record_subscription(user.id, "cus_gone", "sub_old", Some(ended), ended)
            .await?;
        let reply = site
            .post(
                "/membership/checkout?lang=en",
                Some(&session),
                "plan=monthly&withdrawal=yes",
            )
            .await?;
        assert_eq!(reply.location(), "https://checkout.stripe.test/pay");
        let user = accounts.user_by_id(user.id).await?.ok_or("no user")?;
        assert_eq!(user.stripe_customer_id.as_deref(), Some("cus_1"));
        assert!(
            fake.requests()
                .iter()
                .any(|request| request.starts_with("POST /v1/checkout/sessions ")
                    && request.contains("customer=cus_1"))
        );
        Ok(())
    }

    #[tokio::test]
    async fn deleting_a_stripe_customers_account_waits_for_stripe_unless_unused() -> TestResult {
        let site = site(false).await?;
        let notes = |site: &Site| {
            let outbox = site.outbox.clone();
            async move {
                outbox
                    .messages()
                    .await
                    .into_iter()
                    .filter(|(envelope, _)| {
                        envelope
                            .to()
                            .iter()
                            .any(|to| to.to_string() == "admin@example.test")
                    })
                    .map(|(_, raw)| raw.replace("=\r\n", ""))
                    .collect::<Vec<_>>()
            }
        };
        let accounts = &site.members.accounts;
        let user = |email: &'static str| async move {
            let user = accounts.user_by_email(email).await?;
            user.ok_or_else(|| Box::<dyn std::error::Error>::from("no user"))
        };

        // Still paying: without Stripe, the payments couldn't be ended, so
        // the account waits, and the admin is told.
        let session = site.register("ann@example.fi").await?;
        let ann = user("ann@example.fi").await?;
        let until = Utc::now() + Duration::days(20);
        accounts
            .record_subscription(ann.id, "cus_1", "sub_1", Some(until), Utc::now())
            .await?;
        let reply = site
            .post("/account/delete?lang=en", Some(&session), "confirm=yes")
            .await?;
        assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(accounts.user_by_id(ann.id).await?.is_some());
        let sent = notes(&site).await;
        assert_eq!(sent.len(), 1);
        assert!(
            sent[0].contains("Cancel it and delete the customer cus_1"),
            "{}",
            sent[0]
        );
        // Asked again, the note isn't sent again the same day.
        site.post("/account/delete?lang=en", Some(&session), "confirm=yes")
            .await?;
        assert_eq!(notes(&site).await.len(), 1);

        // In the grace days, Stripe may still be retrying: it waits too.
        let session = site.register("bob@example.fi").await?;
        let bob = user("bob@example.fi").await?;
        let just_ended = Utc::now() - Duration::hours(1);
        accounts
            .record_subscription(bob.id, "cus_2", "sub_2", Some(just_ended), just_ended)
            .await?;
        site.post("/account/delete?lang=en", Some(&session), "confirm=yes")
            .await?;
        assert!(accounts.user_by_id(bob.id).await?.is_some());
        assert_eq!(notes(&site).await.len(), 2);

        // Ended: the account goes, its customer left to delete by hand.
        let ended = Utc::now() - Duration::days(2);
        accounts
            .record_subscription(bob.id, "cus_2", "sub_2", Some(ended), ended)
            .await?;
        site.post("/account/delete?lang=en", Some(&session), "confirm=yes")
            .await?;
        assert!(accounts.user_by_id(bob.id).await?.is_none());
        let sent = notes(&site).await;
        assert_eq!(sent.len(), 3);
        assert!(
            sent[2].contains("its Stripe customer cus_2 is left"),
            "{}",
            sent[2]
        );

        // Unused, the sweep deletes it too, with the same note.
        site.register("carl@example.fi").await?;
        let carl = user("carl@example.fi").await?;
        accounts
            .record_subscription(carl.id, "cus_3", "sub_3", Some(ended), ended)
            .await?;
        let later = Utc::now() + accounts::INACTIVE_AFTER + Duration::days(1);
        site.members.sweep_inactive(later).await?;
        site.members
            .sweep_inactive(later + accounts::WARNING_AHEAD + Duration::days(1))
            .await?;
        assert!(accounts.user_by_id(carl.id).await?.is_none());
        // Ann's too, her paid time long over.
        let sent = notes(&site).await;
        assert_eq!(sent.len(), 5);
        assert!(
            sent[3..]
                .iter()
                .any(|note| note.contains("unused account") && note.contains("cus_3 is left")),
            "{sent:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn subscriptions_go_to_their_customers_account_not_a_user_id() -> TestResult {
        let (site, fake) = site_with_stripe().await?;
        site.register("ann@example.fi").await?;
        let user = site
            .members
            .accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        // Ann has no customer cus_1: a subscription naming her id, as a
        // deleted account's with the same id would, gives her nothing.
        let period_end = Utc::now().timestamp() + 30 * 24 * 3600;
        fake.set_subscription(user.id, "active", period_end);
        let payload =
            r#"{"type":"customer.subscription.updated","data":{"object":{"id":"sub_1"}}}"#;
        let signature = stripe::sign("whsec_test", payload.as_bytes(), Utc::now().timestamp());
        assert_eq!(webhook(&site, payload, &signature).await?, StatusCode::OK);
        let user = site
            .members
            .accounts
            .user_by_id(user.id)
            .await?
            .ok_or("no user")?;
        assert!(!user.is_member(Utc::now()));
        Ok(())
    }

    #[tokio::test]
    async fn turning_back_from_the_checkout_isnt_an_ended_membership() -> TestResult {
        let (site, _fake) = site_with_stripe().await?;
        let session = site.register("ann@example.fi").await?;
        site.post(
            "/membership/checkout?lang=en",
            Some(&session),
            "plan=monthly&withdrawal=yes",
        )
        .await?;
        let reply = site.get("/account?lang=en", Some(&session)).await?;
        assert!(reply.body.contains("No membership yet"), "{}", reply.body);
        assert!(!reply.body.contains("Manage membership and payments"));

        // Once paid and ended, the portal stays at hand for the receipts,
        // beside joining again.
        let user = site
            .members
            .accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        let ended = Utc::now() - Duration::days(3);
        site.members
            .accounts
            .record_subscription(user.id, "cus_1", "sub_1", Some(ended), ended)
            .await?;
        let reply = site.get("/account?lang=en", Some(&session)).await?;
        assert!(
            reply.body.contains("Your membership ended on"),
            "{}",
            reply.body
        );
        assert!(reply.body.contains("Manage membership and payments"));
        assert!(reply.body.contains("Join for 25 €"));
        Ok(())
    }

    #[tokio::test]
    async fn a_deleted_customers_ended_subscription_is_answered() -> TestResult {
        let (site, fake) = site_with_stripe().await?;
        let session = site.register("ann@example.fi").await?;
        let accounts = &site.members.accounts;
        let user = accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        let period_end = Utc::now().timestamp() + 30 * 24 * 3600;
        let until = chrono::DateTime::from_timestamp(period_end, 0).ok_or("time")?;
        accounts
            .record_subscription(user.id, "cus_1", "sub_1", Some(until), Utc::now())
            .await?;
        fake.set_subscription(user.id, "canceled", period_end);
        fake.customer_deleted
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let payload =
            r#"{"type":"customer.subscription.deleted","data":{"object":{"id":"sub_1"}}}"#;
        let signature = stripe::sign("whsec_test", payload.as_bytes(), Utc::now().timestamp());
        assert_eq!(webhook(&site, payload, &signature).await?, StatusCode::OK);
        let user = accounts.user_by_id(user.id).await?.ok_or("no user")?;
        assert!(!user.is_member(Utc::now() + accounts::MEMBERSHIP_GRACE));

        // Managing it forgets the customer, instead of failing for good.
        let reply = site
            .post("/membership/manage?lang=en", Some(&session), "")
            .await?;
        assert_eq!(reply.location(), "/account?lang=en");
        let user = accounts.user_by_id(user.id).await?.ok_or("no user")?;
        assert_eq!(user.stripe_customer_id, None);
        let reply = site.get("/account?lang=en", Some(&session)).await?;
        assert!(!reply.body.contains("Manage membership and payments"));
        accounts
            .record_subscription(user.id, "cus_1", "sub_1", Some(until), Utc::now())
            .await?;

        // Nor once the account is gone.
        site.post("/account/delete?lang=en", Some(&session), "confirm=yes")
            .await?;
        assert!(accounts.user_by_id(user.id).await?.is_none());
        assert_eq!(webhook(&site, payload, &signature).await?, StatusCode::OK);
        Ok(())
    }

    #[tokio::test]
    async fn joining_needs_the_right_of_withdrawal_given_up() -> TestResult {
        let (site, fake) = site_with_stripe().await?;
        let session = site.register("ann@example.fi").await?;
        let reply = site.get("/account?lang=en", Some(&session)).await?;
        assert!(
            reply
                .body
                .contains(r#"<input type="checkbox" name="withdrawal" value="yes" required>"#)
        );
        let reply = site
            .post(
                "/membership/checkout?lang=en",
                Some(&session),
                "plan=monthly",
            )
            .await?;
        assert_eq!(reply.location(), "/account?lang=en");
        assert!(
            !fake
                .requests()
                .iter()
                .any(|request| request.starts_with("POST /v1/checkout/sessions"))
        );
        Ok(())
    }
}
