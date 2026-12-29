//! What an action works with: the request, params, session, flash, cookies and the app.

use super::Layout;
use crate::app::App;
use crate::error::{Error, Result};
use crate::http::{Browsers, CookieOptions, Format, Params, Request, SetCookie, UploadedFile};
use crate::monitoring::{self, fault};
use crate::record::{Db, FromValue, Model};
use crate::routing::{PathArgs, Route};
use crate::support::StringExt;
use crate::support::current::{self, Region};
use crate::support::lock;
use crate::support::time::{self, Tz};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use std::any::{Any, TypeId};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

/// What changes while a request is answered, shared by all clones of a [`Context`].
#[derive(Default)]
pub(crate) struct RequestState {
    pub session: Map<String, Value>,
    /// Whether the session must be written.
    pub session_changed: bool,
    /// The key to the session, if it's in a store.
    pub session_id: Option<String>,
    /// Whether the session is a new one from now on.
    pub session_reset: bool,
    /// When a request of the session has last changed something in a database that has replicas.
    pub wrote_at: Option<i64>,
    /// Flash messages set by the previous request.
    pub flash_in: Map<String, Value>,
    /// `flash.now` messages for this request only.
    pub flash_now: Map<String, Value>,
    /// Messages for the next request.
    pub flash_next: Map<String, Value>,
    /// Whether anyone has looked at the messages. They wait until then.
    pub flash_read: bool,
    pub cookies_out: Vec<SetCookie>,
    pub headers_out: Vec<(String, String)>,
    /// Variables for templates.
    pub assigns: BTreeMap<String, minijinja::Value>,
    locals: HashMap<TypeId, Box<dyn Any + Send + Sync>>,
    region: Region,
    layout: Option<String>,
    variant: Option<String>,
    /// The format that `respond_to` chose.
    pub format: Option<Format>,
    path_defaults: Vec<(String, String)>,
    /// What pages depend on besides the record that they show.
    pub etag_parts: Vec<String>,
    /// Whether it's known that the request isn't forged.
    pub forgery_checked: bool,
    /// Seconds until a rate limit ends.
    pub retry_after: Option<u64>,
    csp_nonce: Option<String>,
}

/// Which action a request goes to.
#[derive(Debug, Default)]
pub(crate) struct Target {
    pub controller: String,
    pub action: String,
    pub route_name: Option<String>,
    pub layout: Layout,
    pub skip_csrf: bool,
}

impl Target {
    /// What the controller is about: `post` for `posts` and for `admin/posts`.
    pub fn subject(&self) -> Option<String> {
        let name = self.controller.rsplit('/').next().filter(|name| !matches!(*name, "" | "-"))?;
        Some(name.singularize())
    }
}

impl From<&Route> for Target {
    fn from(route: &Route) -> Self {
        Target {
            controller: route.controller.clone(),
            action: route.action.clone(),
            route_name: route.name.clone(),
            layout: route.layout,
            skip_csrf: route.skip_csrf,
        }
    }
}

/// Everything an action needs: the request, params, session, flash, cookies and the app. Cheap
/// to clone.
#[derive(Clone)]
pub struct Context {
    app: App,
    request: Arc<Request>,
    params: Arc<Params>,
    cookies_in: Arc<HashMap<String, String>>,
    state: Arc<Mutex<RequestState>>,
    target: Arc<Target>,
    formats: Arc<Vec<Format>>,
    request_id: Arc<str>,
    /// Which of the mounted engines this belongs to, if any.
    mount: Option<usize>,
}

impl Context {
    /// Build a context (normally done by the dispatcher).
    pub fn new(app: App, request: Request, params: Params) -> Context {
        Self::for_target(app, Arc::new(request), params, Target::default())
    }

    pub(crate) fn for_target(app: App, request: Arc<Request>, params: Params, target: Target) -> Context {
        let formats = match params.get_str("format") {
            Some(extension) => vec![Format::from_extension(&extension)],
            None => request.formats(),
        };
        let layout = match target.layout {
            Layout::Inherit => Some(app.config().views.default_layout.clone()).filter(|layout| !layout.is_empty()),
            Layout::Named(name) => Some(name.to_string()),
            Layout::None => None,
        };
        let state = RequestState { region: app.region(), layout, ..Default::default() };
        Context {
            app,
            params: Arc::new(params),
            cookies_in: Arc::new(request.cookies()),
            state: Arc::new(Mutex::new(state)),
            target: Arc::new(target),
            formats: Arc::new(formats),
            request_id: current::id().unwrap_or_else(|| request_id(&request).into()),
            request,
            mount: None,
        }
    }

