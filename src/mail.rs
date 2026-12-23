//! The emails: login links, purchase confirmations, reminders and warnings;
//! and how they are sent: by SMTP, e.g. through the server's own mail
//! server, or, without `SMTP_HOST`, only logged.

use lettre::message::header::{ContentType, HeaderName, HeaderValue};
use lettre::message::{Mailbox, MultiPart};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use maud::html;

use crate::accounts::{LINK_LIFETIME, LinkKind};
use crate::{Language, SITE_NAME};

/// Who the emails are from, by default.
pub const DEFAULT_FROM: &str = "TaiChiChuan.mobi <timo@taichichuan.mobi>";

/// How long sending one email may take before giving up.
const SEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// How the emails go out.
pub enum Mailer {
    Smtp(AsyncSmtpTransport<Tokio1Executor>),
    /// They don't: they are only logged, links and all, for development.
    Log,
    /// For tests: keeps them, or fails as told.
    #[cfg(test)]
    Stub(lettre::transport::stub::AsyncStubTransport),
}

/// How the SMTP connection is secured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encryption {
    /// From the start, usually port 465, as Gmail's.
    Tls,
    /// Upgraded after connecting, usually port 587.
    StartTls,
    /// None, for a local relay.
    None,
}

impl Encryption {
    pub fn parse(text: &str) -> Result<Self, String> {
        match text {
            "tls" => Ok(Self::Tls),
            "starttls" => Ok(Self::StartTls),
            "none" => Ok(Self::None),
            other => Err(format!(
                "SMTP_ENCRYPTION should be tls, starttls or none, got {other}"
            )),
        }
    }
}

impl Mailer {
    pub fn smtp(
        host: &str,
        port: u16,
        encryption: Encryption,
        login: Option<(String, String)>,
    ) -> Result<Self, lettre::transport::smtp::Error> {
        let builder = match encryption {
            Encryption::Tls => AsyncSmtpTransport::<Tokio1Executor>::relay(host)?,
            Encryption::StartTls => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(host)?,
            Encryption::None => AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(host),
        };
        let builder = builder.port(port);
        let builder = match login {
            Some((user, password)) => builder.credentials(Credentials::new(user, password)),
            None => builder,
        };
        Ok(Self::Smtp(builder.build()))
    }

    pub async fn send(&self, message: Message) -> Result<(), String> {
        match self {
            Self::Smtp(smtp) => tokio::time::timeout(SEND_TIMEOUT, smtp.send(message))
                .await
                .map_err(|_| "timed out".to_string())?
                .map(drop)
                .map_err(|error| error.to_string()),
            Self::Log => {
                let header = |name| {
                    message
                        .headers()
                        .get_raw(name)
                        .unwrap_or_default()
                        .to_string()
                };
                tracing::info!(to = %header("To"), subject = %header("Subject"), "Email not sent, as SMTP_HOST isn't set");
                Ok(())
            }
            #[cfg(test)]
            Self::Stub(stub) => stub.send(message).await.map_err(|error| error.to_string()),
        }
    }
}

/// The email with a link to log in, or to finish registering.
pub fn login_link(
    from: &Mailbox,
    to: &str,
    language: Language,
    kind: LinkKind,
    link: &str,
) -> Result<Message, String> {
    let minutes = LINK_LIFETIME.as_mins();
    let site = site_of(link);
    let (subject, greeting, intro, button, expiry, ignore) = match (language, kind) {
        (Language::En, LinkKind::Login) => (
            "Your link to log in to TaiChiChuan.mobi",
            "Hi!",
            format!("You asked for a link to log in to the classes at {site}. Here it is:"),
            "Log in",
            format!("The link works once, within {minutes} minutes."),
            "If you didn't ask for it, just ignore this email.",
        ),
        (Language::En, LinkKind::Register) => (
            "Finish registering to TaiChiChuan.mobi",
            "Hi!",
            format!("Thank you for registering to the classes at {site}! Finish with this link:"),
            "Finish registering",
            format!("The link works once, within {minutes} minutes."),
            "If you didn't register, just ignore this email, and no account is made.",
        ),
        (Language::Fi, LinkKind::Login) => (
            "Kirjautumislinkkisi TaiChiChuan.mobi-sivustolle",
            "Hei!",
            format!("Pyysit linkkiä oppitunneille kirjautumiseen osoitteessa {site}. Tässä se on:"),
            "Kirjaudu sisään",
            format!("Linkki toimii kerran {minutes} minuutin ajan."),
            "Jos et pyytänyt linkkiä, voit jättää tämän viestin huomiotta.",
        ),
        (Language::Fi, LinkKind::Register) => (
            "Viimeistele rekisteröitymisesi TaiChiChuan.mobi-sivustolle",
            "Hei!",
            format!(
                "Kiitos, että rekisteröidyit oppitunneille osoitteessa {site}! Viimeistele rekisteröityminen tällä linkillä:"
            ),
            "Viimeistele rekisteröityminen",
            format!("Linkki toimii kerran {minutes} minuutin ajan."),
            "Jos et rekisteröitynyt, voit jättää tämän viestin huomiotta, eikä tiliä luoda.",
        ),
    };
    email(
        from,
        to,
        language,
        &Letter {
            subject,
            before: &[greeting, &intro],
            button: (button, link),
            after: &[&format!("{expiry} {ignore}")],
            off: None,
        },
    )
}

