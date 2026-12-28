//! Error pages: for visitors, for programs and, in development, for you.

use super::App;
use super::dispatch::{MIGRATE_PATH, filtered_path};
use super::files::Content;
use crate::controller::Context;
use crate::error::Error;
use crate::http::{Format, Response, status_text};
use crate::monitoring::fault;
use crate::support::{current, escape_html, humanize};
use minijinja::context;
use serde::Serialize;
use serde_json::{Value, json};
use std::path::Path;

const DEBUG_PAGE: &str = include_str!("debug_page.html");

impl App {
    /// The answer to a request that failed: JSON for those who want that, and for everyone else a
    /// page. Details are only shown if `security.expose_detailed_errors` is on.
    pub(super) fn error_response(&self, c: &Context, error: &Error) -> Response {
        let status = error.status();
        match status {
            500.. => log::error!("{} ({status}): {error}", error.kind()),
            _ => log::info!("{} ({status}): {error}", error.kind()),
        }
        let is_detailed = self.config().security.expose_detailed_errors;
        let mut response = match wanted_format(c) {
            Format::Json => error_as_json(error, is_detailed),
            // Nothing is wrong with the app if a browser is too old.
            Format::Html if is_detailed && !matches!(error, Error::UnsupportedBrowser(_)) => self.debug_page(c, error),
            Format::Html => self.error_page(c, error),
            _ => {
                let message = if is_detailed { Some(error.to_string()) } else { error.public_message() };
                Response::text(message.unwrap_or_else(|| status_text(status).to_string()))
            }
        };
        if let Error::MethodNotAllowed(_, methods) = error {
            response.set_header("allow", methods.join(", "));
        }
        if status == 429
            && let Some(seconds) = c.state().retry_after
        {
            response.set_header("retry-after", seconds.to_string());
        }
        response.with_status(status)
    }

    /// The page for visitors: `app/views/errors/404.html`, `public/404.tr.html` (for one
    /// language), `public/404.html` or a plain one.
    fn error_page(&self, c: &Context, error: &Error) -> Response {
        let status = error.status();
        // Nothing would help visitors less than to read that a page is "not acceptable".
        let special =
            matches!(error, Error::UnsupportedBrowser(_)).then(|| (format!("{status}-unsupported-browser"), "unsupported_browser"));
        for name in special.iter().map(|(name, _)| name).chain([&status.to_string()]) {
            if let Some(page) = self.own_error_page(c, name, status) {
                return page;
            }
        }
        let title = status_text(status);
        let key = special.map_or_else(|| status.to_string(), |(_, key)| key.into());
        let message = self.i18n().t_or(&c.locale(), &format!("errors.pages.{key}"), title, &[]);
        Response::html(format!(
            "<!DOCTYPE html><html lang=\"{}\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\">\
             <title>{status} {title}</title><style>:root{{color-scheme:light dark}}body{{font-family:system-ui,sans-serif;text-align:center;\
             margin:15vh 1rem 0}}h1{{font-size:4rem;margin:0}}</style></head><body><h1>{status}</h1><p>{}</p></body></html>",
            escape_html(&c.locale()),
            escape_html(&message)
        ))
    }

    /// The page with this name, if the app has one.
    fn own_error_page(&self, c: &Context, name: &str, status: u16) -> Option<Response> {
        let template = format!("errors/{name}");
        if self.views().template_exists(&format!("{template}.html")) {
            let layout = Some(self.config().views.default_layout.as_str()).filter(|layout| !layout.is_empty());
            // The layout may need something that is missing now.
            for layout in [layout, None] {
                match self.views().render_for(c, &[Format::Html], &template, &context! { status }, layout) {
                    Ok(page) => return Some(Response::html(page.body)),
                    Err(e) => fault(Some(self.clone()), "controller", format!("{template} could not be shown"), &e),
                }
            }
        }
        let files = [format!("public/{name}.{}.html", c.locale()), format!("public/{name}.html")];
        files.iter().find_map(|file| std::fs::read_to_string(self.config().path(file)).ok()).map(Response::html)
    }

    /// The page for developers.
    fn debug_page(&self, c: &Context, error: &Error) -> Response {
        let filters = &self.config().security.filter_parameters;
        let session = crate::http::Params::from_map(c.state().session.clone()).filtered(filters);
        let is_secret = |name: &str| {
            let name = name.to_ascii_lowercase();
            matches!(name.as_str(), "cookie" | "authorization") || filters.iter().any(|filter| name.contains(&filter.to_lowercase()))
        };
        let headers: Vec<(&str, &str)> =
            c.request().headers.iter().map(|(name, value)| (name.as_str(), if is_secret(name) { "[FILTERED]" } else { value })).collect();
        let pretty = |value: &Value| serde_json::to_string_pretty(value).unwrap_or_default();
        let can_migrate = matches!(error, Error::PendingMigrations(_)) && self.config().env.is_development();
        let action = Some(format!("{}#{}", c.controller_name(), c.action_name())).filter(|action| action != "#");
        let data = context! {
            title => humanize(error.kind()),
            status => error.status(),
            status_text => status_text(error.status()),
            message => error.to_string(),
            hint => hint(error),
            excerpt => self.excerpt(error),
            routes => matches!(error, Error::RoutingError(..) | Error::MethodNotAllowed(..)).then(|| self.routes().describe()),
            migrate_path => can_migrate.then_some(MIGRATE_PATH),
            authenticity_token => can_migrate.then(|| c.authenticity_token()),
            method => c.method(),
            url => format!("{}{}", c.request().base_url(), filtered_path(c.request(), filters)),
            action,
            params => pretty(&c.params().filtered(filters)),
            session => pretty(&session),
            headers,
            request_id => c.request_id(),
        };
        let page = crate::view::render_own("debug_page.html", DEBUG_PAGE, data);
        Response::html(page.unwrap_or_else(|e| format!("<pre>{}\n{}</pre>", escape_html(&error.to_string()), escape_html(&e.to_string()))))
            .with_header("content-security-policy", "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'")
    }

