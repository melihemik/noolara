//! The framework-wide error type. Each variant maps to an HTTP status the same way
//! Rails' `config.action_dispatch.rescue_responses` does.

use crate::http::Response;
use crate::mailer::Mail;
use crate::record::Errors;
use futures_util::FutureExt;
use std::future::Future;
use std::panic::AssertUnwindSafe;

/// Result alias used throughout noolara.
pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// `ActiveRecord::RecordNotFound` -> 404
    #[error("Couldn't find {0}")]
    RecordNotFound(String),

    /// `ActiveRecord::RecordInvalid` -> 422
    #[error("Validation failed: {}", .0.full_messages().join(", "))]
    RecordInvalid(Errors),

    /// `ActiveRecord::RecordNotDestroyed` -> 422
    #[error("Failed to destroy the record: {0}")]
    RecordNotDestroyed(String),

    /// `ActionController::ParameterMissing` -> 400
    #[error("param is missing or the value is empty: {0}")]
    ParameterMissing(String),

    /// `ActionController::BadRequest` -> 400
    #[error("bad request: {0}")]
    BadRequest(String),

    /// `ActionController::InvalidAuthenticityToken` -> 422
    #[error("Can't verify CSRF token authenticity.")]
    InvalidAuthenticityToken,

    /// `ActionController::RoutingError` -> 404
    #[error("No route matches [{0}] \"{1}\"")]
    RoutingError(String, String),

    /// There are routes for this path, but only for other methods -> 405
    #[error("{} is not allowed here, only {}", .0, .1.join(", "))]
    MethodNotAllowed(String, Vec<&'static str>),

    /// `AbstractController::ActionNotFound` -> 404
    #[error("The action '{0}' could not be found")]
    ActionNotFound(String),

    /// `ActionView::MissingTemplate` -> 500
    #[error("Missing template {0}")]
    MissingTemplate(String),

    /// -> 401
    #[error("Unauthorized")]
    Unauthorized,

    /// -> 403
    #[error("Forbidden")]
    Forbidden,

    /// `ActionController::TooManyRequests` (rate limiting) -> 429
    #[error("Too many requests")]
    TooManyRequests,

    /// `ActionController::UnsafeRedirectError`: [`redirect_to`](crate::controller::Context::redirect_to)
    /// would have led to another site -> 400
    #[error("Unsafe redirect to {0:?}. Use Response::redirect if it's meant to leave the site.")]
    UnsafeRedirect(String),

    /// `ActionDispatch::Cookies::CookieOverflow`: browsers wouldn't keep a session cookie of this
    /// many bytes -> 500
    #[error("The session is too large for a cookie: {0} bytes of 4096. Keep ids in it instead of records.")]
    CookieOverflow(usize),

    /// `ActiveRecord::PendingMigrationError` -> 500
    #[error("Migrations are pending: {}. To resolve this issue, run `cargo run -- db:migrate`", .0.join(", "))]
    PendingMigrations(Vec<String>),

    /// An action panicked -> 500
    #[error("panicked: {0}")]
    Panicked(String),

    /// The browser is too old for the app, see
    /// [`Context::allow_browser`](crate::controller::Context::allow_browser) -> 406
    #[error("This browser is not supported: {0}")]
    UnsupportedBrowser(String),

    /// Stop the filter chain and send this response (like rendering inside a `before_action`).
    #[error("halted with status {}", .0.status)]
    Halt(Box<Response>),

    /// Arbitrary HTTP status with a message.
    #[error("{1}")]
    Status(u16, String),

    /// A unique index rejected the write (`ActiveRecord::RecordNotUnique`) -> 409
    #[error("Record is not unique: {0}")]
    RecordNotUnique(String),

    /// `ActiveRecord::InvalidForeignKey` -> 409
    #[error("Foreign key violated: {0}")]
    InvalidForeignKey(String),

    /// `ActiveRecord::NotNullViolation` -> 500
    #[error("NULL is not allowed: {0}")]
    NotNullViolation(String),

    /// `ActiveRecord::CheckViolation` -> 500
    #[error("Check constraint violated: {0}")]
    CheckViolation(String),

    /// Another row excludes this one, on PostgreSQL (`ActiveRecord::ExclusionViolation`) -> 409
    #[error("Another row is in the way: {0}")]
    ExclusionViolation(String),

    /// Others and this statement waited for each other, or have changed the same rows. The database
    /// has undone the whole transaction, which works when it's tried again
    /// (`ActiveRecord::Deadlocked`, `ActiveRecord::SerializationFailure`) -> 500
    #[error("Deadlocked: {0}")]
    Deadlocked(String),

    /// Someone else has a lock for too long, or at all when `NOWAIT` was asked for
    /// (`ActiveRecord::LockWaitTimeout`) -> 500
    #[error("Locked: {0}")]
    LockTimeout(String),

    /// `ActiveRecord::StaleObjectError`: someone else changed the record first -> 409
    #[error("Attempted to {0} a stale object: {1}")]
    StaleObject(&'static str, String),

    /// Everything was saved, but a hook that runs after the commit failed. Has the status of the
    /// hook's error.
    #[error("Saved, but a hook after the commit failed: {0}")]
    AfterCommit(Box<Error>),

    /// The database rejected a statement (`ActiveRecord::StatementInvalid`) -> 500
    #[error("Database error: {source}\n  in: {sql}")]
    StatementInvalid { sql: String, source: sqlx::Error },

    /// Something went wrong between the application and the database -> 500
    #[error("Database error: {0}")]
    Database(sqlx::Error),

    /// There is no connection to the database
    /// (`ActiveRecord::ConnectionNotEstablished`, `ActiveRecord::NoDatabaseError`) -> 500
    #[error("Can't connect to {0}")]
    NotConnected(String),

    /// A mail that can't be sent, now or later: something is wrong with it, or the server of the
    /// recipient doesn't take it -> 500
    #[error("The mail can't be delivered: {0}")]
    Undeliverable(String),

    /// A [mailbox](crate::mailbox) doesn't want a mail, and has this answer for the sender -> 500
    #[error("The mail bounced")]
    Bounced(Option<Box<Mail>>),

    /// The [mailbox](crate::mailbox) of this name has failed -> 500
    #[error("{0} failed: {1}")]
    Mailbox(String, Box<Error>),

    #[error("Migration error: {0}")]
    Migration(String),

    #[error("Template error: {0}")]
    Template(String),

    #[error("Configuration error: {0}")]
    Config(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("{0}")]
    Message(String),
}

impl Error {
    /// Build a generic error from any message.
    pub fn msg(message: impl Into<String>) -> Self {
        Error::Message(message.into())
    }

    /// Halt the request with the given response (useful in `before_action` filters).
    pub fn halt(response: Response) -> Self {
        Error::Halt(Box::new(response))
    }

    /// HTTP status code this error should be rendered with.
    pub fn status(&self) -> u16 {
        match self {
            Error::RecordNotFound(_) | Error::RoutingError(..) | Error::ActionNotFound(_) => 404,
            Error::RecordInvalid(_) | Error::RecordNotDestroyed(_) | Error::InvalidAuthenticityToken => 422,
            Error::ParameterMissing(_) | Error::BadRequest(_) | Error::UnsafeRedirect(_) => 400,
            Error::Unauthorized => 401,
            Error::Forbidden => 403,
            Error::MethodNotAllowed(..) => 405,
            Error::UnsupportedBrowser(_) => 406,
            Error::RecordNotUnique(_) | Error::ExclusionViolation(_) | Error::InvalidForeignKey(_) | Error::StaleObject(..) => 409,
            Error::TooManyRequests => 429,
            Error::Halt(r) => r.status,
            Error::AfterCommit(error) => error.status(),
            Error::Status(s, _) => *s,
            _ => 500,
        }
    }

    /// What anyone may read about this error: the message if it's about the request, and nothing if
    /// it tells more about the application, such as names in the database.
    pub fn public_message(&self) -> Option<String> {
        match self {
            Error::RecordInvalid(_)
            | Error::ParameterMissing(_)
            | Error::BadRequest(_)
            | Error::InvalidAuthenticityToken
            | Error::MethodNotAllowed(..)
            | Error::UnsupportedBrowser(_)
            | Error::TooManyRequests => Some(self.to_string()),
            Error::StaleObject(..) => Some("Someone else has changed it in the meantime".into()),
            Error::Status(status, message) if *status != 500 => Some(message.clone()),
            Error::AfterCommit(error) => error.public_message(),
            _ => None,
        }
    }

    /// The validation errors carried by a [`Error::RecordInvalid`].
    pub fn validation_errors(&self) -> Option<&Errors> {
        match self {
            Error::RecordInvalid(e) => Some(e),
            _ => None,
        }
    }

    /// Short machine-readable name (`record_not_found`, `routing_error`, ...).
    pub fn kind(&self) -> &'static str {
        match self {
            Error::RecordNotFound(_) => "record_not_found",
            Error::RecordInvalid(_) => "record_invalid",
            Error::RecordNotDestroyed(_) => "record_not_destroyed",
            Error::ParameterMissing(_) => "parameter_missing",
            Error::BadRequest(_) => "bad_request",
            Error::InvalidAuthenticityToken => "invalid_authenticity_token",
            Error::RoutingError(..) => "routing_error",
            Error::MethodNotAllowed(..) => "method_not_allowed",
            Error::UnsupportedBrowser(_) => "unsupported_browser",
            Error::UnsafeRedirect(_) => "unsafe_redirect",
            Error::CookieOverflow(_) => "cookie_overflow",
            Error::PendingMigrations(_) => "pending_migrations",
            Error::Panicked(_) => "panicked",
            Error::ActionNotFound(_) => "action_not_found",
            Error::MissingTemplate(_) => "missing_template",
            Error::Unauthorized => "unauthorized",
            Error::Forbidden => "forbidden",
            Error::TooManyRequests => "too_many_requests",
            Error::Halt(_) => "halt",
            Error::Status(..) => "status",
            Error::RecordNotUnique(_) => "record_not_unique",
            Error::InvalidForeignKey(_) => "invalid_foreign_key",
            Error::NotNullViolation(_) => "not_null_violation",
            Error::CheckViolation(_) => "check_violation",
            Error::ExclusionViolation(_) => "exclusion_violation",
            Error::Deadlocked(_) => "deadlocked",
            Error::LockTimeout(_) => "lock_timeout",
            Error::StaleObject(..) => "stale_object",
            Error::AfterCommit(_) => "after_commit",
            Error::StatementInvalid { .. } => "statement_invalid",
            Error::Database(_) => "database_error",
            Error::NotConnected(_) => "not_connected",
            Error::Undeliverable(_) => "undeliverable",
            Error::Bounced(_) => "bounced",
            Error::Mailbox(..) => "mailbox_error",
            Error::Migration(_) => "migration_error",
            Error::Template(_) => "template_error",
            Error::Config(_) => "config_error",
            Error::Io(_) => "io_error",
            Error::Json(_) => "json_error",
            Error::Message(_) => "error",
        }
    }
}

