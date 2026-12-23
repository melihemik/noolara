//! What the current request or job is about, for code that isn't handed the request
//! (`ActiveSupport::CurrentAttributes`): the locale, and values of your own.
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
//! Every request and every job starts without values. Tasks started with `tokio::spawn` don't
//! see them.

use crate::app::{App, AppInner};
use crate::i18n::I18n;
use std::any::{Any, TypeId};
use std::cell::RefCell;
use std::collections::HashMap;
use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, Weak};
use std::time::Duration;

/// What a scope starts with.
#[derive(Clone)]
pub(crate) struct Surroundings {
    pub app: Option<App>,
    pub i18n: Arc<I18n>,
    pub locale: String,
    pub id: Option<Arc<str>>,
}

struct Current {
    surroundings: Surroundings,
    statistics: Statistics,
    panicked_at: Option<(String, usize)>,
    values: HashMap<TypeId, Box<dyn Any + Send>>,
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

static DEFAULT_I18N: LazyLock<Arc<I18n>> = LazyLock::new(|| Arc::new(I18n::new("en")));

fn with<T>(f: impl FnOnce(&mut Current) -> T) -> Option<T> {
    fn lock(current: &Mutex<Current>) -> MutexGuard<'_, Current> {
        current.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
    CURRENT.try_with(|current| f(&mut lock(current))).ok()
}

/// Run a future with room for values of its own. Requests and jobs have it already; this is for
/// scripts and tests.
pub fn scope<F: Future>(future: F) -> impl Future<Output = F::Output> {
    scope_with(surroundings(), future)
}

pub(crate) fn scope_with<F: Future>(surroundings: Surroundings, future: F) -> impl Future<Output = F::Output> {
    let current = Current { surroundings, statistics: Statistics::default(), panicked_at: None, values: HashMap::new() };
    CURRENT.scope(Mutex::new(current), future)
}

fn surroundings() -> Surroundings {
    with(|c| c.surroundings.clone()).unwrap_or_else(|| match app_of_test() {
        Some(app) => app.surroundings(),
        None => Surroundings { app: None, i18n: DEFAULT_I18N.clone(), locale: "en".into(), id: None },
    })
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
    let Surroundings { i18n, locale, .. } = surroundings();
    (i18n, locale)
}

/// The language of the current request or job.
pub fn locale() -> String {
    translations().1
}

/// The same, or none outside of requests and jobs.
pub(crate) fn locale_here() -> Option<String> {
    with(|c| c.surroundings.locale.clone())
}

pub(crate) fn set_locale(locale: &str) {
    with(|c| c.surroundings.locale = locale.to_string());
}

/// See [`crate::i18n::with_locale`].
pub(crate) async fn with_locale<F: Future>(locale: &str, work: F) -> F::Output {
    let mut locale = locale.to_string();
    if locale_here().is_none() {
        return scope_with(Surroundings { locale, ..surroundings() }, work).await;
    }
    // Others may run in between, as with `join!`.
    let mut work = pin!(work);
    poll_fn(|cx| {
        in_locale(&locale.clone(), || {
            let poll = work.as_mut().poll(cx);
            locale = self::locale();
            poll
        })
    })
    .await
}

/// Run something in another language than that of the request.
pub(crate) fn in_locale<T>(locale: &str, f: impl FnOnce() -> T) -> T {
    /// Goes back to the language that was there, also after a panic.
    struct Back(Option<String>);
    impl Drop for Back {
        fn drop(&mut self) {
            if let Some(locale) = self.0.take() {
                with(|c| c.surroundings.locale = locale);
            }
        }
    }
    let _back = Back(with(|c| std::mem::replace(&mut c.surroundings.locale, locale.to_string())));
    f()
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
    async fn another_language_for_a_moment() {
        assert_eq!(in_locale("tr", locale), "en", "there is no request");
        scope(async {
            assert_eq!(in_locale("tr", || (locale(), in_locale("de", locale), locale())), ("tr".into(), "de".into(), "tr".into()));
            assert_eq!(locale(), "en");
        })
        .await;
    }
}
