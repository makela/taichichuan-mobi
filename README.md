# TaiChiChuan.mobi

*Online Tai Chi classes, in English and Finnish — https://www.taichichuan.mobi*

A single-page site served by a small Rust server (axum + maud). The language
comes from `?lang=en` / `?lang=fi`, or else from the browser's languages.

## Development

Enter the dev shell with direnv (`.envrc`) or `nix develop`, then:

```sh
just watch       # run on http://localhost:3000, restart and reload on changes
cargo test       # tests
nix build        # the deployable package, into ./result
nix flake check  # also runs the NixOS module in a virtual machine (nix/test.nix)
```

The dev shell also enables a pre-commit hook (`.githooks/pre-commit`) that runs
a check that staged images carry no GPS location, `cargo fmt --check`,
`cargo clippy` and `cargo test`. Skip it once with
`git commit --no-verify`.

## Configuration

All settings are optional environment variables, read also from a `.env` file.
See `.env.example` for the list and defaults: `HOST`, `PORT`, `SITE_URL`,
`STATIC_DIR`, `DEV` and `RUST_LOG`.

The server refuses to start if `STATIC_DIR` is missing the files the page links
to, and logs which ones.

## Deployment

`nix/module.nix` is a NixOS module that runs the site as a hardened systemd
service, one per instance, listening on 127.0.0.1:3100 by default. With a
`domain`, nginx serves it there with a Let's Encrypt certificate; without one,
put a reverse proxy with TLS in front yourself (`nginxLocations` has the
locations for nginx). Usage is described at the top of the module. With `contentDir` set, an instance also has the lessons and members'
pages, with its database in `/var/lib/taichichuan-mobi-<name>`, and the SMTP
and Stripe secrets read from files outside the Nix store. The reverse proxy
must pass `/stripe/webhook` through as is, for Stripe's signature to match,
and tell the sender's address of `/register` in the header `X-Link-Sender`,
for the limit on registrations from one network (the module's nginx does).

## Content

- Texts in both languages: `Translations::for_language` in `src/main.rs`.
  Links inside texts are written as `{name}` and filled in by the handlers.
- Styles: `dist/styles.css`, the colors of the dark and light themes at the
  top. `dist/theme.js` is the button changing between them.
- Logo and favicon: `dist/favicon.svg`, also embedded as the page logo.
  `favicon.ico` and `apple-touch-icon.png` are made from it.
- Fonts are self-hosted in `dist/fonts` (SIL Open Font License). The Latin files
  in `PRELOADED_FONTS` must match the `@font-face` URLs in `styles.css`.

### Lessons

The course is members' material and is not in this repository. It is read at
start-up from the directory in `CONTENT_DIR`: `course.toml` lists its sets,
which are forms (the slow set, the fast set, weapons) or practices beside them,
and each set's `<set>/lessons.toml` lists its lessons, with each lesson's text in
`<set>/<lesson>/en.md` and `fi.md` (Markdown; subheadings with `###`). A set
can have an intro above its lessons, in `<set>/en.md` and `fi.md`, and a text
shown once the whole set is passed, in `<set>/done.en.md` and `done.fi.md`. The
format is described at the top of `src/lessons.rs`, and `tests/lessons` has a
made-up example. A form's lessons can also include reiterations
(`reiteration = true`) of movements taught in lessons above them, passed in
their place like the others; without a title, one is named after its
movements. The server refuses to start if the course has mistakes, such as a
movement taught in two lessons, and says what is wrong. To check a course
without starting the server, run `nix run .#check-content -- <dir>`; it also
fails on videos the texts show that aren't in the directory, as publishing
copies them from there. The content repository's `just publish` runs it before
copying.

A lesson's text shows videos where it puts them, written like Markdown images
on lines of their own, `![Caption](front.mp4)`, with the files in the lesson's
directory. The site serves a video only to those who may open the lesson, and
only if a text shows it (a set intro's videos, from the set's directory, to
those logged in); a note under the first one says that downloading or
sharing the videos is against the terms of use. A video named in a text but
missing is only warned about when the server starts, as the videos are copied
to the server separately. Before adding a video, remove its metadata,
which in phone videos includes the location, and move its index to the start so
that it starts playing before it has all loaded:

```sh
ffmpeg -i original.mp4 -map_metadata -1 -c copy -movflags +faststart video.mp4
```

A lesson teaching a movement at several places in the form shows their videos
as far as the member has come: its own `video.mp4` of the first place, and for
each later one the `video.mp4` of the reiteration where the movement next
comes, once that reiteration opens. The page shows the video of the last place
reached where the lesson's own is written, and none of the places not reached
yet. The earlier places' videos are behind a toggle at the end of the section
on what their movement comes after, if it is shown, or else after the last
one. A reiteration's video is captioned with its title, a link back to it,
so that a member who followed a link from it to a movement can go on with it.

### Members

With `CONTENT_DIR` set, visitors can register and log in at `/register` and
`/login` with a link sent by email; there are no passwords. Accounts, sessions
the courses bought and the lessons each member has passed are in an SQLite database
(`DATABASE_URL`, tables in `migrations/`). Free lessons and practices are open
to everyone logged in. Members take the lessons of each form in order, each
opening when the one before it is passed, and passed lessons stay open; a lesson
passed by practice is passed once opened, and one passed by a quiz once its
questions are answered right. A form that requires another opens when that one
is finished. Practices open at once, or once a given lesson is passed.
`/account` has logging out and deleting the account.

Bots use such forms to email strangers, so the forms have a field that only
bots fill in and a signed time of opening (`src/form_guard.rs`), and links to
register have low limits in all, 10 an hour and 20 a day
(`LinkKind::limits` in `src/accounts.rs`). Reaching them pauses registering, not
logging in, and is told to `ADMIN_EMAIL`.

Quiz questions added to a lesson later (or reworded: a question is known by its
English text, unless given an `id`) are new to the members who passed the
lesson before. The course page, the set's page and its list of lessons point to
them, and the lesson asks only those, without holding anything back. The site
records the questions when it starts; the first time, none are new.

Members who ask for it, by a button at a pause or on the account page, are
reminded by email that their next lesson is waiting: a week after their last
visit and once more after a month, at 10:00 Finnish time, if that lesson is open
to them (`src/members/reminders.rs`). A link in each turns them off without
logging in. The mail program's own "Unsubscribe" would too, but Mailjet puts
its own address in place of ours, so it only tells Mailjet. Developers can
email themselves the reminder at once on the account page.

Developers, listed by email address in the file `DEVELOPERS_FILE`, have the
development tools without development mode: owning every course, starting
a form at any lesson, passing quizzes by a button, and waiting out pauses. The tools change only their own account. In development mode (`DEV`)
everyone logged in has them.

Each form is a course, bought once for good at its own one-time price: the
course's classes open in order. The first (free) classes and the practices are
open to everyone logged in. A form's page offers its
course and sends the buyer to Stripe's checkout page to pay; coming back
records the purchase at once, and Stripe's webhook to `/stripe/webhook` records
it too, once. A full refund in Stripe's dashboard takes the course back. A
course paid twice, or by a customer of no account, is told to `ADMIN_EMAIL` to
refund. The buyer gets an email confirming the course and the right of
withdrawal given up. Accounts that own a course aren't deleted for being
unused. Deleting an account deletes its Stripe customer; Stripe keeps the
payments. Purchases are stored by the form's slug: renaming a form's slug
loses them. Stripe settings are listed in `.env.example`. In the Stripe
dashboard:

- a product for each course, with a one-time price;
- a webhook endpoint at `<site>/stripe/webhook` for the events
  `checkout.session.completed`, `checkout.session.async_payment_succeeded`,
  `charge.refunded` and `charge.dispute.closed` (a dispute the buyer won
  takes the course back, like a full refund);
- emails to customers about successful payments, for the receipts.

To try payments in development, with test mode keys and the dev shell's Stripe
CLI: `stripe listen --forward-to localhost:3000/stripe/webhook` prints the
webhook secret to use, and test cards such as 4242 4242 4242 4242 pay.

The terms of use and the privacy notice are in `legal/`, as Markdown in both
languages, at `/terms` and `/privacy`; the account page's footer links to them.
Registering needs the terms accepted, and buying a course needs the buyer to ask
for it to open at once, giving up the 14-day right of withdrawal.
Request logs leave out query strings, which can hold login link tokens.

Outside development mode the server needs `SMTP_HOST`. The emails go through
Mailjet's SMTP relay (see the module's example), which the privacy notice names:
a change of email service changes the notice too. The emails carry headers
that turn Mailjet's open and click tracking off. In development mode,
without it the emails aren't sent and the link is logged instead, and the
account page has buttons to own or give back each course for trying out.
Lessons passed by a quiz can be marked practiced there too until quizzes are
made.

Files listed in `VERSIONED_FILES` (`src/assets.rs`) get a content hash in their
URL and are cached for a year, so add new linked files there.

### Profile picture

`dist/img/profile.jpg` (288 px, for 1× and 2× screens) and `profile-432.jpg`
(3× screens) are the same crop of a 2560×1600 screenshot from the class video,
which is kept outside the repository. To make them again from it:

```sh
magick screenshot.png -crop 654x654+599+477 +repage -filter Lanczos -resize 288x288 \
    -strip -sampling-factor 4:4:4 -interlace JPEG -quality 90 dist/img/profile.jpg
magick screenshot.png -crop 654x654+599+477 +repage -filter Lanczos -resize 432x432 \
    -strip -sampling-factor 4:4:4 -interlace JPEG -quality 85 dist/img/profile-432.jpg
```

Update `width`/`height` in `src/main.rs` if the size changes.

## License

The code is under the MIT license, see `LICENSE`. The site's texts, in
`Translations` in `src/main.rs` and in `legal/`, and the photos in `dist/img/`
are all rights reserved. The fonts in `dist/fonts/` are under the SIL Open Font License, with
their license files next to them.
