//! `Rails.error`: who hears about errors, and which.

use super::{Watchers, add, call, chosen, current_app, remove};
use crate::app::App;
use crate::error::{Error, Result};
use crate::support::current;
use serde::ser::SerializeStruct;
use serde::{Serialize, Serializer};
use serde_json::Value;
use std::fmt::Display;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
    Info,
}

impl Severity {
    fn level(self) -> log::Level {
        match self {
            Severity::Error => log::Level::Error,
            Severity::Warning => log::Level::Warn,
            Severity::Info => log::Level::Info,
        }
    }
}

/// An error, for those who [want to know](super#errors) about it.
///
/// Those that an app makes itself are about errors that it has dealt with, unless it says
/// something else:
///
/// ```
/// # use noolara::prelude::*;
/// use noolara::monitoring::{ErrorReport, Severity};
///
/// # async fn send_postcard(city: &str) -> Result<()> { Ok(()) }
/// # async fn f(city: &str) {
/// if let Err(error) = send_postcard(city).await {
///     ErrorReport::new(&error).severity(Severity::Info).with("city", city).send();
/// }
/// # }
/// ```
///
/// As JSON it has `kind`, `message`, `severity`, `handled`, `source` and `context`.
#[derive(Debug)]
#[non_exhaustive]
pub struct ErrorReport<'a> {
    pub error: &'a Error,
    /// Whether the app has gone on in spite of it.
    pub is_handled: bool,
    pub severity: Severity,
    /// Where it happened: `application`, or for the framework `controller`, `jobs`, `cable`,
    /// `cache`, `record` or `task`.
    pub source: &'a str,
    /// The request or job, as for [events](super#events).
    pub context: Value,
}

impl<'a> ErrorReport<'a> {
    pub fn new(error: &'a Error) -> Self {
        let context = Value::Object(current::context());
        ErrorReport { error, is_handled: true, severity: Severity::Warning, source: "application", context }
    }

    /// One that nobody has taken care of.
    pub(crate) fn unhandled(error: &'a Error, source: &'a str) -> Self {
        ErrorReport { is_handled: false, severity: Severity::Error, source, ..ErrorReport::new(error) }
    }

    pub fn severity(self, severity: Severity) -> Self {
        ErrorReport { severity, ..self }
    }

    pub fn source(self, source: &'a str) -> Self {
        ErrorReport { source, ..self }
    }

    /// Add something to the context.
    pub fn with(mut self, key: &str, value: impl Serialize) -> Self {
        self.context[key] = serde_json::to_value(value).unwrap_or_default();
        self
    }

    /// Write it into the log, and tell those who want to know.
    pub fn send(self) {
        log::log!(self.severity.level(), "{} ({}): {}", self.error.kind(), self.source, self.error);
        self.tell();
    }

    /// The same if it's in the log already.
    pub(crate) fn tell(self) {
        if let Some(app) = current_app() {
            self.tell_about(&app);
        }
    }

    pub(crate) fn tell_about(self, app: &App) {
        app.watchers().report(&self);
    }
}

impl Serialize for ErrorReport<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut report = serializer.serialize_struct("ErrorReport", 6)?;
        report.serialize_field("kind", self.error.kind())?;
        report.serialize_field("message", &self.error.to_string())?;
        report.serialize_field("severity", &self.severity)?;
        report.serialize_field("handled", &self.is_handled)?;
        report.serialize_field("source", self.source)?;
        report.serialize_field("context", &self.context)?;
        report.end()
    }
}

pub(crate) type OnError = Box<dyn Fn(&ErrorReport) + Send + Sync>;

impl Watchers {
    pub fn on_error(&self, f: OnError) -> Arc<OnError> {
        let listener = Arc::new(f);
        add(&self.errors, listener.clone());
        listener
    }

    pub fn forget(&self, listener: &Arc<OnError>) {
        remove(&self.errors, listener);
    }

    fn report(&self, report: &ErrorReport) {
        for listener in chosen(&self.errors, |_| true) {
            call(report.error.kind(), || listener(report));
        }
    }
}

impl App {
    /// Tell about an error that nobody has taken care of, unless [`ReportError::reported`] has
    /// done it already.
    pub(crate) fn report(&self, error: &Error, source: &str) {
        if !current::was_reported(error) {
            ErrorReport::unhandled(error, source).tell_about(self);
        }
    }
}

/// Write into the log what hasn't worked, and tell those who want to know.
pub(crate) fn fault(app: Option<App>, source: &str, what: impl Display, error: &Error) {
    log::error!("{what}: {error}");
    if let Some(app) = app {
        app.report(error, source);
    }
}

/// Tell those who [want to know](super#errors) about an error that the app has dealt with. For more
/// than that there is [`ErrorReport`].
pub fn report(error: &Error) {
    ErrorReport::new(error).send();
}

/// Say that something has happened which can't happen (`Rails.error.unexpected`). In development
/// and in tests that's an error. Everywhere else it's reported, and the app goes on.
///
/// ```
/// # use noolara::prelude::*;
/// # struct Order { paid: bool, shipped: bool }
/// # fn f(order: &Order) -> Result<()> {
/// if order.shipped && !order.paid {
///     noolara::monitoring::unexpected("an order was shipped that isn't paid")?;
/// }
/// # Ok(()) }
/// ```
pub fn unexpected(message: &str) -> Result<()> {
    let error = Error::msg(message);
    if current_app().is_none_or(|app| app.config().env.is_local()) {
        return Err(error);
    }
    report(&error);
    Ok(())
}

/// What to do with an error besides passing it on with `?`. Both tell those who
/// [want to know](super#errors) about it.
pub trait ReportError<T> {
    /// Report an error, and go on without the value (`Rails.error.handle`).
    fn or_report(self) -> Option<T>;

    /// Report an error, and pass it on (`Rails.error.record`).
    fn reported(self) -> Result<T>;
}

impl<T, E: Into<Error>> ReportError<T> for std::result::Result<T, E> {
    fn or_report(self) -> Option<T> {
        self.map_err(|error| report(&error.into())).ok()
    }

    fn reported(self) -> Result<T> {
        self.map_err(|error| {
            let error = error.into();
            ErrorReport::unhandled(&error, "application").send();
            current::set_reported(&error);
            error
        })
    }
}
