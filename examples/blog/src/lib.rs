pub mod channels;
pub mod controllers;
pub mod db;
pub mod jobs;
pub mod mailers;
pub mod models;
pub mod routes;

use noolara::prelude::*;

/// The application, configured for the current environment (`NOOLARA_ENV`).
pub fn application() -> noolara::Result<Application> {
    Ok(application_with(Config::load()?))
}

/// The application with an explicit configuration (used by tests).
pub fn application_with(config: Config) -> Application {
    let app = Application::with_config(config).routes(routes::draw).migrations(db::migrate::all()).seeds(db::seeds::run);
    let app = jobs::register(app);
    channels::register(app)
}
