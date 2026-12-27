//! `ActiveSupport::Notifications`: who has subscribed to what, and how they are told.

use super::{Watchers, add, call, chosen, current_app, remove};
use crate::app::{App, AppInner};
use crate::error::{Error, Result};
use crate::support::time::now;
use crate::support::{current, similar};
use chrono::{DateTime, Utc};
use serde::{Serialize, Serializer};
use serde_json::{Map, Value};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

/// The events of the framework itself.
const OWN: &[&str] = &[
    "process_action.controller",
    "halted_callback.controller",
    "redirect_to.controller",
    "rate_limit.controller",
    "unpermitted_parameters.controller",
    "unsupported_browser.controller",
    "render_template.view",
    "render_layout.view",
    "render_partial.view",
    "render_collection.view",
    "read_fragment.view",
    "sql.record",
    "transaction.record",
    "enqueue.jobs",
    "perform.jobs",
    "deliver.mailer",
    "process.mailbox",
    "subscribe.cable",
    "perform_action.cable",
    "broadcast.cable",
    "read.cache",
    "write.cache",
    "delete.cache",
    "increment.cache",
    "generate.cache",
    "upload.storage",
    "download.storage",
    "delete.storage",
    "transform.storage",
    "preview.storage",
    "analyze.storage",
];

/// Whether anybody in this process has ever subscribed. If not, there is no need to look for them.
static IS_USED: AtomicBool = AtomicBool::new(false);

pub(crate) fn is_used() -> bool {
    IS_USED.load(Ordering::Relaxed)
}

/// Something that has happened in the app. As JSON it has the time that it took as `milliseconds`.
#[derive(Debug, Clone, Serialize)]
#[non_exhaustive]
pub struct Event {
    pub name: String,
    /// When it began.
    pub started_at: DateTime<Utc>,
    #[serde(rename = "milliseconds", serialize_with = "in_milliseconds")]
    pub duration: Duration,
    /// What it's about, see [the list](super#events).
    pub payload: Value,
    /// The request or job that it belongs to.
    pub context: Value,
    /// Why it has failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn in_milliseconds<S: Serializer>(time: &Duration, serializer: S) -> std::result::Result<S::Ok, S::Error> {
    serializer.serialize_f64(milliseconds(*time))
}

/// With three digits, which are microseconds.
pub(crate) fn milliseconds(time: Duration) -> f64 {
    time.as_micros() as f64 / 1000.0
}

type OnEvent = Box<dyn Fn(&Event) + Send + Sync>;

pub(super) struct Listener {
    names: String,
    on_event: OnEvent,
}

impl Listener {
    fn wants(&self, name: &str) -> bool {
        let place = || name.rsplit_once('.').is_some_and(|(_, place)| place == self.names);
        self.names == "*" || self.names == name || place()
    }
}

/// Whether there can be such events. Those of an app may have any name.
pub(crate) fn check(names: &str) -> Result<()> {
    let Some((what, place)) = names.rsplit_once('.') else { return Ok(()) };
    let (what, here) = match place {
        "action_controller" => (what, "controller"),
        "action_view" => (what, "view"),
        "active_record" => (what, "record"),
        "active_job" => (what, "jobs"),
        "action_mailer" => (what, "mailer"),
        "action_cable" => (what, "cable"),
        "active_support" => (what.trim_start_matches("cache_"), "cache"),
        "active_storage" => (what.trim_start_matches("service_"), "storage"),
        place => (what, place),
    };
    let is_own = OWN.iter().any(|name| name.rsplit_once('.').is_some_and(|(_, place)| place == here));
    if !is_own || OWN.contains(&names) {
        return Ok(());
    }
    let hint = similar(&format!("{what}.{here}"), OWN.iter().copied()).map(|name| format!(", did you mean {name}?")).unwrap_or_default();
    Err(Error::Config(format!("there is no event {names}{hint}")))
}

/// Hears about events until it's dropped, see [`App::subscribe`].
#[must_use = "it only hears about events until it's dropped"]
pub struct Subscriber {
    app: Weak<AppInner>,
    listener: Arc<Listener>,
}

impl Drop for Subscriber {
    fn drop(&mut self) {
        if let Some(app) = App::upgrade(&self.app) {
            remove(&app.watchers().events, &self.listener);
        }
    }
}

impl Watchers {
    pub fn subscribe(&self, names: &str, on_event: OnEvent) {
        self.listen(names, on_event);
    }

    fn listen(&self, names: &str, on_event: OnEvent) -> Arc<Listener> {
        let listener = Arc::new(Listener { names: names.into(), on_event });
        add(&self.events, listener.clone());
        IS_USED.store(true, Ordering::Relaxed);
        listener
    }

