//! ActionController: the per-request [`Context`] (params, session, flash, cookies,
//! rendering, redirects) and the [`Controller`] / [`Resource`] traits with
//! `before_action`, `after_action` and `rescue_from` hooks.
//!
//! ```no_run
//! use noolara::prelude::*;
//!
//! pub struct PostsController;
//!
//! impl Controller for PostsController {
//!     async fn before_action(c: &mut Context) -> noolara::Result<()> {
//!         if c.action_in(&["new", "create", "edit", "update", "destroy"]) && c.session_get::<i64>("user_id").is_none() {
//!             return Err(Error::halt(Response::redirect("/login").alert("Please sign in")));
//!         }
//!         Ok(())
//!     }
//! }
//!
//! impl Resource for PostsController {
//!     async fn index(c: Context) -> noolara::Result<Response> {
//!         let posts: Vec<serde_json::Value> = vec![];
//!         c.render("posts/index", context! { posts })
//!     }
//! }
//! ```

use crate::app::App;
use crate::error::{Error, Result};
use crate::http::{CookieOptions, Format, Params, Request, Response, SetCookie, UploadedFile};
use crate::record::Db;
use crate::routing::Handler;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};

/// Mutable per-request state shared by all clones of a [`Context`].
#[derive(Default)]
pub struct RequestState {
    pub session: Map<String, Value>,
    pub session_dirty: bool,
    pub session_reset: bool,
    /// Flash messages set by the previous request.
    pub flash_in: Map<String, Value>,
    /// `flash.now` messages for this request only.
    pub flash_now: Map<String, Value>,
    /// Messages for the next request.
    pub flash_next: Map<String, Value>,
    /// Set when flash_in was read or flash_next written (decides session rewrite).
    pub flash_touched: bool,
    pub cookies_out: Vec<SetCookie>,
    pub assigns: Map<String, Value>,
    pub locals: HashMap<TypeId, Box<dyn Any + Send + Sync>>,
    pub locale: String,
    pub headers_out: Vec<(String, String)>,
}

/// Everything an action needs: the request, params, session, flash, cookies and the app.
#[derive(Clone)]
pub struct Context {
    app: App,
    request: Arc<Request>,
    params: Params,
    files: Arc<Vec<UploadedFile>>,
    cookies_in: Arc<HashMap<String, String>>,
    state: Arc<Mutex<RequestState>>,
    pub(crate) controller: String,
    pub(crate) action: String,
    pub(crate) layout: Option<String>,
    pub(crate) route_name: Option<String>,
    format: Format,
    request_id: Arc<str>,
}

impl Context {
    /// Build a context (normally done by the dispatcher).
    pub fn new(app: App, request: Request, params: Params, files: Vec<UploadedFile>) -> Context {
        let cookies_in = request.cookies();
        let format = params.get_str("format").map(|f| Format::from_extension(&f)).unwrap_or_else(|| request.accepted_format());
        let request_id = request
            .header("x-request-id")
            .filter(|v| v.len() <= 200 && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
            .map(String::from)
            .unwrap_or_else(|| crate::support::secure_random_hex(16));
        let locale = app.i18n().default_locale().to_string();
        let layout = Some(app.config().views.default_layout.clone()).filter(|l| !l.is_empty());
        Context {
            app,
            request: Arc::new(request),
            params,
            files: Arc::new(files),
            cookies_in: Arc::new(cookies_in),
            state: Arc::new(Mutex::new(RequestState { locale, ..Default::default() })),
            controller: String::new(),
            action: String::new(),
            layout,
            route_name: None,
            format,
            request_id: request_id.into(),
        }
    }

    pub(crate) fn state(&self) -> MutexGuard<'_, RequestState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    // ----- request -------------------------------------------------------

    pub fn app(&self) -> &App {
        &self.app
    }

    pub fn config(&self) -> &crate::config::Config {
        self.app.config()
    }

    pub fn request(&self) -> &Request {
        &self.request
    }

    pub fn method(&self) -> &str {
        &self.request.method
    }

    pub fn path(&self) -> &str {
        &self.request.path
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.request.header(name)
    }

    pub fn remote_ip(&self) -> &str {
        self.request.remote_ip.as_deref().unwrap_or("0.0.0.0")
    }

    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    /// Requested format (from a `.json` extension, `?format=` or `Accept`).
    pub fn format(&self) -> &Format {
        &self.format
    }

    pub fn wants_json(&self) -> bool {
        self.format == Format::Json
    }

    pub fn wants_turbo_stream(&self) -> bool {
        self.format == Format::TurboStream
    }

    pub fn controller_name(&self) -> &str {
        &self.controller
    }

    pub fn action_name(&self) -> &str {
        &self.action
    }

    /// `only: [...]` helper for filters.
    pub fn action_in(&self, actions: &[&str]) -> bool {
        actions.contains(&self.action.as_str())
    }

    pub fn route_name(&self) -> Option<&str> {
        self.route_name.as_deref()
    }

    // ----- params --------------------------------------------------------

    pub fn params(&self) -> &Params {
        &self.params
    }

    pub fn params_mut(&mut self) -> &mut Params {
        &mut self.params
    }

    /// A single parameter as a string.
    pub fn param(&self, key: &str) -> Option<String> {
        self.params.get_str(key)
    }

    /// The `:id` path parameter.
    pub fn id(&self) -> Result<i64> {
        self.params.id()
    }

    /// Parse a parameter: `c.param_as::<i64>("page")`.
    pub fn param_as<T: std::str::FromStr>(&self, key: &str) -> Option<T> {
        self.params.parse(key)
    }

    /// Uploaded file by form field name (`post[cover]`).
    pub fn file(&self, field: &str) -> Option<&UploadedFile> {
        self.files.iter().find(|f| f.field == field)
    }

    pub fn files(&self) -> &[UploadedFile] {
        &self.files
    }

    // ----- database & services ------------------------------------------

    /// The application database (error when none is configured).
    pub fn db(&self) -> Result<&Db> {
        self.app.db().ok_or_else(|| Error::Config("no database configured".into()))
    }

    // ----- session --------------------------------------------------------

    pub fn session_get<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        self.state().session.get(key).and_then(|v| serde_json::from_value(v.clone()).ok())
    }

