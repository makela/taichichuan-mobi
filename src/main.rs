mod accounts;
mod assets;
mod db;
mod form_guard;
mod lessons;
mod mail;
mod members;
mod names;
mod stripe;

use axum::{
    Router,
    extract::{Query, Request, State, rejection::QueryRejection},
    handler::HandlerWithoutStateExt,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use maud::{DOCTYPE, Markup, PreEscaped, html};
use members::Members;
use serde::Deserialize;
use std::path::Path;
use std::sync::Arc;
use tower_http::{
    compression::{
        CompressionLayer, DefaultPredicate,
        predicate::{NotForContentType, Predicate},
    },
    services::{ServeDir, ServeFile},
    set_header::SetResponseHeaderLayer,
    trace,
    trace::TraceLayer,
};
use tower_livereload::LiveReloadLayer;
use tracing::Level;
use tracing_subscriber::EnvFilter;

/// `check-content <dir>`: whether the course in `dir` is ready to publish,
/// without starting the site. It would refuse to start on the same
/// mistakes; and as the copy replaces the server's videos, the videos the
/// texts show must be there.
fn check_content(dir: &Path) -> Result<(), String> {
    let course = lessons::Course::load(dir)?;
    let missing = course.missing_videos(dir);
    if !missing.is_empty() {
        return Err(format!(
            "videos the texts show aren't in {}: {}",
            dir.display(),
            missing.join(", ")
        ));
    }
    tracing::info!(
        sets = course.sets().len(),
        lessons = course
            .sets()
            .iter()
            .map(|set| set.lessons.len())
            .sum::<usize>(),
        "The course is ready to publish"
    );
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Load .env before tracing so that RUST_LOG from it applies; variables
    // already set in the environment take precedence over the file.
    let dotenv = dotenvy::dotenv();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .or_else(|_| EnvFilter::try_new("taichichuan_mobi=debug,tower_http=info"))
                .unwrap_or_default(),
        )
        .init();
    match dotenv {
        Ok(path) => tracing::info!(path = %path.display(), "Loaded environment file"),
        Err(error) if error.not_found() => {}
        Err(error) => {
            tracing::error!(%error, "Failed to load environment file");
            return Err(error.into());
        }
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [command, content_dir] = args.as_slice()
        && command == "check-content"
    {
        return Ok(check_content(Path::new(content_dir))?);
    }

    let static_dir = std::env::var("STATIC_DIR").unwrap_or("dist".to_string());
    let dev = env_flag("DEV");
    let host = std::env::var("HOST").unwrap_or("0.0.0.0".to_string());
    let port = std::env::var("PORT").unwrap_or("3000".to_string());
    // In development, links in emails lead to this computer.
    let site_url = std::env::var("SITE_URL").unwrap_or(if dev {
        format!("http://localhost:{port}")
    } else {
        DEFAULT_SITE_URL.to_string()
    });
    tracing::info!(%static_dir, %site_url, "Site settings");
    // A wrong STATIC_DIR would otherwise serve pages without styles or photos.
    let missing = assets::missing(Path::new(&static_dir));
    if !missing.is_empty() {
        tracing::error!(%static_dir, ?missing, "Static files not found, check STATIC_DIR");
        return Err(format!(
            "static files not found in {static_dir}: {}",
            missing.join(", ")
        )
        .into());
    }
    let members = match std::env::var("CONTENT_DIR") {
        Ok(content_dir) => match Members::from_env(Path::new(&content_dir), &site_url, dev).await {
            Ok(members) => Some(Arc::new(members)),
            Err(error) => {
                tracing::error!(%content_dir, %error, "Failed to set up the lessons");
                return Err(error.into());
            }
        },
        Err(_) => None,
    };
    if let Some(members) = &members {
        spawn_upkeep(members);
    }
    // Kept to finish the emails being sent when the server stops.
    let sending = members.clone();
    let app = app(Path::new(&static_dir), dev, &site_url, members);
    // Behind a reverse proxy, set HOST=127.0.0.1 to accept local connections only.
    let bind_addr = if host.contains(':') {
        format!("[{host}]:{port}") // IPv6
    } else {
        format!("{host}:{port}")
    };
    let listener = tokio::net::TcpListener::bind(&bind_addr)
        .await
        .map_err(|error| {
            tracing::error!(address = %bind_addr, %error, "Failed to bind HTTP listener");
            error
        })?;
    let local_addr = listener.local_addr().map_err(|error| {
        tracing::error!(address = %bind_addr, %error, "Could not determine listener address");
        error
    })?;
    tracing::info!(address = %local_addr, "HTTP server listening");
    let serve = axum::serve(listener, app.into_make_service());
    let result = if dev {
        // Live reload keeps an event stream open for each browser tab, which a
        // graceful shutdown would wait for, so dev restarts stop at once.
        tokio::select! {
            result = serve.into_future() => result,
            () = shutdown_signal() => Ok(()),
        }
    } else {
        // Finish requests in progress, e.g. when systemd stops the service.
        serve.with_graceful_shutdown(shutdown_signal()).await
    };
    if let Err(error) = result {
        tracing::error!(address = %local_addr, %error, "HTTP server failed");
        return Err(error.into());
    }
    tracing::info!(address = %local_addr, "HTTP server stopped");
    if let Some(members) = sending {
        members.finish_sending(EMAILS_FINISH_WITHIN).await;
    }
    Ok(())
}

/// How long a stopping server waits for the emails still being sent.
const EMAILS_FINISH_WITHIN: std::time::Duration = std::time::Duration::from_secs(30);

/// Starts the members' background work: the daily sweep of unused accounts,
/// the daily reminders, deleting expired links and sessions, and fetching the prices missing.
fn spawn_upkeep(members: &Arc<Members>) {
    let sweeping = members.clone();
    tokio::spawn(async move {
        loop {
            if let Err(error) = sweeping.sweep_inactive(jiff::Timestamp::now()).await {
                tracing::error!(%error, "Failed to look for unused accounts");
            }
            tokio::time::sleep(crate::members::SWEEP_EVERY).await;
        }
    });
    let reminding = members.clone();
    tokio::spawn(async move {
        loop {
            let now = jiff::Timestamp::now();
            let wait = crate::members::next_reminders(now).duration_since(now);
            // A second late, so that the next round found is surely the next day's.
            let late = std::time::Duration::from_secs(1);
            tokio::time::sleep(std::time::Duration::try_from(wait).unwrap_or_default() + late)
                .await;
            if let Err(error) = reminding.send_reminders(jiff::Timestamp::now()).await {
                tracing::error!(%error, "Failed to look for members to remind");
            }
        }
    });
    let purging = members.clone();
    tokio::spawn(async move {
        loop {
            if let Err(error) = purging.purge_expired(jiff::Timestamp::now()).await {
                tracing::error!(%error, "Failed to delete expired links and sessions");
            }
            tokio::time::sleep(crate::members::PURGE_EVERY).await;
        }
    });
    let members = members.clone();
    tokio::spawn(async move { members.fetch_missing_prices().await });
}

/// Completes on Ctrl-C or, on Unix, SIGTERM (sent e.g. by systemd and watchexec).
async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::error!(%error, "Failed to listen for Ctrl-C");
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(error) => {
                tracing::error!(%error, "Failed to listen for SIGTERM");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
    tracing::info!("Shutdown signal received");
}

/// Set (even empty, like `DEV=` in the Justfile) and not "0" or "false".
fn env_flag(name: &str) -> bool {
    flag_enabled(std::env::var(name).ok().as_deref())
}

fn flag_enabled(value: Option<&str>) -> bool {
    value.is_some_and(|value| !matches!(value, "0" | "false"))
}

/// Public address of the site, used for absolute links in the page head.
const DEFAULT_SITE_URL: &str = "https://www.taichichuan.mobi";

/// The site's name, in the header and page titles. The business behind it,
/// Taiji-Timo, is named in the footer, the emails' signature and the legal
/// texts.
const SITE_NAME: &str = "TaiChiChuan.mobi";

/// Tells browsers to use only HTTPS for this host for a year. Without
/// `includeSubDomains`, which from www would only cover *.www anyway: the bare
/// domain's redirect needs its own header from the reverse proxy. Browsers
/// ignore it over plain HTTP.
const STRICT_TRANSPORT_SECURITY: &str = "max-age=31536000";

/// The page loads only its own styles, fonts and images, and runs only its
/// own script files, none inline, such as the one setting the theme.
/// The logo is inline SVG markup, which needs no source of its own. Framing
/// by other sites, forms to other sites and `<base>` are refused. Forms
/// may lead on to Stripe's checkout, as the site's answer to buying a
/// course redirects there, and browsers check those redirects against
/// `form-action` too.
const CONTENT_SECURITY_POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
    connect-src 'self'; \
    font-src 'self'; img-src 'self'; media-src 'self'; base-uri 'none'; \
    form-action 'self' https://checkout.stripe.com; \
    frame-ancestors 'none'";

fn app(static_dir: &Path, dev: bool, site_url: &str, members: Option<Arc<Members>>) -> Router {
    assets::init(static_dir);
    let static_files = Router::new()
        .nest_service(
            "/static",
            // Missing files get the same not found page as missing pages.
            ServeDir::new(static_dir).not_found_service(handler_404.into_service()),
        )
        .route_service(
            "/favicon.ico",
            ServeFile::new(static_dir.join("favicon.ico")),
        )
        .layer(middleware::from_fn_with_state(dev, cache_static));

    let front = Front {
        site_url: site_url.trim_end_matches('/').into(),
    };
    // The pages to find the site by, see `Members::public_paths`.
    let public_paths = members
        .as_ref()
        .map_or_else(|| vec!["/".to_string()], |members| members.public_paths());
    let robots = robots(&front.site_url);
    let sitemap = sitemap(&front.site_url, &public_paths);
    // With the courses, they are the front page and the introduction is
    // at /about, see `members::router`; without, the introduction is.
    let app = if members.is_some() {
        Router::new()
    } else {
        Router::new().route("/", get(index))
    };
    let app = app
        .route("/robots.txt", get(|| async { robots }))
        .route(
            "/sitemap.xml",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "application/xml; charset=utf-8")],
                    sitemap,
                )
            }),
        )
        .fallback(handler_404)
        .with_state(front)
        .merge(static_files);
    let app = match members {
        Some(members) => app.merge(members::router(members)),
        None => app,
    };
    let app = app.layer(
        TraceLayer::new_for_http()
            // The path without the query, which can hold secrets, such as
            // the token of a login link.
            .make_span_with(|request: &axum::http::Request<axum::body::Body>| {
                tracing::info_span!("request", method = %request.method(), path = %request.uri().path())
            })
            .on_response(trace::DefaultOnResponse::new().level(Level::INFO)),
    );
    // Browsers trust the Content-Type of responses rather than guessing from content.
    let app = app.layer(SetResponseHeaderLayer::overriding(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    ));
    // Not in dev mode, so that localhost is never pinned to HTTPS, and live
    // reload's inline script is not blocked.
    let app = if dev {
        app.layer(LiveReloadLayer::new())
    } else {
        app.layer(SetResponseHeaderLayer::overriding(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static(STRICT_TRANSPORT_SECURITY),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(CONTENT_SECURITY_POLICY),
        ))
    };
    // Outermost, so that live reload can still inject into uncompressed HTML.
    // Images are already skipped by the default predicate, and so are fonts and
    // videos here; compressing videos would also break requests for parts.
    app.layer(
        CompressionLayer::new().compress_when(
            DefaultPredicate::new()
                .and(NotForContentType::const_new("font/woff2"))
                .and(NotForContentType::const_new("video/")),
        ),
    )
}

