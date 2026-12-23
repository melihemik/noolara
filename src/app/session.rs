//! The session and the flash: in an encrypted cookie, or in a store, to which the cookie has the
//! key.

use super::App;
use crate::cache::Cache;
use crate::config::SessionStore;
use crate::controller::{Context, RequestState, Target};
use crate::error::{Error, Result};
use crate::http::{CookieOptions, Params, Request, Response, SetCookie};
use crate::record::Db;
use crate::security::sha256_hex;
use crate::support::time::now;
use crate::support::{current, secure_random_hex};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Map, Value};
use std::sync::Arc;

/// Browsers ignore cookies whose name and value are longer.
const MAX_COOKIE: usize = 4096;
/// How many seconds a store keeps sessions that end with the browser, because nobody tells it.
const KEPT: i64 = 30 * 24 * 3600;

const FLASH: &str = "_flash";
/// In the cookie: the key to the session in the store.
const ID: &str = "_id";
/// In the store: when the session was written.
const WRITTEN_AT: &str = "_written_at";
/// When its last change to a database with replicas was, in milliseconds.
const CHANGED_AT: &str = "_changed_at";

type Session = Map<String, Value>;

/// Where the sessions of an app are, if they aren't in cookies.
pub(super) fn open_store(store: SessionStore, cache: &Cache, db: Option<&Db>) -> Result<Option<Cache>> {
    Ok(match store {
        SessionStore::Cookie => None,
        SessionStore::Cache => Some(cache.with_namespace("session")),
        SessionStore::Database => {
            let db = db.ok_or_else(|| Error::Config("session.store = \"database\" needs a database: set database.url".into()))?;
            Some(Cache::sessions(db))
        }
    })
}

/// A session as it was found.
struct Found {
    session: Session,
    id: Option<String>,
    /// Whether it has to be written again, so that it doesn't end while it's in use.
    is_old: bool,
}

/// A session as it has to be written.
struct Changed {
    session: Session,
    /// Where it was.
    old_id: Option<String>,
    /// Where it is going to be, if it isn't new.
    id: Option<String>,
}

/// Whoever can read the store must not be able to take over the sessions in it.
fn key(id: &str) -> String {
    sha256_hex(id)
}

impl App {
    /// The context of a request that opens a WebSocket. It has a session, but there is no
    /// response that could change it.
    pub(crate) async fn context_for_cable(&self, request: Request) -> Result<Context> {
        let params = Params::parse_query(&request.query);
        let target = Target { controller: "noolara/cable".into(), action: "connect".into(), ..Default::default() };
        let c = Context::for_target(self.clone(), Arc::new(request), params, target);
        self.load_session(&c).await?;
        Ok(c)
    }

    /// `None` if there is no such session, or none any more.
    async fn find_session(&self, cookie: &str) -> Result<Option<Found>> {
        let config = &self.config().session;
        let content: Option<(Session, Option<DateTime<Utc>>)> = self.cookie_encryptor(&config.key).decrypt_with_expiry(cookie);
        let Some((mut session, expires_at)) = content else { return Ok(None) };
        let id = session.remove(ID).and_then(|id| Some(id.as_str()?.to_string()));
        // A session ends some time after it was last used. It doesn't need to be exact, so it isn't
        // written with every request.
        Ok(match (self.sessions(), id) {
            (Some(store), Some(id)) => store.try_read::<Session>(&key(&id)).await?.map(|mut session| {
                let written_at = session.remove(WRITTEN_AT).and_then(|time| time.as_i64()).unwrap_or_default();
                let is_old = now().timestamp() - written_at > config.max_age.unwrap_or(KEPT) / 10;
                Found { session, id: Some(id), is_old }
            }),
            // It was in the cookie until now.
            (Some(_), None) => Some(Found { session, id: None, is_old: true }),
            // It was in a store until now.
            (None, Some(_)) => None,
            (None, None) => {
                let ends_soon = |max_age: i64| expires_at.is_none_or(|time| time - now() < Duration::seconds(max_age / 10 * 9));
                Some(Found { is_old: config.max_age.is_some_and(ends_soon), session, id: None })
            }
        })
    }

