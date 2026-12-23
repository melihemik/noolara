//! The session and the flash, which live in an encrypted cookie.

use super::App;
use crate::controller::{Context, Target};
use crate::error::{Error, Result};
use crate::http::{CookieOptions, Params, Request, Response, SetCookie};
use crate::support::time::now;
use chrono::{DateTime, Duration, Utc};
use serde_json::{Map, Value};
use std::sync::Arc;

/// Browsers ignore cookies whose name and value are longer.
const MAX_COOKIE: usize = 4096;
const FLASH: &str = "_flash";

type Session = Map<String, Value>;

impl App {
    /// The context of a request that opens a WebSocket. It has a session, but there is no
    /// response that could change it.
    pub(crate) fn context_for_cable(&self, request: Request) -> Context {
        let params = Params::parse_query(&request.query);
        let target = Target { controller: "noolara/cable".into(), action: "connect".into(), ..Default::default() };
        let c = Context::for_target(self.clone(), Arc::new(request), params, target);
        self.load_session(&c);
        c
    }

    /// The session, and when it ends if nobody uses it.
    fn decrypt_session(&self, cookie: &str) -> Option<(Session, Option<DateTime<Utc>>)> {
        self.cookie_encryptor(&self.config().session.key).decrypt_with_expiry(cookie)
    }

    /// Decrypt the session cookie into the request state.
    pub(super) fn load_session(&self, c: &Context) {
        let config = &self.config().session;
        let Some(cookie) = c.received_cookie(&config.key) else { return };
        let session = self.decrypt_session(cookie);
        let mut state = c.state();
        // A cookie that can't be read is replaced or removed.
        state.session_changed = session.is_none();
        let Some((mut session, expires_at)) = session else { return };
        if let Some(Value::Object(flash)) = session.remove(FLASH) {
            state.flash_in = flash;
        }
        state.session = session;
        // It ends some time after it was last used. It doesn't need to be exact, so there isn't a
        // new cookie for every request.
        if let Some(max_age) = config.max_age {
            let mostly_left = Duration::seconds(max_age / 10 * 9);
            state.session_changed = expires_at.is_none_or(|time| time - now() < mostly_left) && !state.session.is_empty();
        }
    }

    /// Write the session cookie if anything has changed. The flash of the last request goes away
    /// once it was read.
    pub(super) fn store_session(&self, c: &Context, response: &mut Response) -> Result<()> {
        let config = &self.config().session;
        let mut state = c.state();
        for (key, message) in response.flash.drain(..) {
            state.flash_next.insert(key, Value::String(message));
        }
        let was_read = state.flash_read && !state.flash_in.is_empty();
        if !state.session_changed && !was_read && state.flash_next.is_empty() {
            return Ok(());
        }
        let mut session = state.session.clone();
        let flash = if state.flash_read || !state.flash_next.is_empty() { &state.flash_next } else { &state.flash_in };
        if !flash.is_empty() {
            session.insert(FLASH.into(), Value::Object(flash.clone()));
        }

        let options = CookieOptions {
            domain: config.domain.clone(),
            max_age: config.max_age,
            secure: config.secure,
            same_site: Some(config.same_site),
            ..Default::default()
        };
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