/// The email warning that an account nobody has used for nearly two years
/// will be deleted on `deletion_date`, as written in `language`, with a
/// link to log in and keep it.
pub fn inactivity_warning(
    from: &Mailbox,
    to: &str,
    language: Language,
    deletion_date: &str,
    login_link: &str,
) -> Result<Message, String> {
    let (subject, greeting, intro, button, outro) = match language {
        Language::En => (
            "Your TaiChiChuan.mobi account will be deleted",
            "Hi!",
            format!(
                "You haven't used your TaiChiChuan.mobi account for almost two years. \
                 So that your personal data isn't kept longer than needed, the account and your \
                 progress will be deleted on {deletion_date}."
            ),
            "Log in to keep it",
            "Logging in before then keeps your account. If you don't need it any more, you \
             don't have to do anything.",
        ),
        Language::Fi => (
            "TaiChiChuan.mobi-tilisi poistetaan",
            "Hei!",
            format!(
                "Et ole käyttänyt TaiChiChuan.mobi-tiliäsi lähes kahteen vuoteen. \
                 Jotta henkilötietojasi ei säilytettäisi tarpeettoman pitkään, tili ja \
                 edistymisesi poistetaan {deletion_date}."
            ),
            "Kirjaudu ja säilytä tili",
            "Kirjautuminen ennen sitä säilyttää tilisi. Jos et enää tarvitse tiliä, sinun ei \
             tarvitse tehdä mitään.",
        ),
    };
    email(
        from,
        to,
        language,
        &Letter {
            subject,
            before: &[greeting, &intro],
            button: (button, login_link),
            after: &[outro],
            off: None,
        },
    )
}

/// The confirmation of the course `set` bought on `date` for `price` (None
/// if there was nothing to pay), as written in `language`, with a link to
/// it. It also confirms, on a durable medium as consumer law asks, that the
/// buyer asked the course to open at once and gave up the right of
/// withdrawal.
pub fn course_bought(
    from: &Mailbox,
    to: &str,
    language: Language,
    set: &str,
    price: Option<&str>,
    date: &str,
    link: &str,
) -> Result<Message, String> {
    let site = site_of(link);
    let (subject, greeting, intro, paid, button, outro) = match language {
        Language::En => (
            format!("Your course at {site}: {set}"),
            "Hi!",
            format!("Thank you for buying the {set} course. All its classes are yours for good."),
            price.map(|price| {
                format!("Paid: {price}, on {date}. Stripe sends the receipt separately.")
            }),
            "Go to the course",
            "You asked the course to open right away, and agreed that you then lose your right \
             of withdrawal from this purchase.",
        ),
        Language::Fi => (
            format!("Kurssisi osoitteessa {site}: {set}"),
            "Hei!",
            format!(
                "Kiitos, että ostit kurssin {set}. Kaikki sen oppitunnit ovat sinun pysyvästi."
            ),
            price.map(|price| {
                format!("Maksettu: {price}, {date}. Stripe lähettää kuitin erikseen.")
            }),
            "Siirry kurssille",
            "Pyysit kurssin avautuvan heti ja hyväksyit, että menetät silloin tämän oston \
             peruuttamisoikeuden.",
        ),
    };
    let mut before = vec![greeting, intro.as_str()];
    before.extend(paid.as_deref());
    email(
        from,
        to,
        language,
        &Letter {
            subject: &subject,
            before: &before,
            button: (button, link),
            after: &[outro],
            off: None,
        },
    )
}

/// The lesson a member takes next, for a reminder.
pub struct NextLesson<'a> {
    /// The course it's in, and how many of its `lessons` are passed.
    pub set: &'a str,
    pub passed: usize,
    pub lessons: usize,
    pub title: &'a str,
    pub link: &'a str,
}