    pub fn session_set<T: Serialize>(&self, key: &str, value: T) {
        if let Ok(v) = serde_json::to_value(value) {
            let mut s = self.state();
            s.session.insert(key.to_string(), v);
            s.session_dirty = true;
        }
    }

    pub fn session_remove(&self, key: &str) -> Option<Value> {
        let mut s = self.state();
        s.session_dirty = true;
        s.session.remove(key)
    }

    /// `reset_session` – drop all session data (call on login/logout to prevent fixation).
    pub fn reset_session(&self) {
        let mut s = self.state();
        s.session.clear();
        s.session_dirty = true;
        s.session_reset = true;
    }

    /// The whole session as JSON.
    pub fn session(&self) -> Map<String, Value> {
        self.state().session.clone()
    }

    // ----- flash ----------------------------------------------------------

    /// Set a flash message for the next request: `c.flash("notice", "Saved!")`.
    pub fn flash(&self, key: &str, message: impl Into<String>) {
        let mut s = self.state();
        s.flash_next.insert(key.to_string(), Value::String(message.into()));
        s.flash_touched = true;
    }

    /// `flash.now[key]` – visible in the current render only.
    pub fn flash_now(&self, key: &str, message: impl Into<String>) {
        self.state().flash_now.insert(key.to_string(), Value::String(message.into()));
    }

    /// Read a flash message (from the previous request or `flash.now`).
    pub fn flash_get(&self, key: &str) -> Option<String> {
        let s = self.state();
        s.flash_now.get(key).or_else(|| s.flash_in.get(key)).and_then(|v| v.as_str().map(String::from))
    }

    /// `flash.keep` – carry the current flash over to the next request too.
    pub fn flash_keep(&self) {
        let mut s = self.state();
        let incoming = s.flash_in.clone();
        for (k, v) in incoming {
            s.flash_next.entry(k).or_insert(v);
        }
        s.flash_touched = true;
    }

    /// Flash messages visible to views.
    pub fn flash_messages(&self) -> Map<String, Value> {
        let s = self.state();
        let mut out = s.flash_in.clone();
        for (k, v) in &s.flash_now {
            out.insert(k.clone(), v.clone());
        }
        out
    }

    // ----- cookies --------------------------------------------------------

    /// A plain request cookie.
    pub fn cookie(&self, name: &str) -> Option<String> {
        if let Some(c) = self.state().cookies_out.iter().rev().find(|c| c.name == name) {
            return if c.options.max_age == Some(0) { None } else { Some(c.value.clone()) };
        }
        self.cookies_in.get(name).cloned()
    }

    pub fn set_cookie(&self, cookie: SetCookie) {
        self.state().cookies_out.push(cookie);
    }

    /// Set a plain cookie with default options.
    pub fn set_cookie_value(&self, name: &str, value: impl Into<String>) {
        let mut c = SetCookie::new(name, value);
        c.options.secure = self.config().session.secure;
        self.set_cookie(c);
    }

