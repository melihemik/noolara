//! What happens in the app, for those who watch it: [events](#events) with the time that something
//! took (`ActiveSupport::Notifications`), and [errors](#errors) (`Rails.error`).
//!
//! # Events
//!
//! The framework tells about nearly everything that it does. An application can listen, to count
//! something or to find out what is slow:
//!
//! ```
//! # use noolara::prelude::*;
//! # fn f(app: Application) -> Application {
//! app.subscribe("sql.record", |event| {
//!     if event.duration.as_millis() > 100 {
//!         log::warn!("slow, in {}: {}", event.context["controller"], event.payload["sql"]);
//!     }
//! })
//! # }
//! ```
//!
//! A name says what has happened, and after the dot where. `"record"` stands for all events of
//! records, and `"*"` for all that there are. These are the ones of the framework, with what is in
//! their `payload`. Times are in milliseconds.
//!
//! | event | payload |
//! |---|---|
//! | `process_action.controller` | `controller`, `action`, `method`, `path`, `format`, `params`, `status`, `queries`, `query_time`, `view_time` |
//! | `halted_callback.controller` | `controller` |
//! | `redirect_to.controller` | `location`, `status` |
//! | `rate_limit.controller` | `key`, `limit`, `within`, `count` |
//! | `unpermitted_parameters.controller` | `keys` |
//! | `unsupported_browser.controller` | `browser`, `version`, `user_agent` |
//! | `render_template.view`, `render_layout.view`, `render_partial.view` | `template` |
//! | `render_collection.view` | `template`, `count`. The partials of a collection have no events of their own |
//! | `read_fragment.view` | `key`, `hit` |
//! | `sql.record` | `sql`, `params`, `database`, `replica`, `rows` |
//! | `transaction.record` | `database`, `outcome`: `commit` or `rollback` |
//! | `enqueue.jobs` | `job`, `queue`, `priority`, `run_at` |
//! | `perform.jobs` | `job`, `id`, `queue`, `attempt`, `outcome`: `done`, `retry`, `failed`, `discarded` or `interrupted`, `queries`, `query_time` |
//! | `deliver.mailer` | `subject`, `from`, `to`, `cc`, `bcc`, `message_id`, `delivery_method` |
//! | `process.mailbox` | `mailbox`, `id` of the [mail](crate::mailbox::InboundEmail), `status` |
//! | `subscribe.cable` | `channel`, `params` |
//! | `perform_action.cable` | `channel`, `action`, `params` |
//! | `broadcast.cable` | `stream`, `bytes` |
//! | `read.cache` | `keys`, `hits` |
//! | `write.cache`, `delete.cache` | `keys` |
//! | `increment.cache` | `key`, `by` |
//! | `generate.cache` | `key`, for what [`fetch`](crate::cache::Cache::fetch) has to make |
//! | `upload.storage`, `delete.storage` | `service`, `key` |
//! | `download.storage` | `service`, `key`. It's over when the content begins to arrive |
//! | `transform.storage` | `key`, `variation` |
//! | `preview.storage`, `analyze.storage` | `key` |
//!
//! The `context` is the same for all events of a request or job: `request_id`, `method`, `path`,
//! `controller` and `action`, or `job`, `job_id`, `queue` and `attempt`, and what
//! [`set_context`] adds. What channels do has `request_id`, `channel` and `action`, and what a task
//! of the app does has `task`.
//!
//! What an event is about waits until all have heard of it. Those who have more to do with it than
//! to count or to write something down leave that to a task of their own. This one writes all
//! events as lines of JSON:
//!
//! ```no_run
//! # use noolara::prelude::*;
//! use tokio::io::AsyncWriteExt;
//!
//! # async fn f(app: Application) -> std::io::Result<Application> {
//! let mut file = tokio::fs::File::create("log/events.json").await?;
//! let (sender, mut lines) = tokio::sync::mpsc::unbounded_channel();
//! tokio::spawn(async move {
//!     while let Some(line) = lines.recv().await {
//!         let _ = file.write_all(format!("{line}\n").as_bytes()).await;
//!     }
//! });
//! let app = app.subscribe("*", move |event| {
//!     let _ = sender.send(json!(event));
//! });
//! # Ok(app) }
//! ```
//!
//! Apps can have events of their own. [`notify`] tells about something, [`instrument`] also how
//! long it took, and [`start`] is for what isn't a single future:
//!
//! ```
//! # use noolara::prelude::*;
//! use noolara::monitoring;
//!
//! # async fn read(file: &str) -> Result<Vec<String>> { Ok(vec![]) }
//! # async fn import(user_id: i64, file: &str) -> Result<()> {
//! monitoring::notify("sign_up.shop", json!({ "user_id": user_id }));
//! let rows = monitoring::instrument("read_prices.shop", json!({ "file": file }), read(file)).await?;
//! # Ok(()) }
//! ```
//!
//! # Errors
//!
//! Some have to know when something goes wrong, such as a service that writes mails to you:
//!
//! ```
//! # use noolara::prelude::*;
//! # fn tell_service(text: String) {}
//! # fn f(app: Application) -> Application {
//! app.on_error(|report| {
//!     tell_service(format!("{:?} in {}: {} {}", report.severity, report.source, report.error, report.context));
//! })
//! # }
//! ```
//!
//! They hear about each request that ends with a status from 500 on, each job that has failed for
//! good, and what else nobody has taken care of. What a visitor has done wrong isn't an error in
//! this sense. The app can also tell them about an error that isn't the end of everything:
//!
//! ```
//! # use noolara::prelude::*;
//! # async fn ask_the_weather_service() -> Result<String> { Ok(String::new()) }
//! # async fn f() -> Result<()> {
//! // Without a forecast the page is still good: report the error, and go on (`Rails.error.handle`).
//! let forecast = ask_the_weather_service().await.or_report().unwrap_or_default();
//! // Report it, although somebody else is going to deal with it (`Rails.error.record`).
//! let forecast = ask_the_weather_service().await.reported()?;
//! # Ok(()) }
//! ```

