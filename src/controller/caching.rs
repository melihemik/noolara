//! Letting browsers and proxies keep pages: `fresh_when`, `stale?`, `expires_in`.

use super::Context;
use crate::error::{Error, Result};
use crate::http::Response;
use crate::http::freshness::{http_date, is_fresh};
use crate::security::sha256_hex;
use crate::support::current::Region;
use chrono::{DateTime, Utc};

/// Something that a page is made of, with a key that changes when it does: a record, a list or
/// tuple of such things, a time, a number or a text. `#[derive(Model)]` implements it for records.
pub trait CacheKey {
    fn to_cache_key(&self) -> String;

    /// When it was changed, if that is known.
    fn changed_at(&self) -> Option<DateTime<Utc>> {
        None
    }
}

impl<T: CacheKey + ?Sized> CacheKey for &T {
    fn to_cache_key(&self) -> String {
        (**self).to_cache_key()
    }

    fn changed_at(&self) -> Option<DateTime<Utc>> {
        (**self).changed_at()
    }
}

impl<T: CacheKey> CacheKey for [T] {
    fn to_cache_key(&self) -> String {
        self.iter().map(|item| item.to_cache_key()).collect::<Vec<_>>().join("/")
    }

    // An item that was removed doesn't show in the time, so there is none for lists.
}

impl<T: CacheKey> CacheKey for Vec<T> {
    fn to_cache_key(&self) -> String {
        self.as_slice().to_cache_key()
    }
}

impl<T: CacheKey> CacheKey for Option<T> {
    fn to_cache_key(&self) -> String {
        self.as_ref().map(|item| item.to_cache_key()).unwrap_or_default()
    }

    fn changed_at(&self) -> Option<DateTime<Utc>> {
        self.as_ref().and_then(|item| item.changed_at())
    }
}

impl CacheKey for DateTime<Utc> {
    fn to_cache_key(&self) -> String {
        self.format("%Y%m%d%H%M%S%f").to_string()
    }

    fn changed_at(&self) -> Option<DateTime<Utc>> {
        Some(*self)
    }
}

macro_rules! cache_key_as_text {
    ($($type:ty)*) => {$(
        impl CacheKey for $type {
            fn to_cache_key(&self) -> String {
                self.to_string()
            }
        }
    )*};
}
cache_key_as_text!(str String bool i16 i32 i64 u16 u32 u64 usize uuid::Uuid);

macro_rules! cache_key_of_tuple {
    ($($name:ident)*) => {
        impl<$($name: CacheKey),*> CacheKey for ($($name,)*) {
            #[allow(non_snake_case)]
            fn to_cache_key(&self) -> String {
                let ($($name,)*) = self;
                [$($name.to_cache_key()),*].join("/")
            }
        }
    };
}
cache_key_of_tuple!(A B);
cache_key_of_tuple!(A B C);
cache_key_of_tuple!(A B C D);

impl Context {
    /// `fresh_when @post` – answer with "304 Not Modified", and without doing the rest of the
    /// action, if the client has the current version of the page.
    ///
    /// ```
    /// # use noolara::prelude::*;
    /// # async fn show(c: Context) -> noolara::Result<Response> {
    /// # let (post_id, changed) = (1i64, now());
    /// c.fresh_when(&(post_id, changed))?; // usually a record, or a list of them
    /// c.render("posts/show", ())
    /// # }
    /// ```
    ///
    /// Pages also depend on the templates, the language, the time zone, the format and the session
    /// (they may show who is logged in). [`Context::etag_with`] adds what else they show.
    pub fn fresh_when(&self, key: &(impl CacheKey + ?Sized)) -> Result<()> {
        if self.is_stale(key) { Ok(()) } else { Err(Error::halt(Response::new(304))) }
    }

    /// `stale?(@post)` – whether the page must be made anew.
    pub fn is_stale(&self, key: &(impl CacheKey + ?Sized)) -> bool {
        let Region { locale, zone } = self.region();
        let mut parts = vec![key.to_cache_key(), self.format().extension().into(), locale, self.app().views().version()];
        parts.push(zone.name().into());
        {
            let state = self.state();
            parts.extend(state.etag_parts.iter().cloned());
            let session = state.session.iter().filter(|(name, _)| *name != "_csrf_token");
            let messages = state.flash_in.iter().chain(&state.flash_now);
            parts.extend(session.chain(messages).map(|(name, value)| format!("{name}={value}")));
        }
        let etag = format!("W/\"{}\"", &sha256_hex(parts.join("\0"))[..32]);
        // Without a tag the time alone would have to speak for the session and the templates.
        self.add_header("etag", &etag);
        if let Some(time) = key.changed_at() {
            self.add_header("last-modified", http_date(time));
        }
        !(self.request().is_get() && is_fresh(self.request(), Some(&etag), None))
    }

    /// `etag { current_user&.id }` – pages also depend on this value.
    pub fn etag_with(&self, value: &(impl CacheKey + ?Sized)) {
        self.state().etag_parts.push(value.to_cache_key());
    }

    /// `expires_in 5.minutes` – the browser may show the page for this long without asking again.
    pub fn expires_in(&self, duration: chrono::Duration) {
        self.add_header("cache-control", format!("max-age={}, private", duration.num_seconds().max(0)));
    }

    /// `expires_in 5.minutes, public: true` – proxies may keep the page too, and show it to other
    /// people. It must not depend on who is logged in, and sets no cookies.
    pub fn expires_publicly_in(&self, duration: chrono::Duration) {
        self.add_header("cache-control", format!("max-age={}, public", duration.num_seconds().max(0)));
    }

    /// `no_store` – nobody may keep the page, for sensitive content.
    pub fn no_store(&self) {
        self.add_header("cache-control", "no-store");
    }
}