    /// `cookies.permanent[name] = value` (20 years).
    pub fn set_permanent_cookie(&self, name: &str, value: impl Into<String>) {
        let mut c = SetCookie::new(name, value);
        c.options.max_age = Some(20 * 365 * 24 * 3600);
        c.options.secure = self.config().session.secure;
        self.set_cookie(c);
    }

    pub fn delete_cookie(&self, name: &str) {
        self.set_cookie(SetCookie::removal(name));
    }

    /// `cookies.signed[name]` – tamper-proof but readable by the client.
    pub fn signed_cookie<T: DeserializeOwned>(&self, name: &str) -> Option<T> {
        let raw = self.cookie(name)?;
        self.app.message_verifier("signed cookie").verify(&raw)
    }

    pub fn set_signed_cookie<T: Serialize>(&self, name: &str, value: &T, options: CookieOptions) -> Result<()> {
        let v = self.app.message_verifier("signed cookie").generate(value)?;
        self.set_cookie(SetCookie { name: name.into(), value: v, options });
        Ok(())
    }

    /// `cookies.encrypted[name]` – unreadable and tamper-proof.
    pub fn encrypted_cookie<T: DeserializeOwned>(&self, name: &str) -> Option<T> {
        let raw = self.cookie(name)?;
        self.app.cookie_encryptor().decrypt_and_verify(&raw)
    }

    pub fn set_encrypted_cookie<T: Serialize>(&self, name: &str, value: &T, options: CookieOptions) -> Result<()> {
        let v = self.app.cookie_encryptor().encrypt_and_sign(value)?;
        self.set_cookie(SetCookie { name: name.into(), value: v, options });
        Ok(())
    }

    // ----- per-request values --------------------------------------------

    /// Expose a value to templates (like a controller instance variable).
    pub fn assign<T: Serialize>(&self, key: &str, value: T) {
        if let Ok(v) = serde_json::to_value(value) {
            self.state().assigns.insert(key.to_string(), v);
        }
    }

    /// Store a typed value for later filters/actions (e.g. the current user).
    pub fn set_local<T: Any + Send + Sync + Clone>(&self, value: T) {
        self.state().locals.insert(TypeId::of::<T>(), Box::new(value));
    }

    /// Retrieve a value stored with [`Context::set_local`].
    pub fn local<T: Any + Send + Sync + Clone>(&self) -> Option<T> {
        self.state().locals.get(&TypeId::of::<T>()).and_then(|b| b.downcast_ref::<T>()).cloned()
    }

    /// Add a response header to whatever response this request produces.
    pub fn add_header(&self, name: &str, value: impl Into<String>) {
        self.state().headers_out.push((name.to_ascii_lowercase(), value.into()));
    }

    // ----- i18n -----------------------------------------------------------

    pub fn locale(&self) -> String {
        self.state().locale.clone()
    }

    /// `I18n.locale = ...` for this request (ignored when not available).
    pub fn set_locale(&self, locale: &str) {
        if self.app.i18n().is_available(locale) {
            self.state().locale = locale.to_string();
            crate::support::current::set_locale(locale);
        }
    }

    /// `t("posts.created")`
    pub fn t(&self, key: &str) -> String {
        self.app.i18n().t(&self.locale(), key, &[])
    }

    /// `t("greeting", name: "Ada")`
    pub fn t_with(&self, key: &str, vars: &[(&str, &str)]) -> String {
        self.app.i18n().t(&self.locale(), key, vars)
    }

    // ----- security -------------------------------------------------------

    /// The raw CSRF token stored in the session (created on first use).
    pub fn csrf_token(&self) -> String {
        let mut s = self.state();
        if let Some(Value::String(t)) = s.session.get("_csrf_token") {
            return t.clone();
        }
        let t = crate::security::csrf::new_token();
        s.session.insert("_csrf_token".into(), Value::String(t.clone()));
        s.session_dirty = true;
        t
    }

    /// A masked token for forms (`form_authenticity_token`).
    pub fn authenticity_token(&self) -> String {
        crate::security::csrf::mask(&self.csrf_token())
    }

    /// Verify the request's CSRF token (`verify_authenticity_token`).
    pub fn verify_authenticity_token(&self) -> Result<()> {
        if self.request.is_get() || self.request.method == "OPTIONS" {
            return Ok(());
        }
        let session_token = match self.state().session.get("_csrf_token") {
            Some(Value::String(t)) => t.clone(),
            _ => return Err(Error::InvalidAuthenticityToken),
        };
        let submitted = self.header("x-csrf-token").map(String::from).or_else(|| self.params.get_str("authenticity_token"));
        match submitted {
            Some(t) if crate::security::csrf::verify(&session_token, &t) => Ok(()),
            _ => Err(Error::InvalidAuthenticityToken),
        }
    }