/// Sets `Cache-Control` for static files. Versioned URLs (`?v=<hash>`, see
/// `assets::url`) change with their content, so they are cached for a year;
/// other files for a day. Errors are not cached, and nothing is in dev mode.
async fn cache_static(State(dev): State<bool>, request: Request, next: Next) -> Response {
    let versioned = request
        .uri()
        .path()
        .strip_prefix("/static/")
        .zip(
            request
                .uri()
                .query()
                .and_then(|query| query.strip_prefix("v=")),
        )
        .is_some_and(|(name, version)| assets::is_current(name, version));
    let mut response = next.run(request).await;
    if response.status().is_success() {
        let value = if dev {
            "no-cache"
        } else if versioned {
            "public, max-age=31536000, immutable"
        } else {
            "public, max-age=86400"
        };
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static(value));
    }
    response
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Language {
    En,
    Fi,
}

#[derive(Default, Deserialize)]
struct LanguageQuery {
    lang: Option<String>,
}

impl LanguageQuery {
    /// A query string that does not parse, e.g. one with `lang` repeated, counts
    /// as having no `lang`, so the page falls back to the browser's language.
    fn or_default(query: Result<Query<Self>, QueryRejection>) -> Self {
        query.map(|Query(query)| query).unwrap_or_default()
    }
}

impl Language {
    /// A supported language by its code, e.g. "fi" or "FI".
    fn from_code(code: &str) -> Option<Self> {
        [Self::En, Self::Fi]
            .into_iter()
            .find(|language| code.eq_ignore_ascii_case(language.code()))
    }

    fn from_request(query: &LanguageQuery, headers: &HeaderMap) -> Self {
        match query.lang.as_deref() {
            Some(code) => Self::from_code(code).unwrap_or(Self::En),
            None => Self::from_accept_language(headers),
        }
    }

    fn from_accept_language(headers: &HeaderMap) -> Self {
        let Some(value) = headers.get(header::ACCEPT_LANGUAGE) else {
            return Self::En;
        };
        let Ok(value) = value.to_str() else {
            return Self::En;
        };

        value
            .split(',')
            .enumerate()
            .filter_map(|(position, entry)| {
                let mut parts = entry.trim().split(';');
                let range = parts.next()?.trim();
                let language = if range == "*" {
                    Self::En
                } else {
                    Self::from_code(range.split('-').next()?)?
                };
                let quality = parts
                    .find_map(|part| {
                        let (name, value) = part.trim().split_once('=')?;
                        name.trim()
                            .eq_ignore_ascii_case("q")
                            .then(|| value.trim().parse::<f32>().ok())
                            .flatten()
                    })
                    .unwrap_or(1.0);

                (quality > 0.0 && quality <= 1.0).then_some((language, quality, position))
            })
            .max_by(
                |(_, left_quality, left_position), (_, right_quality, right_position)| {
                    left_quality
                        .total_cmp(right_quality)
                        .then_with(|| right_position.cmp(left_position))
                },
            )
            .map_or(Self::En, |(language, _, _)| language)
    }

    fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Fi => "fi",
        }
    }

    /// Open Graph locale, e.g. for link previews.
    fn locale(self) -> &'static str {
        match self {
            Self::En => "en_US",
            Self::Fi => "fi_FI",
        }
    }
}

struct Translations {
    site_title: &'static str,
    description: &'static str,
    /// The description when the front page offers the course
    description_courses: &'static str,
    /// The front page's title with the courses, for search engines and the
    /// browser's tab; the page itself shows `site_title`
    search_title: &'static str,
    /// The same of the introduction at /about, and its description
    about_search_title: &'static str,
    about_description: &'static str,
    /// The front page's words on the courses, once they are on offer
    course_intro: &'static str,
    /// The word of `course_intro` that links to the courses
    course_intro_link: &'static str,
    /// The private classes after the course
    classes_also: &'static str,
    quote_first_line: &'static str,
    quote_second_line: &'static str,
    quote_attribution: &'static str,
    language_label: &'static str,
    bio: &'static str,
    blog_link: &'static str,
    tai_chi: &'static str,
    teachers: &'static str,
    rami_link: &'static str,
    association_link: &'static str,
    master_link: &'static str,
    classes: &'static str,
    booking: &'static str,
    /// What is the teacher's own, and what AI helps with, shown with the
    /// courses
    ai_note: &'static str,
    email_link: &'static str,
    email_subject: &'static str,
    profile_alt: &'static str,
    not_found_title: &'static str,
    not_found: &'static str,
    front_page_link: &'static str,
    business_id_label: &'static str,
    lessons_title: &'static str,
    movement: &'static str,
    movements: &'static str,
    free: &'static str,
    quiz_answer: &'static str,
    quiz_wrong: &'static str,
    /// Under a question answered wrong.
    quiz_wrong_question: &'static str,
    quiz_right: &'static str,
    quiz_choose: &'static str,
    /// What screen readers call each list of an answer in any order
    quiz_place: &'static str,
    /// For keyboards and screen readers, first on every page
    skip_link: &'static str,
    /// The header's button changing the theme, by the one it changes to
    to_light_theme: &'static str,
    to_dark_theme: &'static str,
    /// Questions added to a lesson after the member passed it: the heading
    /// over them on the lesson, and the note in the list of lessons
    new_question: &'static str,
    new_questions: &'static str,
    /// On the course's and a set's page: where the new questions are
    new_question_in: &'static str,
    new_questions_from: &'static str,
    /// Practicing the names of the movements passed, see names.rs; {name}
    /// is a movement's name in the form shown
    names_title: &'static str,
    /// What opens a set's intro, folded once the set is started.
    set_intro_toggle: &'static str,
    quiz_answers_toggle: &'static str,
    names_link: &'static str,
    names_intro: &'static str,
    names_too_few: &'static str,
    names_which: &'static str,
    names_characters: &'static str,
    names_pinyin: &'static str,
    names_right: &'static str,
    names_wrong: &'static str,
    names_score: &'static str,
    names_again: &'static str,
    /// Under a movement's lesson, the way to the blog's posts on it; the
    /// movement's {name} where the language has a place for it
    blog_posts: &'static str,
    blog_posts_exercise: &'static str,
    /// Under an open lesson; {email} is a link to write to the teacher
    ask_teacher: &'static str,
    ask_teacher_link: &'static str,
    /// The subject of that email, before the lesson's name
    ask_subject: &'static str,
    after_lessons: &'static str,
    next_lesson: &'static str,
    /// Besides Next, on to a later lesson this one opens early
    opens_early: &'static str,
    login_title: &'static str,
    register_title: &'static str,
    email_label: &'static str,
    login_intro: &'static str,
    register_intro: &'static str,
    send_link: &'static str,
    no_account: &'static str,
    have_account: &'static str,
    link_sent_title: &'static str,
    link_sent_login: &'static str,
    link_sent_register: &'static str,
    invalid_email: &'static str,
    send_again: &'static str,
    trap_label: &'static str,
    registering_paused_title: &'static str,
    registering_paused: &'static str,
    confirm_intro: &'static str,
    link_expired: &'static str,
    new_link: &'static str,
    account_title: &'static str,
    logged_in_as: &'static str,
    logout: &'static str,
    other_device: &'static str,
    other_devices: &'static str,
    logout_others: &'static str,
    account_inline: &'static str,
    reminders_title: &'static str,
    reminders_info: &'static str,
    reminders_are_on: &'static str,
    reminders_are_off: &'static str,
    reminders_turn_on: &'static str,
    reminders_turn_off: &'static str,
    reminders_offer: &'static str,
    /// After pressing the button above, under a class
    reminders_turned_on: &'static str,
    /// On the page a reminder's link opens
    reminders_off_intro: &'static str,
    reminders_turned_off: &'static str,
    reminders_unknown: &'static str,
    data_title: &'static str,
    data_info: &'static str,
    data_download: &'static str,
    delete_title: &'static str,
    delete_info: &'static str,
    delete_confirm: &'static str,
    account_deleted: &'static str,
    done: &'static str,
    locked: &'static str,
    open: &'static str,
    needs_login: &'static str,
    login_inline: &'static str,
    register_inline: &'static str,
    /// For a lesson of a form whose course isn't owned, {course} linked
    /// to the form's offer
    needs_course: &'static str,
    courses_link: &'static str,
    /// The introduction's own page after the launch, in the navigation
    about_title: &'static str,
    needs_previous: &'static str,
    /// The next three say when the next class opens by `{when}`: the word
    /// `tomorrow`, which the page turns into the day and time it opens in
    /// the student's own time, `when_today` or `when_tomorrow`.
    needs_tomorrow: &'static str,
    opens_tomorrow: &'static str,
    pause_today: &'static str,
    /// In place of a class's questions, or its way on, until its video has
    /// been watched to the end
    watch_first_quiz: &'static str,
    watch_first_practice: &'static str,
    /// Told to screen readers when they come while the video repeats
    watched_quiz: &'static str,
    watched_practice: &'static str,
    /// Without scripts, saying a class's video is watched
    watched_button: &'static str,
    tomorrow: &'static str,
    /// "Opens tomorrow" without a time, for the label of an icon.
    opens_tomorrow_label: &'static str,
    when_today: &'static str,
    when_tomorrow: &'static str,
    continue_from: &'static str,
    lesson_done: &'static str,
    /// On a set's last lesson once the whole set is passed, without a text
    /// of the set's own for it
    set_passed: &'static str,
    /// On a set's page once the whole set is passed
    set_passed_short: &'static str,
    server_error_title: &'static str,
    server_error: &'static str,
    /// Under a lesson's first video, see `lessons::render_lesson_text`
    video_unsupported: &'static str,
    /// The buttons under a video
    video_speed: &'static str,
    video_speed_slower: &'static str,
    video_speed_half: &'static str,
    video_repeat: &'static str,
    /// In place of a video for visitors not logged in, see
    /// `lessons::video_placeholder`
    video_placeholder: &'static str,
    lesson_count: &'static str,
    practice_count: &'static str,
    courses_title: &'static str,
    /// A course on the account page, with {set} and {date}
    course_bought: &'static str,
    course_refunded: &'static str,
    /// {courses} linked to the list of courses
    no_courses: &'static str,
    /// The heading of a form's offer, with the course's name {set} and {price}
    course_price: &'static str,
    course_offer: &'static str,
    buy_course: &'static str,
    welcome_title: &'static str,
    course_owned: &'static str,
    course_pending: &'static str,
    payment_unavailable: &'static str,
    private_class: &'static str,
    private_class_link: &'static str,
    terms_title: &'static str,
    privacy_title: &'static str,
    accept_terms: &'static str,
    terms_link: &'static str,
    privacy_link: &'static str,
    accept_terms_needed: &'static str,
    withdrawal_consent: &'static str,
    set_progress: &'static str,
    set_finished: &'static str,
    needs_set: &'static str,
    needs_lesson: &'static str,
}

