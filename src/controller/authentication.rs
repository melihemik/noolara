//! HTTP authentication and protection against forged requests.

use super::Context;
use crate::error::{Error, Result};
use crate::http::{Response, url};
use crate::security::{csrf, secure_compare};
use serde_json::Value;

impl Context {
    // ----- HTTP authentication --------------------------------------------

    /// `http_basic_authenticate_with name:, password:` – ask for a name and a password.
    ///
    /// ```
    /// use noolara::prelude::*;
    ///
    /// struct AdminController;
    /// impl Controller for AdminController {
    ///     async fn before_action(c: &mut Context) -> noolara::Result<()> {
    ///         let password: String = c.config().credential("admin_password").unwrap_or_default();
    ///         c.require_basic_auth("admin", &password)
    ///     }
    /// }
    /// ```
    ///
    /// An empty password is never accepted.
    pub fn require_basic_auth(&self, name: &str, password: &str) -> Result<()> {
        let accepted = self.request().basic_credentials().is_some_and(|(given_name, given_password)| {
            // Both are compared, so that the time it takes doesn't tell which one is wrong.
            let name = secure_compare(given_name.as_bytes(), name.as_bytes());
            secure_compare(given_password.as_bytes(), password.as_bytes()) & name & !password.is_empty()
        });
        if accepted { Ok(()) } else { Err(self.request_basic_auth("Application")) }
    }

    /// `request_http_basic_authentication` – the error with which the browser asks for a name and
    /// a password. See [`crate::http::Request::basic_credentials`] for what was given.
    pub fn request_basic_auth(&self, realm: &str) -> Error {
        self.ask_for("Basic", realm)
    }

    /// `request_http_token_authentication` – the error for API clients without a valid token.
    ///
    /// ```
    /// # use noolara::prelude::*;
    /// # async fn find_client(c: &Context, token: &str) -> noolara::Result<Option<i64>> { Ok(None) }
    /// async fn authenticate(c: &Context) -> noolara::Result<i64> {
    ///     let client = match c.request().bearer_token() {
    ///         Some(token) => find_client(c, token).await?,
    ///         None => None,
    ///     };
    ///     client.ok_or_else(|| c.request_token_auth("Application"))
    /// }
    /// ```
    pub fn request_token_auth(&self, realm: &str) -> Error {
        self.ask_for("Bearer", realm)
    }

    fn ask_for(&self, scheme: &str, realm: &str) -> Error {
        let realm: String = realm.chars().filter(|c| *c != '"' && !c.is_control()).collect();
        let response = if self.wants_json() {
            Response::json(&serde_json::json!({ "status": 401, "error": "Unauthorized" }))
        } else {
            Response::text(format!("HTTP {scheme}: Access denied.\n"))
        };
        Error::halt(response.with_status(401).with_header("www-authenticate", format!("{scheme} realm=\"{realm}\"")))
    }

    // ----- forged requests ------------------------------------------------

    /// The raw CSRF token stored in the session (created on first use).
    pub fn csrf_token(&self) -> String {
        let mut s = self.state();
        if let Some(Value::String(t)) = s.session.get("_csrf_token") {
            return t.clone();
        }
        let t = csrf::new_token();
        s.session.insert("_csrf_token".into(), Value::String(t.clone()));
        s.session_changed = true;
        t
    }

    /// A masked token for forms (`form_authenticity_token`).
    pub fn authenticity_token(&self) -> String {
        csrf::mask(&self.csrf_token())
    }

    /// The check before every action, unless the route or its controller does without it. It
    /// comes before the first filter, and isn't repeated by the controllers inside.
    pub(crate) fn protect_from_forgery(&self) -> Result<()> {
        let is_checked = std::mem::replace(&mut self.state().forgery_checked, true);
        // Browsers send cookies on their own, but never a token.
        let is_api_client = self.request().bearer_token().is_some() && self.header("cookie").is_none();
        if is_checked || is_api_client || self.skips_forgery_protection() || !self.config().security.csrf_protection {
            return Ok(());
        }
        self.verify_authenticity_token()
    }

    /// Verify that a request that changes something comes from a page of this site
    /// (`verify_authenticity_token`).
    pub fn verify_authenticity_token(&self) -> Result<()> {
        if self.request().is_get() || self.method() == "OPTIONS" {
            return Ok(());
        }
        if let Some(origin) = self.header("origin")
            && url::host_of(origin).as_deref() != Some(&self.request().host_name())
            && !self.app().trusts_origin(origin)
        {
            log::warn!("The Origin header ({origin}) is not of this site ({})", self.request().base_url());
            return Err(Error::InvalidAuthenticityToken);
        }
        let token = self.state().session.get("_csrf_token").and_then(|token| token.as_str().map(String::from));
        let submitted = self.header("x-csrf-token").map(String::from).or_else(|| self.param("authenticity_token"));
        match (token, submitted) {
            (Some(token), Some(submitted)) if csrf::verify(&token, &submitted) => Ok(()),
            _ => Err(Error::InvalidAuthenticityToken),
        }
    }
}