mod errors;
mod events;

pub use errors::{ErrorReport, ReportError, Severity, report, unexpected};
pub(crate) use errors::{OnError, fault};
pub use events::{Event, Measurement, Subscriber, instrument, notify, start};
pub(crate) use events::{check, is_used, milliseconds, publish, publish_in};

use crate::app::App;
use crate::support::current;
use serde::Serialize;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, RwLock};

type Listeners<T> = RwLock<Vec<Arc<T>>>;

/// Those who want to know what happens in an app.
#[derive(Default)]
pub(crate) struct Watchers {
    events: Listeners<events::Listener>,
    errors: Listeners<OnError>,
}

fn current_app() -> Option<App> {
    current::app().or_else(current::app_of_test)
}

/// All of them who want to know about this. They are called without the lock.
fn chosen<T>(all: &Listeners<T>, wants: impl Fn(&T) -> bool) -> Vec<Arc<T>> {
    let all = all.read().unwrap_or_else(|poisoned| poisoned.into_inner());
    all.iter().filter(|listener| wants(listener)).cloned().collect()
}

fn add<T>(all: &Listeners<T>, listener: Arc<T>) {
    all.write().unwrap_or_else(|poisoned| poisoned.into_inner()).push(listener);
}

fn remove<T>(all: &Listeners<T>, listener: &Arc<T>) {
    all.write().unwrap_or_else(|poisoned| poisoned.into_inner()).retain(|other| !Arc::ptr_eq(other, listener));
}

/// What they do wrong is no reason for others to stop.
fn call(about: &str, listener: impl FnOnce()) {
    if catch_unwind(AssertUnwindSafe(listener)).is_err() {
        log::error!("a subscriber has panicked because of {about}");
    }
}

/// Say more about the current request or job. All of its events and errors have it in their
/// `context` from now on (`Rails.error.set_context`).
///
/// ```
/// # use noolara::prelude::*;
/// # struct User { id: i64 }
/// # async fn authenticate(c: &Context) -> Result<User> { Ok(User { id: 1 }) }
/// use noolara::monitoring;
///
/// # struct ApplicationController;
/// impl Controller for ApplicationController {
///     async fn before_action(c: &mut Context) -> Result<()> {
///         let user = authenticate(c).await?;
///         monitoring::set_context("user_id", user.id);
///         Ok(())
///     }
/// }
/// ```
pub fn set_context(key: &str, value: impl Serialize) {
    current::add_context(key, serde_json::to_value(value).unwrap_or_default());
}
