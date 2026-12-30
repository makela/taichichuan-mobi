//! The members' area: registering and logging in with links sent by email,
//! the account page, and the lessons with each member's progress.
//!
//! The login and registration forms are made by `email_form`, so that they
//! can go on the front page too once the lessons are open to all.

use axum::{
    Form, Router,
    extract::{MatchedPath, Path as UrlPath, Query, Request, State, rejection::QueryRejection},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use jiff::{SignedDuration, Timestamp};
use lettre::message::Mailbox;
use maud::{Markup, PreEscaped, html};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tower::ServiceExt;
use tower_http::services::ServeFile;

use crate::accounts::{self, Accounts, LinkKind, Refused, SESSION_LIFETIME, User, days};
use crate::form_guard::{self, FormGuard};
use crate::lessons::{
    Access, Course, Kind, Learner, Lesson, LessonId, Passing, PlaceVideo, Question, Section, Set,
    Shown, VideoGroup, day_start, render_markdown,
};
use crate::mail::{self, Encryption, Mailer};
use crate::names::{self, Direction, Form as NameForm};
use crate::stripe::{self, PaidCheckout, Stripe, Webhook};
use crate::{
    Language, LanguageQuery, Translations, handler_404, layout, linked_markup, not_found,
    teacher_mailto,
};

mod reminders;

pub use reminders::next_round as next_reminders;

/// The session cookie. With the `__Host-` prefix browsers take it only from
/// this very host over HTTPS, so another site under the same domain can't
/// set one, e.g. to log the visitor in to someone else's account.
const SESSION_COOKIE: &str = "__Host-session";

/// The session cookie in development mode: the prefix needs HTTPS.
const DEV_SESSION_COOKIE: &str = "session";

/// The header in which nginx tells the sender's address of the forms that
/// email a link (see nix/module.nix).
const LINK_SENDER: &str = "x-link-sender";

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
    /// Payments; without them, courses can't be bought.
    stripe: Option<Stripe>,
    /// Addresses whose accounts have the development tools, as in
    /// development mode, without its other changes.
    developers: HashSet<String>,
    /// Login links being emailed in the background, see `send_link`.
    sending: std::sync::atomic::AtomicUsize,
    /// The locks of the members buying now, by user id, see `buying_alone`.
    buying: std::sync::Mutex<HashMap<i64, Arc<tokio::sync::Mutex<()>>>>,
    /// Where notes about things to do by hand go, by `ADMIN_EMAIL`; none
    /// without it.
    admin: Option<Mailbox>,
    /// When each note last went out, so that one stuck goes once a day.
    notified: std::sync::Mutex<HashMap<String, std::time::Instant>>,
    /// Keeps bots from emailing strangers with the forms.
    guard: FormGuard,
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
        let mut not_on_sale = Vec::new();
        let stripe = match setting("STRIPE_SECRET_KEY_FILE") {
            None => {
                tracing::info!("STRIPE_SECRET_KEY_FILE isn't set: courses can't be bought");
                None
            }
            Some(key_file) => {
                let read = |name: &str, file: &str| {
                    std::fs::read_to_string(file)
                        .map(|text| text.trim().to_string())
                        .map_err(|error| format!("{name} {file}: {error}"))
                };
                let required = |name: &str| setting(name).ok_or(format!("payments need {name}"));
                let course_prices;
                (course_prices, not_on_sale) =
                    self::course_prices(&required("STRIPE_COURSE_PRICES")?, &course)?;
                let settings = stripe::Settings {
                    api_url: setting("STRIPE_API_URL")
                        .unwrap_or("https://api.stripe.com".to_string()),
                    secret_key: read("STRIPE_SECRET_KEY_FILE", &key_file)?,
                    webhook_secret: read(
                        "STRIPE_WEBHOOK_SECRET_FILE",
                        &required("STRIPE_WEBHOOK_SECRET_FILE")?,
                    )?,
                    course_prices,
                    automatic_tax: crate::flag_enabled(setting("STRIPE_AUTOMATIC_TAX").as_deref()),
                };
                let stripe = Stripe::connect(settings).await?;
                if let Some(prices) = stripe.prices() {
                    for set in course.sets().iter().filter(|set| set.kind == Kind::Form) {
                        match prices.of(&set.slug) {
                            Some(price) => {
                                tracing::info!(set = %set.slug, price = %price.text(Language::En), "A course on sale");
                            }
                            None => {
                                tracing::warn!(set = %set.slug, "A course without a price in STRIPE_COURSE_PRICES isn't on sale");
                            }
                        }
                    }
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
        let developers = addresses_from("DEVELOPERS_FILE", setting("DEVELOPERS_FILE"))?;
        if !developers.is_empty() {
            tracing::info!(developers = developers.len(), "Developers read");
        }
        let members = Self {
            sending: std::sync::atomic::AtomicUsize::new(0),
            buying: std::sync::Mutex::default(),
            notified: std::sync::Mutex::default(),
            guard: FormGuard::new()?,
            stripe,
            admin,
            developers,
            course,
            accounts: Accounts::new(pool),
            mailer,
            from,
            site_url: site_url.trim_end_matches('/').to_string(),
            dev,
        };
        members.note_questions(Timestamp::now()).await?;
        members.tell_not_on_sale(&not_on_sale).await;
        Ok(members)
    }

    /// Tells the admin of the prices that sell nothing, see `course_prices`.
    async fn tell_not_on_sale(&self, problems: &[String]) {
        if problems.is_empty() {
            return;
        }
        let problems = problems.join("\n");
        tracing::error!(%problems, "Prices that sell nothing");
        let body = format!(
            "The site started, but these prices sell nothing:\n{problems}\n\nWas a course \
             renamed or left out of course.toml?"
        );
        // The site doesn't wait long for an email service that's down.
        let notice = self.notify_admin("prices", "a course isn't on sale", &body);
        let wait = std::time::Duration::from_secs(10);
        if tokio::time::timeout(wait, notice).await.is_err() {
            tracing::error!("The admin wasn't told of the prices in time");
        }
    }

    /// Records the course's quiz questions, those not known yet as coming
    /// at `now`, see `Accounts::note_questions`.
    async fn note_questions(&self, now: Timestamp) -> Result<(), String> {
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

/// The sets' slugs with their Stripe prices.
type CoursePrices = Vec<(String, String)>;

/// The courses' Stripe prices in `text`, `STRIPE_COURSE_PRICES`: each the
/// price of a form in `course`. Others are told apart, not refused, so that a
/// course renamed or left out doesn't keep the whole site from starting.
fn course_prices(text: &str, course: &Course) -> Result<(CoursePrices, Vec<String>), String> {
    let prices = stripe::parse_course_prices(text)
        .map_err(|error| format!("STRIPE_COURSE_PRICES: {error}"))?;
    let mut unknown = Vec::new();
    let known = prices
        .into_iter()
        .filter(|(set, _)| match course.find_set(set) {
            Some((_, found)) if found.kind == Kind::Form => true,
            Some(_) => {
                unknown.push(format!(
                    "STRIPE_COURSE_PRICES: {set:?} is practices, which are open to all"
                ));
                false
            }
            None => {
                unknown.push(format!(
                    "STRIPE_COURSE_PRICES: no set {set:?} in the course"
                ));
                false
            }
        })
        .collect();
    Ok((known, unknown))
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

pub fn router(members: Arc<Members>) -> Router {
    // The courses are the front page, and their old address leads there.
    let courses = Router::new()
        .route("/", get(course_page))
        .route("/courses", get(old_courses_url))
        .route("/about", get(about_page));
    let router = courses
        .route("/login", get(login_page).post(login))
        .route("/register", get(register_page).post(register))
        .route("/login/confirm", get(confirm_page).post(confirm))
        .route("/logout", post(logout))
        .route("/logout/others", post(logout_others))
        .route("/account", get(account_page))
        .route("/account/data", get(download_data))
        .route("/account/delete", post(delete_account))
        .route("/reminders", post(reminders::change))
        .route("/reminders/try", post(reminders::send_now))
        .route(
            "/reminders/off",
            get(reminders::off_page).post(reminders::turn_off),
        )
        .route("/courses/videos/{file}", get(course_video))
        .route("/stripe/webhook", post(stripe_webhook))
        .route("/terms", get(terms_page))
        .route("/privacy", get(privacy_page));
    // A form's pages are under /courses, practices' at the top level, see
    // `Set::path`; `set_place` keeps each set at its own.
    let sets = Router::new()
        .route("/courses/{set}", get(set_page))
        .route("/courses/{set}/videos/{file}", get(set_video))
        .route("/courses/{set}/names", get(names_page))
        .route("/courses/{set}/buy", post(buy_course))
        .route("/courses/{set}/welcome", get(course_welcome))
        .route("/courses/{set}/{lesson}", get(lesson_page))
        .route("/courses/{set}/{lesson}/complete", post(complete_lesson))
        .route("/courses/{set}/{lesson}/answer", post(answer_quiz))
        .route("/courses/{set}/{lesson}/watched", post(watched_video))
        .route("/courses/{set}/{lesson}/videos/{file}", get(lesson_video))
        .route("/{set}", get(set_page))
        .route("/{set}/videos/{file}", get(set_video))
        .route("/{set}/{lesson}", get(lesson_page))
        .route("/{set}/{lesson}/complete", post(complete_lesson))
        .route("/{set}/{lesson}/answer", post(answer_quiz))
        .route("/{set}/{lesson}/watched", post(watched_video))
        .route("/{set}/{lesson}/videos/{file}", get(lesson_video))
        // Each answers only developers, see `Members::develops`.
        .route("/courses/{set}/{lesson}/dev", post(dev_progress))
        .route("/{set}/{lesson}/dev", post(dev_progress))
        .route_layer(middleware::from_fn_with_state(members.clone(), set_place));
    router.merge(sets).with_state(members)
}

/// Lets a set's pages through only at the set's own path: anything in the
/// wrong place isn't found.
async fn set_place(
    State(members): State<Arc<Members>>,
    matched: MatchedPath,
    request: Request,
    next: Next,
) -> Response {
    let under_courses = matched.as_str().starts_with("/courses/");
    let path = request.uri().path();
    let slug = path.split('/').nth(if under_courses { 2 } else { 1 });
    let set = slug.and_then(|slug| members.course.find_set(slug));
    match set {
        // Under /courses, the page tells there's no such set.
        None if under_courses => return next.run(request).await,
        Some((_, set)) if under_courses == (set.kind == Kind::Form) => {
            return next.run(request).await;
        }
        _ => {}
    }
    let query = Query::try_from_uri(request.uri());
    handler_404(query, request.headers().clone()).await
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
                (&html! {}, false, false),
                &html! {},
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
    let [vary, cache_control] = public_page_headers();
    [
        vary,
        cache_control,
        (
            header::HeaderName::from_static("x-robots-tag"),
            HeaderValue::from_static("noindex"),
        ),
    ]
}

/// Headers for the pages to find the site by, see `Members::public_paths`:
/// search engines may index them. They aren't stored either, as they show
/// how far a member is.
fn public_page_headers() -> [(header::HeaderName, HeaderValue); 2] {
    [
        (header::VARY, HeaderValue::from_static("Accept-Language")),
        (
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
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
    /// The sets of practices, as links after the courses in the
    /// navigation: their address and title.
    practices: Vec<(String, String)>,
}

/// After the launch, the introduction that was the front page: what's on
/// offer and who teaches it, among the members' pages.
async fn about_page(
    State(members): State<Arc<Members>>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Page {
    let visit = members.visit(query, &headers).await?;
    let (language, t) = (visit.language, &visit.t);
    let path = "/about";
    let head = crate::sharing_head(
        &members.site_url,
        language,
        t,
        (path, t.about_search_title, t.about_description),
    );
    let offered = members.front_course(language).is_some();
    Ok((
        public_page_headers(),
        page_with_head(
            &visit,
            (path, t.about_search_title),
            &head,
            &html! {
                // As on the other sections' pages: the link says it, and the
                // text starts as far under the links.
                h2.visually-hidden { (t.about_title) }
                (crate::intro_sections(t, language, offered))
            },
        ),
    )
        .into_response())
}

/// The courses' old address, after the launch: to the front page, where
/// they are now, in the language asked for.
async fn old_courses_url(
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    let language = Language::from_request(&LanguageQuery::or_default(query), &headers);
    Redirect::permanent(&href("/", language)).into_response()
}

impl Members {
    fn session_cookie_name(&self) -> &'static str {
        if self.dev {
            DEV_SESSION_COOKIE
        } else {
            SESSION_COOKIE
        }
    }

    fn session_token(&self, headers: &HeaderMap) -> Option<String> {
        headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(';'))
            .find_map(|cookie| {
                let (name, value) = cookie.trim().split_once('=')?;
                (name == self.session_cookie_name() && !value.is_empty()).then(|| value.to_string())
            })
    }

    async fn visit(
        &self,
        query: Result<Query<LanguageQuery>, QueryRejection>,
        headers: &HeaderMap,
    ) -> Result<Visit, Failure> {
        let language = Language::from_request(&LanguageQuery::or_default(query), headers);
        let session = self.session_token(headers);
        let user = match &session {
            Some(token) => self.accounts.session_user(token, Timestamp::now()).await?,
            None => None,
        };
        Ok(Visit {
            language,
            t: Translations::for_language(language),
            user,
            session,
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
            "{}={token}; Path=/; Max-Age={}; HttpOnly; SameSite=Lax{}",
            self.session_cookie_name(),
            SESSION_LIFETIME.as_secs(),
            if self.dev { "" } else { "; Secure" }
        )
    }

    fn removed_cookie(&self) -> String {
        format!(
            "{}=; Path=/; Max-Age=0; HttpOnly; SameSite=Lax{}",
            self.session_cookie_name(),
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

/// Whether `path` is the page at `section` or one under it, for marking the
/// link to the section the page is in: "page" on the section's own page,
/// "true" on one under it, e.g. a lesson under Courses.
fn current(path: &str, section: &str) -> Option<&'static str> {
    let section = section.split('?').next().unwrap_or(section);
    // The courses as the front page: their forms are still under /courses.
    if section == "/" && path.starts_with("/courses/") {
        return Some("true");
    }
    if section == "/" && path != "/" {
        return None;
    }
    if path == section {
        Some("page")
    } else if path
        .strip_prefix(section)
        .is_some_and(|rest| rest.starts_with('/'))
    {
        Some("true")
    } else {
        None
    }
}

/// A link in the members' navigation to `target`, marked if the page at
/// `path` is in it, see `current`. On the page itself it isn't a link, as
/// it would only lead back to the same page.
fn nav_link(path: &str, target: &str, title: &str) -> Markup {
    html! {
        @match current(path, target) {
            Some("page") => span aria-current="page" { (title) },
            marked => a href=(target) aria-current=[marked] { (title) },
        }
    }
}

/// A members' page: links to the other members' pages under the line,
/// the one the page is in marked, above `content`.
fn page(visit: &Visit, path: &str, title: &str, content: &Markup) -> Markup {
    page_with_head(visit, (path, title), &html! {}, content)
}

/// A members' page with `head`, such as the front page's tags for search
/// engines; at / it is the front page, the site's name its heading.
fn page_with_head(
    visit: &Visit,
    (path, title): (&str, &str),
    head: &Markup,
    content: &Markup,
) -> Markup {
    let (language, t) = (visit.language, &visit.t);
    layout(
        language,
        t,
        path,
        title,
        // The terms, the privacy notice and who runs the site are in the
        // account page's footer alone, in place of the quote; registering
        // links the first two too.
        (head, path == "/", path == "/account"),
        &html! {
            // The sections on the left, the account's links on the right.
            p.member-nav {
                span.member-sections {
                    (nav_link(path, &href("/", language), t.lessons_title))
                    @for (practices, title) in &visit.practices {
                        " · " (nav_link(path, practices, title))
                    }
                    " · " (nav_link(path, &href("/about", language), t.about_title))
                }
                " "
                span.member-account {
                    @if visit.user.is_some() {
                        (nav_link(path, &href("/account", language), t.account_title))
                    } @else {
                        (nav_link(path, &href("/login", language), t.login_title))
                        " · "
                        (nav_link(path, &href("/register", language), t.register_title))
                    }
                }
            }
        },
        content,
    )
}

/// The form asking for a link to log in or to register. `email` is what was
/// typed before, if anything.
/// `invalid`: the address typed wasn't one, as the error above tells.
/// `stamp`: when the form was opened, from the [`FormGuard`].
pub fn email_form(
    t: &Translations,
    language: Language,
    kind: LinkKind,
    email: &str,
    stamp: &str,
    invalid: bool,
) -> Markup {
    let action = match kind {
        LinkKind::Login => "/login",
        LinkKind::Register => "/register",
    };
    let terms = href("/terms", language);
    let privacy = href("/privacy", language);
    html! {
        form.email-form method="post" action=(href(action, language)) {
            label for="email" { (t.email_label) }
            input #email type="email" name="email" value=(email) required autocomplete="email"
                aria-invalid=[invalid.then_some("true")] aria-describedby=[invalid.then_some("error")];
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
            (form_guard::fields(t, stamp))
            button type="submit" { (t.send_link) }
        }
    }
}

/// The login or registration page, with `error` above the form.
fn email_page(
    visit: &Visit,
    kind: LinkKind,
    email: &str,
    stamp: &str,
    error: Option<&str>,
) -> Markup {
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
            // The link to the page above says the same, big.
            h2.visually-hidden { (title) }
            p { (intro) }
            @if let Some(error) = error {
                p.error #error role="alert" { (error) }
            }
            (email_form(t, language, kind, email, stamp, error == Some(t.invalid_email)))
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
        return Ok(redirect("/", visit.language));
    }
    let stamp = members.guard.stamp(Timestamp::now());
    Ok((page_headers(), email_page(&visit, kind, "", &stamp, None)).into_response())
}

#[derive(Deserialize)]
struct EmailForm {
    email: String,
    /// "yes" when the terms of use are accepted, on registering.
    terms: Option<String>,
    /// When the form was opened, signed; see [`FormGuard`].
    #[serde(default)]
    opened: String,
    /// The field for bots only, [`form_guard::TRAP`].
    #[serde(default, rename = "contact_me_by_fax_only")]
    trap: String,
}

/// The form again, telling what's wrong in it.
fn email_form_again(
    members: &Members,
    visit: &Visit,
    kind: LinkKind,
    form: &EmailForm,
    error: &str,
) -> Response {
    let stamp = members.guard.renewed(&form.opened, Timestamp::now());
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        page_headers(),
        email_page(visit, kind, &form.email, &stamp, Some(error)),
    )
        .into_response()
}

/// Tells that a link is on its way.
fn link_sent_page(visit: &Visit, kind: LinkKind) -> Response {
    let t = &visit.t;
    let (path, message) = match kind {
        LinkKind::Login => ("/login", t.link_sent_login),
        LinkKind::Register => ("/register", t.link_sent_register),
    };
    let content = html! {
        h2 { (t.link_sent_title) }
        p { (message) }
    };
    (
        page_headers(),
        page(visit, path, t.link_sent_title, &content),
    )
        .into_response()
}

/// Tells that no more links to register go out for now.
fn registering_paused_page(visit: &Visit) -> Response {
    let t = &visit.t;
    let mailto = teacher_mailto(t.register_title);
    let content = html! {
        h2 { (t.registering_paused_title) }
        p { (linked_markup(t.registering_paused, &[("email", mailto.as_str(), t.ask_teacher_link)])) }
    };
    (
        StatusCode::SERVICE_UNAVAILABLE,
        page_headers(),
        page(visit, "/register", t.registering_paused_title, &content),
    )
        .into_response()
}

async fn login(
    State(members): State<Arc<Members>>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
    Form(form): Form<EmailForm>,
) -> Page {
    send_link(&members, query, &headers, LinkKind::Login, &form).await
}

async fn register(
    State(members): State<Arc<Members>>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
    Form(form): Form<EmailForm>,
) -> Page {
    send_link(&members, query, &headers, LinkKind::Register, &form).await
}

/// Emails a link to log in or register, in the background: the page says
/// the same at once whether there is an account or not and whatever the
/// sending takes, so it doesn't tell who has one. A link that fails to go
/// is forgotten, so that another can be asked at once.
///
/// A bot that filled in the trap is told the same, but nothing goes. Without
/// a good stamp the form is only shown again: that can happen to people too,
/// as when the site has restarted since they opened the page.
async fn send_link(
    members: &Arc<Members>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: &HeaderMap,
    kind: LinkKind,
    form: &EmailForm,
) -> Page {
    let visit = members.visit(query, headers).await?;
    let (language, t) = (visit.language, &visit.t);
    if !form.trap.trim().is_empty() {
        tracing::info!(?kind, "Ignored a form filled in by a bot");
        return Ok(link_sent_page(&visit, kind));
    }
    let again = |error| Ok(email_form_again(members, &visit, kind, form, error));
    if kind == LinkKind::Register && form.terms.as_deref() != Some("yes") {
        return again(t.accept_terms_needed);
    }
    let Some(email) = accounts::parse_email(&form.email) else {
        return again(t.invalid_email);
    };
    let now = Timestamp::now();
    if !members.guard.accepts(&form.opened, now) {
        tracing::info!(
            ?kind,
            "A form sent without opening it, too soon or too late"
        );
        return again(t.send_again);
    }
    let network = headers
        .get(LINK_SENDER)
        .filter(|_| kind == LinkKind::Register)
        .and_then(|address| members.guard.network(address.to_str().ok()?));
    let link = members
        .accounts
        .new_link(&email, language, kind, network.as_deref(), now)
        .await?;
    match link {
        Err(Refused::Limit) => tell_link_limit(members, kind),
        Err(Refused::Network) => tracing::warn!("Too many links to register from one network"),
        Err(Refused::Address) | Ok(_) => {}
    }
    // Logging in, the page doesn't tell, as it doesn't tell who has an
    // account.
    if kind == LinkKind::Register && matches!(link, Err(Refused::Limit | Refused::Network)) {
        return Ok(registering_paused_page(&visit));
    }
    if let Ok(token) = link {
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
    Ok(link_sent_page(&visit, kind))
}

/// Logs that no more links of the kind go out for now, and tells the admin
/// in the background.
fn tell_link_limit(members: &Arc<Members>, kind: LinkKind) {
    tracing::warn!(?kind, "Emailed links have hit their limit");
    let (key, subject, what) = match kind {
        LinkKind::Login => ("login-limit", "login emails paused", "log in"),
        LinkKind::Register => ("register-limit", "registration emails paused", "register"),
    };
    let limits = kind.limits();
    let (per_hour, per_day, with_used) = (limits.hour, limits.day, limits.day_with_used);
    let body = format!(
        "As many links to {what} have gone out as may (not yet used: {per_hour} an hour, \
         {per_day} a day; in all: {with_used} a day), \
         so none go for now. Most likely a bot is using the form to email strangers; the \
         limit lifts by itself with time. If they are real people, raise the limits in \
         src/accounts.rs.",
    );
    let members = Arc::clone(members);
    tokio::spawn(async move { members.notify_admin(key, subject, &body).await });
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
    let now = Timestamp::now();
    let Some(user) = members.accounts.use_link(&form.token, now).await? else {
        return Ok(expired_link(&visit));
    };
    if let Some(old) = &visit.session {
        members.accounts.end_session(old).await?;
    }
    // The emails follow the language the member uses the site in.
    members
        .accounts
        .set_language(user.id, visit.language)
        .await?;
    let token = members.accounts.new_session(user.id, now).await?;
    tracing::info!(user = user.id, "Logged in");
    Ok((
        [(header::SET_COOKIE, members.session_cookie(&token))],
        redirect("/", visit.language),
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

/// Logs the member out in every other browser, e.g. one left logged in on
/// someone else's computer, and keeps them logged in in this one.
async fn logout_others(
    State(members): State<Arc<Members>>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Page {
    let visit = members.visit(query, &headers).await?;
    let (Some(user), Some(token)) = (&visit.user, &visit.session) else {
        return Ok(redirect("/login", visit.language));
    };
    let ended = members.accounts.end_other_sessions(user.id, token).await?;
    tracing::info!(user = user.id, ended, "Logged out their other devices");
    Ok(redirect("/account", visit.language))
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
    let purchases = members.accounts.purchases(user.id).await?;
    let others = match &visit.session {
        Some(token) => {
            members
                .accounts
                .other_sessions(user.id, token, Timestamp::now())
                .await?
        }
        None => Vec::new(),
    };
    let title = |slug: &str| {
        members
            .course
            .find_set(slug)
            .map_or(slug.to_string(), |(_, set)| set.title(language).to_string())
    };
    Ok((
        page_headers(),
        page(
            &visit,
            "/account",
            t.account_title,
            &html! {
                // The link to the page above says the same, big.
                h2.visually-hidden { (t.account_title) }
                p { (t.logged_in_as) " " strong { (user.email) } }
                form.email-form method="post" action=(href("/logout", language)) {
                    button type="submit" { (t.logout) }
                }
                @if let Some(first) = others.first() {
                    p #other-devices {
                        @if others.len() == 1 {
                            (t.other_device.replace("{date}", &date(first, language)))
                        } @else {
                            (t.other_devices
                                .replace("{n}", &others.len().to_string())
                                .replace("{date}", &date(first, language)))
                        }
                    }
                    form.email-form method="post" action=(href("/logout/others", language)) {
                        button type="submit" { (t.logout_others) }
                    }
                }
                h2 #courses { (t.courses_title) }
                @if purchases.is_empty() {
                    p { (linked_markup(t.no_courses, &[("courses", &href("/", language), t.courses_link)])) }
                } @else {
                    ul.courses {
                        @for purchase in &purchases {
                            @let text = if purchase.refunded_at.is_some() { t.course_refunded } else { t.course_bought };
                            li {
                                (text
                                    .replace("{set}", &title(&purchase.set))
                                    .replace("{date}", &date(&purchase.purchased_at, language)))
                            }
                        }
                    }
                }
                (reminders::account_section(&members, t, user, language))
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
    // The Stripe customer goes too; Stripe keeps its payments.
    match (&user.stripe_customer_id, &members.stripe) {
        (Some(customer), Some(stripe)) => {
            if let Err(error) = stripe.delete_customer(customer).await {
                tracing::error!(user = user.id, %error, "Failed to delete a Stripe customer");
                return Ok(Members::payment_unavailable(&visit));
            }
        }
        // Without Stripe set up, the customer is left to delete by hand.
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
                        "The account {} was deleted at its owner's request, but Stripe isn't \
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
    /// Fetches the courses' prices from Stripe until it can be reached,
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
                Ok(_) => tracing::info!("Stripe reached: courses can be bought"),
                Err(error @ stripe::StripeError::Refused { .. }) => {
                    if !refused {
                        tracing::error!(%error, "Stripe refused the prices: check STRIPE_COURSE_PRICES and the secret key");
                        self.notify_admin(
                            "prices refused",
                            "courses can't be bought",
                            &format!(
                                "Stripe refused the courses' prices: {error}. Check the \
                                 prices in Stripe's dashboard, and the site's settings \
                                 coursePrices and the secret key."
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
        let subject = format!("TaiChiChuan.mobi: {subject}");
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
    pub async fn purge_expired(&self, now: Timestamp) -> Result<(), String> {
        self.accounts
            .purge_expired(now)
            .await
            .map_err(|error| error.to_string())
    }

    /// Warns the members whose accounts nobody has used for nearly
    /// [`accounts::INACTIVE_AFTER`], and deletes those warned a month ago
    /// who haven't been back, as deleting on the account page does.
    /// Accounts with a course are left alone: it's theirs for good. Run every [`SWEEP_EVERY`]; an email or
    /// a deletion that fails is logged and tried again the next time, and
    /// the others go on.
    pub async fn sweep_inactive(&self, now: Timestamp) -> Result<(), String> {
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
    async fn warn_unused(&self, user: &User, now: Timestamp) {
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
    async fn delete_unused(&self, user: &User, now: Timestamp) {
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

    /// Waits until nothing else starts a checkout or records a purchase for
    /// `user`, and keeps others from it until the guard is dropped, so that
    /// two at once can't both start a checkout page to pay, nor both find a
    /// course not owned yet and record it twice. Other members go on: a
    /// checkout waits for Stripe while holding it.
    async fn buying_alone(&self, user: i64) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut buying = self
                .buying
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // Those nobody holds or waits for
            buying.retain(|_, lock| Arc::strong_count(lock) > 1);
            Arc::clone(buying.entry(user).or_default())
        };
        lock.lock_owned().await
    }

    /// Records the course bought in the checkout `paid`, once, for the
    /// account of its Stripe customer, and emails the buyer. The account
    /// recorded, if any: a payment of no account, or of a course owned
    /// already, is told to the admin to refund.
    async fn record_paid(&self, paid: &PaidCheckout) -> Result<Option<i64>, Failure> {
        let now = Timestamp::now();
        let (user, owned, new) = {
            // By the customer, stored before its checkout: the user id in
            // the metadata could be a deleted account's, given to someone
            // since. Read again after waiting: the account may be gone.
            let _one_at_a_time = match self
                .accounts
                .user_by_stripe_customer(&paid.customer)
                .await?
            {
                Some(user) => Some(self.buying_alone(user.id).await),
                None => None,
            };
            let Some(user) = self
                .accounts
                .user_by_stripe_customer(&paid.customer)
                .await?
            else {
                tracing::error!(checkout = %paid.id, customer = %paid.customer, "A course paid by no account");
                self.notify_admin(
                    &format!("paid {}", paid.id),
                    "a course paid by no account",
                    &format!(
                        "The checkout {} of the Stripe customer {} paid for the course {}, but \
                         no account has that customer, e.g. it was deleted while paying. \
                         Refund the payment in Stripe's dashboard.",
                        paid.id, paid.customer, paid.set
                    ),
                )
                .await;
                return Ok(None);
            };
            if paid.user_id.is_some_and(|id| id != user.id) {
                tracing::warn!(checkout = %paid.id, user = user.id, "A checkout's customer and user id differ");
            }
            let owned = self.accounts.courses(user.id).await?.contains(&paid.set);
            let payment = accounts::Payment {
                session: &paid.id,
                intent: paid.payment_intent.as_deref(),
                amount: paid.amount,
                currency: &paid.currency,
            };
            let new = self
                .accounts
                .record_purchase(user.id, &paid.set, &payment, now)
                .await?;
            (user, owned, new)
        };
        if !new {
            return Ok(Some(user.id));
        }
        tracing::info!(user = user.id, set = %paid.set, checkout = %paid.id, "A course bought");
        let set = self
            .course
            .find_set(&paid.set)
            .map(|(_, set)| set)
            .filter(|set| set.kind == Kind::Form);
        let Some(set) = set.filter(|_| !owned) else {
            self.notify_admin(
                &format!("refund {}", paid.id),
                "a course to refund",
                &format!(
                    "The account {} paid for the course {} in the checkout {} (payment {}), \
                     but {}. Refund the payment in Stripe's dashboard; the refund takes the \
                     purchase back on the site too.",
                    user.id,
                    paid.set,
                    paid.id,
                    paid.payment_intent.as_deref().unwrap_or("none"),
                    if owned {
                        "they owned it already"
                    } else {
                        "the site has no such course"
                    }
                ),
            )
            .await;
            return Ok(Some(user.id));
        };
        self.confirm_purchase(&user, set, paid, now).await;
        Ok(Some(user.id))
    }

    /// Emails `user` the confirmation of the course `set` bought in `paid`,
    /// or tells the admin to send it by hand.
    async fn confirm_purchase(&self, user: &User, set: &Set, paid: &PaidCheckout, now: Timestamp) {
        let price = stripe::Price {
            id: String::new(),
            amount: paid.amount,
            currency: paid.currency.clone(),
        };
        let link = format!("{}{}", self.site_url, set_href(set, None, user.language));
        let mailed = match mail::course_bought(
            &self.from,
            &user.email,
            user.language,
            set.title(user.language),
            (paid.amount > 0)
                .then(|| price.text(user.language))
                .as_deref(),
            &date(&accounts::timestamp(now), user.language),
            &link,
        ) {
            Ok(message) => self.mailer.send(message).await,
            Err(error) => Err(error),
        };
        if let Err(error) = mailed {
            tracing::error!(user = user.id, %error, "Failed to send a purchase's confirmation");
            self.notify_admin(
                &format!("confirmation {}", paid.id),
                "a purchase's confirmation wasn't sent",
                &format!(
                    "The confirmation of the account {}'s purchase of {} couldn't be emailed: \
                     {error}. It confirms giving up the right of withdrawal: send it by hand.",
                    user.id, paid.set
                ),
            )
            .await;
        }
    }

    /// The user's Stripe customer, made now if they have none, or if theirs
    /// is gone at Stripe; with the checkout pages it has open expired, so
    /// that only the one made next can be paid.
    async fn checkout_customer(&self, stripe: &Stripe, user: &User) -> Result<String, String> {
        let mut known = user.stripe_customer_id.clone();
        loop {
            let customer = if let Some(customer) = known.take() {
                customer
            } else {
                let created = stripe.create_customer(&user.email, user.id).await?;
                self.keep_customer(stripe, user, created).await?
            };
            match stripe.expire_open_checkouts(&customer).await {
                Ok(()) => return Ok(customer),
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
                "/",
                t.courses_title,
                &html! {
                    h2 { (t.courses_title) }
                    p.error role="alert" { (t.payment_unavailable) }
                    p.lesson-nav { a href=(href("/", visit.language)) { (t.lessons_title) } }
                },
            ),
        )
            .into_response()
    }

    /// For a form whose course the visitor doesn't own: its price, and for
    /// those logged in, the form to buy it. Nothing while the course isn't
    /// on sale.
    fn course_offer(&self, visit: &Visit, set: &Set, progress: Option<&Progress>) -> Markup {
        let owned = progress.is_some_and(|progress| progress.courses.contains(&set.slug));
        let Some(stripe) = self
            .stripe
            .as_ref()
            .filter(|_| set.kind == Kind::Form && !owned)
        else {
            return html! {};
        };
        let (language, t) = (visit.language, &visit.t);
        let Some(prices) = stripe.prices() else {
            return html! {
                @if visit.user.is_some() { p.error role="alert" { (t.payment_unavailable) } }
            };
        };
        let Some(price) = prices.of(&set.slug) else {
            return html! {};
        };
        let price = price.text(language);
        html! {
            section.course-offer #buy {
                h3 { (t.course_price.replace("{set}", set.title(language)).replace("{price}", &price)) }
                p { (t.course_offer) }
                @if visit.user.is_some() {
                    form.email-form method="post" action=(href(&format!("{}/buy", set.path()), language)) {
                        label.checkbox {
                            input type="checkbox" name="withdrawal" value="yes" required;
                            " " span { (t.withdrawal_consent) }
                        }
                        button type="submit" { (t.buy_course.replace("{price}", &price)) }
                    }
                }
            }
        }
    }

    /// The price of a form whose course the visitor doesn't own, if it is
    /// on sale, for the list of forms.
    fn price_of(
        &self,
        set: &Set,
        progress: Option<&Progress>,
        language: Language,
    ) -> Option<String> {
        let owned = progress.is_some_and(|progress| progress.courses.contains(&set.slug));
        if set.kind != Kind::Form || owned {
            return None;
        }
        let prices = self.stripe.as_ref()?.prices()?;
        Some(prices.of(&set.slug)?.text(language))
    }

    /// The pages to find the site by, for the sitemap: the courses on the
    /// front page, the introduction and each form. The others, such as the
    /// lessons and logging in, ask search engines not to index them.
    pub fn public_paths(&self) -> Vec<String> {
        let forms = self
            .course
            .sets()
            .iter()
            .filter(|set| set.kind == Kind::Form)
            .map(Set::path);
        ["/".to_string(), "/about".to_string()]
            .into_iter()
            .chain(forms)
            .collect()
    }

    /// The course the introduction offers: the first form's title.
    pub fn front_course(&self, language: Language) -> Option<String> {
        let set = self
            .course
            .sets()
            .iter()
            .find(|set| set.kind == Kind::Form)?;
        Some(set.title(language).to_string())
    }
}

#[derive(Deserialize)]
struct BuyForm {
    /// "yes" when the buyer asks the course to open at once, giving up the
    /// right of withdrawal.
    withdrawal: Option<String>,
}

/// Starts buying a form's course on Stripe's checkout page.
async fn buy_course(
    State(members): State<Arc<Members>>,
    UrlPath(set_slug): UrlPath<String>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
    Form(form): Form<BuyForm>,
) -> Page {
    let visit = members.visit(query, &headers).await?;
    let language = visit.language;
    let Some(user) = &visit.user else {
        return Ok(redirect("/login", language));
    };
    let set = members
        .course
        .find_set(&set_slug)
        .map(|(_, set)| set)
        .filter(|set| set.kind == Kind::Form);
    let (Some(set), Some(stripe)) = (set, &members.stripe) else {
        return Ok(not_found(language));
    };
    let set_page = set.path();
    let Some(prices) = stripe.prices() else {
        return Ok(Members::payment_unavailable(&visit));
    };
    let Some(price) = prices.of(&set.slug) else {
        return Ok(redirect(&set_page, language));
    };
    // One at a time for a member, so that two can't both find the course not owned and
    // pay for it; the user is read again after waiting, as one before may
    // have changed them, e.g. given them a customer.
    let _one_at_a_time = members.buying_alone(user.id).await;
    let Some(user) = &members.accounts.user_by_id(user.id).await? else {
        return Ok(redirect("/login", language));
    };
    if form.withdrawal.as_deref() != Some("yes") || members.courses(user).await?.contains(&set.slug)
    {
        return Ok(redirect(&set_page, language));
    }
    let started = match members.checkout_customer(stripe, user).await {
        Ok(customer) => stripe
            .checkout(
                price,
                user.id,
                &set.slug,
                &customer,
                language,
                &members.site_url,
            )
            .await
            .map_err(String::from),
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

/// Where Stripe's checkout returns after paying. The course is recorded
/// from the checkout at once, without waiting for Stripe's webhook.
async fn course_welcome(
    State(members): State<Arc<Members>>,
    UrlPath(set_slug): UrlPath<String>,
    welcome: Result<Query<WelcomeQuery>, QueryRejection>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Page {
    let visit = members.visit(query, &headers).await?;
    let language = visit.language;
    if visit.user.is_none() {
        return Ok(redirect("/login", language));
    }
    let Some((position, set)) = members.course.find_set(&set_slug) else {
        return Ok(not_found(language));
    };
    let session = welcome.ok().and_then(|Query(welcome)| welcome.session);
    if let (Some(stripe), Some(session)) = (&members.stripe, session) {
        // On failure the page says the payment is being processed, and the
        // webhook still records the course.
        match stripe.paid_checkout(&session).await {
            Ok(Some(paid)) => {
                if let Err(Failure(error)) = members.record_paid(&paid).await {
                    tracing::error!(%error, "Failed to record a course after checkout");
                }
            }
            Ok(None) => {}
            Err(error) => tracing::error!(%error, "Failed to look up a checkout"),
        }
    }
    let progress = members.progress(&visit).await?;
    let owned = progress
        .as_ref()
        .is_some_and(|progress| progress.courses.contains(&set.slug));
    // Bought, the class to take next, one step from what was paid for.
    let next = owned
        .then(|| members.next_up(position, progress.as_ref()))
        .flatten();
    let t = &visit.t;
    Ok((
        page_headers(),
        page(
            &visit,
            &set.path(),
            t.welcome_title,
            &html! {
                h2 { (t.welcome_title) }
                p {
                    @if owned {
                        (t.course_owned.replace("{set}", set.title(language)))
                    } @else {
                        (t.course_pending)
                    }
                }
                @if let Some(next) = next {
                    p.lesson-nav.lesson-next.set-next { (next_up_line(t, set, next, language)) }
                }
                p.lesson-nav { a href=(set_href(set, None, language)) { (set.title(language)) } }
            },
        ),
    )
        .into_response())
}

/// Stripe telling about a course paid for, or refunded. A failure answers
/// with an error, so that Stripe tries again later.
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
    match stripe.webhook(&body, signature, Timestamp::now().as_second()) {
        Err(error) => {
            tracing::warn!(%error, "Refused a Stripe webhook");
            StatusCode::BAD_REQUEST.into_response()
        }
        Ok(Webhook::Ignored(kind)) => {
            tracing::debug!(%kind, "Ignored a Stripe webhook");
            StatusCode::OK.into_response()
        }
        Ok(Webhook::Paid(paid)) => match members.record_paid(&paid).await {
            Ok(_) => StatusCode::OK.into_response(),
            Err(failure) => failure.into_response(),
        },
        Ok(Webhook::Refunded(intent)) => {
            match members.accounts.refund(&intent, Timestamp::now()).await {
                Ok(refunded) => {
                    for (user, set) in refunded {
                        tracing::info!(user, %set, payment = %intent, "A course refunded");
                    }
                    StatusCode::OK.into_response()
                }
                Err(error) => Failure::from(error).into_response(),
            }
        }
        Ok(Webhook::DisputeLost(intent)) => {
            match members.accounts.refund(&intent, Timestamp::now()).await {
                Ok(taken) => {
                    for (user, set) in taken {
                        tracing::info!(user, %set, payment = %intent, "A course taken back after a lost dispute");
                    }
                    StatusCode::OK.into_response()
                }
                Err(error) => Failure::from(error).into_response(),
            }
        }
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
        Some(lesson) => href(&format!("{}/{}", set.path(), lesson.slug), language),
        None => href(&set.path(), language),
    }
}

// Status icons in the lesson listing, drawn in the text color that the
// status's class sets.
const ICON_DONE: &str = r#"<svg viewBox="0 0 16 16" aria-hidden="true"><path d="M3 8.5l3.25 3.25L13 5" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/></svg>"#;
const ICON_PLAY_SMALL: &str = r#"<svg viewBox="0 0 16 16" aria-hidden="true"><circle cx="8" cy="8" r="6.5" fill="none" stroke="currentColor" stroke-width="1.5"/><path d="M6.5 5v6l4.5-3z" fill="currentColor"/></svg>"#;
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
        | Access::NeedsPrevious
        | Access::NeedsSet(_)
        | Access::NeedsLesson(_) => ("locked", t.locked, ICON_LOCKED),
        // A label: the plain word, not the time the page shows in the text.
        Access::NeedsTomorrow => ("tomorrow", t.opens_tomorrow_label, ICON_TOMORROW),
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
}

/// A section's HTML with the lesson's groups of videos of its movement's
/// places in place of their markers.
fn with_videos(t: &Translations, body: &str, placed: &[Vec<&PlaceVideo>]) -> String {
    let mut body = body.to_string();
    for (index, places) in placed.iter().enumerate() {
        let marker = VideoGroup::marker(index);
        if !body.contains(&marker) {
            continue;
        }
        let html = places_shown(t, places);
        body = body.replace(&marker, &html.into_string());
    }
    body
}

/// Places of a movement: the lesson's own video, or a line linking to the
/// reiteration where it comes later in the form, which has the video.
fn places_shown(t: &Translations, places: &[&PlaceVideo]) -> Markup {
    html! {
        @for place in places {
            @match &place.shown {
                Shown::Video(player) => {
                    (PreEscaped(player))
                },
                Shown::Reiteration { href, title, movements } => p.form-place {
                    a href=(href) {
                        (movements_text(t, movements)) ": "
                        // This lesson's movement in bold, to find it among
                        // the others there.
                        @for (index, (name, own)) in title.iter().enumerate() {
                            @if index > 0 { ", " }
                            @if *own { strong { (name) } } @else { (name) }
                        }
                    }
                },
            }
        }
    }
}

/// Whether a lesson of the set is passed.
fn started(set: &Set, progress: Option<&Progress>) -> bool {
    progress.is_some_and(|progress| {
        set.lessons
            .iter()
            .any(|lesson| progress.completed.contains(&lesson.key))
    })
}

/// A set's intro, if it has one, with its videos for those `logged_in`.
/// Folded once a lesson of the set is passed: those coming back are here
/// for the lessons, but can open it again.
fn set_intro(
    t: &Translations,
    set: &Set,
    logged_in: bool,
    progress: Option<&Progress>,
    language: Language,
) -> Markup {
    let intro = set.intro(language, logged_in);
    html! {
        @if !intro.is_empty() {
            @if started(set, progress) {
                details.set-intro-toggle {
                    summary { (t.set_intro_toggle) }
                    div.lesson-text.set-intro { (PreEscaped(intro)) }
                }
            } @else {
                div.lesson-text.set-intro { (PreEscaped(intro)) }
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
        vec![(lesson_numbers(set, lesson), lesson.title(language))]
    }
}

/// The numbers of a form's lesson by its title, none for a practice. A
/// lesson teaching a movement goes by its first place: the later ones are
/// in the reiterations, in the form's order.
fn lesson_numbers(set: &Set, lesson: &Lesson) -> Option<String> {
    (set.kind == Kind::Form).then(|| {
        if lesson.reiteration {
            movement_numbers(&lesson.movements)
        } else {
            movement_numbers(&lesson.movements[..lesson.movements.len().min(1)])
        }
    })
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

/// The paragraphs a lesson's text starts with, if a video follows them,
/// and the rest of its first section: the paragraphs go above the lesson's
/// names, the video under them.
fn intro(lesson: &Lesson, language: Language) -> Option<(&str, &str)> {
    let first = lesson
        .text(language)
        .first()
        .filter(|section| section.heading.is_empty() && !section.starts_after)?;
    let body = first.body.as_str();
    let mut end = 0;
    loop {
        let rest = body[end..].trim_start();
        let Some(close) = rest.strip_prefix("<p>").and_then(|_| rest.find("</p>")) else {
            break;
        };
        end = body.len() - rest.len() + close + "</p>".len();
    }
    let (intro, rest) = body.split_at(end);
    let video = rest.trim_start();
    (!intro.is_empty() && (video.starts_with("<figure") || video.starts_with("<!--videos:")))
        .then_some((intro, rest))
}

/// The h3 heading of a section on how a movement starts after another as
/// the line above a lesson's names, keeping its anchors; none for another
/// heading.
fn after_heading_line(heading: &str) -> Option<String> {
    let inner = heading
        .trim_end()
        .strip_prefix("<h3")?
        .strip_suffix("</h3>")?;
    Some(format!(r#"<p class="lesson-after"{inner}</p>"#))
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
    /// The questions new to the user, see `Accounts::new_questions`.
    new_questions: HashSet<String>,
}

impl Progress {
    fn learner(&self) -> Learner<'_> {
        Learner {
            courses: &self.courses,
            completed: &self.completed,
            passed_today: &self.passed_today,
        }
    }
}

impl Members {
    /// The progress of `visit`'s user, if logged in.
    async fn progress(&self, visit: &Visit) -> Result<Option<Progress>, Failure> {
        match &visit.user {
            Some(user) => self.progress_of(user, Timestamp::now()).await.map(Some),
            None => Ok(None),
        }
    }

    async fn progress_of(&self, user: &User, now: Timestamp) -> Result<Progress, Failure> {
        Ok(Progress {
            courses: self.courses(user).await?,
            completed: self.accounts.completed(user.id).await?,
            passed_today: self
                .accounts
                .completed_since(user.id, day_start(now))
                .await?,
            new_questions: self.accounts.new_questions(user.id).await?,
        })
    }

    /// The slugs of the forms `user` owns as courses: those bought, and for
    /// developers every form, so that they can try every lesson without
    /// buying.
    async fn courses(&self, user: &User) -> Result<HashSet<String>, Failure> {
        let mut courses = self.accounts.courses(user.id).await?;
        if self.develops(Some(user)) {
            courses.extend(
                self.course
                    .sets()
                    .iter()
                    .filter(|set| set.kind == Kind::Form)
                    .map(|set| set.slug.clone()),
            );
        }
        Ok(courses)
    }

    /// Whether `user` has the development tools: everyone logged in, in
    /// development mode, and otherwise the developers.
    fn develops(&self, user: Option<&User>) -> bool {
        user.is_some_and(|user| self.dev || self.is_developer(&user.email))
    }

    /// Whether `email` is a developer's, see `DEVELOPERS_FILE`.
    fn is_developer(&self, email: &str) -> bool {
        self.developers.contains(&email.to_lowercase())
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

    /// The text's first section on how the lesson's movement starts after
    /// another, if shown, whose heading goes above the lesson's names: the
    /// section the lesson's own video is under.
    fn first_start<'a>(
        &self,
        id: LessonId,
        lesson: &'a Lesson,
        progress: Option<&Progress>,
        language: Language,
    ) -> Option<&'a Section> {
        lesson
            .text(language)
            .iter()
            .find(|section| section.starts_after)
            .filter(|section| after_heading_line(&section.heading).is_some())
            .filter(|section| {
                self.unpassed(id.set, section.opens_after, progress)
                    .is_none()
            })
    }

    /// What goes above a lesson's names: the line on where it comes from,
    /// see `after_line`, and if it is open, the paragraphs its text starts
    /// with, which lead to the names, as "You know these movements…".
    fn above_names(
        &self,
        t: &Translations,
        id: LessonId,
        lesson: &Lesson,
        access: Access,
        progress: Option<&Progress>,
        language: Language,
    ) -> Markup {
        html! {
            (self.after_line(t, id, lesson, access, progress, language))
            @if access.is_open() && let Some((intro, _)) = intro(lesson, language) {
                div.lesson-intro { (PreEscaped(intro)) }
            }
        }
    }

    /// Above a lesson's names, so that the page reads in the form's order:
    /// if it is open, the heading of its first section on how its movement
    /// starts after another, or if the text has none, links to the lessons
    /// it starts after; if it waits for tomorrow, a link back to the lesson
    /// passed today.
    fn after_line(
        &self,
        t: &Translations,
        id: LessonId,
        lesson: &Lesson,
        access: Access,
        progress: Option<&Progress>,
        language: Language,
    ) -> Markup {
        let Some(set) = self.course.sets().get(id.set) else {
            return html! {};
        };
        if access == Access::NeedsTomorrow {
            return previous_line(t, set, id, language);
        }
        if !access.is_open() {
            return html! {};
        }
        if let Some(line) = self
            .first_start(id, lesson, progress, language)
            .and_then(|section| after_heading_line(&section.heading))
        {
            return PreEscaped(line);
        }
        let has_starts = lesson
            .text(language)
            .iter()
            .any(|section| section.starts_after);
        let after = if has_starts {
            Vec::new()
        } else {
            self.after_lessons(id, lesson, progress)
        };
        html! {
            @if !after.is_empty() {
                p.lesson-after { (after_links(t, set, &after, language)) }
            }
        }
    }

    /// A lesson's text, first the ways into its movement: the sections on
    /// how it starts after another, without those waiting for later lessons
    /// not passed yet. Then the rest of the text.
    fn lesson_text(
        &self,
        t: &Translations,
        id: LessonId,
        lesson: &Lesson,
        progress: Option<&Progress>,
        language: Language,
    ) -> Markup {
        let sections = lesson.text(language);
        let shown = |section: &&Section| {
            self.unpassed(id.set, section.opens_after, progress)
                .is_none()
        };
        let starts: Vec<&Section> = sections
            .iter()
            .filter(|section| section.starts_after)
            .filter(shown)
            .collect();
        let placed = self.place_videos(id, lesson, &starts, progress, language);
        // Its heading is above the lesson's names.
        let lifted = self.first_start(id, lesson, progress, language);
        html! {
            @for (section, places) in starts.iter().zip(&placed.in_starts) {
                @if !lifted.is_some_and(|lifted| std::ptr::eq(lifted, *section)) {
                    (PreEscaped(&section.heading))
                }
                (PreEscaped(with_videos(t, &section.body, &placed.groups)))
                (places_shown(t, places))
            }
            @for (index, section) in sections.iter().enumerate().filter(|(_, section)| !section.starts_after) {
                (PreEscaped(&section.heading))
                // Without the paragraphs above the names
                @let body = match intro(lesson, language) {
                    Some((_, rest)) if index == 0 => rest,
                    _ => section.body.as_str(),
                };
                (PreEscaped(with_videos(t, body, &placed.groups)))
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

    /// In a form, the lesson a member takes next: the first one open and
    /// not passed, or waiting for tomorrow (`true`). None for practices,
    /// whose lessons have no order, nor when the next lesson needs the
    /// course bought or an earlier set finished.
    fn next_up(&self, set: usize, progress: Option<&Progress>) -> Option<(&Lesson, bool)> {
        let form = self.course.sets().get(set)?;
        if form.kind != Kind::Form {
            return None;
        }
        (0..form.lessons.len()).find_map(|position| {
            let id = LessonId {
                set,
                lesson: position,
            };
            let waiting = match self.access(id, progress) {
                Access::Open => false,
                Access::NeedsTomorrow => true,
                _ => return None,
            };
            Some((self.course.lesson(id)?, waiting))
        })
    }

    /// [`Self::next_up`] for the top of the form's page and of Courses: none
    /// while the form's intro is shown in full, as it's to be read before
    /// the first lesson.
    fn next_after_intro(
        &self,
        set: usize,
        progress: Option<&Progress>,
        language: Language,
    ) -> Option<(&Lesson, bool)> {
        let form = self.course.sets().get(set)?;
        let unread = !form.intro(language, true).is_empty() && !started(form, progress);
        if unread {
            return None;
        }
        self.next_up(set, progress)
    }

    /// The visitor's progress and access to the lesson `id` as its page
    /// opens. A lesson passed by practice is passed once opened: the way on
    /// shows at once, or after a pause, tomorrow.
    async fn open_lesson_page(
        &self,
        visit: &Visit,
        id: LessonId,
        lesson: &Lesson,
    ) -> Result<(Option<Progress>, Access, bool), Failure> {
        let progress = self.progress(visit).await?;
        let access = self.access(id, progress.as_ref());
        let Some(user) = &visit.user else {
            return Ok((progress, access, false));
        };
        if access != Access::Open || lesson.passing.is_none() {
            return Ok((progress, access, false));
        }
        if self.needs_watching(user, lesson).await? {
            return Ok((progress, access, true));
        }
        if lesson.passing != Some(Passing::Practice) {
            return Ok((progress, access, false));
        }
        self.accounts
            .complete(user.id, &lesson.key, Timestamp::now())
            .await?;
        let progress = self.progress(visit).await?;
        let access = self.access(id, progress.as_ref());
        Ok((progress, access, false))
    }

    /// Whether `user` has yet to watch the lesson's own video to the end:
    /// until then its questions wait, and a lesson passed by practice
    /// isn't passed by opening it. Not a check anyone can't get around (a
    /// script reports it, see dist/watched.js), only a nudge to watch the
    /// video, which is the lesson.
    async fn needs_watching(&self, user: &User, lesson: &Lesson) -> Result<bool, Failure> {
        Ok(lesson.video(OWN_VIDEO).is_some()
            && !self.accounts.watched(user.id, &lesson.key).await?)
    }

    /// Whether `user` can pass a lesson of a form by posting to its
    /// `complete`: a lesson passed by practice, which opening it passes
    /// anyway, and in development a quiz lesson too.
    fn can_mark_done(&self, lesson: &Lesson, user: &User) -> bool {
        match lesson.passing {
            Some(Passing::Practice) => true,
            Some(_) => self.develops(Some(user)),
            None => false,
        }
    }

    /// The set to finish before the one at `position` opens, if any. A
    /// visitor has finished none.
    fn missing_set(&self, position: usize, progress: Option<&Progress>) -> Option<usize> {
        match progress {
            Some(progress) => self.course.missing_set(position, &progress.completed),
            None => self.course.missing_set(position, &HashSet::new()),
        }
    }

    /// Why a locked lesson or set isn't open yet, with links to what opens it.
    fn lock_text(&self, t: &Translations, language: Language, access: Access) -> Markup {
        match access {
            Access::NeedsCourse(set) => {
                let Some(set) = self.course.sets().get(set) else {
                    return html! {};
                };
                let buy = format!("{}#buy", set_href(set, None, language));
                linked_markup(
                    t.needs_course,
                    &[("course", buy.as_str(), set.title(language))],
                )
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
            Access::NeedsTomorrow => {
                html! { (with_when(t.needs_tomorrow, t)) (next_day_reload(Timestamp::now())) }
            }
            Access::Open | Access::Done | Access::NeedsLogin => html! {},
        }
    }
}

/// For a page that says a class opens tomorrow: a script that reloads it
/// once the next day for pauses has begun, at [`day_start`]'s time, so
/// that one left open overnight opens the class without a refresh.
fn next_day_reload(now: Timestamp) -> Markup {
    let next = next_day(now);
    // A second late, so that the page reloaded is surely of the new day.
    let seconds = next.duration_since(now).as_secs() + 1;
    html! { script src=(crate::assets::url("next-day.js")) data-in=(seconds) defer {} }
}

/// When the next day for pauses begins after `now`.
fn next_day(now: Timestamp) -> Timestamp {
    // A day from 4:00 to 4:00 is 23 to 25 hours long: 26 hours after one
    // begins is always in the next.
    day_start(day_start(now) + SignedDuration::from_hours(26))
}

/// `text` with its `{when}`: "tomorrow" as the server says it, marked with
/// the time the next day begins, which next-day.js shows in the reader's
/// own time, "today at 21:00" or "tomorrow at 4:00": the day begins at
/// 4:00 Finnish time, which is still today in America, or today again for
/// one practicing past midnight in Finland.
fn with_when(text: &str, t: &Translations) -> Markup {
    let (before, after) = text.split_once("{when}").unwrap_or((text, ""));
    let next = next_day(Timestamp::now());
    html! {
        (before)
        time.opens datetime=(accounts::timestamp(next))
            data-today=(t.when_today) data-tomorrow=(t.when_tomorrow) { (t.tomorrow) }
        (after)
    }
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
    let progress = members.progress(&visit).await?;
    let (language, t) = (visit.language, &visit.t);
    let status = |position: usize, set: &Set| -> Markup {
        let total = set.lessons.len();
        let count = match set.kind {
            Kind::Form => t.lesson_count,
            Kind::Practices => t.practice_count,
        };
        // What opens it, also for visitors: logging in wouldn't be enough.
        if let Some(required) = members.missing_set(position, progress.as_ref()) {
            return members.lock_text(t, language, Access::NeedsSet(required));
        }
        let price = members.price_of(set, progress.as_ref(), language);
        let Some(progress) = &progress else {
            return html! {
                (count.replace("{count}", &total.to_string()))
                @if let Some(price) = &price { " · " (price) }
            };
        };
        let passed = members.course.passed(position, &progress.completed);
        let status = match set.kind {
            Kind::Practices => html! { (count.replace("{count}", &total.to_string())) },
            Kind::Form if passed == total => html! { (t.set_finished) },
            Kind::Form => html! {
                (t.set_progress
                    .replace("{passed}", &passed.to_string())
                    .replace("{total}", &total.to_string()))
            },
        };
        html! {
            (status)
            @if let Some(price) = &price { " · " (price) }
        }
    };
    // As the front page: what search engines and link previews show of it.
    let path = "/";
    let title = t.search_title;
    let head = crate::sharing_head(
        &members.site_url,
        language,
        t,
        (path, title, t.description_courses),
    );
    Ok((
        public_page_headers(),
        page_with_head(
            &visit,
            (path, title),
            &head,
            &html! {
                // The link to the page above says the same, big.
                h2.visually-hidden { (t.lessons_title) }
                // The class to take next first, in each course begun; with
                // more than one, after the course's name.
                @let nexts: Vec<_> = members.course.sets().iter().enumerate()
                    .filter_map(|(position, set)| Some((set, members.next_after_intro(position, progress.as_ref(), language)?)))
                    .collect();
                @for (set, next) in &nexts {
                    p.lesson-nav.lesson-next.set-next {
                        @if nexts.len() > 1 {
                            a href=(set_href(set, None, language)) { (set.title(language)) }
                            " · "
                        }
                        (next_up_line(t, set, *next, language))
                    }
                }
                @let intro = members.course.intro(language, visit.user.is_some());
                @if !intro.is_empty() {
                    div.lesson-text.course-intro { (PreEscaped(intro)) }
                }
                (new_questions_note(t, members.course.sets(), progress.as_ref(), language))
                // A course waiting for tomorrow: the script that shows when
                // it opens, and reloads the page then.
                @if members.course.sets().iter().enumerate().any(|(position, set)| set.kind == Kind::Form && members.waits_tomorrow(position, progress.as_ref())) {
                    (next_day_reload(Timestamp::now()))
                }
                // The practices are in the navigation.
                ul.lessons {
                    @for (position, set) in members.course.sets().iter().enumerate().filter(|(_, set)| set.kind == Kind::Form) {
                        li {
                            a href=(set_href(set, None, language)) { (set.title(language)) }
                            span.lesson-meta { " · " (status(position, set)) }
                        }
                    }
                }
                // The private classes are on the about page, with how to
                // book one.
                @let about = format!("/about?lang={}#private-classes", language.code());
                p.private-class {
                    (linked_markup(t.private_class, &[("class", &about, t.private_class_link)]))
                }
            },
        ),
    )
        .into_response())
}

/// The title of a set's page, and for a form, as a course to find the site
/// by, what search engines and link previews show of it. Practices are for
/// members.
fn set_head<'a>(
    members: &Members,
    set: &'a Set,
    language: Language,
    t: &Translations,
) -> (&'a str, Markup) {
    let (title, description) = set
        .search(language)
        .unwrap_or((set.title(language), t.description_courses));
    let head = html! {
        @if set.kind == Kind::Form {
            (crate::sharing_head(&members.site_url, language, t, (&set.path(), title, description)))
        }
    };
    (title, head)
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
    let Some((position, set)) = members.course.find_set(&set_slug) else {
        return Ok(not_found(language));
    };
    let progress = members.progress(&visit).await?;
    let t = &visit.t;
    let missing = members.missing_set(position, progress.as_ref());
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
    let path = set.path();
    let (title, head) = set_head(&members, set, language, t);
    let mut response = (
        public_page_headers(),
        page_with_head(
            &visit,
            (&path, title),
            &head,
            &html! {
                // A set of practices has its link above, the same, big; a
                // form is under Courses.
                h2 class=[(set.kind == Kind::Practices).then_some("visually-hidden")] { (set.title(language)) }
                @if members.waits_tomorrow(position, progress.as_ref()) { (next_day_reload(Timestamp::now())) }
                @if let Some(next) = members.next_after_intro(position, progress.as_ref(), language) {
                    p.lesson-nav.lesson-next.set-next { (next_up_line(t, set, next, language)) }
                }
                (set_intro(t, set, visit.user.is_some(), progress.as_ref(), language))
                // Logging in doesn't open a set that waits for another: that
                // is told below, with a link to the other.
                @if visit.user.is_none() && missing.is_none() {
                    (needs_login(t, language))
                }
                (members.course_offer(&visit, set, progress.as_ref()))
                @if let Some(required) = missing {
                    p { (members.lock_text(t, language, Access::NeedsSet(required))) }
                }
                @if let Some(note) = &passed_note { (note) }
                (new_questions_note(t, std::slice::from_ref(set), progress.as_ref(), language))
                (names_link(&members, position, progress.as_ref(), language, t))
                @if developer { (question_totals(set)) }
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
            },
        ),
    )
        .into_response();
    if set.kind == Kind::Practices {
        response.headers_mut().extend(page_headers());
    }
    Ok(response)
}

/// The blog's search, to which a movement's English name is added.
const BLOG_SEARCH: &str = "https://www.taichiwayfarer.com/search?q=";

/// Under a movement's own lesson in a form, or an exercise, a link to what
/// the blog has written about it: a search for its English name, the blog's
/// language, linked from the name in a sentence, like a text's own links to
/// the blog.
fn blog_link(t: &Translations, set: &Set, lesson: &Lesson, language: Language) -> Markup {
    let name = lesson.title(Language::En);
    let text = if set.kind == Kind::Form {
        t.blog_posts
    } else {
        t.blog_posts_exercise
    };
    html! {
        @if !lesson.reiteration {
            @let search = format!("{BLOG_SEARCH}{}", urlencoding::encode(name));
            p.blog-link {
                (linked_markup(text, &[("name", search.as_str(), lesson.title(language))]))
            }
        }
    }
}

/// The way to ask the teacher about a lesson: an email that tells in its
/// subject which one.
fn ask_teacher(t: &Translations, set: &Set, lesson: &Lesson, language: Language) -> Markup {
    let mailto = teacher_mailto(&format!(
        "{}: {}, {}",
        t.ask_subject,
        set.title(language),
        lesson.title(language)
    ));
    html! {
        p.ask-teacher {
            (linked_markup(t.ask_teacher, &[("email", mailto.as_str(), t.ask_teacher_link)]))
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
                a href=(href(&format!("{}/names", set.path()), language)) { (t.names_link) }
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
    let path = format!("{}/names", set.path());
    let content = html! {
        p.lesson-meta.lesson-place {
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
/// quiz; after a wrong one, also the answers to choose again in the form,
/// as `answer_quiz` takes them: those to the questions answered right, and
/// the lists of a question with places, right or not, so that only what is
/// out of place needs choosing again. Then `wrong=q1` and so on for each
/// question answered wrong, to mark them.
const QUIZ_WRONG_QUESTION: &str = "wrong";
const QUIZ_WRONG: &str = "wrong";
const QUIZ_RIGHT: &str = "right";

/// The line above a lesson's name: its set, its movements and whether it is
/// free. A practice's set is linked big in the navigation just above, so
/// the line leaves it out, and is left out if empty.
fn lesson_page_meta(t: &Translations, set: &Set, lesson: &Lesson, language: Language) -> Markup {
    let set_link = set.kind == Kind::Form;
    html! {
        @if set_link || lesson.free {
            // The set's name like a heading, a step below the lesson's
            // title; the rest of the line small and dim after it.
            p.lesson-meta.lesson-place {
                @if set_link {
                    a href=(set_href(set, None, language)) { (set.title(language)) }
                }
                @if set.kind == Kind::Form {
                    span.lesson-place-details { " · " (movements_text(t, &lesson.movements)) }
                }
                @if lesson.free {
                    span.lesson-free {
                        @if set_link { " · " }
                        (t.free)
                    }
                }
            }
        }
    }
}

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
    let (progress, access, waiting) = members.open_lesson_page(&visit, id, lesson).await?;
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
        (lesson_page_meta(t, set, lesson, language))
        (members.above_names(t, id, lesson, access, progress.as_ref(), language))
        (lesson_heading(set, lesson, language))
        @if access.is_open() {
            @let text = members.lesson_text(t, id, lesson, progress.as_ref(), language);
            // A text with its own links to the blog leaves no room for ours.
            @let own_blog_links = text.0.contains(&format!(r#"href="{BLOG_SEARCH}"#));
            div.lesson-text { (text) }
            // More to read, just before the questions, where a text with
            // its own links to the blog has them.
            @if !own_blog_links {
                (blog_link(t, set, lesson, language))
            }
            @if let Some(passing) = lesson.passing {
                @if access == Access::Done {
                    @if passing != Passing::Practice {
                        (passed_lesson(t, set, lesson, progress.as_ref(), language, (right_answer, wrong_answer)))
                    }
                    @if paused {
                        (pause_note(&html! { (with_when(t.pause_today, t)) (next_day_reload(Timestamp::now())) }))
                        @let turned_on = given.contains(&("reminders".to_string(), "on".to_string()));
                        @if let Some(offer) = reminders::offer(&visit, &lesson.key, turned_on) { (offer) }
                    }
                    @if set_passed {
                        (set_passed_note(&members.course, id.set, progress.as_ref(), t, language))
                    }
                } @else if waiting {
                    (watch_first(t, set, lesson, passing, language))
                } @else if passing == Passing::Quiz {
                    (quiz_form(t, set, lesson, &all_questions(lesson), language, wrong_answer.then_some(given.as_slice())))
                }
            }
        } @else {
            @if access == Access::NeedsTomorrow {
                (pause_note(&members.lock_text(t, language, access)))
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
            (early_links(t, set, id, language))
        }
        @if access.is_open() {
            (ask_teacher(t, set, lesson, language))
        }
        @if members.develops(visit.user.as_ref()) && lesson.passing.is_some() {
            (dev_progress_tools(set, lesson, access, waiting, language))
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
            &format!("{}/{}", set.path(), lesson.slug),
            lesson.title(language),
            &content,
        ),
    )
        .into_response())
}

/// Developers only, see `Members::develops`: buttons on a lesson of a form to change the progress
/// in its set, see `dev_progress`; while the lesson waits for its video to
/// be watched, one to skip it.
fn dev_progress_tools(
    set: &Set,
    lesson: &Lesson,
    access: Access,
    waiting: bool,
    language: Language,
) -> Markup {
    let path = format!("{}/{}", set.path(), lesson.slug);
    let action = href(&format!("{path}/dev"), language);
    let button = |value: &str, label: &str| {
        html! { button type="submit" name="action" value=(value) { (label) } }
    };
    // Passing a lesson as its quiz would, today, so that a pause after it
    // holds back the next one; also one passed by practice whose video
    // hasn't been watched yet, which opening it doesn't pass.
    let today = access == Access::Open;
    html! {
        form.email-form.dev-tools method="post" action=(action) {
            @if today {
                button type="submit" formaction=(href(&format!("{path}/complete"), language)) {
                    "Development: mark practiced today"
                }
            }
            @if waiting {
                (button(DEV_SKIP_VIDEO, "Development: skip the video"))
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
/// Marks the lesson's video watched, as if seen to the end.
const DEV_SKIP_VIDEO: &str = "skip-video";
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
        DEV_SKIP_VIDEO if lesson.video(OWN_VIDEO).is_some() => {
            members
                .accounts
                .watch(user.id, &lesson.key, Timestamp::now())
                .await?;
            (vec![], vec![])
        }
        _ => return Ok(StatusCode::BAD_REQUEST.into_response()),
    };
    // Passed yesterday at the latest, also those passed today already,
    // so that no pause holds back the lesson started at.
    let yesterday = Timestamp::now() - days(1);
    for key in &to_pass {
        members
            .accounts
            .complete_by(user.id, key, yesterday)
            .await?;
    }
    let to_unpass: Vec<&str> = to_unpass.iter().map(String::as_str).collect();
    members.accounts.uncomplete(user.id, &to_unpass).await?;
    Ok(Redirect::to(&set_href(set, Some(lesson), language)).into_response())
}

/// What follows a lesson's name in the list of lessons: whether it has
/// questions new to the member, whether it's free or opens tomorrow, and
/// for developers, how many questions its quiz has, or in red that a
/// lesson of a form has none, to see where questions are still missing.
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
            span.lesson-meta.lesson-free { " · " (t.free) }
        }
        @if access == Access::NeedsTomorrow {
            span.lesson-meta.tomorrow { " · " (with_when(t.opens_tomorrow, t)) }
        }
        @if developer && questions > 0 {
            span.lesson-meta {
                " · " (questions) @if questions == 1 { " question" } @else { " questions" }
            }
        } @else if developer && lesson.passing.is_some() {
            span.lesson-meta.no-questions { " · No questions" }
        }
    }
}

/// For developers, above a set's lessons: how many questions its lessons
/// have in all, and how many of the lessons passed by a quiz or practice
/// have none yet, as `lesson_meta` marks them one by one.
fn question_totals(set: &Set) -> Markup {
    let passed: Vec<&Lesson> = set
        .lessons
        .iter()
        .filter(|lesson| lesson.passing.is_some())
        .collect();
    if passed.is_empty() {
        return html! {};
    }
    let questions: usize = passed.iter().map(|lesson| lesson.questions.len()).sum();
    let with = passed
        .iter()
        .filter(|lesson| !lesson.questions.is_empty())
        .count();
    let without = passed.len() - with;
    let plural = |count: usize, one: &str, many: &str| {
        format!("{count} {}", if count == 1 { one } else { many })
    };
    html! {
        p.question-totals {
            "Development: "
            (plural(questions, "question", "questions"))
            " in "
            (plural(with, "class", "classes"))
            @if without > 0 {
                "; "
                span.no-questions { (plural(without, "class", "classes")) " without questions" }
            }
        }
    }
}

/// Above the names of a lesson waiting for tomorrow: a link back to the
/// lesson passed today.
fn previous_line(t: &Translations, set: &Set, id: LessonId, language: Language) -> Markup {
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
    }
}

/// Under a passed lesson of a form, besides Next: "Or go on to: X →" for
/// each later lesson it opens early (`opens_after`), as the form's ending
/// where a section ends. Those don't wait for a pause.
fn early_links(t: &Translations, set: &Set, id: LessonId, language: Language) -> Markup {
    html! {
        @for later in set.lessons.iter().skip(id.lesson + 2) {
            @if later.opens_after == Some(id) {
                p.lesson-nav.lesson-next {
                    (t.opens_early) ": "
                    a href=(set_href(set, Some(later), language)) { (later.title(language)) }
                    " →"
                }
            }
        }
    }
}

/// "Next: X →" under a passed lesson; X isn't linked while it waits for
/// tomorrow, as in the list of lessons.
/// On a form's page and in the list of courses, the lesson to take next,
/// see [`Members::next_up`]: linked, or with the day it opens.
fn next_up_line(
    t: &Translations,
    set: &Set,
    (next, waiting): (&Lesson, bool),
    language: Language,
) -> Markup {
    html! {
        (t.next_lesson) ": "
        @if waiting {
            // Linked all the same, to see what comes, without the arrow on.
            a href=(set_href(set, Some(next), language)) { (next.title(language)) }
            span.lesson-meta.tomorrow { " · " (with_when(t.opens_tomorrow, t)) }
        } @else {
            a href=(set_href(set, Some(next), language)) { (next.title(language)) }
            " →"
        }
    }
}

fn next_link(
    t: &Translations,
    set: &Set,
    next: &Lesson,
    paused: bool,
    language: Language,
) -> Markup {
    html! {
        @if paused {
            p.lesson-nav.lesson-next.waiting { (next_up_line(t, set, (next, true), language)) }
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
/// The lesson's own video, which a lesson's questions wait for, see
/// `Members::needs_watching`.
const OWN_VIDEO: &str = "video.mp4";

/// In place of the questions, or the way on from a lesson passed by
/// practice, until the lesson's video has been watched to the end: a note,
/// and the script that reports the video watched and shows what comes next.
/// Without scripts, the questions, or a button saying the video is watched.
fn watch_first(
    t: &Translations,
    set: &Set,
    lesson: &Lesson,
    passing: Passing,
    language: Language,
) -> Markup {
    let path = format!("{}/{}", set.path(), lesson.slug);
    html! {
        p.watch-first role="status" {
            span.lesson-status.open { (PreEscaped(ICON_PLAY_SMALL)) }
            span {
                @if passing == Passing::Quiz { (t.watch_first_quiz) } @else { (t.watch_first_practice) }
            }
        }
        noscript {
            @if passing == Passing::Quiz {
                (quiz_form(t, set, lesson, &all_questions(lesson), language, None))
            } @else {
                form.email-form method="post" action=(href(&format!("{path}/complete"), language)) {
                    button type="submit" { (t.watched_button) }
                }
            }
        }
        script
            src=(crate::assets::url("watched.js"))
            data-video={ (path) "/videos/" (OWN_VIDEO) }
            data-post=(href(&format!("{path}/watched"), language))
            data-opened=(if passing == Passing::Quiz { t.watched_quiz } else { t.watched_practice })
            defer {}
    }
}

/// Records that the member watched the lesson's own video to the end, as
/// dist/watched.js reports it, see `Members::needs_watching`.
async fn watched_video(
    State(members): State<Arc<Members>>,
    UrlPath((set_slug, lesson_slug)): UrlPath<(String, String)>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Page {
    let visit = members.visit(query, &headers).await?;
    let Some((id, lesson)) = members.course.find(&set_slug, &lesson_slug) else {
        return Ok(not_found(visit.language));
    };
    let Some(user) = &visit.user else {
        return Ok(StatusCode::UNAUTHORIZED.into_response());
    };
    let progress = members.progress(&visit).await?;
    if lesson.video(OWN_VIDEO).is_none() || !members.access(id, progress.as_ref()).is_open() {
        return Ok(StatusCode::FORBIDDEN.into_response());
    }
    members
        .accounts
        .watch(user.id, &lesson.key, Timestamp::now())
        .await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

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

/// A lesson's title, and under it its name in pinyin and then in Chinese
/// characters, each on a line of its own, if it has one; in a form,
/// numbered as in the form's list. A reiteration named after its movements
/// has a block like this for each, the name linked to where the lesson
/// teaching it is on that movement.
fn lesson_heading(set: &Set, lesson: &Lesson, language: Language) -> Markup {
    html! {
        @for heading in lesson.headings(language) {
            @let teaching = heading.movement.and_then(|movement| {
                set.lessons
                    .iter()
                    .find(|other| !other.reiteration && other.movements.contains(&movement))
                    .map(|other| (movement, other))
            });
            @let name = html! {
                @if let Some((movement, other)) = teaching {
                    h2 {
                        a href={ (set_href(set, Some(other), language)) "#movement-" (movement) } {
                            (heading.title)
                        }
                    }
                } @else {
                    h2 { (heading.title) }
                }
                @if let Some((chinese, pinyin)) = heading.chinese {
                    p.lesson-pinyin lang="zh-Latn-pinyin" { (pinyin) }
                    p.lesson-chinese lang="zh" { (chinese) }
                }
            };
            @let number = match heading.movement {
                Some(movement) => Some(movement.to_string()),
                None => lesson_numbers(set, lesson),
            };
            @if let Some(number) = number {
                div.lesson-name.numbered {
                    span.movement-number { (number) }
                    div { (name) }
                }
            } @else if heading.chinese.is_some() {
                div.lesson-name { (name) }
            } @else {
                (name)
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
        (quiz_answers(t, set, lesson, &new, language))
        p.lesson-passed #passed tabindex="-1" {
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

/// A passed quiz's questions with their right answers, folded like a set's
/// introduction, above the passed note: to go over them again. Those still to answer (`new`) are
/// left out.
fn quiz_answers(
    t: &Translations,
    set: &Set,
    lesson: &Lesson,
    new: &[(usize, &Question)],
    language: Language,
) -> Markup {
    let answered: Vec<&Question> = lesson
        .questions
        .iter()
        .filter(|question| new.iter().all(|(_, other)| other.key != question.key))
        .collect();
    html! {
        @if !answered.is_empty() {
            details.quiz-answers {
                summary { (t.quiz_answers_toggle) }
                dl {
                    @for question in answered {
                        dt { (question.text(language)) }
                        @let answer = set.right_answer(question, language);
                        @if question.ordered() {
                            dd { ol { @for part in &answer { li { (part) } } } }
                        } @else {
                            dd { (answer.join(", ")) }
                        }
                    }
                }
            }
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
/// After a wrong answer, `kept` has the answers to choose again and the
/// questions answered wrong, see [`QUIZ_WRONG_QUESTION`].
pub(crate) fn quiz_form(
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
    let action = href(&format!("{}/{}/answer", set.path(), lesson.slug), language);
    html! {
        // Focusable, as the passed note is: after an answer the focus moves
        // there with the page, and a screen reader goes on from there.
        form.quiz #quiz method="post" action=(action) tabindex="-1" {
            @if kept.is_some() {
                p.error role="alert" { (t.quiz_wrong) }
            }
            @for &(number, question) in questions {
                @let name = format!("q{number}");
                @let wrong = kept_values(QUIZ_WRONG_QUESTION).contains(&name.as_str());
                @let kept = kept_values(&name);
                fieldset class=[wrong.then_some("wrong")] {
                    legend { (question.text(language)) }
                    @if wrong {
                        p.error { (t.quiz_wrong_question) }
                    }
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
                                // The number names a list in an order.
                                @let label = (!question.ordered())
                                    .then(|| t.quiz_place.replace("{number}", &(index + 1).to_string()));
                                select name=(name) required aria-label=[label] {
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
            @if kept.is_some() {
                script src=(crate::assets::url("quiz.js")) defer {}
            }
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
        .complete(user.id, &lesson.key, Timestamp::now())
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
    // The answers to choose again in the form, and the questions to mark,
    // see QUIZ_WRONG_QUESTION.
    let mut kept = Vec::new();
    let mut wrong = Vec::new();
    let mut answered = Vec::new();
    let mut right = true;
    for (number, question) in asked {
        let name = format!("q{number}");
        let values: Vec<&str> = answers
            .iter()
            .filter(|(key, _)| *key == name)
            .map(|(_, value)| value.as_str())
            .collect();
        let right_here = set.is_right(question, &values);
        if right_here || question.places().is_some() {
            for value in &values {
                kept.push(format!("&{name}={}", urlencoding::encode(value)));
            }
        }
        if right_here {
            if review {
                members
                    .accounts
                    .answer_question(user.id, &question.key, Timestamp::now())
                    .await?;
            }
            answered.push(&question.key);
        } else {
            right = false;
            wrong.push(format!("&{QUIZ_WRONG_QUESTION}={name}"));
        }
    }
    if !right {
        let link = set_href(set, Some(lesson), language);
        return Ok(Redirect::to(&format!(
            "{link}&quiz={QUIZ_WRONG}{}{}#quiz",
            kept.concat(),
            wrong.concat()
        ))
        .into_response());
    }
    if !review {
        let now = Timestamp::now();
        members.accounts.complete(user.id, &lesson.key, now).await?;
        // Answered, so never new to them, even when the lesson seems passed
        // before a question came, as after the development tools move the
        // times back.
        for key in answered {
            members.accounts.answer_question(user.id, key, now).await?;
        }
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
            developers: HashSet::new(),
            sending: std::sync::atomic::AtomicUsize::new(0),
            buying: std::sync::Mutex::default(),
            admin: Some("admin@example.test".parse()?),
            notified: std::sync::Mutex::default(),
            guard: FormGuard::new()?,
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
            let (name, value) = cookie.split(';').next()?.split_once('=')?;
            assert!(
                [SESSION_COOKIE, DEV_SESSION_COOKIE].contains(&name),
                "{cookie}"
            );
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
                let name = self.members.session_cookie_name();
                request = request.header(header::COOKIE, format!("theme=dark; {name}={session}"));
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

        /// Sends a form; those that email a link as if opened a minute ago,
        /// unless `form` tells itself when.
        async fn post(
            &self,
            uri: &str,
            session: Option<&str>,
            form: &str,
        ) -> Result<Reply, Box<dyn std::error::Error>> {
            let emails_link = uri.starts_with("/login?") || uri.starts_with("/register?");
            if emails_link && !form.contains("opened=") {
                let stamp = self.stamp(SignedDuration::from_mins(1));
                let form = format!("{form}&opened={stamp}");
                return self.request("POST", uri, session, Some(&form)).await;
            }
            self.request("POST", uri, session, Some(form)).await
        }

        /// The stamp of a form opened `ago`.
        fn stamp(&self, ago: SignedDuration) -> String {
            self.members.guard.stamp(Timestamp::now() - ago)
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
            assert_eq!(reply.location(), href("/", Language::En));
            Ok(reply.session().ok_or("no session cookie")?)
        }
    }

    /// A site with ann@example.fi as the only developer.
    async fn developer_site() -> Result<Site, Box<dyn std::error::Error>> {
        let outbox = AsyncStubTransport::new_ok();
        let mut members =
            Arc::try_unwrap(members(false, &outbox, None).await?).map_err(|_| "shared")?;
        members.developers = read_addresses("# Helping\n\nAnn@Example.fi\n")?;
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
    async fn a_developer_owns_every_course_unbought() -> TestResult {
        let site = developer_site().await?;
        // A developer registers, and has bought no course but owns them all.
        site.register("ann@example.fi").await?;
        let user = site
            .members
            .accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        assert_eq!(site.members.accounts.courses(user.id).await?.len(), 0);
        assert_eq!(
            site.members
                .courses(&user)
                .await
                .map_err(|Failure(error)| error)?
                .len(),
            2
        );
        Ok(())
    }

    /// An account unused for nearly two years gets one warning, and is
    /// deleted a month later; a course keeps it, as does coming
    /// back after the warning
    #[tokio::test]
    async fn warns_then_deletes_an_unused_account() -> TestResult {
        let site = site(false).await?;
        let accounts = &site.members.accounts;
        let now = Timestamp::now();
        let long_ago = now - accounts::INACTIVE_AFTER + accounts::WARNING_AHEAD - days(1);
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
        accounts.give_courses(paying).await?;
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
        site.members.sweep_inactive(now + days(29)).await?;
        assert!(id("gone@example.test").await?.is_some());
        let later = now + accounts::WARNING_AHEAD + days(1);
        site.members.sweep_inactive(later).await?;
        assert!(id("gone@example.test").await?.is_none(), "deleted");
        assert!(
            id("paying@example.test").await?.is_some(),
            "a member's kept"
        );
        assert!(id("back@example.test").await?.is_some(), "came back");
        Ok(())
    }

    /// The emails sent after the first `sent`, with quoted-printable undone.
    async fn emails_after(site: &Site, sent: usize) -> Vec<(String, String)> {
        site.outbox.messages().await[sent..]
            .iter()
            .map(|(envelope, raw)| {
                let to = envelope.to().iter().map(ToString::to_string).collect();
                (to, raw.replace("=\r\n", "").replace("=3D", "="))
            })
            .collect()
    }

    /// The address in an email's link to turn the reminders off.
    fn off_link(email: &str) -> Option<String> {
        let header = email.split("List-Unsubscribe: <").nth(1)?;
        let link = header.split('>').next()?;
        Some(link.strip_prefix("https://example.test")?.to_string())
    }

    /// Registers `email` with the course, the first lesson passed; their id
    /// and session.
    async fn student(
        site: &Site,
        email: &str,
    ) -> Result<(i64, String), Box<dyn std::error::Error>> {
        let session = site.register(email).await?;
        let accounts = &site.members.accounts;
        let user = accounts.user_by_email(email).await?.ok_or("no user")?;
        accounts.give_courses(user.id).await?;
        let long_ago = Timestamp::now() - days(60);
        accounts
            .complete(user.id, "slow-set/preparation", long_ago)
            .await?;
        Ok((user.id, session))
    }

    #[test]
    fn reminders_go_out_at_ten_in_finland() -> TestResult {
        let utc = |text: &str| text.parse::<Timestamp>();
        for (now, next) in [
            ("2026-12-20T07:59:59Z", "2026-12-20T08:00:00Z"),
            ("2026-12-20T08:00:00Z", "2026-12-21T08:00:00Z"),
            // Past midnight, but before the day begins at 4:00
            ("2026-12-20T23:00:00Z", "2026-12-21T08:00:00Z"),
            // Summer time, and the nights it begins and ends
            ("2026-07-01T06:59:00Z", "2026-07-01T07:00:00Z"),
            ("2026-03-28T12:00:00Z", "2026-03-29T07:00:00Z"),
            ("2026-10-24T12:00:00Z", "2026-10-25T08:00:00Z"),
        ] {
            assert_eq!(next_reminders(utc(now)?), utc(next)?, "{now}");
        }
        Ok(())
    }

    /// Two reminders at most while away, a week and a month after the last
    /// visit, and again once back
    #[tokio::test]
    async fn reminds_twice_until_the_member_is_back() -> TestResult {
        let site = site(false).await?;
        let (id, session) = student(&site, "ann@example.fi").await?;
        let accounts = &site.members.accounts;
        accounts.set_reminders(id, true, Timestamp::now()).await?;
        let seen = Timestamp::now();
        accounts.set_last_seen(id, seen).await?;
        let sent = site.outbox.messages().await.len();
        let mut reminded = Vec::new();
        for day in 1..90 {
            let before = site.outbox.messages().await.len();
            let now = seen + days(day) + SignedDuration::from_mins(1);
            site.members.send_reminders(now).await?;
            if site.outbox.messages().await.len() > before {
                reminded.push(day);
            }
        }
        assert_eq!(reminded, [7, 30]);
        let emails = emails_after(&site, sent).await;
        for (to, email) in &emails {
            assert_eq!(to, "ann@example.fi");
            for says in [
                "Subject: Your next class is waiting: ",
                "1 of 3 classes passed",
                "https://example.test/courses/slow-set/opening?lang=en",
                "List-Unsubscribe-Post: List-Unsubscribe=One-Click\r\n",
                "Turn the reminders off: https://example.test/reminders/off?lang=en&token=",
            ] {
                assert!(email.contains(says), "{says}: {email}");
            }
        }
        // A visit starts the count again.
        accounts
            .set_last_seen(id, Timestamp::now() - days(8))
            .await?;
        site.get("/?lang=en", Some(&session)).await?;
        site.members.send_reminders(Timestamp::now()).await?;
        assert_eq!(site.outbox.messages().await.len(), sent + 2, "just back");
        site.members
            .send_reminders(Timestamp::now() + days(8))
            .await?;
        assert_eq!(site.outbox.messages().await.len(), sent + 3);
        Ok(())
    }

    /// A first reminder late for some reason isn't followed by the second
    /// the next day
    #[tokio::test]
    async fn a_late_first_reminder_puts_the_second_off() -> TestResult {
        let site = site(false).await?;
        let (id, _) = student(&site, "ann@example.fi").await?;
        let accounts = &site.members.accounts;
        accounts.set_reminders(id, true, Timestamp::now()).await?;
        let now = Timestamp::now();
        accounts.set_last_seen(id, now - days(40)).await?;
        let sent = site.outbox.messages().await.len();
        for (day, emails) in [(0, 1), (1, 1), (19, 1), (21, 2), (60, 2)] {
            site.members.send_reminders(now + days(day)).await?;
            let count = site.outbox.messages().await.len() - sent;
            assert_eq!(count, emails, "day {day}");
        }
        Ok(())
    }

    /// Only those who asked, who have a class to go on to
    #[tokio::test]
    async fn reminds_nobody_without_a_reason() -> TestResult {
        let site = site(false).await?;
        let accounts = &site.members.accounts;
        let now = Timestamp::now();
        let away = now - days(8);
        let sets = site.members.course.sets();

        let (silent, _) = student(&site, "silent@example.fi").await?;
        let (finished, _) = student(&site, "finished@example.fi").await?;
        for lesson in sets.iter().flat_map(|set| &set.lessons) {
            accounts.complete(finished, &lesson.key, away).await?;
        }
        let (starting, _) = student(&site, "starting@example.fi").await?;
        accounts
            .uncomplete(starting, &["slow-set/preparation"])
            .await?;
        // The free lessons passed, and the course not bought
        let (free, _) = student(&site, "free@example.fi").await?;
        for set in sets {
            accounts.take_course(free, &set.slug).await?;
        }
        accounts.complete(free, "slow-set/opening", away).await?;
        let (paused, _) = student(&site, "paused@example.fi").await?;
        accounts.complete(paused, "slow-set/opening", now).await?;
        for id in [finished, starting, free, paused] {
            accounts.set_reminders(id, true, now).await?;
        }
        for id in [silent, finished, starting, free, paused] {
            accounts.set_last_seen(id, away).await?;
        }
        let sent = site.outbox.messages().await.len();
        site.members.send_reminders(now).await?;
        assert_eq!(emails_after(&site, sent).await, []);
        // The pause is over the next day: it wasn't counted as sent.
        site.members.send_reminders(now + days(2)).await?;
        let emails = emails_after(&site, sent).await;
        assert_eq!(emails.len(), 1, "{emails:?}");
        assert_eq!(emails[0].0, "paused@example.fi");
        Ok(())
    }

    /// The link in a reminder turns them off without logging in, but not by
    /// being opened; and the mail program's own button does at once
    #[tokio::test]
    async fn a_reminders_link_turns_them_off() -> TestResult {
        let site = site(false).await?;
        let (id, session) = student(&site, "ann@example.fi").await?;
        let accounts = &site.members.accounts;
        let on = || async {
            let user = accounts.user_by_id(id).await?;
            Ok::<_, sqlx::Error>(user.is_some_and(|user| user.reminders))
        };
        accounts.set_reminders(id, true, Timestamp::now()).await?;
        accounts
            .set_last_seen(id, Timestamp::now() - days(8))
            .await?;
        let sent = site.outbox.messages().await.len();
        site.members.send_reminders(Timestamp::now()).await?;
        let emails = emails_after(&site, sent).await;
        let link = off_link(&emails[0].1).ok_or("no link")?;

        let page = site.get(&link, None).await?;
        assert_eq!(page.status, StatusCode::OK);
        assert!(page.body.contains("no more reminders"), "{}", page.body);
        assert_eq!(page.headers["x-robots-tag"], "noindex");
        assert!(on().await?, "only opened");
        let page = site.post(&link, None, "").await?;
        assert_eq!(page.status, StatusCode::OK);
        assert!(page.body.contains("The reminders are off"), "{}", page.body);
        assert!(!on().await?);
        // Opening it again says they're off, and the same link works after
        // they've been turned on again.
        let page = site.get(&link, None).await?;
        assert!(page.body.contains("The reminders are off"), "{}", page.body);
        site.post("/reminders?lang=en", Some(&session), "on=yes")
            .await?;
        assert!(on().await?);
        let one_click = site.post(&link, None, "List-Unsubscribe=One-Click").await?;
        assert_eq!(one_click.status, StatusCode::OK);
        assert!(!on().await?);

        for wrong in ["", "&token=", "&token=x", "&token=%22%3E"] {
            let uri = format!("/reminders/off?lang=en{wrong}");
            assert_eq!(site.get(&uri, None).await?.status, StatusCode::NOT_FOUND);
            let reply = site.post(&uri, None, "").await?;
            assert_eq!(reply.status, StatusCode::NOT_FOUND, "{uri}");
        }
        Ok(())
    }

    /// Offered in the note on a pause while they're off, and on the account
    /// page either way
    #[tokio::test]
    async fn reminders_are_offered_at_a_pause() -> TestResult {
        let site = site(false).await?;
        let (id, session) = student(&site, "ann@example.fi").await?;
        let accounts = &site.members.accounts;
        let offer = "Remind me by email";
        let lesson = "/courses/slow-set/opening?lang=en";
        let page = site.get(lesson, Some(&session)).await?;
        assert!(!page.body.contains(offer), "not passed: {}", page.body);
        accounts
            .complete(id, "slow-set/opening", Timestamp::now())
            .await?;
        let page = site.get(lesson, Some(&session)).await?;
        assert!(page.body.contains(offer), "{}", page.body);
        let reply = site
            .post(
                "/reminders?lang=en",
                Some(&session),
                "on=yes&lesson=slow-set%2Fopening",
            )
            .await?;
        assert_eq!(
            reply.location(),
            "/courses/slow-set/opening?lang=en&reminders=on#reminders"
        );
        let page = site
            .get(&format!("{lesson}&reminders=on"), Some(&session))
            .await?;
        assert!(
            page.body.contains("if you&#39;re away") || page.body.contains("if you're away"),
            "{}",
            page.body
        );
        let page = site.get(lesson, Some(&session)).await?;
        assert!(!page.body.contains(offer) && !page.body.contains("away for a week"));

        let page = site.get("/account?lang=en", Some(&session)).await?;
        assert!(page.body.contains("The reminders are on."), "{}", page.body);
        assert!(!page.body.contains("Development"), "{}", page.body);
        let data = site.get("/account/data?lang=en", Some(&session)).await?;
        let data: serde_json::Value = serde_json::from_str(&data.body)?;
        assert!(data["account"]["reminders_on_since"].is_string(), "{data}");
        // Somewhere else than a lesson of the course, back to the account
        let reply = site
            .post(
                "/reminders?lang=en",
                Some(&session),
                "on=no&lesson=%2F%2Fevil.example%2Fx",
            )
            .await?;
        assert_eq!(reply.location(), "/account?lang=en#reminders");
        let page = site.get("/account?lang=en", Some(&session)).await?;
        assert!(page.body.contains("The reminders are off."));

        let reply = site.post("/reminders?lang=en", None, "on=yes").await?;
        assert_eq!(reply.location(), "/login?lang=en");
        let reply = site
            .post("/reminders/try?lang=en", Some(&session), "")
            .await?;
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "not a developer");
        Ok(())
    }

    /// The emails are in the language the member last logged in or turned
    /// the reminders on in, not the one they registered in
    #[tokio::test]
    async fn emails_follow_the_language_in_use() -> TestResult {
        let site = site(false).await?;
        let (id, session) = student(&site, "ann@example.fi").await?;
        let accounts = &site.members.accounts;
        let language = || async {
            let user = accounts.user_by_id(id).await?;
            Ok::<_, sqlx::Error>(user.map(|user| user.language))
        };
        assert_eq!(language().await?, Some(Language::En));
        site.post("/reminders?lang=fi", Some(&session), "on=yes")
            .await?;
        assert_eq!(language().await?, Some(Language::Fi));
        accounts
            .set_last_seen(id, Timestamp::now() - days(8))
            .await?;
        let sent = site.outbox.messages().await.len();
        site.members.send_reminders(Timestamp::now()).await?;
        let emails = emails_after(&site, sent).await;
        assert!(emails[0].1.contains("Siirry oppitunnille"), "{emails:?}");
        assert!(emails[0].1.contains("kesken: 1/3 oppituntia"), "{emails:?}");
        assert!(emails[0].1.contains("/opening?lang=fi"), "{emails:?}");

        // Turning them off says nothing of the language.
        site.post("/reminders?lang=en", Some(&session), "on=no")
            .await?;
        assert_eq!(language().await?, Some(Language::Fi));
        // Reading pages doesn't change it, logging in does.
        site.get("/account?lang=en", Some(&session)).await?;
        assert_eq!(language().await?, Some(Language::Fi));
        let token = accounts
            .new_link(
                "ann@example.fi",
                Language::En,
                LinkKind::Login,
                None,
                Timestamp::now() + SignedDuration::from_mins(2),
            )
            .await?
            .map_err(|_| "no link")?;
        site.post("/login/confirm?lang=en", None, &format!("token={token}"))
            .await?;
        assert_eq!(language().await?, Some(Language::En));
        Ok(())
    }

    #[tokio::test]
    async fn a_developer_gets_the_reminder_at_once() -> TestResult {
        let site = developer_site().await?;
        let (id, session) = student(&site, "ann@example.fi").await?;
        let accounts = &site.members.accounts;
        let reply = site
            .post("/reminders/try?lang=fi", Some(&session), "")
            .await?;
        assert_eq!(reply.status, StatusCode::CONFLICT, "they're off");
        accounts.set_reminders(id, true, Timestamp::now()).await?;
        let sent = site.outbox.messages().await.len();
        for _ in 0..2 {
            let reply = site
                .post("/reminders/try?lang=fi", Some(&session), "")
                .await?;
            assert_eq!(reply.status, StatusCode::SEE_OTHER, "{}", reply.body);
        }
        assert_eq!(emails_after(&site, sent).await.len(), 2);
        Ok(())
    }

    #[tokio::test]
    async fn practices_are_at_the_top_and_forms_under_courses() -> TestResult {
        let site = site(false).await?;
        let session = site.register("anna@example.test").await?;
        let reply = site.get("/practices?lang=en", Some(&session)).await?;
        assert_eq!(reply.status, StatusCode::OK);
        assert!(
            reply
                .body
                .contains(r#"<a href="/practices/standing?lang=en">"#)
        );
        // Each set only at its own place.
        for uri in [
            "/courses/practices?lang=fi",
            "/courses/practices/standing?lang=en",
            "/lessons/practices",
            "/slow-set?lang=en",
            "/slow-set/preparation?lang=en",
            "/nothing",
            "/security.txt",
        ] {
            let reply = site.get(uri, Some(&session)).await?;
            assert_eq!(reply.status, StatusCode::NOT_FOUND, "{uri}");
        }
        let reply = site
            .post(
                "/courses/practices/standing/complete?lang=en",
                Some(&session),
                "",
            )
            .await?;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        // The other pages at the top are still theirs.
        for uri in ["/static/styles.css", "/favicon.ico", "/account?lang=en"] {
            let reply = site.get(uri, Some(&session)).await?;
            assert_eq!(reply.status, StatusCode::OK, "{uri}");
        }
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
            .complete(user.id, "slow-set/opening", Timestamp::now() - days(1))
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
        assert_eq!(data["courses"].as_array().map(Vec::len), Some(0));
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
        assert_eq!(reply.location(), "/?lang=fi");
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

    /// The front page once asked not to be indexed, after the courses, until
    /// then for members, became it.
    #[tokio::test]
    async fn search_engines_index_the_public_pages_only() -> TestResult {
        let site = site(false).await?;
        let robots = site.get("/robots.txt", None).await?;
        assert_eq!(robots.status, StatusCode::OK);
        assert!(
            robots
                .body
                .contains("Sitemap: https://example.test/sitemap.xml")
        );
        let sitemap = site.get("/sitemap.xml", None).await?;
        assert_eq!(sitemap.status, StatusCode::OK);
        let public = ["/", "/about", "/courses/slow-set", "/courses/fast-set"];
        assert_eq!(sitemap.body.matches("<loc>").count(), public.len() * 2);
        for path in public {
            for lang in ["en", "fi"] {
                let uri = format!("{path}?lang={lang}");
                let url = format!("https://example.test{uri}");
                assert!(
                    sitemap.body.contains(&format!("<loc>{url}</loc>")),
                    "{uri}: {}",
                    sitemap.body
                );
                let page = site.get(&uri, None).await?;
                assert_eq!(page.status, StatusCode::OK, "{uri}");
                assert!(!page.headers.contains_key("x-robots-tag"), "{uri}");
                assert!(
                    page.body
                        .contains(&format!(r#"<link rel="canonical" href="{url}">"#)),
                    "{uri}"
                );
                assert_eq!(page.body.matches(r#"name="description""#).count(), 1);
            }
        }
        let session = site.register("ann@example.fi").await?;
        for (uri, session) in [
            ("/login", None),
            ("/register", None),
            ("/practices", None),
            ("/account", Some(session.as_str())),
            ("/courses/slow-set/preparation", Some(session.as_str())),
        ] {
            let page = site.get(uri, session).await?;
            assert_eq!(page.status, StatusCode::OK, "{uri}");
            assert_eq!(page.headers["x-robots-tag"], "noindex", "{uri}");
            assert!(!page.body.contains("canonical"), "{uri}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn public_pages_have_titles_for_search_engines() -> TestResult {
        let site = site(false).await?;
        for (uri, title, heading) in [
            (
                "/?lang=en",
                "Online Tai Chi Course",
                "Online Tai Chi Teaching",
            ),
            ("/?lang=fi", "Taijin verkkokurssi", "Taijiopetusta verkossa"),
            ("/about?lang=fi", "Taijiopettaja verkossa", "Tietoa"),
            // Its own in course.toml, and without, the set's name
            (
                "/courses/slow-set?lang=en",
                "Learn the Slow Set",
                "<h2>Slow Set</h2>",
            ),
            ("/courses/fast-set?lang=en", "Fast Set", "<h2>Fast Set</h2>"),
        ] {
            let body = site.get(uri, None).await?.body;
            assert!(
                body.contains(&format!("<title>{title} ☯ TaiChiChuan.mobi</title>")),
                "{uri}: {body}"
            );
            assert!(body.contains(heading), "{uri}: {body}");
        }
        let body = site.get("/courses/slow-set?lang=fi", None).await?.body;
        assert!(
            body.contains(r#"<meta name="description" content="Kaikki 89 liikettä.">"#),
            "{body}"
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
        // The field tells what's wrong with it, also to a screen reader.
        assert!(
            reply
                .body
                .contains(r#"aria-invalid="true" aria-describedby="error""#)
        );
        assert!(
            reply
                .body
                .contains(r#"<p class="error" id="error" role="alert">"#)
        );
        // Not when only the terms weren't accepted
        let reply = site
            .post("/register?lang=en", None, "email=ann%40example.fi")
            .await?;
        assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(!reply.body.contains("aria-invalid"), "{}", reply.body);
        assert_eq!(site.sent_tokens().await, [] as [std::string::String; 0]);
        Ok(())
    }

    #[tokio::test]
    async fn a_bot_filling_in_the_trap_is_told_the_same_but_sends_nothing() -> TestResult {
        let site = site(false).await?;
        for (uri, form) in [
            ("/register?lang=en", "email=ann%40example.fi&terms=yes"),
            ("/login?lang=en", "email=ann%40example.fi"),
        ] {
            let page = site.get(uri, None).await?;
            assert!(
                page.body
                    .contains(&format!(r#"name="{}""#, form_guard::TRAP)),
                "{}",
                page.body
            );
            let person = site.post(uri, None, form).await?;
            let sent = site.sent_tokens().await.len();
            let trapped = format!("{form}&{}=1", form_guard::TRAP);
            let bot = site.post(uri, None, &trapped).await?;
            assert_eq!((bot.status, bot.body), (person.status, person.body));
            assert_eq!(site.sent_tokens().await.len(), sent);
        }
        Ok(())
    }

    #[tokio::test]
    async fn a_form_not_opened_or_sent_at_once_is_shown_again() -> TestResult {
        let site = site(false).await?;
        let page = site.get("/register?lang=en", None).await?;
        let opened = |body: &str| -> Option<String> {
            let rest = body.split(r#"name="opened" value=""#).nth(1)?;
            rest.split('"').next().map(ToString::to_string)
        };
        let new = opened(&page.body).ok_or("no stamp")?;
        for stamp in ["", "1.00", new.as_str()] {
            let form = format!("email=ann%40example.fi&terms=yes&opened={stamp}");
            let reply = site.post("/register?lang=en", None, &form).await?;
            assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
            assert!(reply.body.contains("Please press the button once more."));
            // What was typed stays, and the stamp is one that can be sent.
            assert!(reply.body.contains(r#"value="ann@example.fi""#));
            let given = opened(&reply.body).ok_or("no stamp")?;
            let soon = Timestamp::now() + SignedDuration::from_secs(5);
            assert!(site.members.guard.accepts(&given, soon));
        }
        assert_eq!(site.sent_tokens().await, [] as [std::string::String; 0]);
        Ok(())
    }

    #[tokio::test]
    async fn registering_pauses_at_its_limit_but_not_logging_in() -> TestResult {
        let site = site(false).await?;
        site.register("ann@example.fi").await?;
        // Ann's link is used, so it doesn't count.
        for n in 0..LinkKind::Register.limits().hour {
            let form = format!("email=person{n}%40example.fi&terms=yes");
            let reply = site.post("/register?lang=en", None, &form).await?;
            assert_eq!(reply.status, StatusCode::OK, "{n}");
        }
        let form = "email=late%40example.fi&terms=yes";
        let reply = site.post("/register?lang=en", None, form).await?;
        assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(reply.body.contains("Registering is paused"));
        assert!(reply.body.contains(r#"<a href="mailto:"#), "{}", reply.body);

        let sent = site.sent_tokens().await.len();
        site.post("/login?lang=en", None, "email=ann%40example.fi")
            .await?;
        assert_eq!(site.sent_tokens().await.len(), sent + 1);

        // The admin's told, once.
        site.post("/register?lang=en", None, form).await?;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let messages = site.outbox.messages().await;
        let notes = messages
            .iter()
            .filter(|(_, raw)| raw.contains("registration emails paused"));
        assert_eq!(notes.count(), 1);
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
        let reply = site.get("/?lang=en", None).await?;
        assert!(reply.body.contains(r#"<li><a href="/courses/slow-set?lang=en">Slow Set</a><span class="lesson-meta"> · 3 classes</span></li>"#));
        assert!(reply.body.contains(r#"<p class="private-class">There is also the option of a <a href="/about?lang=en#private-classes">private online class</a> by video call.</p>"#), "{}", reply.body);
        assert_eq!(reply.status, StatusCode::OK);
        // The courses' list doesn't ask them to log in; a course's page does.
        let login = r#"<a href="/login?lang=en">Log in</a> or <a href="/register?lang=en">register</a> to start the classes."#;
        assert!(!reply.body.contains(login), "{}", reply.body);
        let reply = site.get("/courses/slow-set?lang=en", None).await?;
        assert_eq!(reply.status, StatusCode::OK);
        assert!(reply.body.contains(login), "{}", reply.body);
        // Locked, until they log in
        assert!(reply.body.contains(&format!(
            r#"<ol class="lessons by-movement"><li class="locked"><span class="movement-numbers">1</span><span class="lesson-entry"><span class="lesson-status locked" role="img" aria-label="Locked" title="Locked">{ICON_LOCKED}</span>Preparation<span class="lesson-meta lesson-free"> · Free</span></span></li><li class="locked"><span class="movement-numbers">2</span>"#
        )));
        assert!(
            !reply
                .body
                .contains(r#"href="/courses/slow-set/preparation"#)
        );

        // The Fast Set opens after the Slow Set, not by logging in.
        let opens = r#"Opens when <a href="/courses/slow-set?lang=en">Slow Set</a> is finished."#;
        let reply = site.get("/?lang=en", None).await?;
        assert!(
            reply.body.contains(&format!(
                r#"Fast Set</a><span class="lesson-meta"> · {opens}</span>"#
            )),
            "{}",
            reply.body
        );
        let reply = site.get("/courses/fast-set?lang=en", None).await?;
        assert!(
            reply.body.contains(&format!("<p>{opens}</p>")),
            "{}",
            reply.body
        );
        assert!(!reply.body.contains(login), "{}", reply.body);

        for uri in ["/courses/slow-set/preparation?lang=en", "/account?lang=en"] {
            let reply = site.get(uri, None).await?;
            assert_eq!(reply.status, StatusCode::SEE_OTHER, "{uri}");
            assert_eq!(reply.location(), "/login?lang=en", "{uri}");
        }
        let reply = site
            .post("/courses/slow-set/preparation/complete?lang=en", None, "")
            .await?;
        assert_eq!(reply.location(), "/login?lang=en");
        let reply = site.get("/courses/missing?lang=fi", None).await?;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        Ok(())
    }

    #[tokio::test]
    async fn free_lessons_are_open_and_paid_ones_wait_for_the_course() -> TestResult {
        let site = site(false).await?;
        let session = site.register("ann@example.fi").await?;
        let reply = site
            .get("/courses/slow-set?lang=en", Some(&session))
            .await?;
        assert!(
            reply
                .body
                .contains(r#"<a href="/courses/slow-set/preparation?lang=en">Preparation</a>"#)
        );
        // Free, but in order: Opening waits for Preparation to be passed.
        assert!(
            !reply
                .body
                .contains(r#"<a href="/courses/slow-set/opening?lang=en">"#)
        );
        let reply = site
            .get("/courses/slow-set/opening?lang=en", Some(&session))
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
            .complete(ann.id, "slow-set/preparation", Timestamp::now())
            .await?;
        let reply = site
            .get("/courses/slow-set?lang=en", Some(&session))
            .await?;
        assert!(
            reply
                .body
                .contains(r#"<a href="/courses/slow-set/opening?lang=en">Opening</a>"#)
        );
        assert!(reply.body.contains(
            &format!(r#"<li class="locked"><span class="movement-numbers">5</span><span class="lesson-entry"><span class="lesson-status locked" role="img" aria-label="Locked" title="Locked">{ICON_LOCKED}</span>Single Whip</span></li>"#)
        ));

        let reply = site
            .get("/courses/slow-set/opening?lang=en", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::OK);
        assert!(reply.body.contains(
            r#"<p class="lesson-meta lesson-place"><a href="/courses/slow-set?lang=en">Slow Set</a><span class="lesson-place-details"> · Movements 2–3</span><span class="lesson-free"> · Free</span></p><p class="lesson-after">← After: <a href="/courses/slow-set/preparation?lang=en#movement-1" rel="prev">Preparation</a></p><div class="lesson-intro"><p>Raise the arms.</p></div><div class="lesson-name numbered"><span class="movement-number">2</span><div><h2>Opening</h2></div></div><div class="lesson-text">
<figure class="lesson-video">"#
        ), "{}", reply.body);
        assert!(reply.body.contains(r#"<form class="quiz""#));
        // Quizzes aren't made yet, so outside development there is no way to pass it.
        assert!(!reply.body.contains("Mark as practiced"));
        // Single Whip waits for this one to be passed, so it isn't linked.
        assert!(!reply.body.contains(r#"rel="next""#));
        assert!(
            reply
                .body
                .contains(r#"<a href="/courses/slow-set/opening?lang=fi" lang="fi">"#)
        );

        let reply = site
            .get("/courses/slow-set/single-whip?lang=en", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
        assert!(reply.body.contains(r#"This class is part of the <a href="/courses/slow-set?lang=en#buy">Slow Set</a> course."#), "{}", reply.body);
        assert!(!reply.body.contains("Hook the hand"));
        // The practices are open without a course.
        let reply = site
            .get("/practices/silk-reeling?lang=en", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::OK);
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
        site.members.accounts.give_courses(user.id).await?;

        // The form's intro is still to be read: neither its page nor the
        // list of courses links past it to the first lesson.
        for uri in ["/courses/slow-set?lang=en", "/?lang=en"] {
            let reply = site.get(uri, Some(&session)).await?;
            assert!(!reply.body.contains("set-next"), "{uri}: {}", reply.body);
        }
        // Visitors have nothing to take next.
        let reply = site.get("/courses/slow-set?lang=en", None).await?;
        assert!(!reply.body.contains("set-next"));

        let reply = site
            .get("/courses/slow-set/single-whip?lang=en", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
        assert!(
            reply
                .body
                .contains("opens when you have passed the one before it")
        );
        // It points to where to go on from.
        assert!(reply.body.contains(
            r#"<p>Continue from <a href="/courses/slow-set/preparation?lang=en">Preparation</a>.</p>"#
        ));

        let reply = site
            .get("/courses/slow-set/preparation?lang=fi", Some(&session))
            .await?;
        assert!(reply.body.contains("<h3>Jalat</h3>"));
        // What the blog has on the movement, searched by its English name
        // The blog's name kept on one line with "-blogista"
        assert!(reply.body.contains(concat!(r#"<p class="blog-link">Lue lisää liikkeestä <a href="https://www.taichiwayfarer.com/search?q=Preparation">Valmistautuminen</a> Tai Chi Wayfarer"#, "\u{a0}-\u{2060}", "blogista (englanniksi).</p>")), "{}", reply.body);
        // The name in Chinese characters and pinyin, by the title, which is
        // numbered as in the form's list
        assert!(reply.body.contains(r#"<div class="lesson-name numbered"><span class="movement-number">1</span><div><h2>Valmistautuminen</h2><p class="lesson-pinyin" lang="zh-Latn-pinyin">Yùbèi shì</p><p class="lesson-chinese" lang="zh">预备式</p></div></div>"#), "{}", reply.body);
        // Passed by practice, it is passed once opened: no button, and the
        // way on at once.
        assert!(!reply.body.contains("/complete"), "{}", reply.body);
        assert!(
            reply
                .body
                .contains(r#"<a href="/courses/slow-set/opening?lang=fi" rel="next">"#),
            "{}",
            reply.body
        );
        assert_eq!(site.members.accounts.completed(user.id).await?.len(), 1);
        let reply = site
            .get("/courses/slow-set/preparation?lang=en", Some(&session))
            .await?;
        assert!(!reply.body.contains("You have passed this class."));
        assert!(
            reply
                .body
                .contains(r#"<a href="/courses/slow-set/opening?lang=en" rel="next">"#)
        );

        // A quiz lesson can't be marked practiced outside development.
        let reply = site
            .post(
                "/courses/slow-set/opening/complete?lang=en",
                Some(&session),
                "",
            )
            .await?;
        assert_eq!(reply.location(), "/courses/slow-set/opening?lang=en");
        assert_eq!(site.members.accounts.completed(user.id).await?.len(), 1);

        site.members
            .accounts
            .complete(user.id, "slow-set/opening", Timestamp::now() - days(1))
            .await?;
        let reply = site
            .get("/courses/slow-set/single-whip?lang=en", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::OK);
        assert!(reply.body.contains("Hook the hand"));
        let reply = site
            .get("/courses/slow-set?lang=en", Some(&session))
            .await?;
        assert!(reply.body.contains(&format!(r#"<li class="done"><span class="movement-numbers">1</span><span class="lesson-entry"><span class="lesson-status done" role="img" aria-label="Passed" title="Passed">{ICON_DONE}</span><a href="/courses/slow-set/preparation?lang=en">Preparation</a><span class="lesson-meta lesson-free"> · Free</span></span></li>"#)));
        Ok(())
    }

    #[tokio::test]
    async fn developers_can_skip_the_video() -> TestResult {
        let outbox = AsyncStubTransport::new_ok();
        let mut members =
            Arc::try_unwrap(members(false, &outbox, None).await?).map_err(|_| "shared")?;
        members.course = Course::load(Path::new("tests/places"))?;
        members.developers = read_addresses("ann@example.fi\n")?;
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
        let lesson = "/courses/form/a?lang=en";
        let skip = "/courses/form/a/dev?lang=en";
        let button = "Development: skip the video";

        // Only a developer has the button, and only theirs is heard.
        let reply = site.get(lesson, Some(&student)).await?;
        assert!(!reply.body.contains(button), "{}", reply.body);
        let reply = site.post(skip, Some(&student), "action=skip-video").await?;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        let reply = site.get(lesson, Some(&developer)).await?;
        assert!(reply.body.contains(button), "{}", reply.body);
        assert!(reply.body.contains("watched.js"), "{}", reply.body);

        // Skipping it counts as watching it: opening the lesson, passed by
        // practice, now passes it, and the button is gone.
        let reply = site
            .post(skip, Some(&developer), "action=skip-video")
            .await?;
        assert_eq!(reply.location(), lesson);
        let reply = site.get(lesson, Some(&developer)).await?;
        assert!(!reply.body.contains("watched.js"), "{}", reply.body);
        assert!(!reply.body.contains(button), "{}", reply.body);
        let user = site
            .members
            .accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        assert_eq!(site.members.accounts.completed(user.id).await?.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn the_questions_wait_for_the_video() -> TestResult {
        // A lesson passed by practice isn't passed by opening it before its
        // video is watched: a note says so, and a script reports the video
        // watched. Without scripts, a button says it is.
        let (site, session) = places_site().await?;
        let user = site
            .members
            .accounts
            .session_user(&session, Timestamp::now())
            .await?
            .ok_or("no user")?;
        let lesson = "/courses/form/a?lang=en";
        let reply = site.get(lesson, Some(&session)).await?;
        let body = &reply.body;
        assert!(
            body.contains("The class is passed once you've watched the video to the end."),
            "{body}"
        );
        assert!(body.contains("watched.js"), "{body}");
        // The video can be repeated and slowed down; a script sees to it
        assert_eq!(body.matches("video-tools.js").count(), 1, "{body}");
        assert!(
            body.contains(r#"data-video="/courses/form/a/videos/video.mp4" data-post="/courses/form/a/watched?lang=en" data-opened="The class is passed.""#),
            "{body}"
        );
        assert!(body.contains(r#"<noscript><form class="email-form" method="post" action="/courses/form/a/complete?lang=en"><button type="submit">I've watched the video</button></form></noscript>"#), "{body}");
        assert!(site.members.accounts.completed(user.id).await?.is_empty());

        // Reporting it needs a login, and a lesson that is open.
        let watched = "/courses/form/a/watched?lang=en";
        assert_eq!(
            site.post(watched, None, "").await?.status,
            StatusCode::UNAUTHORIZED
        );
        let locked = site
            .post("/courses/form/r/watched?lang=en", Some(&session), "")
            .await?;
        assert_eq!(locked.status, StatusCode::FORBIDDEN);
        let reply = site.post(watched, Some(&session), "").await?;
        assert_eq!(reply.status, StatusCode::NO_CONTENT);
        // Then opening it passes it, the note gone.
        let reply = site.get(lesson, Some(&session)).await?;
        assert!(!reply.body.contains("watched.js"), "{}", reply.body);
        assert_eq!(site.members.accounts.completed(user.id).await?.len(), 1);
        let data = site
            .members
            .accounts
            .personal_data(user.id)
            .await?
            .ok_or("no data")?;
        assert_eq!(data["videos_watched"][0]["lesson"], "form/a");

        let site = site_with(false, AsyncStubTransport::new_ok(), None).await?;
        let session = site.register("ann@example.fi").await?;
        let quiz = r#"<form class="quiz" id="quiz""#;
        // A quiz lesson's questions wait for its video: without scripts,
        // they are there all the same. A lesson without a video of its own
        // is passed by opening it, as before.
        site.get("/courses/slow-set/preparation?lang=en", Some(&session))
            .await?;
        let opening = "/courses/slow-set/opening?lang=en";
        let reply = site.get(opening, Some(&session)).await?;
        assert!(
            reply
                .body
                .contains("The questions appear here once you've watched the video to the end."),
            "{}",
            reply.body
        );
        assert!(
            reply.body.contains(&format!("<noscript>{quiz}")),
            "{}",
            reply.body
        );
        site.post(
            "/courses/slow-set/opening/watched?lang=en",
            Some(&session),
            "",
        )
        .await?;
        let reply = site.get(opening, Some(&session)).await?;
        assert!(reply.body.contains(quiz), "{}", reply.body);
        assert!(!reply.body.contains("<noscript>"), "{}", reply.body);
        assert!(!reply.body.contains("watched.js"), "{}", reply.body);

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
            .complete(user.id, "slow-set/preparation", Timestamp::now())
            .await?;
        // Its video watched, see `the_questions_wait_for_the_video`.
        site.members
            .accounts
            .watch(user.id, "slow-set/opening", Timestamp::now())
            .await?;

        // A quiz lesson asks its questions, its answer among other lessons.
        let reply = site
            .get("/courses/slow-set/opening?lang=en", Some(&session))
            .await?;
        assert!(reply.body.contains(r#"<form class="quiz" id="quiz" method="post" action="/courses/slow-set/opening/answer?lang=en" tabindex="-1"><fieldset><legend>What's the name of the next movement?</legend>"#), "{}", reply.body);
        assert!(reply.body.contains(
            r#"<input type="radio" name="q0" value="single-whip" required> Single Whip</label>"#
        ));
        assert!(
            reply
                .body
                .contains(r#"value="preparation" required> Preparation</label>"#)
        );
        assert!(!reply.body.contains("Not quite"));
        assert!(!reply.body.contains("quiz.js"));
        // The blog's posts on the movement come just before the questions.
        let quiz = reply.body.find(r#"<form class="quiz""#).ok_or("no quiz")?;
        let blog = reply
            .body
            .find(r#"<p class="blog-link">"#)
            .ok_or("no blog link")?;
        assert!(blog < quiz, "{}", reply.body);
        // A wrong answer leads back to the quiz, the lesson not passed.
        let reply = site
            .post(
                "/courses/slow-set/opening/answer?lang=en",
                Some(&session),
                "q0=preparation&q1=To+shoulder+height",
            )
            .await?;
        // The question answered right is kept, chosen again in the form.
        assert_eq!(
            reply.location(),
            "/courses/slow-set/opening?lang=en&quiz=wrong&q1=To%20shoulder%20height&wrong=q0#quiz"
        );
        let reply = site
            .get(
                "/courses/slow-set/opening?lang=fi&quiz=wrong&q1=To%20shoulder%20height&wrong=q0",
                Some(&session),
            )
            .await?;
        // The question answered wrong is marked, the other not.
        assert!(reply.body.contains(r#"<fieldset class="wrong"><legend>Mikä on seuraavan liikkeen nimi?</legend><p class="error">Tämä ei ole vielä oikein.</p>"#), "{}", reply.body);
        assert_eq!(reply.body.matches(r#"class="wrong""#).count(), 1);
        // Changing that answer takes the mark away at once.
        assert!(reply.body.contains("/static/quiz."));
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
                "/courses/slow-set/opening/answer?lang=en",
                Some(&session),
                "",
            )
            .await?;
        assert_eq!(
            reply.location(),
            "/courses/slow-set/opening?lang=en&quiz=wrong&wrong=q0&wrong=q1#quiz"
        );
        assert_eq!(site.members.accounts.completed(user.id).await?.len(), 1);

        // The right answer passes it, and the lesson says so, linking on.
        let reply = site
            .post(
                "/courses/slow-set/opening/answer?lang=en",
                Some(&session),
                "q0=single-whip&q1=To+shoulder+height",
            )
            .await?;
        assert_eq!(
            reply.location(),
            "/courses/slow-set/opening?lang=en&quiz=right#passed"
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
                .complete(user.id, lesson, Timestamp::now() - days(1))
                .await?;
        }
        let reply = site
            .get(
                "/courses/slow-set/opening?lang=en&quiz=right",
                Some(&session),
            )
            .await?;
        assert!(reply.body.contains(&format!(r#"<p class="lesson-passed" id="passed" tabindex="-1"><span class="lesson-status done">{ICON_DONE}</span>Right! You have passed this class.</p>"#)));
        assert!(reply.body.contains(
            r#"Next: <a href="/courses/slow-set/single-whip?lang=en" rel="next">Single Whip</a> →"#
        ));
        // Later visits leave "Right!" out.
        let reply = site
            .get("/courses/slow-set/opening?lang=en", Some(&session))
            .await?;
        assert!(reply.body.contains(&format!(r#"<p class="lesson-passed" id="passed" tabindex="-1"><span class="lesson-status done">{ICON_DONE}</span>You have passed this class.</p>"#)));
        assert!(!reply.body.contains(r#"class="quiz""#));
        // Answering again changes nothing.
        let reply = site
            .post(
                "/courses/slow-set/opening/answer?lang=en",
                Some(&session),
                "q0=preparation",
            )
            .await?;
        assert_eq!(reply.location(), "/courses/slow-set/opening?lang=en");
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
        site.members.accounts.give_courses(user.id).await?;
        site.members
            .accounts
            .complete(user.id, "slow-set/preparation", Timestamp::now())
            .await?;

        // Opening pauses: passed today, it says so and links on all the same.
        let reply = site
            .post(
                "/courses/slow-set/opening/answer?lang=en",
                Some(&session),
                "q0=single-whip&q1=To+shoulder+height",
            )
            .await?;
        assert_eq!(
            reply.location(),
            "/courses/slow-set/opening?lang=en&quiz=right#passed"
        );
        let reply = site
            .get("/courses/slow-set/opening?lang=en", Some(&session))
            .await?;
        let body = untimed(&reply.body);
        assert!(body.contains(&format!(r#"<p class="lesson-pause"><span class="lesson-status tomorrow">{ICON_TOMORROW}</span><span>That's all for now. Practice these movements; the next class opens <time>tomorrow</time>.<script"#)), "{body}");
        // The page shows the time it opens in the reader's own time.
        let next = accounts::timestamp(next_day(Timestamp::now()));
        assert!(reply.body.contains(&format!(r#"<time class="opens" datetime="{next}" data-today="today at {{time}}" data-tomorrow="tomorrow at {{time}}">tomorrow</time>"#)), "{}", reply.body);
        // The next lesson is linked, to see what comes, with when it opens.
        assert!(body.contains(r#"<p class="lesson-nav lesson-next waiting">Next: <a href="/courses/slow-set/single-whip?lang=en">Single Whip</a><span class="lesson-meta tomorrow"> · Opens <time>tomorrow</time></span></p>"#), "{body}");
        assert!(!reply.body.contains(r#"rel="next""#));
        // Left open, the page reloads itself the next day.
        assert!(reply.body.contains("/static/next-day.js"));

        // The next lesson waits, its quiz too.
        let reply = site
            .get("/courses/slow-set/single-whip?lang=fi", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
        assert!(
            untimed(&reply.body)
                .contains("</span><span>Tämä oppitunti avautuu <time>huomenna</time>.")
        );
        // Above the lesson's name
        assert!(reply.body.contains(r#"<p class="lesson-after">← Edeltävä liike: <a href="/courses/slow-set/opening?lang=fi" rel="prev">Avaus</a></p><div class="lesson-name numbered">"#));
        assert!(!reply.body.contains("Hook the hand"));
        assert!(reply.body.contains("/static/next-day.js"));
        let reply = site
            .post(
                "/courses/slow-set/single-whip/answer?lang=en",
                Some(&session),
                "q0=preparation&q1=P%C3%A9ng&q1=L%C7%9A&q1=P%C3%A9ng",
            )
            .await?;
        assert_eq!(reply.location(), "/courses/slow-set/single-whip?lang=en");
        assert_eq!(site.members.accounts.completed(user.id).await?.len(), 2);
        let reply = site
            .get("/courses/slow-set?lang=en", Some(&session))
            .await?;
        let body = untimed(&reply.body);
        assert!(body.contains(&format!(r#"<span class="lesson-status tomorrow" role="img" aria-label="Opens tomorrow" title="Opens tomorrow">{ICON_TOMORROW}</span>Single Whip<span class="lesson-meta tomorrow"> · Opens <time>tomorrow</time></span>"#)), "{body}");
        assert!(body.contains("/static/next-day.js"));
        // Above the list and in the list of courses, what comes next.
        let waiting = r#"Next: <a href="/courses/slow-set/single-whip?lang=en">Single Whip</a><span class="lesson-meta tomorrow"> · Opens <time>tomorrow</time></span>"#;
        assert!(body.contains(&format!(
            r#"<p class="lesson-nav lesson-next set-next">{waiting}</p>"#
        )));
        let reply = site.get("/?lang=en", Some(&session)).await?;
        let body = untimed(&reply.body);
        assert!(
            body.contains(&format!(
                r#"<p class="lesson-nav lesson-next set-next">{waiting}</p>"#
            )),
            "{body}"
        );
        // There too, the time is shown in the reader's own time.
        assert!(body.contains("/static/next-day.js"));
        // A page with nothing waiting for tomorrow doesn't reload.
        let reply = site
            .get("/courses/slow-set/preparation?lang=en", Some(&session))
            .await?;
        assert!(!reply.body.contains("next-day.js"));
        Ok(())
    }

    /// `body` with the times of `with_when` as plain `<time>`, as they
    /// change with the day the test runs.
    fn untimed(body: &str) -> String {
        let mut out = String::new();
        let mut rest = body;
        while let Some(start) = rest.find(r#"<time class="opens""#) {
            out.push_str(&rest[..start]);
            let tag = &rest[start..];
            let end = tag.find('>').map_or(tag.len(), |end| end + 1);
            out.push_str("<time>");
            rest = &tag[end..];
        }
        out.push_str(rest);
        out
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
        site.members.accounts.give_courses(user.id).await?;
        for lesson in ["slow-set/preparation", "slow-set/opening"] {
            site.members
                .accounts
                .complete(user.id, lesson, Timestamp::now() - days(1))
                .await?;
        }

        // A list for each place, each thing in it once.
        let reply = site
            .get("/courses/slow-set/single-whip?lang=fi", Some(&session))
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
                "/courses/slow-set/single-whip/answer?lang=en",
                Some(&session),
                order,
            )
        };
        // The question answered right is kept for the form, and so is the
        // order, wrong as it is, to change only what is out of place.
        let wrong = answer("q0=preparation&q1=P%C3%A9ng&q1=P%C3%A9ng&q1=L%C7%9A")
            .await?
            .location()
            .to_string();
        assert_eq!(
            wrong,
            "/courses/slow-set/single-whip?lang=en&quiz=wrong&q0=preparation&q1=P%C3%A9ng&q1=P%C3%A9ng&q1=L%C7%9A&wrong=q1#quiz"
        );
        let reply = site.get(&wrong, Some(&session)).await?;
        assert_eq!(
            reply.body.matches(" selected>").count(),
            3,
            "{}",
            reply.body
        );
        assert_eq!(reply.body.matches(r#"class="wrong""#).count(), 1);
        assert_eq!(
            answer("q0=preparation&q1=P%C3%A9ng&q1=L%C7%9A")
                .await?
                .location(),
            "/courses/slow-set/single-whip?lang=en&quiz=wrong&q0=preparation&q1=P%C3%A9ng&q1=L%C7%9A&wrong=q1#quiz"
        );
        assert_eq!(site.members.accounts.completed(user.id).await?.len(), 2);
        // An order answered right is kept place by place.
        let kept = answer("q0=opening&q1=P%C3%A9ng&q1=L%C7%9A&q1=P%C3%A9ng")
            .await?
            .location()
            .to_string();
        assert_eq!(
            kept,
            "/courses/slow-set/single-whip?lang=en&quiz=wrong&q1=P%C3%A9ng&q1=L%C7%9A&q1=P%C3%A9ng&wrong=q0#quiz"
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
            "/courses/slow-set/single-whip?lang=en&quiz=right#passed"
        );
        assert_eq!(site.members.accounts.completed(user.id).await?.len(), 3);
        Ok(())
    }

    #[tokio::test]
    async fn questions_answered_to_pass_are_never_new() -> TestResult {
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
            .complete(
                user.id,
                "slow-set/preparation",
                Timestamp::now() - SignedDuration::from_hours(1),
            )
            .await?;
        // Opening's questions came just now.
        accounts
            .note_questions(
                &[("slow-set/gone#0", "slow-set/gone")],
                Timestamp::now() - SignedDuration::from_hours(1),
            )
            .await?;
        site.members.note_questions(Timestamp::now()).await?;
        let reply = site
            .post(
                "/courses/slow-set/opening/answer?lang=en",
                Some(&session),
                "q0=single-whip&q1=To+shoulder+height",
            )
            .await?;
        assert_eq!(
            reply.location(),
            "/courses/slow-set/opening?lang=en&quiz=right#passed"
        );
        // Passed a day earlier, as by "pretend it's tomorrow", before the
        // questions came: they were answered all the same.
        accounts.complete_a_day_earlier(user.id).await?;
        assert!(accounts.new_questions(user.id).await?.is_empty());
        let reply = site
            .get("/courses/slow-set/opening?lang=en", Some(&session))
            .await?;
        assert!(!reply.body.contains("New question"), "{}", reply.body);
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
        let earlier = Timestamp::now() - SignedDuration::from_hours(1);
        for lesson in ["slow-set/preparation", "slow-set/opening"] {
            accounts.complete(user.id, lesson, earlier).await?;
        }
        // The site has known other questions; Opening's two come now.
        accounts
            .note_questions(&[("slow-set/gone#0", "slow-set/gone")], earlier)
            .await?;
        site.members.note_questions(Timestamp::now()).await?;

        let note = r#"There are 2 new questions for you. Start from <a href="/courses/slow-set/opening?lang=en#new">Opening</a>."#;
        let reply = site.get("/?lang=en", Some(&session)).await?;
        assert!(reply.body.contains(note), "{}", reply.body);
        let reply = site
            .get("/courses/slow-set?lang=en", Some(&session))
            .await?;
        assert!(reply.body.contains(note));
        assert!(
            reply
                .body
                .contains(r#"<span class="lesson-meta new-questions"> · New questions</span>"#)
        );
        let opening = "/courses/slow-set/opening?lang=en";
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
                "/courses/slow-set/opening/answer?lang=en",
                Some(&session),
                answers,
            )
        };
        let reply = answer("q0=single-whip&q1=Above+the+head").await?;
        assert_eq!(
            reply.location(),
            "/courses/slow-set/opening?lang=en&quiz=wrong&q0=single-whip&wrong=q1#quiz"
        );
        let reply = site.get(reply.location(), Some(&session)).await?;
        assert!(reply.body.contains(r#"<h3 id="new">New question</h3>"#));
        assert!(reply.body.contains("Not quite"));
        // The one answered right is no longer asked, but is among the
        // answers to go over; the one still to answer isn't.
        assert!(
            !reply
                .body
                .contains("<legend>What's the name of the next movement?</legend>")
        );
        assert!(reply.body.contains(r#"<details class="quiz-answers"><summary>Questions and answers</summary><dl><dt>What's the name of the next movement?</dt><dd>Single Whip</dd></dl></details>"#), "{}", reply.body);
        assert!(
            reply
                .body
                .contains("<legend>How high do you raise your hands?</legend>")
        );
        let reply = site
            .get("/courses/slow-set?lang=en", Some(&session))
            .await?;
        assert!(reply.body.contains(
            r#"There's a new question for you in <a href="/courses/slow-set/opening?lang=en#new">Opening</a>."#
        ));

        let reply = answer("q1=To+shoulder+height").await?;
        assert_eq!(
            reply.location(),
            "/courses/slow-set/opening?lang=en&quiz=right#passed"
        );
        let reply = site.get(opening, Some(&session)).await?;
        assert!(!reply.body.contains("New question"));
        let reply = site
            .get("/courses/slow-set?lang=en", Some(&session))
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
            .complete(user.id, "slow-set/preparation", Timestamp::now())
            .await?;

        let reply = site
            .get("/courses/slow-set/opening?lang=en", Some(&session))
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
            .get("/courses/slow-set/opening?lang=fi", Some(&session))
            .await?;
        assert!(
            reply
                .body
                .contains(r#"value="To shoulder height" required> Olkapäiden korkeudelle</label>"#)
        );
        // Every question must be answered right.
        let reply = site
            .post(
                "/courses/slow-set/opening/answer?lang=en",
                Some(&session),
                "q0=single-whip&q1=Above+the+head",
            )
            .await?;
        assert_eq!(
            reply.location(),
            "/courses/slow-set/opening?lang=en&quiz=wrong&q0=single-whip&wrong=q1#quiz"
        );
        assert_eq!(site.members.accounts.completed(user.id).await?.len(), 1);
        Ok(())
    }

    #[test]
    fn current_marks_the_section_of_a_path() {
        assert_eq!(current("/courses", "/courses"), Some("page"));
        assert_eq!(current("/practices", "/practices?lang=en"), Some("page"));
        assert_eq!(
            current("/courses/slow-set/opening", "/courses"),
            Some("true")
        );
        assert_eq!(current("/coursesx", "/courses"), None);
        assert_eq!(current("/account", "/courses"), None);
    }

    #[tokio::test]
    async fn practices_are_in_the_navigation_not_among_the_classes() -> TestResult {
        let site = site(false).await?;
        let session = site.register("ann@example.fi").await?;
        let reply = site.get("/?lang=en", Some(&session)).await?;
        assert!(
            reply.body.contains(
                r#"<a href="/courses/slow-set?lang=en">Slow Set</a><span class="lesson-meta">"#
            ),
            "{}",
            reply.body
        );
        assert!(
            !reply.body.contains(r#"<li><a href="/practices?lang=en">"#),
            "{}",
            reply.body
        );
        // Each page is marked in the navigation, as text rather than a link
        // back to itself.
        let item = |path: &str, title: &str, here: bool| {
            if here {
                format!(r#"<span aria-current="page">{title}</span>"#)
            } else {
                format!(r#"<a href="{path}?lang=fi">{title}</a>"#)
            }
        };
        // The courses are the front page, the introduction at /about.
        for (uri, [account, courses, practices, about]) in [
            ("/account?lang=fi", [true, false, false, false]),
            ("/?lang=fi", [false, true, false, false]),
            ("/practices?lang=fi", [false, false, true, false]),
            ("/about?lang=fi", [false, false, false, true]),
        ] {
            let nav = format!(
                r#"<p class="member-nav"><span class="member-sections">{} · {} · {}</span> <span class="member-account">{}</span></p>"#,
                item("/", "Kurssit", courses),
                item("/practices", "Harjoitukset", practices),
                item("/about", "Tietoa", about),
                item("/account", "Tili", account),
            );
            let reply = site.get(uri, Some(&session)).await?;
            assert!(reply.body.contains(&nav), "{uri}: {}", reply.body);
        }
        // Their headings are only for screen readers: the link says the same.
        for (uri, title) in [
            ("/?lang=en", "Courses"),
            ("/practices?lang=en", "Practices"),
            ("/account?lang=en", "Account"),
            ("/about?lang=en", "About"),
        ] {
            let reply = site.get(uri, Some(&session)).await?;
            assert!(
                reply
                    .body
                    .contains(&format!(r#"<h2 class="visually-hidden">{title}</h2>"#)),
                "{uri}: {}",
                reply.body
            );
        }
        // A class is in Courses.
        let reply = site
            .get("/courses/slow-set/opening?lang=en", Some(&session))
            .await?;
        assert!(
            reply
                .body
                .contains(r#"<a href="/?lang=en" aria-current="true">"#),
            "{}",
            reply.body
        );
        // Visitors who aren't logged in see the way to log in instead.
        let reply = site.get("/?lang=en", None).await?;
        assert!(
            reply
                .body
                .contains(r#"<span class="member-account"><a href="/login?lang=en">Log in</a>"#),
            "{}",
            reply.body
        );
        Ok(())
    }

    #[tokio::test]
    async fn open_lessons_tell_how_to_ask_the_teacher() -> TestResult {
        let site = site(false).await?;
        let session = site.register("ann@example.fi").await?;
        // Not yet open: nothing to ask about.
        let reply = site
            .get("/courses/slow-set/opening?lang=en", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
        assert!(!reply.body.contains("ask-teacher"), "{}", reply.body);
        // The lesson is in the email's subject.
        let reply = site
            .get("/courses/slow-set/preparation?lang=fi", Some(&session))
            .await?;
        assert!(reply.body.contains(r#"<p class="ask-teacher">Jäikö jokin epäselväksi? Kirjoita <a href="mailto:timo@taichichuan.mobi?subject=Kysymys%3A%20Hidas%20sarja%2C%20Valmistautuminen">minulle</a>.</p>"#), "{}", reply.body);
        // Exercises have it too.
        let reply = site
            .get("/practices/silk-reeling?lang=en", Some(&session))
            .await?;
        assert!(reply.body.contains(r#"Write to <a href="mailto:timo@taichichuan.mobi?subject=Question%3A%20Practices%2C%20Silk%20Reeling">me</a>.</p>"#), "{}", reply.body);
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

        // Without a course the practices are open too, but for one
        // waiting for a lesson.
        let reply = site.get("/practices?lang=en", Some(&session)).await?;
        assert!(reply.body.contains(&format!(r#"<ul class="lessons"><li class="open"><span class="lesson-entry"><span class="lesson-status open" role="img" aria-label="Open" title="Open">{ICON_OPEN}</span><a href="/practices/standing?lang=en">Standing</a><span class="lesson-meta lesson-free"> · Free</span></span></li><li class="open"><span class="lesson-entry"><span class="lesson-status open" role="img" aria-label="Open" title="Open">{ICON_OPEN}</span><a href="/practices/silk-reeling?lang=en">Silk Reeling</a></span></li><li class="locked"><span class="lesson-entry"><span class="lesson-status locked" role="img" aria-label="Locked" title="Locked">{ICON_LOCKED}</span>Push Hands</span>"#)), "{}", reply.body);
        let reply = site
            .get("/practices/standing?lang=en", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::OK);
        assert!(!reply.body.contains(r#"<form class="quiz""#));
        assert!(!reply.body.contains("Mark as practiced"));

        let reply = site
            .get("/practices/silk-reeling?lang=en", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::OK);
        // An exercise links to the blog too.
        assert!(reply.body.contains(r#"<p class="blog-link">Read about <a href="https://www.taichiwayfarer.com/search?q=Silk%20Reeling">Silk Reeling</a> in the Tai Chi Wayfarer blog.</p>"#), "{}", reply.body);
        let reply_fi = site
            .get("/practices/silk-reeling?lang=fi", Some(&session))
            .await?;
        assert!(
            reply_fi
                .body
                .contains(r#"<p class="blog-link">Lue lisää harjoituksesta <a href="https://www.taichiwayfarer.com/search?q=Silk%20Reeling">"#)
        );
        // Practices aren't in an order: no way on, though Standing before it
        // is open, only back to their set by the navigation above, which a
        // line under it doesn't repeat.
        assert!(!reply.body.contains("lesson-nav"), "{}", reply.body);
        assert!(
            reply
                .body
                .contains(r#"<a href="/practices?lang=en" aria-current="true">"#),
            "{}",
            reply.body
        );
        assert!(!reply.body.contains("lesson-meta"), "{}", reply.body);
        let reply = site
            .get("/practices/push-hands?lang=en", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
        assert!(reply.body.contains(
            r#"Opens when you have passed <a href="/courses/slow-set/opening?lang=en">Opening</a>."#
        ));

        let reply = site.get("/?lang=en", Some(&session)).await?;
        assert!(
            reply.body.contains(
                "Slow Set</a><span class=\"lesson-meta\"> · 0 of 3 classes passed</span>"
            )
        );
        assert!(reply.body.contains(r#"Fast Set</a><span class="lesson-meta"> · Opens when <a href="/courses/slow-set?lang=en">Slow Set</a> is finished.</span>"#));
        let reply = site
            .get("/courses/fast-set?lang=fi", Some(&session))
            .await?;
        assert!(reply.body.contains(
            r#"Avautuu, kun <a href="/courses/slow-set?lang=fi">Hidas sarja</a> on suoritettu."#
        ));
        assert!(
            reply
                .body
                .contains(&format!(r#"<li class="locked"><span class="movement-numbers">1</span><span class="lesson-entry"><span class="lesson-status locked" role="img" aria-label="Lukittu" title="Lukittu">{ICON_LOCKED}</span>Nopea avaus</span></li>"#))
        );
        let reply = site
            .get("/courses/fast-set/fast-opening?lang=en", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
        assert!(!reply.body.contains("Practice fast-opening"));

        for key in ["slow-set/preparation", "slow-set/opening"] {
            site.members
                .accounts
                .complete(user.id, key, Timestamp::now())
                .await?;
        }
        let reply = site
            .get("/practices/push-hands?lang=en", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::OK);
        // single-whip is passed by a quiz, so it is marked here directly.
        site.members
            .accounts
            .complete(user.id, "slow-set/single-whip", Timestamp::now())
            .await?;
        let reply = site.get("/?lang=en", Some(&session)).await?;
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
        accounts.give_courses(user.id).await?;
        for lesson in ["preparation", "opening", "single-whip"] {
            let day_before = Timestamp::now() - days(1);
            accounts
                .complete(user.id, &format!("slow-set/{lesson}"), day_before)
                .await?;
        }
        // The last lesson of a passed set shows the set's own text for it,
        // and links to the set it opened.
        let reply = site
            .get("/courses/slow-set/single-whip?lang=en", Some(&session))
            .await?;
        assert!(
            reply.body.contains(r#"<div class="set-passed"><div class="lesson-text"><p>Well done: now <a href="/courses/slow-set/preparation?lang=en#movement-1">practice it</a> every day.</p>"#),
            "{}",
            reply.body
        );
        assert!(
            reply
                .body
                .contains(r#"src="/courses/slow-set/videos/whole.mp4?lang=en""#)
        );
        assert!(
            reply
                .body
                .contains(r#"Next: <a href="/courses/fast-set?lang=en">Fast Set</a> →"#)
        );
        // Its videos are for those who have passed the set only.
        let video = "/courses/slow-set/videos/whole.mp4?lang=en";
        let reply = site.get(video, Some(&session)).await?;
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.body, "not a real video: whole\n");
        let other = site.register("bob@example.fi").await?;
        let reply = site.get(video, Some(&other)).await?;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        let reply = site
            .get("/courses/slow-set/videos/intro.mp4?lang=en", Some(&other))
            .await?;
        assert_eq!(reply.status, StatusCode::OK);
        let reply = site
            .get("/courses/slow-set?lang=en", Some(&session))
            .await?;
        assert!(reply.body.contains("You've passed the whole set."));
        // Its earlier lessons don't.
        let reply = site
            .get("/courses/slow-set/opening?lang=en", Some(&session))
            .await?;
        assert!(!reply.body.contains("set-passed"));

        // Passing the last lesson of a set leads back to it, which says so.
        let reply = site
            .get("/courses/fast-set?lang=en", Some(&session))
            .await?;
        assert!(!reply.body.contains("passed the whole set"));
        let reply = site
            .post(
                "/courses/fast-set/fast-opening/complete?lang=en",
                Some(&session),
                "",
            )
            .await?;
        assert_eq!(
            reply.location(),
            "/courses/fast-set/fast-opening?lang=en#passed"
        );
        let reply = site
            .get("/courses/fast-set/fast-opening?lang=en", Some(&session))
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
    async fn development_lets_any_lesson_be_marked_and_every_course_owned() -> TestResult {
        let site = site(true).await?;
        let session = site.register("ann@example.fi").await?;
        // A lesson passed by practicing is passed once opened, as for
        // members, with no button to mark it.
        let reply = site
            .get("/courses/slow-set/preparation?lang=en", Some(&session))
            .await?;
        assert!(!reply.body.contains("mark practiced today"));
        assert!(reply.body.contains(r#"rel="next""#), "{}", reply.body);
        // A quiz, in development, can be marked too.
        let reply = site
            .get("/courses/slow-set/opening?lang=en", Some(&session))
            .await?;
        assert!(reply.body.contains("Development: mark practiced today"));
        assert!(!reply.body.contains("Mark as practiced"));
        let reply = site
            .post(
                "/courses/slow-set/opening/complete?lang=en",
                Some(&session),
                "",
            )
            .await?;
        assert_eq!(reply.location(), "/courses/slow-set/single-whip?lang=en");
        let reply = site
            .get("/courses/slow-set/opening?lang=en", Some(&session))
            .await?;
        assert!(!reply.body.contains("mark practiced today"));

        // Developers own every course without buying it. (Past the pause
        // after the opening.)
        site.post(
            "/courses/slow-set/opening/dev?lang=en",
            Some(&session),
            "action=next-day",
        )
        .await?;
        let reply = site.get("/account?lang=en", Some(&session)).await?;
        assert!(reply.body.contains("No courses yet"));
        assert_eq!(
            site.get("/courses/slow-set/single-whip?lang=en", Some(&session))
                .await?
                .status,
            StatusCode::OK
        );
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
                "/courses/slow-set/preparation/complete?lang=en",
                Some(session),
                "",
            )
            .await?;
        }

        // Only the developer sees the tools, and only theirs answer.
        let opening = "/courses/slow-set/opening?lang=en";
        let reply = site.get(opening, Some(&developer)).await?;
        assert!(reply.body.contains("Development: mark practiced today"));
        assert!(reply.body.contains("Development: start the set here"));
        let reply = site.get(opening, Some(&student)).await?;
        assert!(!reply.body.contains("Development:"), "{}", reply.body);
        let reply = site
            .get("/courses/slow-set?lang=en", Some(&developer))
            .await?;
        // How many questions each quiz has, to see where they're missing.
        assert!(
            reply
                .body
                .contains("<span class=\"lesson-meta\"> · 2 questions</span>"),
            "{}",
            reply.body
        );
        assert!(
            reply
                .body
                .contains("Preparation</a><span class=\"lesson-meta lesson-free\"> · Free</span><span class=\"lesson-meta no-questions\"> · No questions</span>"),
            "{}",
            reply.body
        );
        // And in all, above the lessons.
        assert!(
            reply.body.contains(
                "<p class=\"question-totals\">Development: 4 questions in 2 classes; \
                 <span class=\"no-questions\">1 class without questions</span></p>"
            ),
            "{}",
            reply.body
        );
        let reply = site
            .get("/courses/slow-set?lang=en", Some(&student))
            .await?;
        assert!(!reply.body.contains("Development:"));
        assert!(!reply.body.contains("questions"));

        let tools = [(
            "/courses/slow-set/single-whip/dev?lang=en",
            "action=start-here",
        )];
        for (path, form) in tools {
            for session in [Some(student.as_str()), None] {
                let reply = site.post(path, session, form).await?;
                assert_eq!(reply.status, StatusCode::NOT_FOUND, "{path}");
            }
        }
        // A quiz isn't passed by marking it, for others.
        let complete = "/courses/slow-set/opening/complete?lang=en";
        let reply = site.post(complete, Some(&student), "").await?;
        assert_eq!(reply.location(), opening);
        let reply = site.get(opening, Some(&student)).await?;
        assert!(!reply.body.contains("lesson-passed"));

        let reply = site.post(complete, Some(&developer), "").await?;
        assert_eq!(reply.location(), "/courses/slow-set/single-whip?lang=en");
        for (path, form) in tools {
            let reply = site.post(path, Some(&developer), form).await?;
            assert_eq!(reply.status, StatusCode::SEE_OTHER, "{path}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn development_changes_progress_and_pauses() -> TestResult {
        let site = site(true).await?;
        let session = site.register("ann@example.fi").await?;
        let user = site
            .members
            .accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        let status = |uri: &'static str| {
            let site = &site;
            let session = &session;
            async move {
                Ok::<_, Box<dyn std::error::Error>>(site.get(uri, Some(session)).await?.status)
            }
        };
        let whip = "/courses/slow-set/single-whip?lang=en";
        let dev = |lesson: &str, action: &str| {
            let (site, session) = (&site, &session);
            let uri = format!("/courses/slow-set/{lesson}/dev?lang=en");
            let form = format!("action={action}");
            async move { site.post(&uri, Some(session), &form).await }
        };
        assert_eq!(status(whip).await?, StatusCode::FORBIDDEN);
        let reply = site
            .get("/courses/slow-set?lang=en", Some(&session))
            .await?;
        assert!(
            reply
                .body
                .contains(r#"<a href="/courses/slow-set/single-whip?lang=en">"#),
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

        // A lesson before it passed today, with a pause after it, doesn't
        // hold it back: it counts as passed yesterday.
        dev("opening", DEV_START_HERE).await?;
        site.members
            .accounts
            .complete(user.id, "slow-set/opening", Timestamp::now())
            .await?;
        assert_eq!(status(whip).await?, StatusCode::FORBIDDEN);
        dev("single-whip", DEV_START_HERE).await?;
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
    async fn other_devices_are_counted_and_logged_out() -> TestResult {
        let site = site(false).await?;
        let session = site.register("ann@example.fi").await?;
        let reply = site.get("/account?lang=en", Some(&session)).await?;
        assert!(!reply.body.contains("other-devices"), "{}", reply.body);
        assert!(!reply.body.contains("/logout/others"));

        let accounts = &site.members.accounts;
        let user = accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        let phone_since = "2026-12-03T09:00:00Z".parse()?;
        let phone = accounts.new_session(user.id, phone_since).await?;
        let reply = site.get("/account?lang=en", Some(&session)).await?;
        assert!(
            reply
                .body
                .contains("You're also logged in on another device or browser, since 2026-12-03."),
            "{}",
            reply.body
        );
        assert!(reply.body.contains(r#"action="/logout/others?lang=en""#));

        let laptop = accounts.new_session(user.id, Timestamp::now()).await?;
        let reply = site.get("/account?lang=fi", Some(&session)).await?;
        assert!(
            reply.body.contains(
                "Olet kirjautuneena myös 2 muulla laitteella tai selaimella, ensimmäisellä 3.12.2026 alkaen."
            ),
            "{}",
            reply.body
        );

        // Someone else's account isn't counted, nor touched.
        let ben = site.register("ben@example.fi").await?;

        let reply = site
            .post("/logout/others?lang=en", Some(&session), "")
            .await?;
        assert_eq!(reply.status, StatusCode::SEE_OTHER);
        assert_eq!(reply.location(), "/account?lang=en");
        for other in [&phone, &laptop] {
            assert!(
                accounts
                    .session_user(other, Timestamp::now())
                    .await?
                    .is_none()
            );
        }
        assert!(
            accounts
                .session_user(&session, Timestamp::now())
                .await?
                .is_some()
        );
        assert!(
            accounts
                .session_user(&ben, Timestamp::now())
                .await?
                .is_some()
        );
        let reply = site.get("/account?lang=en", Some(&session)).await?;
        assert!(!reply.body.contains("other-devices"));

        // Logged out, it only leads to logging in.
        let reply = site.post("/logout/others?lang=en", None, "").await?;
        assert_eq!(reply.location(), "/login?lang=en");
        assert!(
            accounts
                .session_user(&ben, Timestamp::now())
                .await?
                .is_some()
        );
        Ok(())
    }

    #[tokio::test]
    async fn account_page_lists_the_courses_bought_and_refunded() -> TestResult {
        let site = site(false).await?;
        let session = site.register("ann@example.fi").await?;
        let reply = site.get("/account?lang=fi", Some(&session)).await?;
        assert!(reply.body.contains(r#"Ei vielä kursseja: maksuttomat oppitunnit ovat avoinna. <a href="/?lang=fi">Katso kurssit</a>."#), "{}", reply.body);
        // The terms, the privacy notice and who runs the site are its
        // footer, in place of the quote.
        assert!(reply.body.contains(r#"<footer><div class="site-info"><p class="legal-links"><a href="/terms?lang=fi">Käyttöehdot</a> · <a href="/privacy?lang=fi">Tietosuojaseloste</a></p><p class="operator">Taiji-Timo · Y-tunnus 2212553-3</p></div></footer>"#));
        let user = site
            .members
            .accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        let accounts = &site.members.accounts;
        let payment = accounts::Payment {
            session: "cs_1",
            intent: Some("pi_1"),
            amount: 8900,
            currency: "eur",
        };
        let bought = "2026-12-07T12:00:00Z".parse()?;
        accounts
            .record_purchase(user.id, "slow-set", &payment, bought)
            .await?;
        let reply = site.get("/account?lang=fi", Some(&session)).await?;
        assert!(
            reply
                .body
                .contains("<li>Hidas sarja: ostettu 7.12.2026, sinun pysyvästi.</li>"),
            "{}",
            reply.body
        );
        accounts.refund("pi_1", Timestamp::now()).await?;
        let reply = site.get("/account?lang=en", Some(&session)).await?;
        assert!(
            reply
                .body
                .contains("<li>Slow Set: bought on 2026-12-07, refunded.</li>"),
            "{}",
            reply.body
        );
        let whip = "/courses/slow-set/single-whip?lang=en";
        assert_eq!(
            site.get(whip, Some(&session)).await?.status,
            StatusCode::FORBIDDEN
        );
        Ok(())
    }

    #[tokio::test]
    async fn development_waits_out_a_pause() -> TestResult {
        let site = site(true).await?;
        let session = site.register("ann@example.fi").await?;
        let status = |uri: &'static str| {
            let site = &site;
            let session = &session;
            async move {
                Ok::<_, Box<dyn std::error::Error>>(site.get(uri, Some(session)).await?.status)
            }
        };
        let whip = "/courses/slow-set/single-whip?lang=en";
        let next_day = "/courses/slow-set/opening/dev?lang=en";
        site.post(
            "/courses/slow-set/preparation/complete?lang=en",
            Some(&session),
            "",
        )
        .await?;
        // Passing the opening today pauses the set until tomorrow.
        site.post(
            "/courses/slow-set/opening/complete?lang=en",
            Some(&session),
            "",
        )
        .await?;
        assert_eq!(status(whip).await?, StatusCode::FORBIDDEN);
        let reply = site
            .get("/courses/slow-set?lang=en", Some(&session))
            .await?;
        // The tools are on the lessons' pages, not the set's.
        assert!(!reply.body.contains("Development: pretend it's tomorrow"));
        site.post(next_day, Some(&session), "action=next-day")
            .await?;
        assert_eq!(status(whip).await?, StatusCode::OK);

        let production = self::site(false).await?;
        let session = production.register("bob@example.fi").await?;
        let reply = production.get(whip, Some(&session)).await?;
        assert!(!reply.body.contains("Development"));
        let reply = production
            .get("/courses/slow-set?lang=en", Some(&session))
            .await?;
        assert!(
            !reply
                .body
                .contains(r#"href="/courses/slow-set/single-whip"#)
        );
        let reply = production
            .post(
                "/courses/slow-set/preparation/dev?lang=en",
                Some(&session),
                "action=start-here",
            )
            .await?;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        Ok(())
    }

    #[tokio::test]
    async fn videos_are_shown_to_those_who_may_open_the_lesson() -> TestResult {
        let site = site(false).await?;
        let reply = site
            .get("/courses/slow-set/opening/videos/video.mp4?lang=en", None)
            .await?;
        assert_eq!(reply.location(), "/login?lang=en");

        let session = site.register("ann@example.fi").await?;
        // Opening is free, but waits for Preparation, its video too.
        let reply = site
            .get(
                "/courses/slow-set/opening/videos/video.mp4?lang=en",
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
            .complete(ann.id, "slow-set/preparation", Timestamp::now())
            .await?;
        let reply = site
            .get("/courses/slow-set/opening?lang=fi", Some(&session))
            .await?;
        assert!(reply.body.contains(r#"<figure class="lesson-video"><video controls preload="metadata" controlslist="nodownload" src="/courses/slow-set/opening/videos/video.mp4?lang=fi""#));
        assert!(reply.body.contains("<figcaption>Avaus edestä</figcaption>"));
        let reply = site
            .get("/courses/slow-set/preparation?lang=en", Some(&session))
            .await?;
        assert!(!reply.body.contains("<video"));

        let reply = site
            .get(
                "/courses/slow-set/opening/videos/video.mp4?lang=en",
                Some(&session),
            )
            .await?;
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.body, "not a real video: opening\n");
        assert_eq!(reply.headers[header::CONTENT_TYPE], "video/mp4");
        assert_eq!(reply.headers[header::CACHE_CONTROL], "private, no-cache");
        assert_eq!(reply.headers[header::CONTENT_DISPOSITION], "inline");

        let request = Request::builder()
            .uri("/courses/slow-set/opening/videos/video.mp4?lang=en")
            .header(header::COOKIE, format!("{SESSION_COOKIE}={session}"))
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
                "/courses/slow-set/single-whip/videos/video-fi.mp4?lang=en",
                Some(&session),
            )
            .await?;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
        assert_eq!(reply.body, "");
        let reply = site
            .get(
                "/courses/slow-set/preparation/videos/video.mp4?lang=en",
                Some(&session),
            )
            .await?;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        // Only videos a text shows, not the lesson's other files
        for file in ["en.md", "other.mp4", "..%2Fopening%2Fvideo.mp4"] {
            let uri = format!("/courses/slow-set/opening/videos/{file}?lang=en");
            let reply = site.get(&uri, Some(&session)).await?;
            assert_eq!(reply.status, StatusCode::NOT_FOUND, "{file}");
        }
        Ok(())
    }

    /// A form's page doesn't repeat the menu's link to the courses under
    /// its list; nor do the practices, in the menu.
    #[tokio::test]
    async fn form_pages_leave_the_way_back_to_the_menu() -> TestResult {
        let site = site(false).await?;
        let session = site.register("ann@example.fi").await?;
        for language in ["en", "fi"] {
            let uri = format!("/courses/slow-set?lang={language}");
            let reply = site.get(&uri, Some(&session)).await?;
            assert!(
                reply.body.contains(&format!(
                    r#"<a href="/?lang={language}" aria-current="true">"#
                )),
                "{}",
                reply.body
            );
            assert!(
                !reply.body.contains(r#"<p class="lesson-nav"><a"#),
                "{}",
                reply.body
            );
            let uri = format!("/practices?lang={language}");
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
        let reply = site.get("/courses/slow-set?lang=en", None).await?;
        assert!(reply.body.contains(r#"<h2>Slow Set</h2><div class="lesson-text set-intro"><p>The slow set, step by step"#), "{}", reply.body);
        assert!(!reply.body.contains("<video"));
        let reply = site
            .get("/courses/slow-set/videos/intro.mp4?lang=en", None)
            .await?;
        assert_eq!(reply.location(), "/login?lang=en");

        let session = site.register("ann@example.fi").await?;
        let reply = site
            .get("/courses/slow-set?lang=fi", Some(&session))
            .await?;
        assert!(reply.body.contains(r#"<video controls preload="metadata" controlslist="nodownload" src="/courses/slow-set/videos/intro.mp4?lang=fi""#));
        assert!(reply.body.contains("<figcaption>Koko sarja</figcaption>"));
        assert!(!reply.body.contains("<details"));
        assert!(!reply.body.contains("set-next"));
        // Once a lesson of the set is passed, the intro is folded, to open,
        // and the next lesson linked above it.
        site.get("/courses/slow-set/preparation?lang=fi", Some(&session))
            .await?;
        let reply = site
            .get("/courses/slow-set?lang=fi", Some(&session))
            .await?;
        assert!(
            reply.body.contains(r#"<details class="set-intro-toggle"><summary>Johdanto</summary><div class="lesson-text set-intro">"#),
            "{}",
            reply.body
        );
        for uri in ["/courses/slow-set?lang=fi", "/?lang=fi"] {
            let reply = site.get(uri, Some(&session)).await?;
            assert!(reply.body.contains("set-next"), "{uri}: {}", reply.body);
        }
        let reply = site
            .get("/courses/slow-set/videos/intro.mp4?lang=en", Some(&session))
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
            .uri("/courses/slow-set/videos/intro.mp4?lang=en")
            .header(header::COOKIE, format!("{SESSION_COOKIE}={session}"))
            .header(header::IF_MODIFIED_SINCE, modified)
            .body(Body::empty())?;
        let again = site.app.clone().oneshot(request).await?;
        assert_eq!(again.status(), StatusCode::NOT_MODIFIED);
        // Only the videos the intro shows, not the set's other files
        for uri in [
            "/courses/slow-set/videos/en.md?lang=en",
            "/courses/slow-set/videos/lessons.toml?lang=en",
            "/courses/slow-set/videos/other.mp4?lang=en",
            "/practices/videos/intro.mp4?lang=en",
            "/courses/no-such-set/videos/intro.mp4?lang=en",
        ] {
            let reply = site.get(uri, Some(&session)).await?;
            assert_eq!(reply.status, StatusCode::NOT_FOUND, "{uri}");
        }
        let reply = site.get("/practices?lang=en", Some(&session)).await?;
        assert!(!reply.body.contains("set-intro"));
        Ok(())
    }

    #[tokio::test]
    async fn the_course_intro_comes_above_the_sets() -> TestResult {
        let site = site(false).await?;
        let reply = site.get("/?lang=en", None).await?;
        assert!(
            reply.body.contains(
                r#"<h2 class="visually-hidden">Courses</h2><div class="lesson-text course-intro"><p>Welcome to the course."#
            ),
            "{}",
            reply.body
        );
        // Visitors have the courses and practices in the navigation too.
        assert!(reply.body.contains(r#"<p class="member-nav"><span class="member-sections"><span aria-current="page">Courses</span> · <a href="/practices?lang=en">Practices</a> · <a href="/about?lang=en">About</a></span> <span class="member-account"><a href="/login?lang=en">Log in</a> · <a href="/register?lang=en">Register</a></span></p>"#), "{}", reply.body);
        assert!(!reply.body.contains("<video"));
        let reply = site
            .get("/courses/videos/welcome.mp4?lang=en", None)
            .await?;
        assert_eq!(reply.location(), "/login?lang=en");

        let session = site.register("ann@example.fi").await?;
        let reply = site.get("/?lang=fi", Some(&session)).await?;
        assert!(
            reply.body.contains("<p>Tervetuloa kurssille."),
            "{}",
            reply.body
        );
        assert!(
            reply
                .body
                .contains(r#"src="/courses/videos/welcome.mp4?lang=fi""#)
        );
        let reply = site
            .get("/courses/videos/welcome.mp4?lang=en", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.body, "not a real video: welcome\n");
        for uri in [
            "/courses/videos/en.md?lang=en",
            "/courses/videos/course.toml?lang=en",
            "/courses/videos/intro.mp4?lang=en",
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
            .give_course(user.id, "form", Timestamp::now())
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
                let uri = format!("/courses/form/{lesson}/complete?lang=en");
                let reply = site.post(&uri, Some(session), "").await?;
                assert_eq!(reply.status, StatusCode::SEE_OTHER, "{lesson}");
                Ok::<_, Box<dyn std::error::Error>>(())
            }
        };
        // Not before a few movements are passed
        for lesson in ["a", "b"] {
            pass(lesson).await?;
        }
        let reply = site.get("/courses/form?lang=en", Some(&session)).await?;
        assert!(!reply.body.contains("/courses/form/names"));
        let reply = site
            .get("/courses/form/names?lang=en", Some(&session))
            .await?;
        assert!(
            reply.body.contains("Pass a few more movements first"),
            "{}",
            reply.body
        );
        let reply = site.get("/courses/form/names?lang=en", None).await?;
        assert_eq!(reply.location(), "/login?lang=en");

        // The reiteration r is passed along, but has no name of its own.
        for lesson in ["c", "p", "r"] {
            pass(lesson).await?;
        }
        let reply = site.get("/courses/form?lang=en", Some(&session)).await?;
        assert!(reply.body.contains(r#"<p class="names-link"><a href="/courses/form/names?lang=en">Practice the names of the movements you've learned</a></p>"#), "{}", reply.body);
        let reply = site
            .get("/courses/form/names?lang=fi", Some(&session))
            .await?;
        let body = &reply.body;
        assert!(body.contains(r#"<form class="quiz names" method="get" action="/courses/form/names"><input type="hidden" name="lang" value="fi">"#), "{body}");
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
                "/courses/form/names?lang=en&m0=a&d0=cn&a0=a&m1=b&d1=nc&a1=c&m2=d&d2=np&a2=d",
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
            body.contains(r#"<a class="button" href="/courses/form/names?lang=en">New round</a>"#)
        );
        let reply = site
            .get("/courses/missing/names?lang=en", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        Ok(())
    }

    /// A lesson passed by practice that pauses is passed once opened, and
    /// the next one waits for tomorrow.
    #[tokio::test]
    async fn opening_a_practiced_lesson_passes_it_and_pauses() -> TestResult {
        let (site, session) = course_site("tests/practice-pause").await?;
        let reply = site.get("/courses/form/a?lang=en", Some(&session)).await?;
        let body = &reply.body;
        assert!(body.contains("That's all for now."), "{body}");
        assert!(!body.contains(r#"rel="next""#), "{body}");
        let reply = site.get("/courses/form/b?lang=en", Some(&session)).await?;
        assert_eq!(reply.status, StatusCode::FORBIDDEN);
        Ok(())
    }

    #[tokio::test]
    async fn lessons_show_their_video_and_link_to_later_places() -> TestResult {
        let (site, session) = places_site().await?;
        let first = r#"src="/courses/form/a/videos/video.mp4?lang=en""#;
        let third = r#"<p class="form-place"><a href="/courses/form/r?lang=en">Movement 3: Reiteration</a></p>"#;

        // At first, only the first place
        let reply = site.get("/courses/form/a?lang=en", Some(&session)).await?;
        assert!(reply.body.contains(first), "{}", reply.body);
        assert!(!reply.body.contains("form-place"));
        assert!(reply.body.contains("other.mp4"));

        for lesson in ["a", "b"] {
            let uri = format!("/courses/form/{lesson}/complete?lang=en");
            let reply = site.post(&uri, Some(&session), "").await?;
            assert_eq!(reply.status, StatusCode::SEE_OTHER, "{lesson}");
        }
        // The reiteration going over movement 3 is open: a link to it at
        // the end of the section on how movement 3 starts, not its video.
        let reply = site.get("/courses/form/a?lang=en", Some(&session)).await?;
        let body = &reply.body;
        let from_b = body.find("From B.").ok_or("no section on B")?;
        let link = body.find(third).ok_or("no link to movement 3")?;
        assert!(from_b < link, "{body}");
        // The first section's heading is above the lesson's name, with its
        // anchor, the second's stays in the text.
        let after_b = body
            .find(r#"<p class="lesson-after" id="movement-3">← After: <a "#)
            .ok_or("no line on B")?;
        let name = body.find("<h2").ok_or("no name")?;
        assert!(after_b < name && name < from_b, "{body}");
        assert!(!body.contains("<h3 id=\"movement-3\">"), "{body}");
        assert!(!body.contains("/courses/form/r/videos/"), "{body}");
        assert_eq!(body.matches("<video").count(), 2, "{body}");
        let reply = site.get("/courses/form/a?lang=fi", Some(&session)).await?;
        assert!(
            reply
                .body
                .contains(r#"<a href="/courses/form/r?lang=fi">Liike 3: Toisto</a>"#),
            "{}",
            reply.body
        );

        // Movement 5 reached: its link goes at the end of its section, the
        // video stays where the text has it.
        for lesson in ["r", "c"] {
            let uri = format!("/courses/form/{lesson}/complete?lang=en");
            let reply = site.post(&uri, Some(&session), "").await?;
            assert_eq!(reply.status, StatusCode::SEE_OTHER, "{lesson}");
        }
        let reply = site.get("/courses/form/a?lang=en", Some(&session)).await?;
        let body = &reply.body;
        let fifth = r#"<a href="/courses/form/s?lang=en">Movements 3–5: <strong>A</strong>, C, <strong>A</strong></a>"#;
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
        let reply = site.get("/courses/form/r?lang=en", Some(&session)).await?;
        assert!(!reply.body.contains("blog-link"), "{}", reply.body);
        let reply = site.get("/courses/form/a?lang=en", Some(&session)).await?;
        assert!(reply.body.contains(r#"Read about <a href="https://www.taichiwayfarer.com/search?q=A">A</a> in the Tai Chi Wayfarer blog."#), "{}", reply.body);
        // A text linking to the blog itself has no blog link of ours.
        let reply = site.get("/courses/form/b?lang=en", Some(&session)).await?;
        assert!(
            reply.body.contains(
                r#"<a href="https://www.taichiwayfarer.com/search?q=B">B and its parts</a>"#
            ),
            "{}",
            reply.body
        );
        assert!(!reply.body.contains("blog-link"), "{}", reply.body);
        // The way on from a passed lesson to a reiteration, by its title
        let reply = site.get("/courses/form/c?lang=en", Some(&session)).await?;
        assert!(
            reply.body.contains(r#"rel="next">A, C, A</a>"#),
            "{}",
            reply.body
        );

        // A reiteration without a title is listed by its movements' names
        let reply = site.get("/courses/form?lang=fi", Some(&session)).await?;
        let rows = concat!(
            r#"<span class="movement-numbers">3</span><span class="lesson-entry">"#,
            r#"<span class="lesson-status open" role="img" aria-label="Avoinna" title="Avoinna">"#,
        );
        assert!(reply.body.contains(rows), "{}", reply.body);
        let rows = concat!(
            r#"<a href="/courses/form/s?lang=fi">Aa</a></span>"#,
            r#"<span class="movement-numbers">4</span><span class="lesson-entry continued">"#,
            r#"<a href="/courses/form/s?lang=fi">Cee</a></span>"#,
            r#"<span class="movement-numbers">5</span><span class="lesson-entry continued">"#,
            r#"<a href="/courses/form/s?lang=fi">Aa</a></span></li>"#,
        );
        assert!(reply.body.contains(rows), "{}", reply.body);
        let reply = site.get("/courses/form/s?lang=fi", Some(&session)).await?;
        // Each numbered and linked to where its movement is taught.
        let headings = concat!(
            r#"<div class="lesson-name numbered"><span class="movement-number">3</span>"#,
            r#"<div><h2><a href="/courses/form/a?lang=fi#movement-3">Aa</a></h2></div></div>"#,
            r#"<div class="lesson-name numbered"><span class="movement-number">4</span>"#,
            r#"<div><h2><a href="/courses/form/c?lang=fi#movement-4">Cee</a></h2></div></div>"#,
            r#"<div class="lesson-name numbered"><span class="movement-number">5</span>"#,
            r#"<div><h2><a href="/courses/form/a?lang=fi#movement-5">Aa</a></h2></div></div>"#,
        );
        assert!(reply.body.contains(headings), "{}", reply.body);
        Ok(())
    }

    #[tokio::test]
    async fn the_session_cookie_is_only_from_this_host() -> TestResult {
        let live = site(false).await?;
        assert!(
            live.members
                .session_cookie("x")
                .starts_with("__Host-session=x; Path=/; ")
        );
        let session = live.register("ann@example.fi").await?;
        let page = |name: &str| {
            Request::builder()
                .uri("/account?lang=en")
                .header(header::COOKIE, format!("{name}={session}"))
                .body(Body::empty())
        };
        let reply = live.app.clone().oneshot(page("__Host-session")?).await?;
        assert_eq!(reply.status(), StatusCode::OK);
        // One without the prefix could be another site's under the domain.
        let reply = live.app.clone().oneshot(page("session")?).await?;
        assert_eq!(reply.status(), StatusCode::SEE_OTHER);

        // Over plain HTTP browsers refuse the prefix.
        let dev = site(true).await?;
        let cookie = dev.members.session_cookie("x");
        assert!(cookie.starts_with("session=x; Path=/; "), "{cookie}");
        assert!(!cookie.contains("Secure"), "{cookie}");
        Ok(())
    }

    #[tokio::test]
    async fn members_buy_without_waiting_for_each_other() -> TestResult {
        let site = site(false).await?;
        let moment = std::time::Duration::from_millis(50);
        let first = site.members.buying_alone(1).await;
        let other = tokio::time::timeout(moment, site.members.buying_alone(2)).await;
        assert!(other.is_ok());
        drop(other);
        let same = tokio::time::timeout(moment, site.members.buying_alone(1)).await;
        assert!(same.is_err());
        drop(first);
        let same = tokio::time::timeout(moment, site.members.buying_alone(1)).await;
        assert!(same.is_ok());
        // The other's lock is forgotten once nobody uses it.
        let locks = site
            .members
            .buying
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        assert_eq!(locks, 1);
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
                .starts_with("__Host-session=; Path=/; Max-Age=0")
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
            "/courses",
            "/courses/slow-set",
            "/courses/slow-set/preparation",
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
    /// requests, and has the checkout sessions the test sets.
    #[derive(Default)]
    struct FakeStripe {
        requests: std::sync::Mutex<Vec<String>>,
        /// Checkout sessions by id, as Stripe gives them.
        checkouts: std::sync::Mutex<HashMap<String, serde_json::Value>>,
        /// Whether every request is answered "too many requests".
        rate_limited: std::sync::atomic::AtomicBool,
        /// Whether the customer `cus_1` is deleted at Stripe: a new one is
        /// then `cus_2`.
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

        fn count(&self, prefix: &str) -> usize {
            self.requests()
                .iter()
                .filter(|request| request.starts_with(prefix))
                .count()
        }

        /// The checkout `id` of `customer` for the course `set`, in the
        /// payment status `status`.
        fn set_checkout(&self, id: &str, customer: &str, user_id: i64, set: &str, status: &str) {
            if let Ok(mut checkouts) = self.checkouts.lock() {
                checkouts.insert(
                    id.to_string(),
                    serde_json::json!({
                        "id": id,
                        "customer": customer,
                        "payment_status": status,
                        "payment_intent": format!("pi_{id}"),
                        "amount_total": 8900,
                        "currency": "eur",
                        "metadata": { "user_id": user_id.to_string(), "set": set },
                    }),
                );
            }
        }

        fn checkout(&self, id: &str) -> Option<serde_json::Value> {
            self.checkouts.lock().ok()?.get(id).cloned()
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
            requests.push(format!(
                "{method} {path} {}{body}",
                uri.query()
                    .map(|query| format!("?{query} "))
                    .unwrap_or_default()
            ));
        }
        if fake.failing.load(std::sync::atomic::Ordering::Relaxed) {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        if fake.rate_limited.load(std::sync::atomic::Ordering::Relaxed) {
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        }
        let query = uri.query().unwrap_or_default();
        let deleted = fake
            .customer_deleted
            .load(std::sync::atomic::Ordering::Relaxed);
        if path == "/v1/checkout/sessions"
            && method == axum::http::Method::GET
            && (deleted && query.contains("customer=cus_1") || query.contains("customer=cus_gone"))
        {
            let error = serde_json::json!({
                "error": { "code": "resource_missing", "param": "customer", "message": "No such customer" },
            });
            return (StatusCode::BAD_REQUEST, axum::Json(error)).into_response();
        }
        let price = |id: &str, amount: i64, currency: &str, recurring: serde_json::Value| serde_json::json!({ "id": id, "unit_amount": amount, "currency": currency, "recurring": recurring });
        let json = match (method.as_str(), path.as_str()) {
            ("GET", "/v1/prices/price_slow") => {
                price("price_slow", 8900, "eur", serde_json::Value::Null)
            }
            ("GET", "/v1/prices/price_dollars") => {
                price("price_dollars", 8900, "usd", serde_json::Value::Null)
            }
            ("GET", "/v1/prices/price_month") => price(
                "price_month",
                2500,
                "eur",
                serde_json::json!({ "interval": "month" }),
            ),
            ("POST", "/v1/checkout/sessions") => {
                serde_json::json!({ "url": "https://checkout.stripe.test/pay" })
            }
            ("GET", "/v1/checkout/sessions") => {
                serde_json::json!({ "data": [{ "id": "cs_open_1" }] })
            }
            ("POST", "/v1/checkout/sessions/cs_open_1/expire") => {
                serde_json::json!({ "id": "cs_open_1", "status": "expired" })
            }
            ("GET", session) if session.starts_with("/v1/checkout/sessions/") => {
                let Some(checkout) = fake.checkout(&session["/v1/checkout/sessions/".len()..])
                else {
                    let error = serde_json::json!({
                        "error": { "code": "resource_missing", "param": "session", "message": "No such checkout" },
                    });
                    return (StatusCode::NOT_FOUND, axum::Json(error)).into_response();
                };
                checkout
            }
            ("POST", "/v1/customers") => {
                serde_json::json!({ "id": if deleted { "cus_2" } else { "cus_1" } })
            }
            ("DELETE", customer)
                if customer.starts_with("/v1/customers/cus_") && !customer.contains("gone") =>
            {
                serde_json::json!({ "id": &customer["/v1/customers/".len()..], "deleted": true })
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

    /// A fake Stripe API, served on a port of its own, and its address.
    async fn serve_fake_stripe(
        fake: &Arc<FakeStripe>,
    ) -> Result<String, Box<dyn std::error::Error>> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let api = Router::new()
            .fallback(fake_stripe_api)
            .with_state(fake.clone());
        tokio::spawn(async move { axum::serve(listener, api).await });
        Ok(format!("http://{address}"))
    }

    fn stripe_settings(api_url: String, price: &str) -> stripe::Settings {
        stripe::Settings {
            api_url,
            secret_key: "sk_test".to_string(),
            webhook_secret: "whsec_test".to_string(),
            course_prices: vec![("slow-set".to_string(), price.to_string())],
            automatic_tax: false,
        }
    }

    async fn site_with_stripe() -> Result<(Site, Arc<FakeStripe>), Box<dyn std::error::Error>> {
        site_with_stripe_failing(false).await
    }

    /// A site whose Stripe is `failing` already when the site starts. The
    /// Slow Set is on sale, at 89 €, and the Fast Set isn't.
    async fn site_with_stripe_failing(
        failing: bool,
    ) -> Result<(Site, Arc<FakeStripe>), Box<dyn std::error::Error>> {
        let fake = Arc::new(FakeStripe::default());
        fake.failing
            .store(failing, std::sync::atomic::Ordering::Relaxed);
        let api_url = serve_fake_stripe(&fake).await?;
        let stripe = Stripe::connect(stripe_settings(api_url, "price_slow")).await?;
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

    /// Stripe's webhook of `kind` about `object`, signed as Stripe signs.
    async fn signed_webhook(
        site: &Site,
        kind: &str,
        object: &serde_json::Value,
    ) -> Result<StatusCode, Box<dyn std::error::Error>> {
        let payload = serde_json::json!({ "type": kind, "data": { "object": object } }).to_string();
        let signature = stripe::sign(
            "whsec_test",
            payload.as_bytes(),
            Timestamp::now().as_second(),
        );
        webhook(site, &payload, &signature).await
    }

    /// The emails sent so far to `to`, as their raw text without
    /// quoted-printable line breaks and escaped equals signs.
    async fn emails_to(site: &Site, to: &str) -> Vec<String> {
        site.emails_sent().await;
        site.outbox
            .messages()
            .await
            .into_iter()
            .filter(|(envelope, _)| {
                envelope
                    .to()
                    .iter()
                    .any(|address| address.to_string() == to)
            })
            .map(|(_, raw)| raw.replace("=\r\n", "").replace("=3D", "="))
            .collect()
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines, reason = "one course from offer to refund")]
    async fn courses_are_bought_through_stripe_and_refunded() -> TestResult {
        let (site, fake) = site_with_stripe().await?;
        // The price is shown to all, the form to buy to those logged in.
        let reply = site.get("/courses/slow-set?lang=en", None).await?;
        assert!(reply.body.contains(r#"<section class="course-offer" id="buy"><h3>Slow Set: 89 €</h3><p>Buy the course once and all its classes are yours for good. The first classes are free to try.</p></section>"#), "{}", reply.body);
        let reply = site.get("/?lang=fi", None).await?;
        assert!(reply.body.contains("3 oppituntia · 89 €"), "{}", reply.body);
        // The introduction, now at /about, offers the courses, without
        // their prices, before the private classes.
        let reply = site.get("/about?lang=en", None).await?;
        let body = &reply.body;
        assert!(
            body.contains(r#"<p id="private-classes">I teach Tai Chi online as <a href="/?lang=en">courses</a> you take at your own pace. The first classes are free to try. I also offer private online classes"#),
            "{body}"
        );
        assert!(!body.contains("89 €"), "{body}");
        // Among the members' pages, with their navigation.
        assert!(
            body.contains(r#"<a href="/practices?lang=en">Practices</a> · <span aria-current="page">About</span></span> <span class="member-account"><a href="/login?lang=en">Log in</a> · <a href="/register?lang=en">Register</a></span></p>"#),
            "{body}"
        );
        assert!(!body.contains("See the courses"), "{body}");
        assert!(
            body.contains("The first classes are free to try. I also offer private online classes"),
            "{body}"
        );
        // How to book one in the same paragraph, where the courses' page
        // links to
        assert!(
            body.contains(
                r#"a video call at the same time. Send me an <a href="mailto:timo@taichichuan.mobi?subject=Interest%20in%20Tai%20Chi%20Classes">email</a>"#
            ),
            "{body}"
        );
        assert!(
            body.contains(r#"<meta name="description" content="I teach Tai Chi online"#),
            "{body}"
        );
        assert!(body.contains("<p>The teaching and the videos are my own. I use AI"));
        let reply = site.get("/about?lang=fi", None).await?;
        assert!(reply.body.contains("Käytän tekoälyä apuna"));
        assert!(
            reply
                .body
                .contains(r#"<p id="private-classes">Opetan taijia <a href="/?lang=fi">verkkokursseilla</a>, joilla etenet omaan tahtiisi. Ensimmäiset oppitunnit voit kokeilla maksutta. Tarjoan myös"#),
            "{}",
            reply.body
        );
        // The Fast Set has no price: it isn't on sale.
        let reply = site.get("/courses/fast-set?lang=en", None).await?;
        assert!(!reply.body.contains("course-offer"));

        let session = site.register("ann@example.fi").await?;
        let user = site
            .members
            .accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        let reply = site
            .get("/courses/slow-set?lang=fi", Some(&session))
            .await?;
        assert!(reply.body.contains(r#"<form class="email-form" method="post" action="/courses/slow-set/buy?lang=fi"><label class="checkbox"><input type="checkbox" name="withdrawal" value="yes" required> <span>Haluan kurssin avautuvan heti ja ymmärrän, että menetän silloin peruuttamisoikeuteni.</span></label><button type="submit">Osta: 89 €</button></form>"#), "{}", reply.body);
        let reply = site
            .get("/courses/slow-set/single-whip?lang=en", Some(&session))
            .await?;
        assert!(reply.body.contains(r#"This class is part of the <a href="/courses/slow-set?lang=en#buy">Slow Set</a> course."#));

        // Without the right of withdrawal given up, nothing is bought.
        let reply = site
            .post("/courses/slow-set/buy?lang=en", Some(&session), "")
            .await?;
        assert_eq!(reply.location(), "/courses/slow-set?lang=en");
        assert_eq!(fake.count("POST /v1/checkout/sessions "), 0);
        // Nor a course not on sale.
        let reply = site
            .post(
                "/courses/fast-set/buy?lang=en",
                Some(&session),
                "withdrawal=yes",
            )
            .await?;
        assert_eq!(reply.location(), "/courses/fast-set?lang=en");

        let reply = site
            .post(
                "/courses/slow-set/buy?lang=en",
                Some(&session),
                "withdrawal=yes",
            )
            .await?;
        assert_eq!(reply.status, StatusCode::SEE_OTHER);
        assert_eq!(reply.location(), "https://checkout.stripe.test/pay");
        let requests = fake.requests();
        let customer = requests
            .iter()
            .find(|request| request.starts_with("POST /v1/customers "))
            .ok_or("no customer made")?;
        assert!(customer.contains("email=ann%40example.fi"), "{customer}");
        // A checkout page left open in another tab can't be paid any more.
        let expired = requests
            .iter()
            .position(|request| request.starts_with("POST /v1/checkout/sessions/cs_open_1/expire"));
        let made = requests
            .iter()
            .position(|request| request.starts_with("POST /v1/checkout/sessions "));
        assert!(expired.is_some() && expired < made, "{requests:?}");
        let checkout = made
            .and_then(|made| requests.get(made))
            .ok_or("no checkout")?;
        for part in [
            "mode=payment",
            "line_items%5B0%5D%5Bprice%5D=price_slow",
            "customer=cus_1",
            &format!("metadata%5Buser_id%5D={}", user.id),
            "metadata%5Bset%5D=slow-set",
            "invoice_creation%5Benabled%5D=true",
            "success_url=https%3A%2F%2Fexample.test%2Fcourses%2Fslow-set%2Fwelcome%3Fsession%3D%7BCHECKOUT_SESSION_ID%7D%26lang%3Den",
            "cancel_url=https%3A%2F%2Fexample.test%2Fcourses%2Fslow-set%3Flang%3Den",
            "locale=en",
            "allow_promotion_codes=true",
        ] {
            assert!(checkout.contains(part), "{part} not in {checkout}");
        }

        // Back unpaid yet, e.g. a delayed payment: it's being processed.
        fake.set_checkout("cs_test_1", "cus_1", user.id, "slow-set", "unpaid");
        let welcome = "/courses/slow-set/welcome?session=cs_test_1&lang=en";
        let reply = site.get(welcome, Some(&session)).await?;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert!(reply.body.contains("Your payment is being processed."));
        assert!(!reply.body.contains("set-next"));
        // Paid, the course opens without waiting for Stripe's webhook.
        fake.set_checkout("cs_test_1", "cus_1", user.id, "slow-set", "paid");
        let reply = site.get(welcome, Some(&session)).await?;
        assert!(
            reply
                .body
                .contains("The Slow Set course is yours. Welcome!"),
            "{}",
            reply.body
        );
        // It leads on to the class to take next.
        assert!(reply.body.contains(r#"<p class="lesson-nav lesson-next set-next">Next: <a href="/courses/slow-set/preparation?lang=en">Preparation</a> →</p>"#), "{}", reply.body);
        let reply = site
            .get("/courses/slow-set/single-whip?lang=en", Some(&session))
            .await?;
        assert!(
            reply
                .body
                .contains("opens when you have passed the one before it")
        );
        let reply = site
            .get("/practices/silk-reeling?lang=en", Some(&session))
            .await?;
        assert_eq!(reply.status, StatusCode::OK);
        let reply = site
            .get("/courses/slow-set?lang=en", Some(&session))
            .await?;
        assert!(!reply.body.contains("course-offer"));
        let reply = site.get("/account?lang=en", Some(&session)).await?;
        assert!(
            reply.body.contains("Slow Set: bought on 20"),
            "{}",
            reply.body
        );
        // Buying it again isn't offered.
        let reply = site
            .post(
                "/courses/slow-set/buy?lang=en",
                Some(&session),
                "withdrawal=yes",
            )
            .await?;
        assert_eq!(reply.location(), "/courses/slow-set?lang=en");
        assert_eq!(fake.count("POST /v1/checkout/sessions "), 1);

        // The buyer gets a confirmation, once, though the webhook comes too.
        let paid = fake.checkout("cs_test_1").ok_or("no checkout")?;
        let wrong = stripe::sign("whsec_other", b"{}", Timestamp::now().as_second());
        assert_eq!(webhook(&site, "{}", &wrong).await?, StatusCode::BAD_REQUEST);
        assert_eq!(
            signed_webhook(&site, "checkout.session.completed", &paid).await?,
            StatusCode::OK
        );
        let emails = emails_to(&site, "ann@example.fi").await;
        let confirmations: Vec<&String> = emails
            .iter()
            .filter(|raw| raw.contains("Subject: Your course at example.test: Slow Set"))
            .collect();
        assert_eq!(confirmations.len(), 1, "{emails:?}");
        assert!(confirmations[0].contains("lose your right of withdrawal"));
        assert!(confirmations[0].contains("https://example.test/courses/slow-set?lang=en"));
        assert_eq!(site.members.accounts.purchases(user.id).await?.len(), 1);

        // A partial refund keeps the course; a full one takes it back.
        let partial = serde_json::json!({ "refunded": false, "payment_intent": "pi_cs_test_1" });
        assert_eq!(
            signed_webhook(&site, "charge.refunded", &partial).await?,
            StatusCode::OK
        );
        assert_eq!(site.members.accounts.courses(user.id).await?.len(), 1);
        let full = serde_json::json!({ "refunded": true, "payment_intent": "pi_cs_test_1" });
        assert_eq!(
            signed_webhook(&site, "charge.refunded", &full).await?,
            StatusCode::OK
        );
        assert_eq!(site.members.accounts.courses(user.id).await?.len(), 0);
        let reply = site.get("/account?lang=en", Some(&session)).await?;
        assert!(reply.body.contains("Slow Set: bought on 20"));
        assert!(reply.body.contains(", refunded."));
        let reply = site
            .get("/courses/slow-set?lang=en", Some(&session))
            .await?;
        assert!(reply.body.contains("course-offer"));

        // Deleting the account deletes the Stripe customer too.
        site.post("/account/delete?lang=en", Some(&session), "confirm=yes")
            .await?;
        assert_eq!(fake.count("DELETE /v1/customers/cus_1"), 1);
        Ok(())
    }

    #[tokio::test]
    async fn a_payment_to_refund_is_told_to_the_admin() -> TestResult {
        let (site, fake) = site_with_stripe().await?;
        let session = site.register("ann@example.fi").await?;
        site.post(
            "/courses/slow-set/buy?lang=en",
            Some(&session),
            "withdrawal=yes",
        )
        .await?;
        let user = site
            .members
            .accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        // Paid in two tabs after all: the second is to refund.
        for id in ["cs_a", "cs_b"] {
            fake.set_checkout(id, "cus_1", user.id, "slow-set", "paid");
            let paid = fake.checkout(id).ok_or("no checkout")?;
            assert_eq!(
                signed_webhook(&site, "checkout.session.completed", &paid).await?,
                StatusCode::OK
            );
        }
        // Paid by a customer of no account, e.g. one deleted while paying.
        fake.set_checkout("cs_c", "cus_nobody", user.id, "slow-set", "paid");
        let paid = fake.checkout("cs_c").ok_or("no checkout")?;
        assert_eq!(
            signed_webhook(&site, "checkout.session.completed", &paid).await?,
            StatusCode::OK
        );
        let notes = emails_to(&site, "admin@example.test").await;
        assert!(
            notes.iter().any(|raw| raw.contains("a course to refund")
                && raw.contains("cs_b")
                && raw.contains("they owned it already")),
            "{notes:?}"
        );
        assert!(
            notes
                .iter()
                .any(|raw| raw.contains("a course paid by no account") && raw.contains("cs_c")),
            "{notes:?}"
        );
        let confirmations = emails_to(&site, "ann@example.fi")
            .await
            .into_iter()
            .filter(|raw| raw.contains("Your course at"))
            .count();
        assert_eq!(confirmations, 1);
        assert_eq!(site.members.accounts.purchases(user.id).await?.len(), 2);
        Ok(())
    }

    #[tokio::test]
    async fn stripe_failures_are_told() -> TestResult {
        let (site, fake) = site_with_stripe().await?;
        let session = site.register("ann@example.fi").await?;
        fake.failing
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let reply = site
            .post(
                "/courses/slow-set/buy?lang=en",
                Some(&session),
                "withdrawal=yes",
            )
            .await?;
        assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            reply
                .body
                .contains("The payment service can't be reached right now.")
        );
        // Back from the checkout, the payment is being processed; the
        // webhook still records it.
        let reply = site
            .get(
                "/courses/slow-set/welcome?session=cs_x&lang=en",
                Some(&session),
            )
            .await?;
        assert!(reply.body.contains("Your payment is being processed."));
        let ignored = serde_json::json!({ "id": "in_1" });
        assert_eq!(
            signed_webhook(&site, "invoice.paid", &ignored).await?,
            StatusCode::OK
        );

        // Deleting an account with a Stripe customer waits for Stripe, saying so.
        let accounts = &site.members.accounts;
        let user = accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        accounts.set_stripe_customer(user.id, "cus_1").await?;
        let reply = site
            .post("/account/delete?lang=en", Some(&session), "confirm=yes")
            .await?;
        assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);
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
        // Only the account page links to both in its footer.
        let reply = site.get("/?lang=fi", None).await?;
        assert!(reply.body.contains(r#"<footer><figure class="quote">"#));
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
            // A customer since deleted in Stripe's dashboard.
            accounts.set_stripe_customer(user.id, customer).await?;
        }
        let reply = site
            .post("/account/delete?lang=en", Some(&sessions[0]), "confirm=yes")
            .await?;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert!(accounts.user_by_email("ann@example.fi").await?.is_none());
        assert_eq!(fake.count("DELETE /v1/customers/cus_gone "), 1);

        // The sweep of unused accounts deletes such an account too.
        let later = Timestamp::now() + accounts::INACTIVE_AFTER + days(1);
        site.members.sweep_inactive(later).await?;
        site.members
            .sweep_inactive(later + accounts::WARNING_AHEAD + days(1))
            .await?;
        assert!(accounts.user_by_email("bob@example.fi").await?.is_none());
        assert_eq!(fake.count("DELETE /v1/customers/cus_gone_too"), 1);
        Ok(())
    }

    #[tokio::test]
    async fn the_site_starts_while_stripe_limits_requests() -> TestResult {
        let fake = Arc::new(FakeStripe::default());
        fake.rate_limited
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let api_url = serve_fake_stripe(&fake).await?;
        let stripe = Stripe::connect(stripe_settings(api_url, "price_slow")).await?;
        assert_eq!(stripe.prices(), None);
        Ok(())
    }

    #[tokio::test]
    async fn the_site_starts_while_stripe_cant_be_reached() -> TestResult {
        let (site, fake) = site_with_stripe_failing(true).await?;
        let session = site.register("ann@example.fi").await?;
        let reply = site
            .get("/courses/slow-set?lang=en", Some(&session))
            .await?;
        assert!(!reply.body.contains("Buy for"), "{}", reply.body);
        assert!(reply.body.contains(r#"<p class="error" role="alert">"#));
        let reply = site
            .post(
                "/courses/slow-set/buy?lang=en",
                Some(&session),
                "withdrawal=yes",
            )
            .await?;
        assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);

        fake.failing
            .store(false, std::sync::atomic::Ordering::Relaxed);
        let stripe = site.members.stripe.as_ref().ok_or("no Stripe")?;
        stripe.fetch_prices().await?;
        let reply = site
            .get("/courses/slow-set?lang=en", Some(&session))
            .await?;
        assert!(reply.body.contains("Buy for 89 €"), "{}", reply.body);
        Ok(())
    }

    #[tokio::test]
    async fn a_price_unknown_recurring_or_not_in_euros_stops_the_start() -> TestResult {
        let fake = Arc::new(FakeStripe::default());
        let api_url = serve_fake_stripe(&fake).await?;
        for (price, said) in [
            ("price_mistyped", "price_mistyped"),
            ("price_dollars", "should be in euros, not usd"),
            ("price_month", "should be a one-time price"),
        ] {
            let connected = Stripe::connect(stripe_settings(api_url.clone(), price)).await;
            let error = connected.err().ok_or("connected")?;
            assert!(error.contains(said), "{error}");
        }
        Ok(())
    }

    #[test]
    fn course_prices_are_for_the_forms() -> TestResult {
        let course = Course::load(Path::new("tests/lessons"))?;
        let slow_set = ("slow-set".to_string(), "price_1".to_string());
        assert_eq!(
            course_prices("slow-set=price_1", &course)?,
            (vec![slow_set.clone()], vec![])
        );
        // Others are told of, and the rest stay on sale.
        let (known, unknown) =
            course_prices("practices=price_2 slow-set=price_1 slow=price_3", &course)?;
        assert_eq!(known, [slow_set]);
        assert_eq!(unknown.len(), 2);
        assert!(unknown[0].contains("open to all"), "{unknown:?}");
        assert!(unknown[1].contains("no set \"slow\""), "{unknown:?}");
        assert!(course_prices("slow-set", &course).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn buys_at_the_same_moment_go_one_at_a_time() -> TestResult {
        let (site, fake) = site_with_stripe().await?;
        let session = site.register("ann@example.fi").await?;
        let buy = || {
            let (site, session) = (&site, &session);
            async move {
                site.post(
                    "/courses/slow-set/buy?lang=en",
                    Some(session),
                    "withdrawal=yes",
                )
                .await
            }
        };
        let (first, second) = tokio::join!(buy(), buy());
        assert_eq!(first?.status, StatusCode::SEE_OTHER);
        assert_eq!(second?.status, StatusCode::SEE_OTHER);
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
        let looked = at("GET /v1/checkout/sessions ?");
        let made = at("POST /v1/checkout/sessions ");
        assert_eq!((looked.len(), made.len()), (2, 2), "{requests:?}");
        assert!(made[0] < looked[1], "{requests:?}");
        // The second finds the customer the first made, and makes none.
        assert_eq!(at("POST /v1/customers ").len(), 1, "{requests:?}");
        assert_eq!(at("DELETE /v1/customers/").len(), 0, "{requests:?}");
        Ok(())
    }

    #[tokio::test]
    async fn buying_replaces_a_stripe_customer_since_deleted() -> TestResult {
        let (site, fake) = site_with_stripe().await?;
        let session = site.register("ann@example.fi").await?;
        let accounts = &site.members.accounts;
        let user = accounts
            .user_by_email("ann@example.fi")
            .await?
            .ok_or("no user")?;
        accounts.set_stripe_customer(user.id, "cus_1").await?;
        fake.customer_deleted
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let reply = site
            .post(
                "/courses/slow-set/buy?lang=en",
                Some(&session),
                "withdrawal=yes",
            )
            .await?;
        assert_eq!(reply.location(), "https://checkout.stripe.test/pay");
        let user = accounts.user_by_id(user.id).await?.ok_or("no user")?;
        assert_eq!(user.stripe_customer_id.as_deref(), Some("cus_2"));
        let requests = fake.requests();
        let checkout = requests
            .iter()
            .find(|request| request.starts_with("POST /v1/checkout/sessions "))
            .ok_or("no checkout")?;
        assert!(checkout.contains("customer=cus_2"), "{checkout}");
        Ok(())
    }
}