    /// `make` tells the payload, if anybody wants to know it.
    fn publish(&self, name: &str, duration: Duration, error: Option<String>, make: impl FnOnce() -> Value) {
        let listeners = chosen(&self.events, |listener| listener.wants(name));
        if listeners.is_empty() {
            return;
        }
        let started_at = now() - chrono::Duration::from_std(duration).unwrap_or_default();
        let context = Value::Object(current::context());
        let event = Event { name: name.into(), started_at, duration, payload: make(), context, error };
        for listener in listeners {
            call(name, || (listener.on_event)(&event));
        }
    }
}

impl App {
    /// Hear about [events](crate::monitoring#events) from now on, and only as long as the returned
    /// value is kept. For all of the time there is
    /// [`Application::subscribe`](crate::app::Application::subscribe).
    pub fn subscribe(&self, names: &str, f: impl Fn(&Event) + Send + Sync + 'static) -> Result<Subscriber> {
        check(names)?;
        Ok(Subscriber { app: self.downgrade(), listener: self.watchers().listen(names, Box::new(f)) })
    }
}

/// Tell those who watch the current app about something that the framework has done.
pub(crate) fn publish(name: &'static str, started: Instant, error: Option<&Error>, payload: impl FnOnce() -> Value) {
    if is_used()
        && let Some(app) = current_app()
    {
        publish_in(&app, name, started, error, payload);
    }
}

/// The same for an app that is known.
pub(crate) fn publish_in(app: &App, name: &'static str, started: Instant, error: Option<&Error>, payload: impl FnOnce() -> Value) {
    debug_assert!(OWN.contains(&name), "{name} is missing in the list");
    if is_used() {
        app.watchers().publish(name, started.elapsed(), error.map(Error::to_string), payload);
    }
}

fn publish_own(name: &str, duration: Duration, error: Option<String>, payload: impl FnOnce() -> Value) {
    if let Some(app) = current_app() {
        app.watchers().publish(name, duration, error, payload);
    }
}

/// Tell [subscribers](super#events) that something has happened (`Rails.event.notify`). The
/// payload is anything that serde can write as JSON.
pub fn notify(name: &str, payload: impl Serialize) {
    publish_own(name, Duration::ZERO, None, || serde_json::to_value(payload).unwrap_or_default());
}

/// Do something, and tell [subscribers](super#events) how long it took and whether it has failed
/// (`ActiveSupport::Notifications.instrument`).
pub async fn instrument<T>(name: &str, payload: impl Serialize, work: impl Future<Output = Result<T>>) -> Result<T> {
    let started = Instant::now();
    let result = work.await;
    let error = result.as_ref().err().map(Error::to_string);
    publish_own(name, started.elapsed(), error, || serde_json::to_value(payload).unwrap_or_default());
    result
}

/// Begin with something that [subscribers](super#events) hear about when it's over, which is when
/// the returned value is dropped.
///
/// ```
/// # use noolara::prelude::*;
/// use noolara::monitoring;
///
/// # fn save(line: &str) -> Result<()> { Ok(()) }
/// fn import(lines: &[&str]) -> Result<()> {
///     let mut event = monitoring::start("import.shop");
///     for line in lines {
///         save(line)?;
///     }
///     event.set("lines", lines.len());
///     Ok(())
/// }
/// ```
pub fn start(name: &str) -> Measurement {
    Measurement { name: name.into(), started: Instant::now(), payload: Map::new() }
}

/// Something that goes on, see [`start`].
#[must_use = "the event is over when this is dropped"]
pub struct Measurement {
    name: String,
    started: Instant,
    payload: Map<String, Value>,
}

impl Measurement {
    /// Add something to the payload.
    pub fn set(&mut self, key: &str, value: impl Serialize) {
        self.payload.insert(key.into(), serde_json::to_value(value).unwrap_or_default());
    }
}

impl Drop for Measurement {
    fn drop(&mut self) {
        let payload = std::mem::take(&mut self.payload);
        publish_own(&self.name, self.started.elapsed(), None, || Value::Object(payload));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_events() {
        let wants = |names: &str, name: &str| Listener { names: names.into(), on_event: Box::new(|_| ()) }.wants(name);
        assert!(wants("sql.record", "sql.record") && wants("record", "sql.record") && wants("*", "sql.record") && wants("done", "done"));
        assert!(!wants("sql", "sql.record") && !wants("sql.record", "transaction.record") && !wants("cord", "sql.record"));

        let problem =
            |names: &str| check(names).err().map(|error| error.to_string().replace("Configuration error: there is no event ", ""));
        for names in ["sql.record", "record", "*", "import.shop", "anything"] {
            assert_eq!(problem(names), None);
        }
        assert_eq!(problem("sqll.record").unwrap(), "sqll.record, did you mean sql.record?");
        assert_eq!(problem("something_else.view").unwrap(), "something_else.view");
        assert_eq!(problem("sql.active_record").unwrap(), "sql.active_record, did you mean sql.record?");
        assert_eq!(problem("cache_read.active_support").unwrap(), "cache_read.active_support, did you mean read.cache?");
        assert_eq!(problem("service_upload.active_storage").unwrap(), "service_upload.active_storage, did you mean upload.storage?");
    }
}