    /// Rails 8 `rate_limit to: limit, within: period` keyed by client IP and action.
    pub fn rate_limit(&self, limit: u64, within: chrono::Duration) -> Result<()> {
        let key = format!("rate-limit:{}#{}:{}", self.controller, self.action, self.remote_ip());
        self.rate_limit_by(&key, limit, within)
    }

    /// Rate limit with a custom key (e.g. per user).
    pub fn rate_limit_by(&self, key: &str, limit: u64, within: chrono::Duration) -> Result<()> {
        let count = self.app.rate_limiter().hit(key, within);
        if count > limit { Err(Error::TooManyRequests) } else { Ok(()) }
    }

    // ----- URLs -----------------------------------------------------------

    /// Named route path: `c.path_for("post", &[&post.id.unwrap()])`.
    pub fn path_for(&self, name: &str, args: &[&dyn std::fmt::Display]) -> Result<String> {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        self.app.routes().path(name, &args)
    }

    /// Absolute URL for a named route.
    pub fn url_for(&self, name: &str, args: &[&dyn std::fmt::Display]) -> Result<String> {
        Ok(format!("{}://{}{}", self.request.scheme, self.request.host, self.path_for(name, args)?))
    }

    // ----- responses ------------------------------------------------------

    /// Render `app/views/<template>.html` inside the layout.
    pub fn render<S: Serialize>(&self, template: &str, data: S) -> Result<Response> {
        let body = self.app.views().render_with_layout(self, template, &data, self.layout.as_deref())?;
        let res = Response::html(body);
        Ok(match self.format {
            Format::Html | Format::Other(_) => res,
            ref f => res.with_content_type(&format!("{}; charset=utf-8", f.mime())),
        })
    }

    /// Render with an explicit status (`render :new, status: :unprocessable_entity`).
    pub fn render_status<S: Serialize>(&self, status: u16, template: &str, data: S) -> Result<Response> {
        Ok(self.render(template, data)?.with_status(status))
    }

    /// Render without a layout.
    pub fn render_without_layout<S: Serialize>(&self, template: &str, data: S) -> Result<Response> {
        let html = self.app.views().render_with_layout(self, template, &data, None)?;
        Ok(Response::html(html))
    }

    /// Render a template to a string (`render_to_string`).
    pub fn render_to_string<S: Serialize>(&self, template: &str, data: S) -> Result<String> {
        self.app.views().render_with_layout(self, template, &data, None)
    }

    /// Render a Turbo Stream response from `app/views/<template>.turbo_stream`
    /// (or an explicit list of streams with [`crate::view::TurboStream`]).
    pub fn render_turbo_stream<S: Serialize>(&self, template: &str, data: S) -> Result<Response> {
        let body = self.app.views().render_with_layout(self, template, &data, None)?;
        Ok(Response::html(body).with_content_type(Format::TurboStream.mime()))
    }

    /// `render json:`
    pub fn json<S: Serialize + ?Sized>(&self, value: &S) -> Result<Response> {
        Ok(Response::json(value))
    }

    /// `redirect_to` – 302 for GET, 303 for other methods (what Turbo expects).
    pub fn redirect_to(&self, location: impl Into<String>) -> Response {
        if self.request.is_get() { Response::redirect(location) } else { Response::see_other(location) }
    }

    /// `redirect_back(fallback_location:)`
    pub fn redirect_back(&self, fallback: &str) -> Response {
        let target = self
            .header("referer")
            .filter(|r| r.contains(&self.request.host) || r.starts_with('/'))
            .map(String::from)
            .unwrap_or_else(|| fallback.to_string());
        self.redirect_to(target)
    }

    /// `head :status`
    pub fn head(&self, status: u16) -> Response {
        Response::head(status)
    }

    /// Respond depending on the requested format (`respond_to`).
    pub fn respond_to(&self) -> RespondTo<'_> {
        RespondTo { c: self, response: None }
    }

    // ----- services -------------------------------------------------------

    pub fn cache(&self) -> &crate::cache::Cache {
        self.app.cache()
    }
}

/// Builder for `respond_to do |format| ... end`.
pub struct RespondTo<'a> {
    c: &'a Context,
    response: Option<Result<Response>>,
}

