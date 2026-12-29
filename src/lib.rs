//! A web framework that does what Ruby on Rails does, and does it the way Rails does: routes,
//! controllers, models with migrations, templates and forms, background jobs, mails, live updates,
//! files, texts with formatting, a cache, tests, and generators that write the first version of your
//! code.
//!
//! ```no_run
//! use noolara::prelude::*;
//!
//! #[tokio::main]
//! async fn main() -> Result<()> {
//!     Application::new()?
//!         .routes(|r| {
//!             r.root(|_c: Context| async { Ok(Response::html("<h1>Hello, noolara!</h1>")) });
//!         })
//!         .run()
//!         .await
//! }
//! ```
//!
//! Most applications begin with `noolara new blog`, which writes one with everything in its place.
//! The [README](https://github.com/melihemik/noolara#readme) shows how to go on from there.
//!
//! # Guides
//!
//! The page of each module begins with a guide.
//!
//! | What you want to do | Where it is explained |
//! |---|---|
//! | Put an application together, and know what happens to a request | [`app`] |
//! | Say which address leads where | [`routing`] |
//! | Share a part of an application with others, or take one of theirs | [`app::engine`] |
//! | Answer requests: parameters, sessions, cookies, filters, redirects, streams | [`controller`] |
//! | Write pages and forms, with Turbo and Stimulus | [`view`] |
//! | Describe models, and find, check and save records | [`record`] |
//! | Connect models with each other | [`record::associations`] |
//! | Ask the database questions | [`record::query`] |
//! | Change its tables | [`record::migration`] |
//! | Use transactions, replicas and several databases | [`record::db`] |
//! | Keep columns secret | [`record::encryption`] |
//! | Do work in the background, or every day at five | [`jobs`] |
//! | Send mails | [`mailer`] |
//! | Get mails | [`mailbox`] |
//! | Change pages that are open | [`cable`] |
//! | Keep files, and show images in several sizes | [`storage`] |
//! | Let people write texts with formatting and pictures | [`rich_text`] |
//! | Speak the language of the visitor | [`i18n`] |
//! | Work with times and time zones | [`support::time`] |
//! | Not compute things twice | [`cache`] |
//! | Test all of this | [`testing`] |
//! | Watch the application at work, and hear of errors | [`monitoring`] |
//! | Change settings, and keep secrets in the repository | [`config`] |
//! | Generate code | [`generators`] |
//! | Write commands of your own | [`cli`] |
//! | Sign, encrypt and hash | [`security`] |
//!
//! What applications need most is in the [`prelude`].
//!
//! # Features
//!
//! `sqlite` is on unless you turn it off. `postgres` and `mysql` add these databases, `smtp` sends
//! mails, `images` makes other sizes of images, `s3` keeps files in Amazon S3 and what works like
//! it, and `mongodb` adds a connection to MongoDB (in the module `mongo`).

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
pub use noolara_macros::{Model, Polymorphic, files, run};

/// The template engine, for [helpers of your own](app::Application::helpers).
pub use minijinja;
#[doc(hidden)]
pub use {chrono, log, regex, serde, serde_json, tokio};

// Lets the framework's own models use the derive macro, whose code refers to `::noolara`.
extern crate self as noolara;

/// Everything an application usually needs: `use noolara::prelude::*;`.
pub mod prelude {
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
        Polymorphic, Query, Record, Schema, ToValue, Value,
    };
    pub use crate::rich_text::{Embeddable, HasRichText, RichText};
    pub use crate::routing::{Router, ScopeOptions};
    pub use crate::storage::{Attachable, Attachment, Blob, HasManyAttached, HasOneAttached};
    pub use crate::support::time::{DurationExt, NumericDuration, TimeExt, Tz, now, today};
    pub use crate::support::{Blank, StringExt};
    pub use crate::view::{TurboStream, context};
    pub use crate::{Model, Polymorphic, db_enum, values};
    pub use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
    pub use rust_decimal::Decimal;
    pub use serde::{Deserialize, Serialize};
    pub use serde_json::json;
    pub use uuid::Uuid;
}
