//! Tests of a whole app (`ActionDispatch::IntegrationTest`): send requests as a browser does, and
//! look at the answers.
//!
//! ```no_run
//! use noolara::prelude::*;
//! use noolara::testing::TestClient;
//!
//! #[tokio::test]
//! async fn home_page() {
//!     let app = Application::with_config(noolara::config::Config::defaults(noolara::config::Environment::Test))
//!         .routes(|r| { r.root(|_c: Context| async { Ok(Response::html("<h1>Hi</h1>")) }); });
//!     let client = TestClient::build(app).await.unwrap();
//!     client.get("/").await.assert_ok().assert_select("h1", "Hi");
//! }
//! ```
//!
//! [`TestResponse::assert_select`] finds elements with CSS selectors, and looks what is in them.
//! [`HtmlPart`] does the same with mails and the results of helpers.
//!
//! # Real browsers
//!
//! [`TestClient::browser`] opens the app in Chrome, for tests of whole stories with everything that
//! scripts do. The module [`browser`] tells more about these system tests.
//!
//! # The database
//!
//! Tests run at the same time, and none of them sees what the others do:
//!
//! * SQLite in memory (`database.url = "sqlite::memory:"`) is new for each [`TestClient::build`].
//! * On a server there are as many databases as tests run at the same time: `blog_test`,
//!   `blog_test_2` and so on. They are created when they are needed, and again when the migrations
//!   or the schema have changed. Whatever a test does there is part of a transaction that is never
//!   committed, so the next one finds everything as it was. Transactions within, and what is to
//!   happen after them, work as usual.
//! * A file is shared by all tests, so let them run one after the other: `cargo test -- --test-threads=1`.
//!
//! The records in `tests/fixtures` are there from the start, see [`Fixtures`].
//!
//! # Time
//!
//! [`TestClient::travel`] lets days pass in no time.
//!
//! # What nobody sees
//!
//! [`TestClient::capture_events`] tells what the app does meanwhile, such as asking the database,
//! and [`TestClient::capture_errors`] which errors were reported.

pub mod browser;
mod cable;
mod client;
mod database;
mod fixtures;
mod html;
mod monitoring;
mod response;

pub use browser::{PagePart, TestBrowser};
pub use cable::{TestCable, TestSubscription};
pub use client::TestClient;
pub use fixtures::{Fixtures, identify};
pub use html::{Expected, HtmlPart};
pub use response::TestResponse;