impl Translations {
    #[expect(clippy::too_many_lines, reason = "every text in both languages")]
    fn for_language(language: Language) -> Self {
        match language {
            Language::En => Self {
                site_title: "Online Tai Chi Teaching",
                description: "Private online Tai Chi teaching. Book a free introductory session.",
                description_courses: "Learn Tai Chi online at your own pace: a course with videos, the first classes free. Private online classes too.",
                search_title: "Online Tai Chi Course",
                about_search_title: "Online Tai Chi Teacher",
                about_description: "I teach Tai Chi online, in courses and in private classes by video call. Book a free introductory session.",
                course_intro: "I teach Tai Chi online as {courses} you take at your own pace. The first classes are free to try.",
                classes_also: "I also offer private online classes that we can personalize to suit your needs. You only need enough space to practice and make a video call at the same time.",
                quote_first_line: "Practice Tai Chi.",
                quote_second_line: "It's good for you.",
                quote_attribution: "Master Tung Chen Wei",
                language_label: "Language",
                bio: "{tai_chi} is my passion, and I write a {blog} about my own experience with the art.",
                blog_link: "blog",
                tai_chi: "Tai Chi",
                teachers: "{rami} is my teacher from {association}, and my master is {master}.",
                rami_link: "Rami Salo",
                association_link: "Tai Chi Chuan ry",
                master_link: "Tung Chen Wei",
                classes: "I offer private online classes that we can personalize to suit your needs. You only need enough space to practice and make a video call at the same time.",
                booking: "Send me an {email} to schedule a free introductory session!",
                ai_note: "The teaching and the videos are my own. I use AI to help develop the site and produce the content. I check everything myself.",
                email_link: "email",
                email_subject: "Interest in Tai Chi Classes",
                profile_alt: "Timo practicing Tai Chi in a garden",
                not_found_title: "Not Found",
                not_found: "The page you are looking for does not exist. Try the {front_page} instead.",
                front_page_link: "front page",
                business_id_label: "Business ID",
                lessons_title: "Courses",
                movement: "Movement",
                movements: "Movements",
                free: "Free",
                quiz_answer: "Answer",
                quiz_wrong: "Not quite. Try again.",
                quiz_wrong_question: "This one isn't right yet.",
                quiz_right: "Right!",
                quiz_choose: "Choose…",
                quiz_place: "Answer {number}",
                skip_link: "Skip to the content",
                to_light_theme: "Light theme",
                to_dark_theme: "Dark theme",
                new_question: "New question",
                new_questions: "New questions",
                new_question_in: "There's a new question for you in {lesson}.",
                new_questions_from: "There are {count} new questions for you. Start from {lesson}.",
                names_title: "Practice the names",
                set_intro_toggle: "Introduction",
                quiz_answers_toggle: "Questions and answers",
                names_link: "Practice the names of the movements you've learned",
                names_intro: "The names of the movements you've passed, in English, in Chinese characters and in pinyin.",
                names_too_few: "Pass a few more movements first, then practice their names here.",
                names_which: "Which movement is {name}?",
                names_characters: "How is {name} written in Chinese characters?",
                names_pinyin: "How is {name} said in Chinese?",
                names_right: "Right",
                names_wrong: "Not quite: {name}",
                names_score: "{right} of {count} right",
                names_again: "New round",
                blog_posts: "Read about {name} in the Tai Chi Wayfarer blog.",
                blog_posts_exercise: "Read about {name} in the Tai Chi Wayfarer blog.",
                ask_teacher: "Is something unclear? Write to {email}.",
                ask_teacher_link: "me",
                ask_subject: "Question",
                after_lessons: "After",
                next_lesson: "Next",
                opens_early: "Or go on to",
                login_title: "Log in",
                register_title: "Register",
                email_label: "Email address",
                login_intro: "Enter your email address, and I'll send you a link to log in.",
                register_intro: "Register with your email address to start the classes. The first classes are free.",
                send_link: "Send the link",
                no_account: "No account yet? {register}.",
                have_account: "Already registered? {login}.",
                link_sent_title: "Check your email",
                link_sent_login: "If there is an account for this address, a link to log in is on its way to it. Look in the spam folder too if it doesn't arrive.",
                link_sent_register: "A link to finish registering is on its way to you. Look in the spam folder too if it doesn't arrive.",
                invalid_email: "Please check the email address.",
                send_again: "Please press the button once more.",
                trap_label: "Leave this empty",
                registering_paused_title: "Registering is paused",
                registering_paused: "So many links to register have been asked for lately that no more go out for now, and none was sent to you. Please try again tomorrow, or write to {email}.",
                confirm_intro: "Press the button to log in.",
                link_expired: "This link has expired or has already been used. {login}.",
                new_link: "Ask for a new link",
                account_title: "Account",
                logged_in_as: "Logged in as",
                logout: "Log out",
                other_device: "You're also logged in on another device or browser, since {date}.",
                other_devices: "You're also logged in on {n} other devices or browsers, the first since {date}.",
                logout_others: "Log out of the other devices",
                account_inline: "account page",
                reminders_title: "Reminders",
                reminders_info: "If you stop partway through a course, I can remind you by email that your next class is waiting: after a week, and once more after a month.",
                reminders_are_on: "The reminders are on.",
                reminders_are_off: "The reminders are off.",
                reminders_turn_on: "Turn the reminders on",
                reminders_turn_off: "Turn the reminders off",
                reminders_offer: "Remind me by email if I forget to come back",
                reminders_turned_on: "I'll remind you by email if you're away for a week. You can turn the reminders off on your {account}.",
                reminders_off_intro: "Press the button to get no more reminders of your next class.",
                reminders_turned_off: "The reminders are off. You can turn them on again on your {account}.",
                reminders_unknown: "This link doesn't work. You can turn the reminders on and off on your {account}.",
                data_title: "Your data",
                data_info: "You can download everything stored about you here as a machine-readable file (JSON): your account, courses, progress and logins. Payment records are kept by Stripe.",
                data_download: "Download your data",
                delete_title: "Delete account",
                delete_info: "Deleting your account removes your email address, your progress and the courses you have bought, for good.",
                delete_confirm: "I want to delete my account",
                account_deleted: "Your account has been deleted.",
                done: "Passed",
                locked: "Locked",
                open: "Open",
                needs_login: "{login} or {register} to start the classes.",
                login_inline: "Log in",
                register_inline: "register",
                needs_course: "This class is part of the {course} course.",
                courses_link: "See the courses",
                course_intro_link: "courses",
                about_title: "About",
                needs_previous: "This class opens when you have passed the one before it.",
                needs_tomorrow: "This class opens {when}. Until then, practice the movements you have learned.",
                opens_tomorrow: "Opens {when}",
                pause_today: "That's all for now. Practice these movements; the next class opens {when}.",
                watch_first_quiz: "The questions appear here once you've watched the video to the end.",
                watch_first_practice: "The class is passed once you've watched the video to the end.",
                watched_quiz: "The questions are now below the video.",
                watched_practice: "The class is passed.",
                watched_button: "I've watched the video",
                tomorrow: "tomorrow",
                opens_tomorrow_label: "Opens tomorrow",
                when_today: "today at {time}",
                when_tomorrow: "tomorrow at {time}",
                continue_from: "Continue from {lesson}.",
                lesson_done: "You have passed this class.",
                set_passed: "Congratulations, you've passed the whole set!",
                set_passed_short: "You've passed the whole set.",
                server_error_title: "Something went wrong",
                server_error: "Please try again in a while.",
                video_unsupported: "Your browser can't play this video.",
                video_speed: "Speed",
                video_speed_slower: "0.75×",
                video_speed_half: "0.5×",
                video_repeat: "Repeat",
                video_placeholder: "{login} or {register} to watch the video.",
                lesson_count: "{count} classes",
                practice_count: "{count} practices",
                courses_title: "Courses",
                course_bought: "{set}: bought on {date}, yours for good.",
                course_refunded: "{set}: bought on {date}, refunded.",
                no_courses: "No courses yet: the free classes are open to you. {courses}.",
                course_price: "{set}: {price}",
                course_offer: "Buy the course once and all its classes are yours for good. The first classes are free to try.",
                buy_course: "Buy for {price}",
                welcome_title: "Thank you!",
                course_owned: "The {set} course is yours. Welcome!",
                course_pending: "Your payment is being processed. The course opens as soon as it is through.",
                payment_unavailable: "The payment service can't be reached right now. Please try again in a while.",
                private_class: "There is also the option of a {class} by video call.",
                private_class_link: "private online class",
                terms_title: "Terms of use",
                privacy_title: "Privacy notice",
                accept_terms: "I accept the {terms} and have read the {privacy}.",
                terms_link: "terms of use",
                privacy_link: "privacy notice",
                accept_terms_needed: "Please accept the terms of use.",
                withdrawal_consent: "I want the course to open right away, and I understand that I then lose my right of withdrawal.",
                set_progress: "{passed} of {total} classes passed",
                set_finished: "Finished",
                needs_set: "Opens when {set} is finished.",
                needs_lesson: "Opens when you have passed {lesson}.",
            },
            Language::Fi => Self {
                site_title: "Taijiopetusta verkossa",
                description: "Yksityistä taijiopetusta verkossa. Varaa maksuton tutustumistunti.",
                description_courses: "Opi taijia verkossa omaan tahtiisi: videokurssi, jonka ensimmäiset oppitunnit ovat maksuttomia. Myös yksityisiä verkkotunteja.",
                search_title: "Taijin verkkokurssi",
                about_search_title: "Taijiopettaja verkossa",
                about_description: "Opetan taijia verkossa kursseilla ja yksityistunneilla videopuheluna. Varaa maksuton tutustumistunti.",
                course_intro: "Opetan taijia {courses}, joilla etenet omaan tahtiisi. Ensimmäiset oppitunnit voit kokeilla maksutta.",
                classes_also: "Tarjoan myös yksityisiä verkkotunteja, joita voimme mukauttaa omiin tarpeisiisi. Tarvitset vain tarpeeksi tilaa, jotta voit harjoitella ja olla samalla videopuhelussa.",
                quote_first_line: "Harjoittele taijia.",
                quote_second_line: "Se on hyväksi sinulle.",
                quote_attribution: "Mestari Tung Chen Wei",
                language_label: "Kieli",
                bio: "Intohimoni on {tai_chi}, ja kirjoitan {blog} omasta kokemuksestani lajin tiimoilta.",
                blog_link: "blogia",
                tai_chi: "taiji",
                teachers: "{rami} on opettajani {association}:stä, ja mestarini on {master}.",
                rami_link: "Rami Salo",
                association_link: "Tai Chi Chuan ry",
                master_link: "Tung Chen Wei",
                classes: "Tarjoan yksityisiä verkkotunteja, joita voimme mukauttaa omiin tarpeisiisi. Tarvitset vain tarpeeksi tilaa, jotta voit harjoitella ja olla samalla videopuhelussa.",
                booking: "Lähetä minulle {email}, niin sovitaan maksuton tutustumistunti!",
                ai_note: "Opetus ja videot ovat omiani. Käytän tekoälyä apuna sivuston kehittämiseen ja sisällön tuottamiseen. Tarkistan kaiken itse.",
                email_link: "sähköpostia",
                email_subject: "Kiinnostusta taijiopetuksesta",
                profile_alt: "Timo harjoittelee taijia puutarhassa",
                not_found_title: "Sivua ei löydy",
                not_found: "Etsimääsi sivua ei ole olemassa. Kokeile {front_page}.",
                front_page_link: "etusivua",
                business_id_label: "Y-tunnus",
                lessons_title: "Kurssit",
                movement: "Liike",
                movements: "Liikkeet",
                free: "Maksuton",
                quiz_answer: "Vastaa",
                quiz_wrong: "Ei aivan. Yritä uudelleen.",
                quiz_wrong_question: "Tämä ei ole vielä oikein.",
                quiz_right: "Oikein!",
                quiz_choose: "Valitse…",
                quiz_place: "Vastaus {number}",
                skip_link: "Siirry sisältöön",
                to_light_theme: "Vaalea teema",
                to_dark_theme: "Tumma teema",
                new_question: "Uusi kysymys",
                new_questions: "Uusia kysymyksiä",
                new_question_in: "Sinulle on uusi kysymys oppitunnilla {lesson}.",
                new_questions_from: "Sinulle on {count} uutta kysymystä. Aloita oppitunnista {lesson}.",
                names_title: "Harjoittele nimiä",
                set_intro_toggle: "Johdanto",
                quiz_answers_toggle: "Kysymykset ja vastaukset",
                names_link: "Harjoittele oppimiesi liikkeiden nimiä",
                names_intro: "Läpäisemiesi liikkeiden nimet suomeksi, kiinalaisin merkein ja pinyinillä.",
                names_too_few: "Läpäise ensin vielä muutama liike, niin voit harjoitella niiden nimiä täällä.",
                names_which: "Mikä liike on {name}?",
                names_characters: "Miten {name} kirjoitetaan kiinalaisin merkein?",
                names_pinyin: "Miten {name} sanotaan kiinaksi?",
                names_right: "Oikein",
                names_wrong: "Ei aivan: {name}",
                names_score: "{right}/{count} oikein",
                names_again: "Uusi kierros",
                blog_posts: "Lue lisää liikkeestä {name} Tai Chi Wayfarer\u{a0}-\u{2060}blogista (englanniksi).",
                blog_posts_exercise: "Lue lisää harjoituksesta {name} Tai Chi Wayfarer\u{a0}-\u{2060}blogista (englanniksi).",
                ask_teacher: "Jäikö jokin epäselväksi? Kirjoita {email}.",
                ask_teacher_link: "minulle",
                ask_subject: "Kysymys",
                after_lessons: "Edeltävä liike",
                next_lesson: "Seuraava",
                opens_early: "Tai siirry suoraan",
                login_title: "Kirjaudu sisään",
                register_title: "Rekisteröidy",
                email_label: "Sähköpostiosoite",
                login_intro: "Anna sähköpostiosoitteesi, niin lähetän sinulle linkin, jolla kirjaudut sisään.",
                register_intro: "Rekisteröidy sähköpostiosoitteellasi aloittaaksesi oppitunnit. Ensimmäiset oppitunnit ovat maksuttomia.",
                send_link: "Lähetä linkki",
                no_account: "Eikö sinulla ole vielä tiliä? {register}.",
                have_account: "Oletko jo rekisteröitynyt? {login}.",
                link_sent_title: "Tarkista sähköpostisi",
                link_sent_login: "Jos tällä osoitteella on tili, kirjautumislinkki on matkalla siihen. Katso myös roskapostikansio, jos viestiä ei kuulu.",
                link_sent_register: "Linkki rekisteröitymisen viimeistelyyn on matkalla sinulle. Katso myös roskapostikansio, jos viestiä ei kuulu.",
                invalid_email: "Tarkista sähköpostiosoite.",
                send_again: "Paina painiketta vielä kerran.",
                trap_label: "Jätä tämä tyhjäksi",
                registering_paused_title: "Rekisteröityminen on tauolla",
                registering_paused: "Rekisteröitymislinkkejä on pyydetty viime aikoina niin paljon, ettei niitä nyt lähde enempää, eikä sinullekaan lähetetty linkkiä. Yritä uudelleen huomenna tai kirjoita {email}.",
                confirm_intro: "Kirjaudu sisään painamalla painiketta.",
                link_expired: "Tämä linkki on vanhentunut tai jo käytetty. {login}.",
                new_link: "Pyydä uusi linkki",
                account_title: "Tili",
                logged_in_as: "Kirjautuneena",
                logout: "Kirjaudu ulos",
                other_device: "Olet kirjautuneena myös toisella laitteella tai selaimella {date} alkaen.",
                other_devices: "Olet kirjautuneena myös {n} muulla laitteella tai selaimella, ensimmäisellä {date} alkaen.",
                logout_others: "Kirjaudu ulos muilta laitteilta",
                account_inline: "tilisivullasi",
                reminders_title: "Muistutukset",
                reminders_info: "Jos kurssi jää sinulta kesken, voin muistuttaa sähköpostilla, että seuraava oppituntisi odottaa: viikon kuluttua ja vielä kerran kuukauden kuluttua.",
                reminders_are_on: "Muistutukset ovat päällä.",
                reminders_are_off: "Muistutukset eivät ole päällä.",
                reminders_turn_on: "Ota muistutukset käyttöön",
                reminders_turn_off: "Lopeta muistutukset",
                reminders_offer: "Muistuta sähköpostilla, jos unohdan palata",
                reminders_turned_on: "Muistutan sinua sähköpostilla, jos olet viikon poissa. Voit lopettaa muistutukset {account}.",
                reminders_off_intro: "Paina painiketta, niin et saa enää muistutuksia seuraavasta oppitunnistasi.",
                reminders_turned_off: "Muistutukset on lopetettu. Voit ottaa ne uudelleen käyttöön {account}.",
                reminders_unknown: "Tämä linkki ei toimi. Voit ottaa muistutukset käyttöön ja lopettaa ne {account}.",
                data_title: "Tietosi",
                data_info: "Voit ladata kaikki sinusta täällä tallennetut tiedot koneluettavana tiedostona (JSON): tilisi, kurssisi, edistymisesi ja kirjautumisesi. Maksutiedot säilyttää Stripe.",
                data_download: "Lataa tietosi",
                delete_title: "Poista tili",
                delete_info: "Tilin poistaminen poistaa sähköpostiosoitteesi, edistymisesi ja ostamasi kurssit pysyvästi.",
                delete_confirm: "Haluan poistaa tilini",
                account_deleted: "Tilisi on poistettu.",
                done: "Läpäisty",
                locked: "Lukittu",
                open: "Avoinna",
                needs_login: "{login} tai {register} aloittaaksesi oppitunnit.",
                login_inline: "Kirjaudu sisään",
                register_inline: "rekisteröidy",
                needs_course: "Tämä oppitunti kuuluu kurssiin {course}.",
                courses_link: "Katso kurssit",
                course_intro_link: "verkkokursseilla",
                about_title: "Tietoa",
                needs_previous: "Tämä oppitunti avautuu, kun olet läpäissyt sitä edeltävän.",
                needs_tomorrow: "Tämä oppitunti avautuu {when}. Harjoittele siihen asti oppimiasi liikkeitä.",
                opens_tomorrow: "Avautuu {when}",
                pause_today: "Tämä riittää tältä erää. Harjoittele näitä liikkeitä; seuraava oppitunti avautuu {when}.",
                watch_first_quiz: "Kysymykset tulevat tähän, kun olet katsonut videon loppuun.",
                watch_first_practice: "Oppitunti merkitään läpäistyksi, kun olet katsonut videon loppuun.",
                watched_quiz: "Kysymykset ovat nyt videon alla.",
                watched_practice: "Oppitunti on läpäisty.",
                watched_button: "Olen katsonut videon",
                tomorrow: "huomenna",
                opens_tomorrow_label: "Avautuu huomenna",
                when_today: "tänään klo {time}",
                when_tomorrow: "huomenna klo {time}",
                continue_from: "Jatka oppitunnista {lesson}.",
                lesson_done: "Olet läpäissyt tämän oppitunnin.",
                set_passed: "Onnittelut, olet läpäissyt koko sarjan!",
                set_passed_short: "Olet läpäissyt koko sarjan.",
                server_error_title: "Jokin meni vikaan",
                server_error: "Yritä hetken päästä uudelleen.",
                video_unsupported: "Selaimesi ei pysty toistamaan tätä videota.",
                video_speed: "Nopeus",
                video_speed_slower: "0,75×",
                video_speed_half: "0,5×",
                video_repeat: "Toista jatkuvasti",
                video_placeholder: "{login} tai {register} katsoaksesi videon.",
                lesson_count: "{count} oppituntia",
                practice_count: "{count} harjoitusta",
                courses_title: "Kurssit",
                course_bought: "{set}: ostettu {date}, sinun pysyvästi.",
                course_refunded: "{set}: ostettu {date}, hyvitetty.",
                no_courses: "Ei vielä kursseja: maksuttomat oppitunnit ovat avoinna. {courses}.",
                course_price: "{set}: {price}",
                course_offer: "Osta kurssi kerran, ja kaikki sen oppitunnit ovat sinun pysyvästi. Ensimmäiset oppitunnit voit kokeilla maksutta.",
                buy_course: "Osta: {price}",
                welcome_title: "Kiitos!",
                course_owned: "Kurssi {set} on nyt sinun. Tervetuloa!",
                course_pending: "Maksuasi käsitellään. Kurssi avautuu heti, kun maksu on mennyt läpi.",
                payment_unavailable: "Maksupalveluun ei juuri nyt saada yhteyttä. Yritä hetken päästä uudelleen.",
                private_class: "Voit myös varata {class} videopuheluna.",
                private_class_link: "yksityisen verkko-oppitunnin",
                terms_title: "Käyttöehdot",
                privacy_title: "Tietosuojaseloste",
                accept_terms: "Hyväksyn {terms} ja olen lukenut {privacy}.",
                terms_link: "käyttöehdot",
                privacy_link: "tietosuojaselosteen",
                accept_terms_needed: "Hyväksy käyttöehdot.",
                withdrawal_consent: "Haluan kurssin avautuvan heti ja ymmärrän, että menetän silloin peruuttamisoikeuteni.",
                set_progress: "{passed}/{total} oppituntia läpäisty",
                set_finished: "Suoritettu",
                needs_set: "Avautuu, kun {set} on suoritettu.",
                needs_lesson: "Avautuu, kun {lesson} on läpäisty.",
            },
        }
    }
}