impl RespondTo<'_> {
    pub fn html(mut self, f: impl FnOnce() -> Result<Response>) -> Self {
        if self.response.is_none() && self.c.format == Format::Html {
            self.response = Some(f());
        }
        self
    }
    pub fn json(mut self, f: impl FnOnce() -> Result<Response>) -> Self {
        if self.response.is_none() && self.c.format == Format::Json {
            self.response = Some(f());
        }
        self
    }
    pub fn turbo_stream(mut self, f: impl FnOnce() -> Result<Response>) -> Self {
        if self.response.is_none() && self.c.format == Format::TurboStream {
            self.response = Some(f());
        }
        self
    }
    pub fn format(mut self, format: Format, f: impl FnOnce() -> Result<Response>) -> Self {
        if self.response.is_none() && self.c.format == format {
            self.response = Some(f());
        }
        self
    }
    /// Fallback for any other format.
    pub fn any(mut self, f: impl FnOnce() -> Result<Response>) -> Self {
        if self.response.is_none() {
            self.response = Some(f());
        }
        self
    }
    /// Finish: 406 Not Acceptable when no branch matched.
    pub fn finish(self) -> Result<Response> {
        self.response.unwrap_or_else(|| Ok(Response::text("Not Acceptable").with_status(406)))
    }
}

/// A controller: filters, layout and error handling shared by its actions.
pub trait Controller: Send + Sync + 'static {
    /// Name used in logs, `routes` output and view lookup (`PostsController` -> `posts`).
    fn controller_name() -> String {
        default_controller_name(std::any::type_name::<Self>())
    }

    /// Layout in `app/views/layouts/` (`None` = no layout).
    fn layout() -> Option<&'static str> {
        Some("application")
    }

    /// `skip_forgery_protection` (APIs, webhooks).
    fn skip_forgery_protection() -> bool {
        false
    }

    /// Runs before every action; return `Err(Error::halt(response))` to stop the chain.
    fn before_action(_c: &mut Context) -> impl Future<Output = Result<()>> + Send {
        async { Ok(()) }
    }

    /// Runs after a successful action and may change the response.
    fn after_action(_c: &Context, response: Response) -> impl Future<Output = Result<Response>> + Send {
        async move { Ok(response) }
    }

    /// `rescue_from` – turn errors into responses (re-raise by returning `Err`).
    fn rescue_from(_c: &Context, error: Error) -> impl Future<Output = Result<Response>> + Send {
        async move { Err(error) }
    }
}

async fn action_missing(c: Context, action: &'static str) -> Result<Response> {
    drop(c);
    Err(Error::ActionNotFound(action.to_string()))
}

/// The seven RESTful actions. Unimplemented actions respond with 404.
pub trait Resource: Controller {
    fn index(c: Context) -> impl Future<Output = Result<Response>> + Send {
        action_missing(c, "index")
    }
    fn show(c: Context) -> impl Future<Output = Result<Response>> + Send {
        action_missing(c, "show")
    }
    fn new(c: Context) -> impl Future<Output = Result<Response>> + Send {
        action_missing(c, "new")
    }
    fn create(c: Context) -> impl Future<Output = Result<Response>> + Send {
        action_missing(c, "create")
    }
    fn edit(c: Context) -> impl Future<Output = Result<Response>> + Send {
        action_missing(c, "edit")
    }
    fn update(c: Context) -> impl Future<Output = Result<Response>> + Send {
        action_missing(c, "update")
    }
    fn destroy(c: Context) -> impl Future<Output = Result<Response>> + Send {
        action_missing(c, "destroy")
    }
}

/// `blog::controllers::PostsController` -> `posts`.
pub fn default_controller_name(type_name: &str) -> String {
    let last = type_name.rsplit("::").next().unwrap_or(type_name);
    let base = last.strip_suffix("Controller").unwrap_or(last);
    crate::support::underscore(base)
}

/// Wrap an action handler with controller `C`'s filters.
pub fn wrap_action<C: Controller>(inner: Handler, action: String) -> Handler {
    let controller = C::controller_name();
    let layout = C::layout().map(String::from);
    Arc::new(move |mut c: Context| {
        let inner = inner.clone();
        c.controller = controller.clone();
        c.action = action.clone();
        c.layout = layout.clone();
        Box::pin(async move {
            if let Err(e) = C::before_action(&mut c).await {
                return C::rescue_from(&c, e).await;
            }
            match inner(c.clone()).await {
                Ok(res) => C::after_action(&c, res).await,
                Err(e) => C::rescue_from(&c, e).await,
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(default_controller_name("app::controllers::PostsController"), "posts");
        assert_eq!(default_controller_name("BlogPostsController"), "blog_posts");
        assert_eq!(default_controller_name("Sessions"), "sessions");
    }
}