impl Error {
    /// Attach the statement that caused a driver error.
    pub(crate) fn in_statement(self, sql: &str) -> Self {
        match self {
            Error::Database(source @ (sqlx::Error::Database(_) | sqlx::Error::ColumnDecode { .. } | sqlx::Error::Decode(_))) => {
                Error::StatementInvalid { sql: sql.to_string(), source }
            }
            Error::Deadlocked(message) => Error::Deadlocked(format!("{message}\n  in: {sql}")),
            Error::LockTimeout(message) => Error::LockTimeout(format!("{message}\n  in: {sql}")),
            other => other,
        }
    }
}

/// Turn a panic into an error, so that it only ends what has caused it.
pub(crate) async fn catch_panic<T>(work: impl Future<Output = Result<T>>) -> Result<T> {
    AssertUnwindSafe(work).catch_unwind().await.unwrap_or_else(|panic| {
        let message = panic.downcast_ref::<String>().map(String::as_str).or(panic.downcast_ref::<&str>().copied());
        Err(Error::Panicked(message.unwrap_or("without a message").to_string()))
    })
}

impl From<sqlx::Error> for Error {
    fn from(err: sqlx::Error) -> Self {
        use sqlx::error::ErrorKind;
        if let sqlx::Error::Database(e) = &err {
            let message = e.message().to_string();
            match e.kind() {
                ErrorKind::UniqueViolation => return Error::RecordNotUnique(message),
                ErrorKind::ForeignKeyViolation => return Error::InvalidForeignKey(message),
                ErrorKind::NotNullViolation => return Error::NotNullViolation(message),
                ErrorKind::CheckViolation => return Error::CheckViolation(message),
                _ => {}
            }
            match e.code().as_deref() {
                Some("23P01") => return Error::ExclusionViolation(message),
                Some("40001" | "40P01") => return Error::Deadlocked(message),
                Some("55P03") => return Error::LockTimeout(message),
                // SQLite: SQLITE_BUSY and SQLITE_LOCKED, with the reason in the upper bits.
                Some(code) if code.len() < 5 && code.parse::<u32>().is_ok_and(|code| matches!(code & 0xff, 5 | 6)) => {
                    return Error::LockTimeout(message);
                }
                _ => {}
            }
            #[cfg(feature = "mysql")]
            if let Some(e) = e.try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>()
                && matches!(e.number(), 1205 | 3572)
            {
                return Error::LockTimeout(message);
            }
        }
        Error::Database(err)
    }
}

impl From<minijinja::Error> for Error {
    fn from(err: minijinja::Error) -> Self {
        if err.kind() == minijinja::ErrorKind::TemplateNotFound {
            return Error::MissingTemplate(err.detail().unwrap_or("").to_string());
        }
        let mut msg = err.to_string();
        let mut source = std::error::Error::source(&err);
        while let Some(s) = source {
            msg.push_str(&format!("\n  caused by: {s}"));
            source = s.source();
        }
        Error::Template(msg)
    }
}

impl From<toml::de::Error> for Error {
    fn from(err: toml::de::Error) -> Self {
        Error::Config(err.to_string())
    }
}