    /// From here on it's about one of the mounted engines. What surrounds it has a context of its
    /// own, and stays outside.
    pub(crate) fn enter(&mut self, mount: usize) {
        self.mount = Some(mount);
        // `/:tenant/shop`: links in the engine stay with the same tenant.
        let params = self.app.routes().mounts().get(mount).map(|mount| mount.params.clone()).unwrap_or_default();
        let known = self.path_defaults();
        for name in params.iter().filter(|name| known.iter().all(|(known, _)| known != *name)) {
            if let Some(value) = self.param(name) {
                self.default_path_param(name, value);
            }
        }
    }

    pub(crate) fn mount(&self) -> Option<usize> {
        self.mount
    }

    pub(crate) fn state(&self) -> MutexGuard<'_, RequestState> {
        lock(&self.state)
    }

    /// Undo what an action has done to the response before it failed. The session must be loaded
    /// again afterwards.
    pub(crate) fn discard_changes(&self) {
        let mut s = self.state();
        let s = &mut *s;
        for map in [&mut s.session, &mut s.flash_in, &mut s.flash_now, &mut s.flash_next] {
            map.clear();
        }
        (s.session_changed, s.session_id, s.session_reset, s.wrote_at, s.flash_read) = (false, None, false, None, false);
        s.cookies_out.clear();
        s.headers_out.clear();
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

    /// The format to answer in: the one chosen by [`Context::respond_to`], or else what the client
    /// prefers (a `.json` extension, `?format=` or `Accept`).
    ///
    /// Browsers don't only prefer HTML: after a form, Turbo asks for a stream first, and HTML will
    /// do as well. This is so for the page that the form redirects to, too. So better ask for what
    /// is special, as in `c.wants_json()`, than whether it's [`Format::Html`].
    pub fn format(&self) -> Format {
        self.state().format.clone().or_else(|| self.formats.first().cloned()).unwrap_or(Format::Html)
    }

    /// All formats that the client accepts, the preferred ones first.
    pub(crate) fn formats(&self) -> Vec<Format> {
        match &self.state().format {
            Some(chosen) => vec![chosen.clone()],
            None => self.formats.to_vec(),
        }
    }

    pub fn wants_json(&self) -> bool {
        self.format() == Format::Json
    }

    pub fn wants_turbo_stream(&self) -> bool {
        self.format() == Format::TurboStream
    }

    /// `posts`, or `admin/posts` for a controller in the module `controllers::admin`.
    pub fn controller_name(&self) -> &str {
        &self.target.controller
    }

    pub fn action_name(&self) -> &str {
        &self.target.action
    }

    /// `only: [...]` helper for filters.
    pub fn action_in(&self, actions: &[&str]) -> bool {
        actions.contains(&self.action_name())
    }

    pub fn route_name(&self) -> Option<&str> {
        self.target.route_name.as_deref()
    }

    pub(super) fn skips_forgery_protection(&self) -> bool {
        self.target.skip_csrf
    }

    // ----- params --------------------------------------------------------

    pub fn params(&self) -> &Params {
        &self.params
    }

    /// Change the params for the actions and filters that follow.
    pub fn params_mut(&mut self) -> &mut Params {
        Arc::make_mut(&mut self.params)
    }

    /// A single parameter as a string.
    pub fn param(&self, key: &str) -> Option<String> {
        self.params.get_str(key)
    }

    /// The `:id` path parameter.
    pub fn id(&self) -> Result<i64> {
        self.params.id()
    }

    /// The id in another parameter: `c.id_of("post_id")?` in `/posts/:post_id/comments`.
    pub fn id_of(&self, key: &str) -> Result<i64> {
        self.params.id_of(key)
    }

    /// The `:id` path parameter of another type: `c.id_as::<Uuid>()?`, or
    /// `c.id_as::<(i64, String)>()?` for a [key of several columns](crate::record::key#keys-of-several-columns).
    pub fn id_as<T: FromValue>(&self) -> Result<T> {
        self.params.id_as()
    }

    /// The same for the id in another parameter: `c.id_of_as::<Uuid>("post_id")?`.
    pub fn id_of_as<T: FromValue>(&self, key: &str) -> Result<T> {
        self.params.id_of_as(key)
    }

    /// Parse a parameter: `c.param_as::<i64>("page")`.
    pub fn param_as<T: std::str::FromStr>(&self, key: &str) -> Option<T> {
        self.params.parse(key)
    }

    /// The uploaded file of a form field: `c.file("post[cover]")`. A record takes it from its
    /// parameters, see [`storage`](crate::storage).
    pub fn file(&self, field: &str) -> Option<&UploadedFile> {
        self.params.file(field)
    }

    /// All files that came with the request, those of a field with several one by one.
    pub fn files(&self) -> &[UploadedFile] {
        self.params.uploads()
    }

    // ----- database & services ------------------------------------------

    /// The database, or an error if the app has none.
    pub fn db(&self) -> Result<&Db> {
        self.app.db()
    }

    /// Another database than the main one, see [`App::db_of`].
    pub fn db_of(&self, name: &str) -> Result<&Db> {
        self.app.db_of(name)
    }

    /// The [cache](crate::cache) of the app.
    pub fn cache(&self) -> &crate::cache::Cache {
        self.app.cache()
    }

    // ----- session --------------------------------------------------------

    pub fn session_get<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        self.state().session.get(key).and_then(|v| serde_json::from_value(v.clone()).ok())
    }

    pub fn session_set<T: Serialize>(&self, key: &str, value: T) {
        match serde_json::to_value(value) {
            Ok(value) => {
                let mut s = self.state();
                s.session.insert(key.to_string(), value);
                s.session_changed = true;
            }
            Err(e) => fault(Some(self.app.clone()), "controller", format!("could not keep {key:?} in the session"), &e.into()),
        }
    }

    pub fn session_remove(&self, key: &str) -> Option<Value> {
        let mut s = self.state();
        let removed = s.session.shift_remove(key);
        s.session_changed |= removed.is_some();
        removed
    }

    /// Begin a new session without anything in it (`reset_session`). That belongs to logging in and
    /// out, so that nobody else can use the old one.
    pub fn reset_session(&self) {
        let mut s = self.state();
        s.session.clear();
        (s.session_changed, s.session_reset) = (true, true);
    }

    /// The whole session as JSON.
    pub fn session(&self) -> Map<String, Value> {
        self.state().session.clone()
    }

    // ----- flash ----------------------------------------------------------

    /// Set a flash message for the next request: `c.flash("notice", "Saved!")`.
    pub fn flash(&self, key: &str, message: impl Into<String>) {
        self.state().flash_next.insert(key.to_string(), Value::String(message.into()));
    }

    /// `flash.now[key]` – visible in the current render only.
    pub fn flash_now(&self, key: &str, message: impl Into<String>) {
        self.state().flash_now.insert(key.to_string(), Value::String(message.into()));
    }

    /// Read a flash message (from the previous request or `flash.now`). Messages wait until a
    /// request that reads them; then they are gone.
    pub fn flash_get(&self, key: &str) -> Option<String> {
        let mut s = self.state();
        s.flash_read = true;
        s.flash_now.get(key).or_else(|| s.flash_in.get(key)).and_then(|v| v.as_str().map(String::from))
    }

    /// `flash.keep` – carry the current flash over to the next request too.
    pub fn flash_keep(&self) {
        let mut s = self.state();
        let incoming = s.flash_in.clone();
        for (k, v) in incoming {
            s.flash_next.entry(k).or_insert(v);
        }
    }

    /// Flash messages visible to views.
    pub fn flash_messages(&self) -> Map<String, Value> {
        let mut s = self.state();
        s.flash_read = true;
        s.flash_in.iter().chain(&s.flash_now).map(|(k, v)| (k.clone(), v.clone())).collect()
    }

    // ----- cookies --------------------------------------------------------

    /// A plain request cookie.
    pub fn cookie(&self, name: &str) -> Option<String> {
        if let Some(c) = self.state().cookies_out.iter().rev().find(|c| c.name == name) {
            return (!c.is_removal()).then(|| c.value.clone());
        }
        self.cookies_in.get(name).cloned()
    }

    /// A cookie as it came with the request, whatever has happened to it since.
    pub(crate) fn received_cookie(&self, name: &str) -> Option<&str> {
        self.cookies_in.get(name).map(String::as_str)
    }

    pub fn set_cookie(&self, cookie: SetCookie) {
        self.state().cookies_out.push(cookie);
    }

    /// Set a plain cookie with default options.
    pub fn set_cookie_value(&self, name: &str, value: impl Into<String>) {
        self.set_cookie(SetCookie { name: name.into(), value: value.into(), options: self.cookie_options() });
    }

    /// `cookies.permanent[name] = value` (20 years).
    pub fn set_permanent_cookie(&self, name: &str, value: impl Into<String>) {
        self.set_cookie(SetCookie { name: name.into(), value: value.into(), options: self.cookie_options().permanent() });
    }

    fn cookie_options(&self) -> CookieOptions {
        CookieOptions { secure: self.config().session.secure, ..Default::default() }
    }

    pub fn delete_cookie(&self, name: &str) {
        self.set_cookie(SetCookie::removal(name));
    }

    /// `cookies.signed[name]` – tamper-proof but readable by the client.
    pub fn signed_cookie<T: DeserializeOwned>(&self, name: &str) -> Option<T> {
        self.app.message_verifier("signed cookie").for_purpose(name).verify_expiring(&self.cookie(name)?)
    }

    pub fn set_signed_cookie<T: Serialize>(&self, name: &str, value: &T, options: CookieOptions) -> Result<()> {
        let value = self.app.message_verifier("signed cookie").for_purpose(name).generate_expiring(value, options.expires_at())?;
        self.set_cookie(SetCookie { name: name.into(), value, options });
        Ok(())
    }

    /// `cookies.encrypted[name]` – unreadable and tamper-proof.
    pub fn encrypted_cookie<T: DeserializeOwned>(&self, name: &str) -> Option<T> {
        self.app.cookie_encryptor(name).decrypt_expiring(&self.cookie(name)?)
    }

    pub fn set_encrypted_cookie<T: Serialize>(&self, name: &str, value: &T, options: CookieOptions) -> Result<()> {
        let value = self.app.cookie_encryptor(name).encrypt_expiring(value, options.expires_at())?;
        self.set_cookie(SetCookie { name: name.into(), value, options });
        Ok(())
    }

    // ----- per-request values --------------------------------------------

    /// Give a value to the templates of this request, for example in a filter for all actions of a
    /// controller: `c.assign("current_user", &user)`.
    pub fn assign<T: Serialize>(&self, key: &str, value: T) {
        self.state().assigns.insert(key.to_string(), crate::view::to_value(&value));
    }

    /// Store a typed value for later filters/actions (e.g. the current user).
    pub fn set_local<T: Any + Send + Sync + Clone>(&self, value: T) {
        self.state().locals.insert(TypeId::of::<T>(), Box::new(value));
    }

    /// Retrieve a value stored with [`Context::set_local`].
    pub fn local<T: Any + Send + Sync + Clone>(&self) -> Option<T> {
        self.state().locals.get(&TypeId::of::<T>()).and_then(|b| b.downcast_ref::<T>()).cloned()
    }

    /// Set a header of whatever response this request produces. An empty value takes away a
    /// header that all responses have: `c.add_header("x-frame-options", "")`.
    pub fn add_header(&self, name: &str, value: impl Into<String>) {
        self.state().headers_out.push((name.to_ascii_lowercase(), value.into()));
    }

    /// The value that scripts of this page need in their `nonce` attribute if
    /// `security.content_security_policy` has a `{nonce}`.
    pub fn csp_nonce(&self) -> String {
        self.state().csp_nonce.get_or_insert_with(|| crate::support::secure_random_hex(16)).clone()
    }

    /// The layout for this request: `c.set_layout("print")`, or `c.set_layout(None)`.
    pub fn set_layout<'a>(&self, layout: impl Into<Option<&'a str>>) {
        self.state().layout = layout.into().map(String::from);
    }

    pub(crate) fn layout(&self) -> Option<String> {
        self.state().layout.clone()
    }

    /// Prefer templates for this kind of client, if there are any (`request.variant = :phone`):
    /// after `c.set_variant("phone")`, `show+phone.html` is rendered instead of `show.html`. The
    /// same goes for partials and layouts.
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// fn detect_phones(c: &Context) {
    ///     if c.header("user-agent").is_some_and(|browser| browser.contains("Mobile")) {
    ///         c.set_variant("phone");
    ///     }
    /// }
    /// ```
    pub fn set_variant<'a>(&self, variant: impl Into<Option<&'a str>>) {
        self.state().variant = variant.into().map(String::from);
    }

    pub fn variant(&self) -> Option<String> {
        self.state().variant.clone()
    }

    // ----- i18n -----------------------------------------------------------

    /// The language of the request, or that of [`i18n::with_locale`](crate::i18n::with_locale).
    pub fn locale(&self) -> String {
        self.region().locale
    }

    /// `I18n.locale = ...` for this request (ignored when not available).
    pub fn set_locale(&self, locale: &str) {
        if self.app.i18n().is_available(locale) {
            self.state().region.locale = locale.to_string();
            current::set_locale(locale);
        }
    }

    /// The time zone of the request, or that of [`time::with_zone`].
    pub fn time_zone(&self) -> Tz {
        self.region().zone
    }

    /// `Time.zone = ...` for this request (ignored if there is no such [zone](time::find_zone)).
    /// Times are shown and read on the clocks of this zone, such as `"Europe/Istanbul"`.
    pub fn set_time_zone(&self, name: &str) {
        if let Ok(zone) = time::find_zone(name) {
            self.state().region.zone = zone;
            current::set_zone(zone);
        }
    }

    pub(crate) fn region(&self) -> Region {
        current::region_here().unwrap_or_else(|| self.state().region.clone())
    }

    /// The available language that the browser asks for first.
    pub fn preferred_locale(&self) -> Option<String> {
        crate::i18n::negotiate_locale(self.header("accept-language")?, &self.app.i18n().available_locales())
    }

    /// `t("posts.created")`. With a dot in front the key belongs to the action: `t(".done")` is
    /// `posts.create.done`.
    pub fn t(&self, key: &str) -> String {
        self.t_with(key, &[])
    }

    /// `t("greeting", name: "Ada")`
    pub fn t_with(&self, key: &str, vars: &[(&str, &str)]) -> String {
        let of_action = key.starts_with('.').then(|| format!("{}.{}{key}", self.controller_name().replace('/', "."), self.action_name()));
        self.app.i18n().t(&self.locale(), of_action.as_deref().unwrap_or(key), vars)
    }

    // ----- limits ---------------------------------------------------------

    /// Answer with 429 if the same address asks for this action more often than that
    /// (`rate_limit to: 10, within: 3.minutes`):
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// async fn create(c: Context) -> Result<Response> {
    ///     c.rate_limit(10, 3.minutes()).await?;
    /// #   Ok(Response::no_content())
    ///     // ...
    /// }
    /// ```
    ///
    /// The [cache](crate::cache) counts. If its store is one for all servers, so is the limit.
    pub async fn rate_limit(&self, limit: u64, within: chrono::Duration) -> Result<()> {
        let key = format!("{}#{}:{}", self.controller_name(), self.action_name(), self.remote_ip());
        self.rate_limit_by(&key, limit, within).await
    }

    /// The same for whatever the key stands for, such as a user:
    /// `c.rate_limit_by(&format!("exports of {user_id}"), 5, 1.hours()).await?`.
    pub async fn rate_limit_by(&self, key: &str, limit: u64, within: chrono::Duration) -> Result<()> {
        let count = match self.app.limits().count(key, 1, Some(within)).await {
            Ok(count) => count,
            // The cache must not be able to stop the app.
            Err(error) => {
                crate::cache::go_on(&error, "a rate limit can't be counted");
                return Ok(());
            }
        };
        if count.value.max(0) as u64 <= limit {
            return Ok(());
        }
        self.state().retry_after = Some(count.expires_in.unwrap_or(within).num_seconds().max(0) as u64 + 1);
        monitoring::publish(
            "rate_limit.controller",
            Instant::now(),
            None,
            || json!({ "key": key, "limit": limit, "within": within.num_milliseconds(), "count": count.value }),
        );
        Err(Error::TooManyRequests)
    }

    /// Let only browsers in that the app is made for (`allow_browser`), in a `before_action`:
    ///
    /// ```
    /// use noolara::http::{Browser, Browsers};
    /// # use noolara::prelude::*;
    ///
    /// # struct ApplicationController;
    /// impl Controller for ApplicationController {
    ///     async fn before_action(c: &mut Context) -> Result<()> {
    ///         c.allow_browser(Browsers::modern().since(Browser::Safari, (16, 4)))
    ///     }
    /// }
    /// ```
    ///
    /// Programs, search engines and browsers that aren't known may do everything. The others get
    /// `errors/406-unsupported-browser.html` or `public/406-unsupported-browser.html`, if there is
    /// such a page, with the status 406.
    pub fn allow_browser(&self, browsers: Browsers) -> Result<()> {
        let user_agent = self.request.user_agent();
        if browsers.allow(user_agent) {
            return Ok(());
        }
        let (name, version) = self.request.browser().map(|(name, version)| (name.to_string(), version.to_string())).unwrap_or_default();
        monitoring::publish(
            "unsupported_browser.controller",
            Instant::now(),
            None,
            || json!({ "browser": name, "version": version, "user_agent": user_agent }),
        );
        Err(Error::UnsupportedBrowser(format!("{name} {version}")))
    }

    // ----- URLs -----------------------------------------------------------

    /// Named route path: `c.path_for("post", &[&post.id.unwrap()])`.
    ///
    /// The routes of an [engine](crate::app::engine) have its name in front: `shop.products`. In its
    /// own actions that isn't necessary, and `main_app.root` is the root of the application there.
    pub fn path_for(&self, name: &str, args: &[&dyn std::fmt::Display]) -> Result<String> {
        let positional = args.iter().map(|a| a.to_string()).collect();
        self.path_in(self.mount, name, positional)
    }

    fn path_in(&self, mount: Option<usize>, name: &str, positional: Vec<String>) -> Result<String> {
        let args = PathArgs { positional, defaults: self.path_defaults(), ..Default::default() };
        self.app.routes().build_path_in(mount, name, &args)
    }

    /// The path of a record: `/posts/1` for a post, as long as its route is called `post`.
    ///
    /// ```
    /// # use noolara::prelude::*;
    /// # #[derive(Model, Debug, Clone, Default)] struct Post { id: Id }
    /// # impl Model for Post {}
    /// async fn create(c: Context) -> Result<Response> {
    ///     let post = Post::create(c.db()?, Post::default()).await?;
    ///     Ok(c.redirect_to(c.path_to(&post)?).notice("Post was created."))
    /// }
    /// ```
    ///
    /// Records of an [engine](crate::app::engine) are found where that is mounted.
    pub fn path_to<M: Model>(&self, record: &M) -> Result<String> {
        let of_engine = M::namespace().and_then(|engine| self.app.routes().mount_of(engine, self.mount));
        self.path_in(of_engine.or(self.mount), &M::param_key(), vec![record.to_param()])
    }

    /// Absolute URL for a named route.
    pub fn url_for(&self, name: &str, args: &[&dyn std::fmt::Display]) -> Result<String> {
        let path = self.path_for(name, args)?;
        Ok(if path.starts_with('/') { format!("{}{path}", self.request.base_url()) } else { path })
    }

    /// `default_url_options` – fill in a segment of all paths made while answering this request,
    /// in views too.
    ///
    /// ```
    /// use noolara::prelude::*;
    ///
    /// // With routes in the scope `(/:locale)`, links keep the language of the page.
    /// fn switch_locale(c: &Context) {
    ///     if let Some(locale) = c.param("locale") {
    ///         c.set_locale(&locale);
    ///         c.default_path_param("locale", &locale);
    ///     }
    /// }
    /// ```
    pub fn default_path_param(&self, key: &str, value: impl ToString) {
        let mut s = self.state();
        s.path_defaults.retain(|(known, _)| known != key);
        s.path_defaults.push((key.to_string(), value.to_string()));
    }

    pub(crate) fn path_defaults(&self) -> Vec<(String, String)> {
        self.state().path_defaults.clone()
    }
}

/// What the client (or a proxy in front) calls the request, or else a new name for it.
pub(crate) fn request_id(request: &Request) -> String {
    let is_valid = |id: &&str| !id.is_empty() && id.len() <= 200 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    request.header("x-request-id").filter(is_valid).map_or_else(|| crate::support::secure_random_hex(16), String::from)
}