enum Segment<'a> {
    Text(&'a str),
    Link { href: &'a str, label: &'a str },
}

/// Render translated text with a closed set of named links; all text and attributes are Maud-escaped.
fn linked_markup<'a>(template: &'a str, links: &'a [(&'a str, &'a str, &'a str)]) -> Markup {
    let mut segments = Vec::new();
    let mut rest = template;

    while let Some(start) = rest.find('{') {
        let Some(end_offset) = rest[start + 1..].find('}') else {
            break;
        };
        let end = start + 1 + end_offset;

        if start > 0 {
            segments.push(Segment::Text(&rest[..start]));
        }

        let key = &rest[start + 1..end];
        if let Some((_, href, label)) = links.iter().find(|(name, _, _)| *name == key) {
            segments.push(Segment::Link { href, label });
        } else {
            segments.push(Segment::Text(&rest[start..=end]));
        }

        rest = &rest[end + 1..];
    }

    if !rest.is_empty() {
        segments.push(Segment::Text(rest));
    }

    html! {
        @for segment in segments {
            @match segment {
                Segment::Text(text) => (text),
                Segment::Link { href, label } => a href=(href) { (label) },
            }
        }
    }
}

/// Latin subsets of the fonts used above the fold, see `@font-face` in styles.css.
const PRELOADED_FONTS: &[&str] = &[
    "/static/fonts/nunito-latin.woff2",
    "/static/fonts/electrolize-latin.woff2",
    "/static/fonts/gloria-hallelujah-latin.woff2",
];

