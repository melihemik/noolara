//! What the current request or job is about, for code that isn't handed the request
//! (`ActiveSupport::CurrentAttributes`): the language, the time zone, and values of your own.
//!
//! ```
//! use noolara::support::current;
//!
//! #[derive(Clone)]
//! struct CurrentUser { name: String }
//!
//! # tokio::runtime::Runtime::new().unwrap().block_on(current::scope(async {
//! // In a `before_action`:
//! current::set(CurrentUser { name: "Ada".into() });
//! // Anywhere below, such as a model's `before_save`:
//! assert_eq!(current::get::<CurrentUser>().unwrap().name, "Ada");
//! # }));
//! ```
//!
//! Every request and every job starts without values, except for jobs with those that
//! [`Application::pass_to_jobs`](crate::app::Application::pass_to_jobs) speaks of. Tasks started with
//! `tokio::spawn` don't see them.

use crate::app::{App, AppInner};
use crate::error::Error;
use crate::i18n::I18n;
use crate::support::lock;
use chrono_tz::Tz;
use serde_json::{Map, Value};
use std::any::{Any, TypeId};
use std::cell::RefCell;
use std::collections::HashMap;
use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::Duration;

/// The language and the clocks of the people that the work is for.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Region {
    pub locale: String,
    pub zone: Tz,
}

/// What a scope starts with.
#[derive(Clone)]
pub(crate) struct Surroundings {
    pub app: Option<App>,
    pub i18n: Arc<I18n>,
    pub region: Region,
    pub id: Option<Arc<str>>,
    /// What those who watch the app are told with everything that happens.
    pub context: Map<String, Value>,
}

impl Default for Surroundings {
    /// Without an app, everything is in English and UTC.
    fn default() -> Self {
        static I18N: LazyLock<Arc<I18n>> = LazyLock::new(|| Arc::new(I18n::new("en")));
        let region = Region { locale: "en".into(), zone: Tz::UTC };
        Surroundings { app: None, i18n: I18N.clone(), region, id: None, context: Map::new() }
    }
}

struct Current {
    surroundings: Surroundings,
    statistics: Statistics,
    /// Whether questions may go to replicas of the database.
    may_ask_replicas: bool,
    /// Whether it has changed something in a database that has replicas.
    has_written: bool,
    panicked_at: Option<(String, usize)>,
    /// The last error that they were told about, although it goes on.
    reported: Option<String>,
    values: HashMap<TypeId, Box<dyn Any + Send>>,
}

impl Current {
    fn new(surroundings: Surroundings) -> Self {
        Current {
            surroundings,
            statistics: Statistics::default(),
            may_ask_replicas: false,
            has_written: false,
            panicked_at: None,
            reported: None,
            values: HashMap::new(),
        }
    }
}

/// What a request or job has done so far.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Statistics {
    /// Database statements.
    pub queries: u32,
    pub query_time: Duration,
    /// Time spent on templates, including the queries that they make.
    pub view_time: Duration,
}

tokio::task_local! {
    static CURRENT: Mutex<Current>;
}

fn with<T>(f: impl FnOnce(&mut Current) -> T) -> Option<T> {
    CURRENT.try_with(|current| f(&mut lock(current))).ok()
}

/// Run a future with room for values of its own. Requests and jobs have it already; this is for
/// scripts and tests.
pub fn scope<F: Future>(future: F) -> impl Future<Output = F::Output> {
    scope_with(surroundings(), future)
}

pub(crate) fn scope_with<F: Future>(surroundings: Surroundings, future: F) -> impl Future<Output = F::Output> {
    CURRENT.scope(Mutex::new(Current::new(surroundings)), future)
}

fn surroundings() -> Surroundings {
    with(|c| c.surroundings.clone()).unwrap_or_else(|| app_of_test().map(|app| app.surroundings()).unwrap_or_default())
}

thread_local! {
    /// Every test has a thread for itself.
    static OF_TEST: RefCell<Weak<AppInner>> = const { RefCell::new(Weak::new()) };
}

/// The app of the test that runs in this thread, for what it does outside of requests.
pub(crate) fn app_of_test() -> Option<App> {
    OF_TEST.with_borrow(App::upgrade)
}

pub(crate) fn set_app_of_test(app: &App) {
    OF_TEST.set(app.downgrade());
}

/// The app that the current request or job belongs to.
pub(crate) fn app() -> Option<App> {
    with(|c| c.surroundings.app.clone()).flatten()
}

/// The id of the request, which is also in its log lines and its `X-Request-Id` header.
pub fn id() -> Option<Arc<str>> {
    with(|c| c.surroundings.id.clone()).flatten()
}