/// The reminder that the lesson `next` is waiting, as written in
/// `language`, with the link `off` to get no more of them.
pub fn reminder(
    from: &Mailbox,
    to: &str,
    language: Language,
    next: &NextLesson,
    off: &str,
) -> Result<Message, String> {
    let NextLesson {
        set,
        passed,
        lessons,
        title,
        link,
    } = next;
    let (subject, greeting, intro, advice, button, why, off_label) = match language {
        Language::En => (
            format!("Your next class is waiting: {title}"),
            "Hi!",
            format!(
                "You are partway through the {set}: {passed} of {lessons} classes passed. Next is \
                 {title}."
            ),
            "Go over the movements you already know first.",
            "Go to the class",
            "You get this because you asked to be reminded. At most two come, until you visit \
             the site again.",
            "Turn the reminders off",
        ),
        Language::Fi => (
            format!("Seuraava oppituntisi odottaa: {title}"),
            "Hei!",
            format!(
                "{set} on sinulla kesken: {passed}/{lessons} oppituntia läpäisty. \
                 Seuraavana on {title}."
            ),
            "Kertaa ensin jo oppimasi liikkeet.",
            "Siirry oppitunnille",
            "Saat tämän, koska pyysit muistutusta. Niitä tulee enintään kaksi, kunnes käyt taas \
             sivustolla.",
            "Lopeta muistutukset",
        ),
    };
    email(
        from,
        to,
        language,
        &Letter {
            subject: &subject,
            before: &[greeting, &intro, advice],
            button: (button, link),
            after: &[why],
            off: Some((off_label, off)),
        },
    )
}

/// The site `link` goes to, which tells the reader where the email comes
/// from: the site's name, if the link is to its own address, with or without
/// www, or else the host name, e.g. test.taichichuan.mobi.
fn site_of(link: &str) -> &str {
    let rest = link.split_once("://").map_or(link, |(_, rest)| rest);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let bare = host.strip_prefix("www.").unwrap_or(host);
    if bare.eq_ignore_ascii_case(SITE_NAME) {
        SITE_NAME
    } else {
        host
    }
}

/// Headers asking Mailjet, which sends the emails, not to track opens or
/// clicks, whatever the account's settings: the privacy notice says there is
/// no tracking, and rewritten links would take login tokens through Mailjet.
/// Other SMTP servers ignore them.
fn untracked(builder: lettre::message::MessageBuilder) -> lettre::message::MessageBuilder {
    builder
        .raw_header(HeaderValue::new(
            HeaderName::new_from_ascii_str("X-Mailjet-TrackOpen"),
            "0".to_string(),
        ))
        .raw_header(HeaderValue::new(
            HeaderName::new_from_ascii_str("X-Mailjet-TrackClick"),
            "0".to_string(),
        ))
}

/// Headers for the mail program's own "Unsubscribe": a press of it posts to
/// the link `off`, without opening it (RFC 8058). Mailjet replaces them with
/// its own (seen 2026-12-20); other mail servers pass them on.
fn unsubscribable(
    builder: lettre::message::MessageBuilder,
    off: &str,
) -> lettre::message::MessageBuilder {
    builder
        .raw_header(HeaderValue::new(
            HeaderName::new_from_ascii_str("List-Unsubscribe"),
            format!("<{off}>"),
        ))
        .raw_header(HeaderValue::new(
            HeaderName::new_from_ascii_str("List-Unsubscribe-Post"),
            "List-Unsubscribe=One-Click".to_string(),
        ))
}

/// A plain note to the site's admin about something to do by hand.
pub fn admin_notice(
    from: &Mailbox,
    to: &Mailbox,
    subject: &str,
    body: &str,
) -> Result<Message, String> {
    untracked(Message::builder())
        .from(from.clone())
        .to(to.clone())
        .subject(subject)
        .header(ContentType::TEXT_PLAIN)
        .body(body.to_string())
        .map_err(|error| error.to_string())
}

/// What an email says: paragraphs, a button with its link and more
/// paragraphs.
struct Letter<'a> {
    subject: &'a str,
    before: &'a [&'a str],
    button: (&'a str, &'a str),
    after: &'a [&'a str],
    /// In the emails one can stop getting, the link for it, after the rest;
    /// mail programs show it as "Unsubscribe" too.
    off: Option<(&'a str, &'a str)>,
}

