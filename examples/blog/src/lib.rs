//! Blog: the parts of the application, and what puts them together.

pub mod channels;
pub mod controllers;
pub mod db;
pub mod jobs;
pub mod mailboxes;
pub mod mailers;
pub mod models;
pub mod routes;
pub mod tasks;

use noolara::prelude::*;

/// The application, for `main` and for tests.
pub fn application(config: Config) -> Application {
    Application::with_config(config)
        .routes(routes::draw)
        .migrations(db::migrate::all())
        .schema(db::schema::define)
        .seeds(db::seeds::run)
        .include(jobs::register)
        .include(mailers::register)
        .include(mailboxes::register)
        .include(channels::register)
        .include(tasks::register)
}