    /// The lines around the one where it happened, if that is known.
    fn excerpt(&self, error: &Error) -> Option<Excerpt> {
        let (file, name, line) = match error {
            Error::Template(message) => {
                // `undefined value (in posts/show.html:3)`, where the last one is the cause.
                let (_, place) = message.rsplit_once("(in ")?;
                let (name, line) = place.split(')').next()?.rsplit_once(':')?;
                (self.views().source(name)?, name.to_string(), line.parse().ok()?)
            }
            Error::Panicked(_) => {
                let (file, line) = current::panic_location()?;
                // Relative to the workspace, which the app may be only a part of.
                let path = self.config().root.ancestors().chain([Path::new(".")]).map(|dir| dir.join(&file)).find(|path| path.is_file())?;
                (Content::File(path), file, line)
            }
            _ => return None,
        };
        Excerpt::read(&file, name, line)
    }
}

/// What kind of answer suits the client. Turbo shows the HTML page of a failed form submission.
fn wanted_format(c: &Context) -> Format {
    let formats = c.formats();
    formats
        .into_iter()
        .find_map(|format| match format {
            Format::Json => Some(Format::Json),
            Format::Html | Format::TurboStream | Format::Any => Some(Format::Html),
            _ => None,
        })
        .unwrap_or(Format::Text)
}

/// `{"status": 422, "error": "Unprocessable Content", "errors": {"title": ["can't be blank"]}}`
fn error_as_json(error: &Error, is_detailed: bool) -> Response {
    let status = error.status();
    let mut body = json!({ "status": status, "error": status_text(status) });
    if let Some(errors) = error.validation_errors() {
        body["errors"] = errors.to_json();
    } else if let Some(message) = if is_detailed { Some(error.to_string()) } else { error.public_message() } {
        body["message"] = message.into();
    }
    Response::json(&body)
}

/// What to do about an error, where that is likely.
fn hint(error: &Error) -> Option<&'static str> {
    let message = error.to_string();
    match error {
        Error::MissingTemplate(_) => Some("Create this file, or check the name that the action renders."),
        Error::InvalidAuthenticityToken => Some(
            "Forms made with form_with() and button_to() have the token already. In a form of your own, put {{ hidden_authenticity_token() }}; \
             with fetch(), send the content of the csrf-token meta tag as the X-CSRF-Token header. Webhooks and APIs can do without: \
             see skip_forgery_protection() and skip_csrf().",
        ),
        Error::StatementInvalid { .. }
            if ["no such table", "does not exist", "doesn't exist"].iter().any(|part| message.contains(part)) =>
        {
            Some("Have all migrations run? cargo run -- db:migrate")
        }
        Error::UnsafeRedirect(_) => {
            Some("This protects visitors from links that seem to lead to your site, but lead elsewhere because of a parameter.")
        }
        _ => None,
    }
}

/// Lines of a file, around the one that matters.
#[derive(Serialize)]
struct Excerpt {
    name: String,
    lines: Vec<Line>,
}

#[derive(Serialize)]
struct Line {
    number: usize,
    text: String,
    is_cause: bool,
}

impl Excerpt {
    fn read(file: &Content, name: String, line: usize) -> Option<Excerpt> {
        const AROUND: usize = 4;
        let text = file.read_text().ok()?;
        let first = line.saturating_sub(AROUND).max(1);
        let lines = text.lines().enumerate().skip(first - 1).take(line + AROUND + 1 - first);
        let lines: Vec<Line> =
            lines.map(|(index, text)| Line { number: index + 1, text: text.to_string(), is_cause: index + 1 == line }).collect();
        (!lines.is_empty()).then_some(Excerpt { name, lines })
    }
}

/// Remember where panics happen, for the page about them.
pub(super) fn watch_panics() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let report = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |panic| {
            if let Some(location) = panic.location() {
                current::set_panic_location(location.file().to_string(), location.line() as usize);
            }
            report(panic);
        }));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excerpts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.html");
        std::fs::write(&path, (1..=20).map(|n| format!("line {n}\n")).collect::<String>()).unwrap();
        let file = Content::File(path);
        let numbers = |line| Excerpt::read(&file, "a".into(), line).map(|e| e.lines.iter().map(|l| l.number).collect::<Vec<_>>());
        assert_eq!(numbers(2), Some(vec![1, 2, 3, 4, 5, 6]));
        assert_eq!(numbers(10), Some((6..=14).collect()));
        assert_eq!(numbers(20), Some((16..=20).collect()));
        assert_eq!(numbers(99), None);
        let excerpt = Excerpt::read(&file, "a".into(), 10).unwrap();
        assert_eq!(excerpt.lines.iter().find(|line| line.is_cause).unwrap().text, "line 10");
    }
}