/// An email as they all are: the letter and the signature with the site and
/// the business ID, as HTML and as plain text.
fn email(from: &Mailbox, to: &str, language: Language, letter: &Letter) -> Result<Message, String> {
    let Letter {
        subject,
        before,
        button: (button, link),
        after,
        off,
    } = *letter;
    let to: Mailbox = to.parse().map_err(|error| format!("{to}: {error}"))?;
    let business_id = match language {
        Language::En => "Business ID",
        Language::Fi => "Y-tunnus",
    };
    let signature = format!("Taiji-Timo · {} · {business_id} 2212553-3", site_of(link));
    let text = format!(
        "{}\n\n{link}\n\n{}\n\n{}Timo\n{signature}\n",
        before.join("\n\n"),
        after.join("\n\n"),
        off.map_or(String::new(), |(label, off)| format!("{label}: {off}\n\n"))
    );
    let html = html! {
        (maud::DOCTYPE)
        html lang=(language.code()) {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { (subject) }
            }
            body style="margin:0;padding:24px 16px;background:#f8fafc;color:#182939;font-family:Helvetica,Arial,sans-serif;font-size:16px;line-height:1.5" {
                div style="max-width:560px;margin:0 auto" {
                    @for paragraph in before { p { (paragraph) } }
                    p style="margin:24px 0" {
                        a href=(link) style="background:#182939;color:#f8fafc;padding:10px 20px;border-radius:8px;text-decoration:none;display:inline-block" {
                            (button)
                        }
                    }
                    @for paragraph in after { p { (paragraph) } }
                    @if let Some((label, off)) = off {
                        p { a href=(off) style="color:#182939" { (label) } }
                    }
                    p {
                        "Timo" br;
                        span style="color:#5b6b7a;font-size:14px" { (signature) }
                    }
                }
            }
        }
    };
    let mut builder = untracked(Message::builder())
        .from(from.clone())
        .to(to)
        .subject(subject);
    if let Some((_, off)) = off {
        builder = unsubscribable(builder, off);
    }
    builder
        .multipart(MultiPart::alternative_plain_html(text, html.into_string()))
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn site_is_named_or_the_links_host() {
        assert_eq!(
            site_of("https://taichichuan.mobi/login/confirm?token=x"),
            "TaiChiChuan.mobi"
        );
        assert_eq!(
            site_of("https://www.taichichuan.mobi/login/confirm?token=x"),
            "TaiChiChuan.mobi"
        );
        assert_eq!(
            site_of("https://test.taichichuan.mobi/login/confirm?token=x"),
            "test.taichichuan.mobi"
        );
        assert_eq!(
            site_of("http://localhost:3000/login?token=x"),
            "localhost:3000"
        );
        assert_eq!(site_of("example.test"), "example.test");
    }

    #[test]
    fn course_email_confirms_the_withdrawal_right_given_up() -> Result<(), String> {
        let from: Mailbox = DEFAULT_FROM.parse().map_err(|error| format!("{error}"))?;
        let link = "https://taichichuan.mobi/courses/slow-set?lang=en";
        let message = course_bought(
            &from,
            "ann@example.fi",
            Language::En,
            "Slow Set",
            Some("89 €"),
            "2026-12-07",
            link,
        )?;
        let raw = String::from_utf8_lossy(&message.formatted()).replace("=\r\n", "");
        assert!(
            raw.contains("Subject: Your course at TaiChiChuan.mobi: Slow Set"),
            "{raw}"
        );
        assert!(raw.contains("lose your right of withdrawal"), "{raw}");
        assert!(raw.contains("Paid: 89 =E2=82=AC, on 2026-12-07"), "{raw}");
        let free = course_bought(
            &from,
            "ann@example.fi",
            Language::Fi,
            "Hidas sarja",
            None,
            "7.12.2026",
            link,
        )?;
        let raw = String::from_utf8_lossy(&free.formatted()).replace("=\r\n", "");
        assert!(!raw.contains("Maksettu"), "{raw}");
        assert!(raw.contains("peruuttamisoikeuden"), "{raw}");
        Ok(())
    }

    #[test]
    fn login_email_says_where_it_comes_from() -> Result<(), String> {
        let from: Mailbox = DEFAULT_FROM.parse().map_err(|error| format!("{error}"))?;
        let link = "https://taichichuan.mobi/login/confirm?token=x";
        for (language, says) in [
            (Language::En, "classes at TaiChiChuan.mobi."),
            (Language::Fi, "osoitteessa TaiChiChuan.mobi."),
        ] {
            let message = login_link(&from, "ann@example.fi", language, LinkKind::Login, link)?;
            let raw = String::from_utf8_lossy(&message.formatted()).replace("=\r\n", "");
            assert!(raw.contains(says), "{raw}");
            assert!(
                raw.contains("TaiChiChuan.mobi =C2=B7"),
                "the signature: {raw}"
            );
        }
        Ok(())
    }

    #[test]
    fn emails_ask_not_to_be_tracked() -> Result<(), String> {
        let from: Mailbox = DEFAULT_FROM.parse().map_err(|error| format!("{error}"))?;
        let link = "https://taichichuan.mobi/login/confirm?token=x";
        let login = login_link(&from, "ann@example.fi", Language::En, LinkKind::Login, link)?;
        let notice = admin_notice(&from, &from, "Note", "Something to do")?;
        for message in [login, notice] {
            let raw = String::from_utf8_lossy(&message.formatted()).into_owned();
            assert!(raw.contains("X-Mailjet-TrackOpen: 0\r\n"), "{raw}");
            assert!(raw.contains("X-Mailjet-TrackClick: 0\r\n"), "{raw}");
        }
        Ok(())
    }
}
