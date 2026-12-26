//! # noolara
//!
//! A Rails-inspired, batteries-included web framework for Rust: routing, controllers
//! with filters, an ActiveRecord-style ORM with migrations and validations, views with
//! layouts/partials/helpers/forms, sessions, flash, cookies, CSRF protection, i18n,
//! caching, background jobs, mailers, ActionCable websockets, file storage, encrypted
//! credentials, generators and an integration test client.
//!
//! ```no_run
//! use noolara::prelude::*;
//!
//! #[tokio::main]
//! async fn main() -> noolara::Result<()> {
//!     Application::new()?
//!         .routes(|r| {
//!             r.root(|_c: Context| async { Ok(Response::html("<h1>Hello, noolara!</h1>")) });
//!         })
//!         .run()
//!         .await
//! }
//! ```

pub mod app;
pub mod cable;
pub mod cache;
pub mod cli;
pub mod config;
pub mod controller;
pub mod error;
pub mod generators;
pub mod http;
pub mod i18n;
pub mod jobs;
pub mod mailbox;
pub mod mailer;
#[cfg(feature = "mongodb")]
pub mod mongo;
pub mod monitoring;
pub mod record;
pub mod rich_text;
pub mod routing;
pub mod security;
pub mod server;
pub mod storage;
pub mod support;
pub mod testing;
pub mod view;

pub use cli::main as run;
pub use error::{Error, Result};
pub use noolara_macros::Model;

/// The template engine, for [helpers of your own](app::Application::helpers).
pub use minijinja;
#[doc(hidden)]
pub use {chrono, log, regex, serde, serde_json, tokio};

// Lets the framework's own models use the derive macro, whose code refers to `::noolara`.
extern crate self as noolara;

/// Everything an application usually needs: `use noolara::prelude::*;`.
pub mod prelude {
    pub use crate::Model;
    pub use crate::app::{App, Application, Next};
    pub use crate::cable::{Channel, Subscription};
    pub use crate::config::{Config, Environment};
    pub use crate::controller::{Context, Controller, Layout, Resource};
    pub use crate::error::{Error, Result};
    pub use crate::http::{CookieOptions, Format, Params, Permit, Request, Response, SetCookie, UploadedFile};
    pub use crate::jobs::Job;
    pub use crate::mailbox::{IncomingMail, Mailbox};
    pub use crate::mailer::Mail;
    pub use crate::monitoring::ReportError;
    pub use crate::record::{
        BelongsTo, ColumnType, Db, Errors, FromValue, HasMany, HasOne, HasSecurePassword, Id, Migration, Model, ModelSchema, Order, Page,
        Query, Record, Schema, ToValue, Value,
    };
    pub use crate::rich_text::{Embeddable, HasRichText, RichText};
    pub use crate::routing::{Router, ScopeOptions};
    pub use crate::storage::{Attachable, Attachment, Blob, HasManyAttached, HasOneAttached};
    pub use crate::support::time::{DurationExt, NumericDuration, TimeExt, Tz, now, today};
    pub use crate::support::{Blank, StringExt};
    pub use crate::view::{TurboStream, context};
    pub use crate::{db_enum, values};
    pub use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
    pub use rust_decimal::Decimal;
    pub use serde::{Deserialize, Serialize};
    pub use serde_json::json;
    pub use uuid::Uuid;
}
