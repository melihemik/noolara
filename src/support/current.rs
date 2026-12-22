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

use crate::i18n::I18n;
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

struct Current {
    i18n: Arc<I18n>,
    locale: String,
    id: Option<Arc<str>>,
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
pub async fn scope<F: Future>(future: F) -> F::Output {
    let (i18n, locale) = translations();
    scope_with(i18n, locale, id(), future).await
}

pub(crate) async fn scope_with<F: Future>(i18n: Arc<I18n>, locale: String, id: Option<Arc<str>>, future: F) -> F::Output {
    let current = Current { i18n, locale, id, statistics: Statistics::default(), panicked_at: None, values: HashMap::new() };
    CURRENT.scope(Mutex::new(current), future).await
}

/// The id of the request, which is also in its log lines and its `X-Request-Id` header.
pub fn id() -> Option<Arc<str>> {
    with(|c| c.id.clone()).flatten()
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
    with(|c| (c.i18n.clone(), c.locale.clone())).unwrap_or_else(|| (DEFAULT_I18N.clone(), "en".into()))
}

/// The language of the current request or job.
pub fn locale() -> String {
    translations().1
}

pub(crate) fn set_locale(locale: &str) {
    with(|c| c.locale = locale.to_string());
}

/// Run something in another language than that of the request.
pub(crate) fn in_locale<T>(locale: &str, f: impl FnOnce() -> T) -> T {
    /// Goes back to the language that was there, also after a panic.
    struct Back(Option<String>);
    impl Drop for Back {
        fn drop(&mut self) {
            if let Some(locale) = self.0.take() {
                with(|c| c.locale = locale);
            }
        }
    }
    let _back = Back(with(|c| std::mem::replace(&mut c.locale, locale.to_string())));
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