/// Seconds the logo takes to turn once; the same as `.logo`'s animation in
/// styles.css, which has a `phase-<n>` class for each second of the turn.
const LOGO_TURN_SECONDS: u64 = 90;

/// The class starting the logo's turn where the clock has it now, so it keeps
/// turning from page to page instead of starting over on each.
fn logo_phase(now: std::time::SystemTime) -> String {
    let millis = now
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis());
    let seconds = (millis + 500) / 1000 % u128::from(LOGO_TURN_SECONDS);
    format!("logo phase-{seconds}")
}

/// The site's name, leading to the front page, and what it offers.
fn site_name(language: Language, t: &Translations) -> Markup {
    html! {
        a href={ "/?lang=" (language.code()) } { (SITE_NAME) }
        span.site-tagline { span.tagline-separator { " · " } (t.site_title) }
    }
}

/// The button changing between the light and dark themes: a sun in the dark
/// one, a moon in the light. Hidden until dist/theme.js makes it work.
fn theme_toggle(t: &Translations) -> Markup {
    html! {
        button #theme-toggle .theme-toggle type="button" hidden
            data-to-light=(t.to_light_theme) data-to-dark=(t.to_dark_theme) {
            svg.sun viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"
                stroke-linecap="round" aria-hidden="true" {
                circle cx="12" cy="12" r="4" {}
                path d="M12 2v2M12 20v2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M2 12h2M20 12h2M4.9 19.1l1.4-1.4M17.7 6.3l1.4-1.4" {}
            }
            svg.moon viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"
                stroke-linejoin="round" aria-hidden="true" {
                path d="M21 12.8A9 9 0 1 1 11.2 3a7 7 0 0 0 9.8 9.8z" {}
            }
        }
    }
}

/// `path` is the page's own path, for the links to it in each language.
/// Every page starts with the same header: the logo on the left, and
/// beside it the choice of language, as all else depends on it, above the
/// site's name; on the `front_page`, the name is the page's heading. Under
/// the line, `under_line`: the links on members' pages, the account's
/// links on the right, under the logo. Master Tung's words close every
/// page, in the footer.
fn layout(
    language: Language,
    t: &Translations,
    path: &str,
    page_title: &str,
    (head, front_page, site_info): (&Markup, bool, bool),
    under_line: &Markup,
    content: &Markup,
) -> Markup {
    html! {
        (DOCTYPE)
        html lang=(language.code()) {
            head {
                meta charset="utf-8";
                title { (page_title) " ☯ " (SITE_NAME) }
                meta name="viewport" content="width=device-width, initial-scale=1";
                link href=(assets::url("styles.css")) rel="stylesheet";
                // Not deferred: a theme chosen earlier is set before the page
                // is first drawn.
                script src=(assets::url("theme.js")) {}
                // The .ico for browsers without SVG icons; sizes keeps others from preferring it.
                link rel="icon" href="/favicon.ico" sizes="32x32";
                link rel="icon" href=(assets::url("favicon.svg")) type="image/svg+xml";
                link rel="apple-touch-icon" href=(assets::url("apple-touch-icon.png"));
                // Fetch the first screen's fonts together with the stylesheet instead of
                // after it. The URLs must match what styles.css resolves to.
                @for font in PRELOADED_FONTS {
                    link rel="preload" href=(font) as="font" type="font/woff2" crossorigin;
                }
                (head)
                @if content.0.contains(r#"class="video-tools""#) {
                    script src=(assets::url("video-tools.js")) defer {}
                }
            }
            body {
                // Seen only when the keyboard gets to it: past the links
                // that are the same on every page.
                a.skip-link href="#content" { (t.skip_link) }
                // The logo, as high as the language and the site's name
                // beside it together; the front page has the name as its
                // heading. Under the line, `under_line`.
                header.compact {
                    // The logo before the name, leading to the front page as
                    // the name does; the name's link is the one for keyboards
                    // and screen readers. The same file is the favicon, so
                    // the logo is kept in one place.
                    a.logo-link href={ "/?lang=" (language.code()) } tabindex="-1" aria-hidden="true" {
                        div class=(logo_phase(std::time::SystemTime::now())) { (PreEscaped(include_str!("../dist/favicon.svg"))) }
                    }
                    div.header-text {
                        // The language first: the current one as plain text.
                        nav.languages aria-label=(t.language_label) {
                            a href={ (path) "?lang=en" } lang="en" aria-current=[(language == Language::En).then_some("page")] { "In English" }
                            " · "
                            a href={ (path) "?lang=fi" } lang="fi" aria-current=[(language == Language::Fi).then_some("page")] { "suomeksi" }
                        }
                        @if front_page {
                            h1.site-name { (site_name(language, t)) }
                        } @else {
                            p.site-name { (site_name(language, t)) }
                        }
                    }
                    (theme_toggle(t))
                }
                div.masthead {
                    (under_line)
                }
                main #content tabindex="-1" {
                    (content)
                }
                // With `site_info` (the account page): the terms, the
                // privacy notice and who runs the site, on the left; on
                // other pages, Master Tung's words, on the right.
                footer {
                    @if site_info {
                        div.site-info {
                            p.legal-links {
                                a href={ "/terms?lang=" (language.code()) } { (t.terms_title) }
                                " · "
                                a href={ "/privacy?lang=" (language.code()) } { (t.privacy_title) }
                            }
                            p.operator { "Taiji-Timo · " (t.business_id_label) " 2212553-3" }
                        }
                    } @else {
                        (quote(t))
                    }
                }
            }
        }
    }
}

/// What the front page needs: the site's address.
#[derive(Clone)]
struct Front {
    site_url: Arc<str>,
}

/// The front page's section on who teaches: the photo, the blog and the
/// teachers.
fn who_am_i(t: &Translations) -> Markup {
    let bio_links = [
        (
            "tai_chi",
            "https://en.wikipedia.org/wiki/Tai_chi",
            t.tai_chi,
        ),
        ("blog", "https://www.taichiwayfarer.com", t.blog_link),
    ];
    let teacher_links = [
        (
            "rami",
            "https://www.facebook.com/taichichuanboscofalconeria/",
            t.rami_link,
        ),
        ("association", "https://taichichuan.fi", t.association_link),
        ("master", "http://tungtaichi.com", t.master_link),
    ];
    html! {
        p { (linked_markup(t.bio, &bio_links)) " " (linked_markup(t.teachers, &teacher_links)) }
    }
}

/// The teacher's photo, floated at the right of the introduction's
/// paragraphs.
/// Shown 9rem (144 CSS px) wide: 288 px for 1x and 2x screens, 432 px for 3x.
fn profile(t: &Translations) -> Markup {
    html! {
        img .profile
            src=(assets::url("img/profile.jpg"))
            srcset={ (assets::url("img/profile.jpg")) " 2x, " (assets::url("img/profile-432.jpg")) " 3x" }
            width="288" height="288" alt=(t.profile_alt);
    }
}