/// How many statements and how much time the current request or job has needed so far.
///
/// ```
/// # use noolara::prelude::*;
/// use noolara::support::current;
///
/// # tokio::runtime::Runtime::new().unwrap().block_on(current::scope(async {
/// let db = Db::memory().await?;
/// db.scalar::<i64>("SELECT 1", &[]).await?;
/// assert_eq!(current::statistics().queries, 1);
/// # Ok::<(), noolara::Error>(())
/// # })).unwrap();
/// ```
pub fn statistics() -> Statistics {
    with(|c| c.statistics).unwrap_or_default()
}

/// `12.3ms (Views: 3.1ms | Database: 1.2ms, 4 queries)`
pub(crate) fn summary(elapsed: Duration) -> String {
    let milliseconds = |time: Duration| format!("{:.1}ms", time.as_secs_f64() * 1000.0);
    let done = statistics();
    let mut parts = Vec::new();
    if !done.view_time.is_zero() {
        parts.push(format!("Views: {}", milliseconds(done.view_time)));
    }
    if done.queries > 0 {
        let queries = if done.queries == 1 { "query" } else { "queries" };
        parts.push(format!("Database: {}, {} {queries}", milliseconds(done.query_time), done.queries));
    }
    match parts.is_empty() {
        true => milliseconds(elapsed),
        false => format!("{} ({})", milliseconds(elapsed), parts.join(" | ")),
    }
}

pub(crate) fn count_query(time: Duration) {
    with(|c| {
        c.statistics.queries += 1;
        c.statistics.query_time += time;
    });
}

/// Let replicas of the database answer questions from now on.
pub(crate) fn allow_replicas() {
    with(|c| c.may_ask_replicas = true);
}

/// Whether they may. Not after a change: they don't know about it yet.
pub(crate) fn may_ask_replicas() -> bool {
    with(|c| c.may_ask_replicas && !c.has_written).unwrap_or_default()
}

pub(crate) fn note_change() {
    with(|c| c.has_written = true);
}

pub(crate) fn has_written() -> bool {
    with(|c| c.has_written).unwrap_or_default()
}

pub(crate) fn count_view(time: Duration) {
    with(|c| c.statistics.view_time += time);
}

/// File and line of the last panic.
pub(crate) fn panic_location() -> Option<(String, usize)> {
    with(|c| c.panicked_at.clone()).flatten()
}

pub(crate) fn set_panic_location(file: String, line: usize) {
    with(|c| c.panicked_at = Some((file, line)));
}

/// See [`crate::monitoring::set_context`].
pub(crate) fn add_context(key: &str, value: Value) {
    with(|c| c.surroundings.context.insert(key.into(), value));
}

/// What is known about the request or job.
pub(crate) fn context() -> Map<String, Value> {
    with(|c| c.surroundings.context.clone()).unwrap_or_default()
}

pub(crate) fn from_context(key: &str) -> Option<Value> {
    with(|c| c.surroundings.context.get(key).cloned()).flatten()
}

pub(crate) fn set_reported(error: &Error) {
    with(|c| c.reported = Some(error.to_string()));
}

pub(crate) fn was_reported(error: &Error) -> bool {
    with(|c| c.reported.as_ref().is_some_and(|reported| *reported == error.to_string())).unwrap_or_default()
}

/// Keep a value, one for each type, until the request or job ends.
pub fn set<T: Send + 'static>(value: T) {
    let kept = with(|c| c.values.insert(TypeId::of::<T>(), Box::new(value)));
    if kept.is_none() {
        log::warn!("current::set outside of a request, job or current::scope has no effect");
    }
}

/// The value of this type, if one was set.
pub fn get<T: Clone + 'static>() -> Option<T> {
    with(|c| c.values.get(&TypeId::of::<T>()).and_then(|v| v.downcast_ref::<T>()).cloned()).flatten()
}

/// Remove and return the value of this type.
pub fn take<T: 'static>() -> Option<T> {
    with(|c| c.values.remove(&TypeId::of::<T>())).flatten().and_then(|v| v.downcast::<T>().ok()).map(|v| *v)
}

/// The application's translations and the current locale; built-in English outside of a request.
pub(crate) fn translations() -> (Arc<I18n>, String) {
    let of = |known: &Surroundings| (known.i18n.clone(), known.region.locale.clone());
    with(|c| of(&c.surroundings)).unwrap_or_else(|| of(&surroundings()))
}

/// The language of the current request or job.
pub fn locale() -> String {
    translations().1
}

/// The time zone of the current request or job.
pub fn zone() -> Tz {
    with(|c| c.surroundings.region.zone).unwrap_or_else(|| surroundings().region.zone)
}

/// Both, for work that goes on elsewhere.
pub(crate) fn region() -> Region {
    region_here().unwrap_or_else(|| surroundings().region)
}

