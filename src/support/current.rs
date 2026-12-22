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

struct Current {
    i18n: Arc<I18n>,
    locale: String,
    values: HashMap<TypeId, Box<dyn Any + Send>>,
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
    scope_with(i18n, locale, future).await
}

pub(crate) async fn scope_with<F: Future>(i18n: Arc<I18n>, locale: String, future: F) -> F::Output {
    CURRENT.scope(Mutex::new(Current { i18n, locale, values: HashMap::new() }), future).await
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

pub(crate) fn set_locale(locale: &str) {
    with(|c| c.locale = locale.to_string());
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
}