/// For search engines and link previews: the page at `path` in each
/// language, its `title` and `description`, and the photo. Each language
/// has its own URL; the plain path picks one from the browser's languages.
pub(crate) fn sharing_head(
    site_url: &str,
    language: Language,
    t: &Translations,
    (path, title, description): (&str, &str, &str),
) -> Markup {
    let page_url = |language: Language| format!("{site_url}{path}?lang={}", language.code());
    html! {
        meta name="description" content=(description);
        link rel="canonical" href=(page_url(language));
        @for alternate in [Language::En, Language::Fi] {
            link rel="alternate" hreflang=(alternate.code()) href=(page_url(alternate));
        }
        link rel="alternate" hreflang="x-default" href={ (site_url) (path) };
        meta property="og:type" content="website";
        meta property="og:site_name" content=(SITE_NAME);
        meta property="og:title" content=(title);
        meta property="og:description" content=(description);
        meta property="og:url" content=(page_url(language));
        meta property="og:locale" content=(language.locale());
        // The largest crop in the repository; previews show larger images better.
        meta property="og:image" content={ (site_url) (assets::url("img/profile-432.jpg")) };
        meta property="og:image:width" content="432";
        meta property="og:image:height" content="432";
        meta property="og:image:alt" content=(t.profile_alt);
    }
}

/// Search engines may read every page, so that they see which ones ask not
/// to be indexed; and where the sitemap is.
fn robots(site_url: &str) -> String {
    format!("User-agent: *\nAllow: /\n\nSitemap: {site_url}/sitemap.xml\n")
}

/// The pages at `paths` in each language, by the addresses that
/// `sharing_head` calls canonical.
fn sitemap(site_url: &str, paths: &[String]) -> String {
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n",
    );
    for path in paths {
        for language in [Language::En, Language::Fi] {
            xml.push_str("  <url><loc>");
            xml.push_str(site_url);
            xml.push_str(path);
            xml.push_str("?lang=");
            xml.push_str(language.code());
            xml.push_str("</loc></url>\n");
        }
    }
    xml.push_str("</urlset>\n");
    xml
}

/// Master Tung's words, in every page's footer.
fn quote(t: &Translations) -> Markup {
    html! {
        figure.quote {
            blockquote {
                span.keep-together { (t.quote_first_line) }
                " "
                span.keep-together { (t.quote_second_line) }
            }
            figcaption { "— " (t.quote_attribution) }
        }
    }
}

/// The introduction: what's on offer first, the courses once they are
/// (`courses_offered`) and the private classes, then who teaches it.
/// The teacher's address, for booking a private class and asking about a
/// lesson.
const TEACHER_EMAIL: &str = "timo@taichichuan.mobi";

/// An email to the teacher, its subject filled in.
pub(crate) fn teacher_mailto(subject: &str) -> String {
    let subject = urlencoding::encode(subject);
    format!("mailto:{TEACHER_EMAIL}?subject={subject}")
}

/// An email to book a private class.
pub(crate) fn booking_mailto(t: &Translations) -> String {
    teacher_mailto(t.email_subject)
}

pub(crate) fn intro_sections(
    t: &Translations,
    language: Language,
    courses_offered: bool,
) -> Markup {
    let mailto = booking_mailto(t);
    let booking_links = [("email", mailto.as_str(), t.email_link)];
    // The courses are the front page once they are on offer.
    let courses_href = format!("/?lang={}", language.code());
    // Who teaches first, then what's on offer, without headings: the page
    // is all about the one teacher.
    html! {
        (profile(t))
        (who_am_i(t))
        // What's on offer in one paragraph: the courses, the private
        // classes and how to book one, where the courses' page links to.
        p #private-classes {
            @if courses_offered {
                (linked_markup(t.course_intro, &[("courses", &courses_href, t.course_intro_link)]))
                " " (t.classes_also)
            } @else {
                (t.classes)
            }
            " " (linked_markup(t.booking, &booking_links))
        }
        @if courses_offered {
            p { (t.ai_note) }
        }
    }
}

/// The introduction as the front page of a site without the courses; with
/// them, the courses are the front page and the introduction is a members'
/// page at /about, see `members::router`.
async fn index(
    State(Front { site_url }): State<Front>,
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    let path = "/";
    let language = Language::from_request(&LanguageQuery::or_default(query), &headers);
    let t = Translations::for_language(language);
    let title = t.site_title;

    (
        [(header::VARY, "Accept-Language")],
        layout(
            language,
            &t,
            path,
            title,
            (
                &sharing_head(&site_url, language, &t, (path, title, t.description)),
                true,
                // The terms and the privacy notice are served with the courses.
                false,
            ),
            &html! {},
            &intro_sections(&t, language, false),
        ),
    )
        .into_response()
}