/// The same, or none outside of requests and jobs.
pub(crate) fn region_here() -> Option<Region> {
    with(|c| c.surroundings.region.clone())
}

pub(crate) fn set_locale(locale: &str) {
    with(|c| c.surroundings.region.locale = locale.to_string());
}

pub(crate) fn set_zone(zone: Tz) {
    with(|c| c.surroundings.region.zone = zone);
}

/// See [`crate::i18n::with_locale`].
pub(crate) async fn with_locale<F: Future>(locale: &str, work: F) -> F::Output {
    replaced_for(|region| &mut region.locale, locale.to_string(), work).await
}

/// See [`crate::i18n::in_locale`].
pub(crate) fn in_locale<T>(locale: &str, work: impl FnOnce() -> T) -> T {
    replaced(|region| &mut region.locale, locale.to_string(), work)
}

/// See [`crate::support::time::with_zone`].
pub(crate) async fn with_zone<F: Future>(zone: Tz, work: F) -> F::Output {
    replaced_for(|region| &mut region.zone, zone, work).await
}

/// See [`crate::support::time::in_zone`].
pub(crate) fn in_zone<T>(zone: Tz, work: impl FnOnce() -> T) -> T {
    replaced(|region| &mut region.zone, zone, work)
}

type Part<T> = fn(&mut Region) -> &mut T;

/// Something else in a part of the region while this runs.
fn replaced<T, R>(part: Part<T>, value: T, work: impl FnOnce() -> R) -> R {
    /// Goes back to what was there, also after a panic.
    struct Back<T>(Part<T>, Option<T>);
    impl<T> Drop for Back<T> {
        fn drop(&mut self) {
            if let Some(value) = self.1.take() {
                with(|c| *(self.0)(&mut c.surroundings.region) = value);
            }
        }
    }
    if with(|_| ()).is_none() {
        // Without a scope there is one for this.
        let mut surroundings = surroundings();
        *part(&mut surroundings.region) = value;
        return CURRENT.sync_scope(Mutex::new(Current::new(surroundings)), work);
    }
    let _back = Back(part, with(|c| std::mem::replace(part(&mut c.surroundings.region), value)));
    work()
}

async fn replaced_for<T: Clone, F: Future>(part: Part<T>, mut value: T, work: F) -> F::Output {
    if with(|_| ()).is_none() {
        let mut surroundings = surroundings();
        *part(&mut surroundings.region) = value;
        return scope_with(surroundings, work).await;
    }
    // Others may run in between, as with `join!`.
    let mut work = pin!(work);
    poll_fn(|cx| {
        replaced(part, value.clone(), || {
            let poll = work.as_mut().poll(cx);
            if let Some(mut region) = region_here() {
                value = part(&mut region).clone();
            }
            poll
        })
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn values_belong_to_their_scope() {
        set(1u8);
        assert_eq!(get::<u8>(), None);
        scope(async {
            set(1u8);
            set("text");
            scope(async { assert_eq!(get::<u8>(), None) }).await;
            assert_eq!((get::<u8>(), get::<&str>(), get::<u16>()), (Some(1), Some("text"), None));
            assert_eq!((take::<u8>(), get::<u8>()), (Some(1), None));
        })
        .await;
    }

    #[tokio::test]
    async fn another_region_for_a_moment() {
        assert_eq!((in_locale("tr", locale), locale()), ("tr".into(), "en".into()));
        scope(async {
            assert_eq!(in_locale("tr", || (locale(), in_locale("de", locale), locale())), ("tr".into(), "de".into(), "tr".into()));
            assert_eq!(in_locale("tr", || in_zone(Tz::Asia__Tokyo, region)), Region { locale: "tr".into(), zone: Tz::Asia__Tokyo });
            assert_eq!(region(), Region { locale: "en".into(), zone: Tz::UTC });
        })
        .await;
    }

    /// Work in different zones that takes turns.
    #[tokio::test]
    async fn regions_belong_to_their_work() {
        let work = |zone: Tz| async move {
            with_zone(zone, async move {
                for _ in 0..3 {
                    assert_eq!(self::zone(), zone);
                    tokio::task::yield_now().await;
                }
                set_zone(Tz::Africa__Cairo);
                tokio::task::yield_now().await;
                assert_eq!(self::zone(), Tz::Africa__Cairo, "it changes its mind");
            })
            .await
        };
        scope(async { tokio::join!(work(Tz::Asia__Tokyo), work(Tz::Europe__Paris)) }).await;
        tokio::join!(work(Tz::Asia__Tokyo), work(Tz::Europe__Paris));
        assert_eq!(zone(), Tz::UTC);
    }
}