    /// Get the session for a request. If a store can't be read, it's an error and not a new
    /// session, or else everybody would have to log in again after a problem with it.
    pub(super) async fn load_session(&self, c: &Context) -> Result<()> {
        let Some(cookie) = c.received_cookie(&self.config().session.key) else { return Ok(()) };
        let found = self.find_session(cookie).await?;
        let mut state = c.state();
        // A cookie that can't be read is replaced or removed.
        state.session_changed = found.is_none();
        let Some(Found { mut session, id, is_old }) = found else { return Ok(()) };
        if let Some(Value::Object(flash)) = session.remove(FLASH) {
            state.flash_in = flash;
        }
        state.wrote_at = session.remove(CHANGED_AT).and_then(|time| time.as_i64()).filter(|time| self.is_new_to_replicas(*time));
        state.session_changed = is_old && !session.is_empty();
        (state.session, state.session_id) = (session, id);
        Ok(())
    }

    /// Whether replicas may not know yet what was changed at this time.
    fn is_new_to_replicas(&self, time: i64) -> bool {
        self.databases().replica_delay().is_some_and(|delay| now().timestamp_millis() < time + delay.num_milliseconds())
    }

    /// Let replicas answer questions of requests that only read, unless the same browser has just
    /// changed something.
    pub(super) fn choose_databases(&self, c: &Context) {
        if c.request().is_get() && c.state().wrote_at.is_none() {
            current::allow_replicas();
        }
    }

    /// Write the session if anything has changed.
    pub(super) async fn store_session(&self, c: &Context, response: &mut Response) -> Result<()> {
        let Some(Changed { mut session, old_id, id }) = changes(&mut c.state(), response) else { return Ok(()) };
        let config = &self.config().session;
        let options = CookieOptions {
            domain: config.domain.clone(),
            max_age: config.max_age,
            secure: config.secure,
            same_site: Some(config.same_site),
            ..Default::default()
        };
        if let Some(store) = self.sessions() {
            if let Some(old) = old_id.filter(|_| session.is_empty() || id.is_none()) {
                store.try_delete(&key(&old)).await?;
            }
            if !session.is_empty() {
                let is_known = id.is_some();
                let id = id.unwrap_or_else(|| secure_random_hex(32));
                session.insert(WRITTEN_AT.into(), now().timestamp().into());
                store.try_write(&key(&id), &session, Duration::seconds(config.max_age.unwrap_or(KEPT))).await?;
                if is_known && config.max_age.is_none() {
                    return Ok(());
                }
                session = Session::from_iter([(ID.to_string(), id.into())]);
            }
        }
        if session.is_empty() {
            if c.received_cookie(&config.key).is_some() {
                response.cookies.push(SetCookie::removal(&config.key).with_options(options));
            }
            return Ok(());
        }
        if config.secure && !c.request().is_ssl() {
            warn_about_http(c.request());
        }
        let value = self.cookie_encryptor(&config.key).encrypt_expiring(&session, options.expires_at())?;
        let size = config.key.len() + value.len();
        if size > MAX_COOKIE {
            return Err(Error::CookieOverflow(size));
        }
        response.cookies.push(SetCookie::new(&config.key, value).with_options(options));
        Ok(())
    }
}

/// The session with the flash for the next request, if either has changed. The flash of the last
/// request goes away once it was read.
fn changes(state: &mut RequestState, response: &mut Response) -> Option<Changed> {
    for (key, message) in response.flash.drain(..) {
        state.flash_next.insert(key, Value::String(message));
    }
    let was_read = state.flash_read && !state.flash_in.is_empty();
    let has_written = current::has_written();
    if !state.session_changed && !was_read && state.flash_next.is_empty() && !has_written {
        return None;
    }
    let mut session = state.session.clone();
    if let Some(time) = if has_written { Some(now().timestamp_millis()) } else { state.wrote_at } {
        session.insert(CHANGED_AT.into(), time.into());
    }
    let flash = if state.flash_read || !state.flash_next.is_empty() { &state.flash_next } else { &state.flash_in };
    if !flash.is_empty() {
        session.insert(FLASH.into(), Value::Object(flash.clone()));
    }
    let id = state.session_id.clone();
    Some(Changed { session, id: id.clone().filter(|_| !state.session_reset), old_id: id })
}

/// Browsers don't send secure cookies over HTTP, so that nobody could log in.
fn warn_about_http(request: &Request) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    if request.host_name() != "localhost" {
        ONCE.call_once(|| {
            log::warn!(
                "Sessions only work over HTTPS (session.secure), but there was a request over HTTP. If a proxy takes care of HTTPS, \
                 it has to send X-Forwarded-Proto, and its address must be among server.trusted_proxies"
            );
        });
    }
}