pub(crate) async fn handler_404(
    query: Result<Query<LanguageQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Response {
    not_found(Language::from_request(
        &LanguageQuery::or_default(query),
        &headers,
    ))
}

fn not_found(language: Language) -> Response {
    let t = Translations::for_language(language);
    let front_page_href = format!("/?lang={}", language.code());
    let front_page_links = [("front_page", front_page_href.as_str(), t.front_page_link)];

    (
        StatusCode::NOT_FOUND,
        [(header::VARY, "Accept-Language")],
        layout(
            language,
            &t,
            "/",
            t.not_found_title,
            (&html! {}, false, false),
            &html! {},
            &html! {
                h2 { (t.not_found_title) }
                p { (linked_markup(t.not_found, &front_page_links)) }
            },
        ),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, http::HeaderValue, http::Request};
    use tower::ServiceExt;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// With a trailing slash, which `app` removes.
    const TEST_SITE_URL: &str = "https://example.test/";

    fn accept_language(value: &'static str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT_LANGUAGE, HeaderValue::from_static(value));
        headers
    }

    fn query(lang: Option<&str>) -> LanguageQuery {
        LanguageQuery {
            lang: lang.map(str::to_string),
        }
    }

    #[test]
    fn logo_starts_where_the_clock_has_it() {
        use std::time::{Duration, UNIX_EPOCH};
        let at = |millis| logo_phase(UNIX_EPOCH + Duration::from_millis(millis));
        assert_eq!(at(0), "logo phase-0");
        assert_eq!(at(1_499), "logo phase-1");
        assert_eq!(at(1_500), "logo phase-2");
        assert_eq!(at(89_600), "logo phase-0");
        assert_eq!(at(90_000 * 1_000 + 30_000), "logo phase-30");
    }

    #[test]
    fn styles_have_each_logo_phase() {
        let styles = include_str!("../dist/styles.css");
        assert!(styles.contains(&format!(
            "animation: spin {LOGO_TURN_SECONDS}s linear infinite"
        )));
        for second in 1..LOGO_TURN_SECONDS {
            let rule = format!(".logo.phase-{second} {{ animation-delay: -{second}s; }}");
            assert!(styles.contains(&rule), "{rule}");
        }
    }

    #[test]
    fn light_theme_is_the_same_chosen_or_from_the_system() -> TestResult {
        let styles = include_str!("../dist/styles.css");
        let declarations = |selector: &str| -> Result<Vec<&str>, String> {
            let (_, rest) = styles.split_once(selector).ok_or(selector)?;
            let (block, _) = rest.split_once('}').ok_or(selector)?;
            Ok(block
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .collect())
        };
        let system = declarations(r#":root:not([data-theme="dark"]) {"#)?;
        let chosen = declarations(r#":root[data-theme="light"] {"#)?;
        assert!(system.contains(&"color-scheme: light;"));
        assert_eq!(system, chosen);
        // Every color of the dark theme has its light one.
        for line in declarations("\n:root {")? {
            if let Some((name, _)) = line.split_once(':').filter(|_| line.starts_with("--")) {
                let light = format!("{name}: ");
                assert!(chosen.iter().any(|line| line.starts_with(&light)), "{name}");
            }
        }
        Ok(())
    }

    fn assert_accept_language(value: &'static str, expected: Language) {
        assert!(
            Language::from_accept_language(&accept_language(value)) == expected,
            "Accept-Language {value:?} should resolve to {:?}",
            expected.code()
        );
    }

    #[test]
    fn accept_language_missing_defaults_to_english() {
        assert_eq!(
            Language::from_accept_language(&HeaderMap::new()),
            Language::En
        );
    }

    #[test]
    fn accept_language_picks_supported_language() {
        assert_accept_language("fi", Language::Fi);
        assert_accept_language("en", Language::En);
        assert_accept_language("FI", Language::Fi);
        assert_accept_language("fi-FI", Language::Fi);
        assert_accept_language("fi-FI,fi;q=0.9,en;q=0.8", Language::Fi);
        assert_accept_language("en-US,en;q=0.9,fi;q=0.8", Language::En);
    }

    #[test]
    fn accept_language_prefers_highest_quality() {
        assert_accept_language("en;q=0.5, fi;q=0.8", Language::Fi);
        assert_accept_language("fi;q=0.3, en;q=0.4", Language::En);
        assert_accept_language("fi ; q = 0.9 , en ; q = 0.1", Language::Fi);
    }

    #[test]
    fn accept_language_breaks_ties_by_position() {
        assert_accept_language("fi;q=0.8, en;q=0.8", Language::Fi);
        assert_accept_language("en, fi", Language::En);
    }

    #[test]
    fn accept_language_skips_unsupported_languages() {
        assert_accept_language("sv,fi;q=0.5", Language::Fi);
        assert_accept_language("de,sv", Language::En);
    }

    #[test]
    fn accept_language_ignores_out_of_range_quality() {
        assert_accept_language("fi;q=0", Language::En);
        assert_accept_language("fi;q=0,en", Language::En);
        assert_accept_language("fi;q=2", Language::En);
        assert_accept_language("fi;q=-1", Language::En);
    }

    #[test]
    fn accept_language_wildcard_resolves_to_english() {
        assert_accept_language("*", Language::En);
        assert_accept_language("*, fi;q=0.5", Language::En);
        assert_accept_language("*;q=0.1, fi", Language::Fi);
    }

    #[test]
    fn accept_language_treats_unparsable_quality_as_one() {
        assert_accept_language("en;q=0.9, fi;q=abc", Language::Fi);
    }

    #[test]
    fn accept_language_non_ascii_header_defaults_to_english() -> TestResult {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT_LANGUAGE, HeaderValue::from_bytes(b"fi\xff")?);
        assert_eq!(Language::from_accept_language(&headers), Language::En);
        Ok(())
    }

    #[test]
    fn flag_is_enabled_when_set_and_not_false() {
        assert!(flag_enabled(Some("")));
        assert!(flag_enabled(Some("1")));
        assert!(flag_enabled(Some("true")));
        assert!(!flag_enabled(None));
        assert!(!flag_enabled(Some("0")));
        assert!(!flag_enabled(Some("false")));
    }

    #[test]
    fn language_from_code_round_trips_and_ignores_case() {
        for language in [Language::En, Language::Fi] {
            assert_eq!(Language::from_code(language.code()), Some(language));
        }
        assert_eq!(Language::from_code("FI"), Some(Language::Fi));
        assert!(Language::from_code("sv").is_none());
        assert!(Language::from_code("").is_none());
        assert!(Language::from_code("*").is_none());
    }

    #[test]
    fn query_parameter_overrides_accept_language() {
        let finnish = accept_language("fi");
        let english = accept_language("en");
        assert_eq!(
            Language::from_request(&query(Some("en")), &finnish),
            Language::En
        );
        assert_eq!(
            Language::from_request(&query(Some("fi")), &english),
            Language::Fi
        );
        assert_eq!(
            Language::from_request(&query(Some("FI")), &english),
            Language::Fi
        );
        assert_eq!(Language::from_request(&query(None), &finnish), Language::Fi);
    }

    #[test]
    fn unknown_query_language_falls_back_to_english_not_header() {
        let finnish = accept_language("fi");
        assert_eq!(
            Language::from_request(&query(Some("sv")), &finnish),
            Language::En
        );
        assert_eq!(
            Language::from_request(&query(Some("")), &finnish),
            Language::En
        );
    }

    #[test]
    fn linked_markup_replaces_placeholders_with_links() {
        let links = [("a", "https://a.example", "A"), ("b", "/b", "B")];
        let markup = linked_markup("x {a} y {b}{a} z", &links);
        assert_eq!(
            markup.into_string(),
            r#"x <a href="https://a.example">A</a> y <a href="/b">B</a><a href="https://a.example">A</a> z"#
        );
    }

    #[test]
    fn linked_markup_without_placeholders_is_plain_text() {
        assert_eq!(linked_markup("plain", &[]).into_string(), "plain");
        assert_eq!(linked_markup("", &[]).into_string(), "");
    }

    #[test]
    fn linked_markup_keeps_unknown_and_unclosed_placeholders() {
        let links = [("a", "/a", "A")];
        assert_eq!(
            linked_markup("{missing} {a}", &links).into_string(),
            r#"{missing} <a href="/a">A</a>"#
        );
        assert_eq!(
            linked_markup("{a} {open", &links).into_string(),
            r#"<a href="/a">A</a> {open"#
        );
    }

    #[test]
    fn linked_markup_escapes_text_href_and_label() {
        let links = [("a", r#"/?x="1"&y"#, "<b>")];
        assert_eq!(
            linked_markup("<i>{a}</i>", &links).into_string(),
            r#"&lt;i&gt;<a href="/?x=&quot;1&quot;&amp;y">&lt;b&gt;</a>&lt;/i&gt;"#
        );
    }

    async fn get(
        uri: &str,
        accept_language: Option<&'static str>,
    ) -> Result<(StatusCode, HeaderMap, String), Box<dyn std::error::Error>> {
        get_from(
            app(Path::new("dist"), false, TEST_SITE_URL, None),
            uri,
            accept_language,
        )
        .await
    }

    async fn get_from(
        app: Router,
        uri: &str,
        accept_language: Option<&'static str>,
    ) -> Result<(StatusCode, HeaderMap, String), Box<dyn std::error::Error>> {
        let mut request = Request::builder().uri(uri);
        if let Some(value) = accept_language {
            request = request.header(header::ACCEPT_LANGUAGE, value);
        }
        let response = app.oneshot(request.body(Body::empty())?).await?;
        let status = response.status();
        let headers = response.headers().clone();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        Ok((status, headers, String::from_utf8_lossy(&body).into_owned()))
    }

    #[tokio::test]
    async fn index_renders_english_by_default() -> TestResult {
        let (status, headers, body) = get("/", None).await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::VARY], "Accept-Language");
        assert!(
            headers[header::CONTENT_TYPE]
                .to_str()?
                .starts_with("text/html")
        );
        assert!(body.starts_with("<!DOCTYPE html>"));
        assert!(body.contains(r#"<head><meta charset="utf-8"><title>"#));
        assert!(!body.contains("X-UA-Compatible"));
        assert!(
            body.contains(
                r#" width="288" height="288" alt="Timo practicing Tai Chi in a garden">"#
            )
        );
        assert!(
            body.contains("</blockquote><figcaption>— Master Tung Chen Wei</figcaption></figure>")
        );
        assert!(body.contains(r#"<html lang="en">"#));
        assert!(body.contains("<title>Online Tai Chi Teaching ☯ TaiChiChuan.mobi</title>"));
        assert!(body.contains(r#"<footer><figure class="quote">"#));
        assert!(
            !body.contains("role='banner'"),
            "<header> is already the banner landmark"
        );
        assert!(body.contains("<div class=\"logo phase-"));
        assert!(body.contains(
            "\"><svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 360 360' aria-hidden='true'"
        ));
        assert!(
            !body.contains("fonts.googleapis.com") && !body.contains("fonts.gstatic.com"),
            "fonts are self-hosted"
        );
        Ok(())
    }

    #[tokio::test]
    async fn index_renders_finnish_from_query_or_header() -> TestResult {
        for (uri, accept) in [("/?lang=fi", None), ("/", Some("fi-FI,fi;q=0.9"))] {
            let (status, _, body) = get(uri, accept).await?;
            assert_eq!(status, StatusCode::OK);
            assert!(body.contains(r#"<html lang="fi">"#), "{uri} {accept:?}");
            assert!(
                body.contains("<title>Taijiopetusta verkossa ☯ TaiChiChuan.mobi</title>"),
                "{uri} {accept:?}"
            );
            assert!(
                body.contains(r#"<footer><figure class="quote">"#),
                "{uri} {accept:?}"
            );
            assert!(
                body.contains(r#"alt="Timo harjoittelee taijia puutarhassa">"#),
                "{uri} {accept:?}"
            );
            assert!(
                body.contains("<figcaption>— Mestari Tung Chen Wei</figcaption>"),
                "{uri} {accept:?}"
            );
            // Both languages, beside the logo above the name, the current one marked.
            assert!(
                body.contains(r#"<div class="header-text"><nav class="languages" aria-label="Kieli"><a href="/?lang=en" lang="en">In English</a> · <a href="/?lang=fi" lang="fi" aria-current="page">suomeksi</a></nav>"#),
                "{uri} {accept:?}"
            );
            assert!(
                body.contains(r#"<a href="/?lang=en" lang="en">In English</a>"#),
                "{uri} {accept:?}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn index_resolves_every_placeholder() -> TestResult {
        for lang in ["en", "fi"] {
            let (_, _, body) = get(&format!("/?lang={lang}"), None).await?;
            assert!(!body.contains('{'), "unresolved placeholder in {lang} page");
        }
        Ok(())
    }

    #[tokio::test]
    async fn pages_start_with_a_link_past_the_menu() -> TestResult {
        for (language, text) in [("en", "Skip to the content"), ("fi", "Siirry sisältöön")] {
            let (_, _, body) = get(&format!("/?lang={language}"), None).await?;
            let link = format!(r##"<body><a class="skip-link" href="#content">{text}</a>"##);
            assert!(body.contains(&link), "{body}");
            assert!(body.contains(r#"<main id="content" tabindex="-1">"#));
        }
        Ok(())
    }

    #[tokio::test]
    async fn index_encodes_email_subject() -> TestResult {
        let (_, _, body) = get("/?lang=fi", None).await?;
        assert!(
            body.contains("mailto:timo@taichichuan.mobi?subject=Kiinnostusta%20taijiopetuksesta")
        );
        Ok(())
    }

    #[tokio::test]
    async fn unparsable_query_falls_back_to_accept_language() -> TestResult {
        for (uri, status) in [
            ("/?lang=en&lang=en", StatusCode::OK),
            ("/does-not-exist?lang=en&lang=en", StatusCode::NOT_FOUND),
        ] {
            let (actual, headers, body) = get(uri, Some("fi")).await?;
            assert_eq!(actual, status, "{uri}");
            assert!(
                headers[header::CONTENT_TYPE]
                    .to_str()?
                    .starts_with("text/html"),
                "{uri}"
            );
            assert!(body.contains(r#"<html lang="fi">"#), "{uri}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn index_head_describes_page_for_search_and_sharing() -> TestResult {
        for (lang, description) in [
            ("en", "Private online Tai Chi teaching"),
            ("fi", "Yksityistä taijiopetusta verkossa"),
        ] {
            let (_, _, body) = get(&format!("/?lang={lang}"), None).await?;
            let url = format!("https://example.test/?lang={lang}");
            for tag in [
                format!(r#"<meta name="description" content="{description}"#),
                format!(r#"<link rel="canonical" href="{url}">"#),
                format!(r#"<meta property="og:url" content="{url}">"#),
                format!(r#"<meta property="og:description" content="{description}"#),
                r#"<link rel="alternate" hreflang="en" href="https://example.test/?lang=en">"#
                    .to_string(),
                r#"<link rel="alternate" hreflang="fi" href="https://example.test/?lang=fi">"#
                    .to_string(),
                r#"<link rel="alternate" hreflang="x-default" href="https://example.test/">"#
                    .to_string(),
                format!(
                    r#"<meta property="og:image" content="https://example.test{}">"#,
                    assets::url("img/profile-432.jpg")
                ),
                r#"<meta property="og:image:width" content="432">"#.to_string(),
                r#"<meta property="og:image:height" content="432">"#.to_string(),
            ] {
                assert!(body.contains(&tag), "{lang}: missing {tag}");
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn not_found_page_has_no_search_or_sharing_tags() -> TestResult {
        let (_, _, body) = get("/does-not-exist", None).await?;
        for marker in ["canonical", "hreflang", "og:", r#"name="description""#] {
            assert!(!body.contains(marker), "{marker}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn only_the_front_page_has_the_name_as_heading() -> TestResult {
        let (_, _, body) = get("/?lang=en", None).await?;
        assert!(
            body.contains(r#"<h1 class="site-name"><a href="/?lang=en">TaiChiChuan.mobi</a>"#),
            "{body}"
        );
        let (_, _, body) = get("/does-not-exist?lang=en", None).await?;
        assert!(
            body.contains(r#"<p class="site-name"><a href="/?lang=en">TaiChiChuan.mobi</a>"#),
            "{body}"
        );
        assert!(!body.contains("<h1"));
        // Master Tung's words are in the footer.
        assert!(body.contains(r#"<footer><figure class="quote">"#), "{body}");
        Ok(())
    }

    #[tokio::test]
    async fn unknown_path_renders_translated_404() -> TestResult {
        let (status, headers, body) = get("/does-not-exist?lang=fi", None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(headers[header::VARY], "Accept-Language");
        assert!(body.contains("<title>Sivua ei löydy ☯ TaiChiChuan.mobi</title>"));
        assert!(body.contains(r#"<a href="/?lang=fi">etusivua</a>"#));
        Ok(())
    }

    #[tokio::test]
    async fn static_files_are_served() -> TestResult {
        let (status, headers, _) = get("/static/styles.css", None).await?;
        assert_eq!(status, StatusCode::OK);
        assert!(
            headers[header::CONTENT_TYPE]
                .to_str()?
                .starts_with("text/css")
        );

        let (status, _, _) = get("/static/img/profile.jpg", None).await?;
        assert_eq!(status, StatusCode::OK);

        let (status, _, _) = get("/favicon.ico", None).await?;
        assert_eq!(status, StatusCode::OK);
        Ok(())
    }

    #[tokio::test]
    async fn preloaded_fonts_match_stylesheet() -> TestResult {
        let (_, _, body) = get("/", None).await?;
        let (_, _, css) = get("/static/styles.css", None).await?;
        for font in PRELOADED_FONTS {
            assert!(
                body.contains(&format!(
                    r#"<link rel="preload" href="{font}" as="font" type="font/woff2" crossorigin>"#
                )),
                "{font} not preloaded"
            );
            let relative = font.strip_prefix("/static/").unwrap_or(font);
            assert!(
                css.contains(&format!("url({relative})")),
                "{font} not in styles.css"
            );
            let (status, _, _) = get(font, None).await?;
            assert_eq!(status, StatusCode::OK, "{font}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn stylesheet_fonts_are_served() -> TestResult {
        let (_, _, css) = get("/static/styles.css", None).await?;
        let fonts: Vec<&str> = css
            .split("url(")
            .skip(1)
            .filter_map(|rest| rest.split_once(')').map(|(url, _)| url))
            .collect();
        assert_eq!(fonts.len(), 5, "{fonts:?}");
        for font in fonts {
            let (status, headers, _) = get(&format!("/static/{font}"), None).await?;
            assert_eq!(status, StatusCode::OK, "{font}");
            assert_eq!(headers[header::CONTENT_TYPE], "font/woff2", "{font}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn page_links_versioned_assets() -> TestResult {
        let (_, _, body) = get("/", None).await?;
        for name in [
            "styles.css",
            "img/profile.jpg",
            "img/profile-432.jpg",
            "favicon.svg",
            "apple-touch-icon.png",
        ] {
            let url = assets::url(name);
            assert!(url.contains("?v="), "{url}");
        }
        for name in [
            "styles.css",
            "img/profile.jpg",
            "favicon.svg",
            "apple-touch-icon.png",
        ] {
            let url = assets::url(name);
            assert!(body.contains(&format!(r#"="{url}""#)), "{url} not linked");
        }
        let srcset = format!(
            r#"srcset="{} 2x, {} 3x""#,
            assets::url("img/profile.jpg"),
            assets::url("img/profile-432.jpg")
        );
        assert!(body.contains(&srcset), "missing {srcset}");
        Ok(())
    }

    #[tokio::test]
    async fn versioned_static_files_are_cached_immutably() -> TestResult {
        for name in [
            "styles.css",
            "img/profile.jpg",
            "img/profile-432.jpg",
            "favicon.svg",
            "apple-touch-icon.png",
        ] {
            let (status, headers, _) = get(&assets::url(name), None).await?;
            assert_eq!(status, StatusCode::OK, "{name}");
            assert_eq!(
                headers[header::CACHE_CONTROL],
                "public, max-age=31536000, immutable",
                "{name}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn unversioned_or_stale_static_files_are_cached_for_a_day() -> TestResult {
        for uri in [
            "/static/styles.css",
            "/static/styles.css?v=0000000000000000",
            "/static/fonts/nunito-latin.woff2",
            "/favicon.ico",
        ] {
            let (status, headers, _) = get(uri, None).await?;
            assert_eq!(status, StatusCode::OK, "{uri}");
            assert_eq!(
                headers[header::CACHE_CONTROL],
                "public, max-age=86400",
                "{uri}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn missing_static_files_render_translated_404() -> TestResult {
        for uri in [
            "/static/missing.css",
            "/static/",
            "/static/img/",
            "/static/../Cargo.toml",
        ] {
            let (status, headers, body) = get(uri, Some("fi")).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
            assert!(
                headers[header::CONTENT_TYPE]
                    .to_str()?
                    .starts_with("text/html"),
                "{uri}"
            );
            assert!(
                body.contains("<title>Sivua ei löydy ☯ TaiChiChuan.mobi</title>"),
                "{uri}"
            );
        }
        Ok(())
    }

    /// The `Content-Encoding` and `Vary` of a response to `uri` for a browser accepting `encoding`.
    async fn encoding_of(
        app: Router,
        uri: &str,
        encoding: &'static str,
    ) -> Result<(Option<String>, String), Box<dyn std::error::Error>> {
        let request = Request::builder()
            .uri(uri)
            .header(header::ACCEPT_ENCODING, encoding)
            .body(Body::empty())?;
        let response = app.oneshot(request).await?;
        let content_encoding = response
            .headers()
            .get(header::CONTENT_ENCODING)
            .map(|value| value.to_str().map(str::to_string))
            .transpose()?;
        let vary = response
            .headers()
            .get_all(header::VARY)
            .iter()
            .map(|value| value.to_str().map(str::to_string))
            .collect::<Result<Vec<_>, _>>()?
            .join(", ");
        Ok((content_encoding, vary))
    }

    #[tokio::test]
    async fn text_responses_are_compressed() -> TestResult {
        for uri in ["/", "/?lang=fi", "/static/styles.css", "/does-not-exist"] {
            let (encoding, vary) = encoding_of(
                app(Path::new("dist"), false, TEST_SITE_URL, None),
                uri,
                "gzip, br",
            )
            .await?;
            assert_eq!(encoding.as_deref(), Some("br"), "{uri}");
            assert!(
                vary.to_lowercase().contains("accept-encoding"),
                "{uri}: {vary}"
            );
        }
        let (encoding, vary) = encoding_of(
            app(Path::new("dist"), false, TEST_SITE_URL, None),
            "/",
            "gzip",
        )
        .await?;
        assert_eq!(encoding.as_deref(), Some("gzip"));
        assert!(vary.contains("Accept-Language"), "{vary}");
        Ok(())
    }

    #[tokio::test]
    async fn fonts_and_images_are_not_compressed_again() -> TestResult {
        for uri in [
            "/static/fonts/nunito-latin.woff2",
            "/static/img/profile.jpg",
            "/static/apple-touch-icon.png",
        ] {
            let (encoding, _) = encoding_of(
                app(Path::new("dist"), false, TEST_SITE_URL, None),
                uri,
                "gzip, br",
            )
            .await?;
            assert_eq!(encoding, None, "{uri}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn missing_static_files_and_pages_are_not_cached() -> TestResult {
        for uri in ["/static/missing.css", "/", "/does-not-exist"] {
            let (_, headers, _) = get(uri, None).await?;
            assert!(!headers.contains_key(header::CACHE_CONTROL), "{uri}");
        }
        Ok(())
    }

    #[tokio::test]
    async fn dev_mode_disables_static_caching() -> TestResult {
        let (_, headers, _) = get_from(
            app(Path::new("dist"), true, TEST_SITE_URL, None),
            &assets::url("styles.css"),
            None,
        )
        .await?;
        assert_eq!(headers[header::CACHE_CONTROL], "no-cache");
        Ok(())
    }

    #[tokio::test]
    async fn responses_require_https_except_in_dev_mode() -> TestResult {
        for uri in ["/", "/static/styles.css", "/does-not-exist"] {
            let (_, headers, _) = get(uri, None).await?;
            assert_eq!(
                headers[header::STRICT_TRANSPORT_SECURITY],
                "max-age=31536000",
                "{uri}"
            );
            let (_, headers, _) =
                get_from(app(Path::new("dist"), true, TEST_SITE_URL, None), uri, None).await?;
            assert!(
                !headers.contains_key(header::STRICT_TRANSPORT_SECURITY),
                "{uri}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn responses_restrict_content_except_in_dev_mode() -> TestResult {
        for uri in ["/", "/static/styles.css", "/does-not-exist"] {
            let (_, headers, _) = get(uri, None).await?;
            assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff", "{uri}");
            let policy = headers[header::CONTENT_SECURITY_POLICY].to_str()?;
            assert!(
                policy.starts_with("default-src 'none'; "),
                "{uri}: {policy}"
            );
            assert!(policy.contains("frame-ancestors 'none'"), "{uri}: {policy}");
            assert!(!policy.contains("  "), "{uri}: {policy}");

            let (_, headers, _) =
                get_from(app(Path::new("dist"), true, TEST_SITE_URL, None), uri, None).await?;
            assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff", "{uri}");
            assert!(
                !headers.contains_key(header::CONTENT_SECURITY_POLICY),
                "{uri}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn pages_need_nothing_the_policy_blocks() -> TestResult {
        for uri in ["/", "/does-not-exist"] {
            let (_, _, body) = get(uri, None).await?;
            for blocked in ["<style", " style=", "<iframe", "<form", "<base"] {
                assert!(!body.contains(blocked), "{uri}: {blocked}");
            }
            // Scripts only from the site's own files, as the policy allows.
            for script in body.split("<script").skip(1) {
                assert!(script.starts_with(r#" src="/static/"#), "{uri}: {script}");
            }
            // Images, the stylesheet, icons and fonts all come from the site
            // itself; links and the search engine tags may point anywhere.
            for tag in body.split('<').skip(1) {
                let tag = tag.split_once('>').map_or(tag, |(tag, _)| tag);
                if tag.starts_with("a ")
                    || tag.contains(r#"rel="canonical""#)
                    || tag.contains(r#"rel="alternate""#)
                {
                    continue;
                }
                for attribute in [r#" src=""#, r#" srcset=""#, r#" href=""#] {
                    let Some((_, value)) = tag.split_once(attribute) else {
                        continue;
                    };
                    let value = value.split_once('"').map_or(value, |(value, _)| value);
                    for url in value.split(", ") {
                        assert!(url.starts_with('/'), "{uri}: <{tag}>");
                    }
                }
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn lessons_are_not_served_without_content() -> TestResult {
        for uri in ["/courses", "/courses/preparation"] {
            let (status, _, _) = get(uri, None).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
        }
        Ok(())
    }
}
