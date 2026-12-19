//! The framework-wide error type. Each variant maps to an HTTP status the same way
//! Rails' `config.action_dispatch.rescue_responses` does.

use crate::http::Response;
use crate::record::Errors;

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

    /// Stop the filter chain and send this response (like rendering inside a `before_action`).
    #[error("halted with status {}", .0.status)]
    Halt(Box<Response>),

    /// Arbitrary HTTP status with a message.
    #[error("{1}")]
    Status(u16, String),

    #[error("Database error: {0}")]
    Database(#[from] sqlx::Error),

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
            Error::ParameterMissing(_) | Error::BadRequest(_) => 400,
            Error::Unauthorized => 401,
            Error::Forbidden => 403,
            Error::TooManyRequests => 429,
            Error::Halt(r) => r.status,
            Error::Status(s, _) => *s,
            _ => 500,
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
            Error::ActionNotFound(_) => "action_not_found",
            Error::MissingTemplate(_) => "missing_template",
            Error::Unauthorized => "unauthorized",
            Error::Forbidden => "forbidden",
            Error::TooManyRequests => "too_many_requests",
            Error::Halt(_) => "halt",
            Error::Status(..) => "status",
            Error::Database(_) => "database_error",
            Error::Migration(_) => "migration_error",
            Error::Template(_) => "template_error",
            Error::Config(_) => "config_error",
            Error::Io(_) => "io_error",
            Error::Json(_) => "json_error",
            Error::Message(_) => "error",
        }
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
