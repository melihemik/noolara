//! The application: configuration, services and the request dispatcher
//! (ActionDispatch's middleware stack in one place).
//!
//! ```no_run
//! use noolara::prelude::*;
//!
//! #[tokio::main]
//! async fn main() -> noolara::Result<()> {
//!     Application::new()?
//!         .routes(|r| {
//!             r.root(|_c: Context| async { Ok(Response::text("Hello from noolara")) });
//!         })
//!         .run()
//!         .await
//! }
//! ```

use crate::cache::{Cache, RateLimiter};
use crate::config::Config;
use crate::controller::Context;
use crate::error::{Error, Result};
use crate::http::{Request, Response, SetCookie, status_text};
use crate::i18n::I18n;
use crate::record::{Db, Migration};
use crate::routing::{BoxFuture, Handler, RouteTable, Router};
use crate::security::{KeyGenerator, MessageEncryptor, MessageVerifier};
use crate::support::{current, escape_html};
use crate::view::ViewEngine;
use serde_json::{Map, Value};
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

/// Middleware: receives the context and the rest of the chain.
///
/// ```no_run
/// # use noolara::prelude::*;
/// # fn f(app: Application) -> Application {
/// app.middleware(|c: Context, next: Next| async move {
///     let mut res = next(c).await?;
///     res.set_header("x-powered-by", "noolara");
///     Ok(res)
/// })
/// # }
/// ```
pub type Middleware = Arc<dyn Fn(Context, Next) -> BoxFuture<Result<Response>> + Send + Sync>;
/// The remainder of the middleware chain.
pub type Next = Handler;

type SeedFn = Arc<dyn Fn(App) -> BoxFuture<Result<()>> + Send + Sync>;
type InitFn = Box<dyn FnOnce(&App) + Send>;

/// Builder for an [`App`] (`config/application.rb` + `config/routes.rb`).
pub struct Application {
    config: Config,
    router: Router,
    migrations: Vec<Box<dyn Migration>>,
    seeds: Option<SeedFn>,
    middleware: Vec<Middleware>,
    extensions: HashMap<TypeId, Arc<dyn Any + Send + Sync>>,
    initializers: Vec<InitFn>,
    i18n_setup: Vec<Box<dyn FnOnce(&mut I18n) + Send>>,
    pub(crate) jobs: crate::jobs::JobRegistry,
    pub(crate) channels: crate::cable::ChannelRegistry,
    db: Option<Db>,
}

impl Application {
    /// Load the configuration for the current environment (`NOOLARA_ENV`).
    pub fn new() -> Result<Self> {
        Ok(Self::with_config(Config::load()?))
    }

    pub fn with_config(config: Config) -> Self {
        Application {
            config,
            router: Router::new(),
            migrations: Vec::new(),
            seeds: None,
            middleware: Vec::new(),
            extensions: HashMap::new(),
            initializers: Vec::new(),
            i18n_setup: Vec::new(),
            jobs: Default::default(),
            channels: Default::default(),
            db: None,
        }
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Change configuration in code (`config.x = ...`).
    pub fn configure(mut self, f: impl FnOnce(&mut Config)) -> Self {
        f(&mut self.config);
        self
    }

    /// Draw routes (`config/routes.rb`).
    pub fn routes(mut self, f: impl FnOnce(&mut Router)) -> Self {
        self.router.draw(f);
        self
    }

    /// Register the app's migrations (`db/migrate`).
    pub fn migrations(mut self, migrations: Vec<Box<dyn Migration>>) -> Self {
        self.migrations.extend(migrations);
        self
    }

    /// `db/seeds.rb`.
    pub fn seeds<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(App) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        self.seeds = Some(Arc::new(move |app| Box::pin(f(app))));
        self
    }

    /// Add a middleware around every routed request (outermost first).
    pub fn middleware<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(Context, Next) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Response>> + Send + 'static,
    {
        self.middleware.push(Arc::new(move |c, next| Box::pin(f(c, next))));
        self
    }

    /// Share a value with every request (`c.app().state::<T>()`).
    pub fn manage<T: Any + Send + Sync>(mut self, value: T) -> Self {
        self.extensions.insert(TypeId::of::<T>(), Arc::new(value));
        self
    }

    /// Run code once the app is built (`config/initializers`).
    pub fn initializer(mut self, f: impl FnOnce(&App) + Send + 'static) -> Self {
        self.initializers.push(Box::new(f));
        self
    }

    /// Add translations in code.
    pub fn i18n(mut self, f: impl FnOnce(&mut I18n) + Send + 'static) -> Self {
        self.i18n_setup.push(Box::new(f));
        self
    }

    /// Register a background job type (needed by the `database` adapter and `jobs:work`).
    pub fn job<J: crate::jobs::Job>(mut self) -> Self {
        self.jobs.register::<J>();
        self
    }

    /// Register an ActionCable channel.
    pub fn channel<C: crate::cable::Channel>(mut self) -> Self {
        self.channels.register::<C>();
        self
    }

    /// Use an existing database handle instead of connecting to `database.url`.
    pub fn database(mut self, db: Db) -> Self {
        self.db = Some(db);
        self
    }

    /// Connect services and compile routes.
    pub async fn build(self) -> Result<App> {
        let config = self.config;
        config.validate()?;
        let db = match self.db {
            Some(db) => Some(db),
            None if !config.database.url.is_empty() => {
                let db = Db::connect_with(&config.database.url, config.database.pool_options()).await?;
                Some(if config.database.log_queries { db.with_query_logging(true) } else { db })
            }
            None => None,
        };

        let mut i18n = I18n::new(&config.i18n.default_locale);
        i18n.set_available_locales(config.i18n.available_locales.clone());
        let locales_dir = config.path("config/locales");
        if locales_dir.is_dir() {
            i18n.load_dir(&locales_dir)?;
        }
        for f in self.i18n_setup {
            f(&mut i18n);
        }
        let i18n = Arc::new(i18n);

        let routes = Arc::new(self.router.build());
        let asset_dirs = asset_dirs(&config);
        let views = ViewEngine::new(config.path(&config.views.path), asset_dirs.clone(), config.views.reload, routes.clone(), i18n.clone());

        let cache = match config.cache.store.as_str() {
            "null" => Cache::null(),
            _ => Cache::memory(config.cache.max_entries),
        };
        let keys = KeyGenerator::new(&config.secret_key_base);
        let cookie_encryptor = MessageEncryptor::new(keys.generate_key("authenticated encrypted cookie"));
        let session_key = config.session.key.clone();

        let inner = AppInner {
            routes,
            views,
            i18n,
            cache,
            rate_limiter: RateLimiter::default(),
            keys,
            cookie_encryptor,
            session_key,
            asset_dirs,
            migrations: self.migrations,
            seeds: self.seeds,
            middleware: self.middleware,
            extensions: self.extensions,
            jobs: crate::jobs::JobSystem::new(&config, self.jobs),
            mailer: crate::mailer::Mailer::new(&config),
            cable: crate::cable::Cable::new(self.channels),
            storage: crate::storage::Storage::new(config.path(&config.storage.root)),
            db,
            config,
        };
        let app = App(Arc::new(inner));
        app.0.jobs.attach(&app);
        app.0.views.set_stream_signer(app.message_verifier("turbo-stream"));
        for init in self.initializers {
            init(&app);
        }
        Ok(app)
    }

    /// Build the app and run the command-line interface (`server`, `db:migrate`, `routes`, ...).
    pub async fn run(self) -> Result<()> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        crate::cli::run(self, args).await
    }
}

fn asset_dirs(config: &Config) -> Vec<PathBuf> {
    ["app/assets/builds", "app/assets/stylesheets", "app/assets/javascripts", "app/assets/images", "app/assets", "vendor/assets"]
        .iter()
        .map(|d| config.path(d))
        .collect()
}

pub(crate) struct AppInner {
    config: Config,
    db: Option<Db>,
    routes: Arc<RouteTable>,
    views: ViewEngine,
    i18n: Arc<I18n>,
    cache: Cache,
    rate_limiter: RateLimiter,
    keys: KeyGenerator,
    cookie_encryptor: MessageEncryptor,
    session_key: String,
    asset_dirs: Vec<PathBuf>,
    migrations: Vec<Box<dyn Migration>>,
    seeds: Option<SeedFn>,
    middleware: Vec<Middleware>,
    extensions: HashMap<TypeId, Arc<dyn Any + Send + Sync>>,
    jobs: crate::jobs::JobSystem,
    mailer: crate::mailer::Mailer,
    cable: crate::cable::Cable,
    storage: crate::storage::Storage,
}

/// A running application. Cheap to clone.
#[derive(Clone)]
pub struct App(Arc<AppInner>);

impl App {
    pub(crate) fn downgrade(&self) -> std::sync::Weak<AppInner> {
        Arc::downgrade(&self.0)
    }

    pub(crate) fn upgrade(weak: &std::sync::Weak<AppInner>) -> Option<App> {
        weak.upgrade().map(App)
    }

    pub fn config(&self) -> &Config {
        &self.0.config
    }
    pub fn db(&self) -> Option<&Db> {
        self.0.db.as_ref()
    }
    pub fn routes(&self) -> &RouteTable {
        &self.0.routes
    }
    pub fn views(&self) -> &ViewEngine {
        &self.0.views
    }
    pub fn i18n(&self) -> &I18n {
        &self.0.i18n
    }
    pub fn cache(&self) -> &Cache {
        &self.0.cache
    }
    pub fn rate_limiter(&self) -> &RateLimiter {
        &self.0.rate_limiter
    }
    pub fn jobs(&self) -> &crate::jobs::JobSystem {
        &self.0.jobs
    }
    pub fn mailer(&self) -> &crate::mailer::Mailer {
        &self.0.mailer
    }
    pub fn cable(&self) -> &crate::cable::Cable {
        &self.0.cable
    }
    pub fn storage(&self) -> &crate::storage::Storage {
        &self.0.storage
    }
    pub fn asset_dirs(&self) -> &[PathBuf] {
        &self.0.asset_dirs
    }
    pub fn migrations(&self) -> &[Box<dyn Migration>] {
        &self.0.migrations
    }

    /// `Rails.application.message_verifier(purpose)`.
    pub fn message_verifier(&self, purpose: &str) -> MessageVerifier {
        MessageVerifier::new(self.0.keys.generate_key(purpose))
    }

    /// The encryptor used for encrypted cookies and the session cookie.
    pub fn cookie_encryptor(&self) -> &MessageEncryptor {
        &self.0.cookie_encryptor
    }

    /// Host authorization (`config.hosts`): empty `allowed_hosts` allows every host.
    pub fn is_host_allowed(&self, host: &str) -> bool {
        let allowed = &self.config().security.allowed_hosts;
        allowed.is_empty() || host_allowed(host, allowed)
    }

    /// A value registered with [`Application::manage`].
    pub fn state<T: Any + Send + Sync>(&self) -> Option<&T> {
        self.0.extensions.get(&TypeId::of::<T>()).and_then(|b| b.downcast_ref::<T>())
    }

    /// Run `db/seeds`.
    pub async fn seed(&self) -> Result<()> {
        match &self.0.seeds {
            Some(f) => self.scope(f(self.clone())).await,
            None => Ok(()),
        }
    }

    /// Run something with the application's translations and room for values in
    /// [`current`], as requests and jobs do.
    pub async fn scope<F: Future>(&self, future: F) -> F::Output {
        current::scope_with(self.0.i18n.clone(), self.i18n().default_locale().to_string(), future).await
    }

    /// A migrator over the app's migrations plus the framework's own tables
    /// (jobs, Active Storage).
    pub fn migrator(&self) -> Result<crate::record::Migrator<'_>> {
        let db = self.db().ok_or_else(|| Error::Config("no database configured".into()))?;
        let mut all: Vec<&dyn Migration> = self.0.migrations.iter().map(|m| m.as_ref()).collect();
        all.extend(crate::storage::migrations().iter().copied());
        all.extend(crate::jobs::migrations().iter().copied());
        Ok(crate::record::Migrator::from_refs(db, all))
    }

    /// Apply pending migrations; returns the applied versions.
    pub async fn migrate(&self) -> Result<Vec<String>> {
        self.migrator()?.migrate().await
    }

    /// Dispatch a request through the full stack and return the response.
    pub async fn handle(&self, request: Request) -> Response {
        self.scope(self.dispatch(request)).await
    }

    async fn dispatch(&self, mut request: Request) -> Response {
        let started = Instant::now();
        let config = self.config();

        // Host authorization (ActionDispatch::HostAuthorization).
        if !self.is_host_allowed(&request.host) {
            log::warn!("Blocked host: {}", request.host);
            return finish_headers(config, Response::text(format!("Blocked host: {}", request.host)).with_status(403), "", started);
        }
        // config.force_ssl
        if config.security.force_ssl && request.scheme != "https" && request.path != "/up" {
            let target = format!("https://{}{}", request.host, request.fullpath());
            return Response::redirect(target).with_status(301);
        }

        let (mut params, files) = match request.parse_params().await {
            Ok(p) => p,
            Err(e) => return self.error_without_context(&request, e, started),
        };

        // Rack::MethodOverride: `_method=delete` in a POST form.
        if request.method == "POST"
            && let Some(m) = params.get_str("_method")
        {
            let m = m.to_ascii_uppercase();
            if ["PUT", "PATCH", "DELETE"].contains(&m.as_str()) {
                request.method = m;
            }
        }

        log::info!(
            "Started {} \"{}\" for {} at {}",
            request.method,
            request.fullpath(),
            request.remote_ip.as_deref().unwrap_or("-"),
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S %z")
        );

        // Active Storage blob downloads.
        if request.is_get()
            && request.path.starts_with("/storage/blobs/")
            && let Some(res) = self.storage().serve(self, &request.path).await
        {
            return finish_headers(config, res, "", started);
        }

        let routes = self.0.routes.clone();
        let Some(matched) = routes.recognize(&request.method, &request.path) else {
            let allowed = routes.allowed_methods(&request.path);
            if request.method == "OPTIONS" && !allowed.is_empty() {
                let res = Response::no_content().with_header("allow", allowed.join(", "));
                return finish_headers(config, res, "", started);
            }
            let err = if allowed.is_empty() {
                Error::RoutingError(request.method.clone(), request.path.clone())
            } else {
                Error::Status(405, format!("{} not allowed; allowed: {}", request.method, allowed.join(", ")))
            };
            return self.error_without_context(&request, err, started);
        };
        let route = matched.route.clone();
        for (k, v) in &matched.params {
            params.insert(k.clone(), Value::String(v.clone()));
        }
        if let Some(f) = &matched.format {
            params.insert("format", Value::String(f.clone()));
        }

        let filtered = params.filtered(&config.security.filter_parameters);
        let mut c = Context::new(self.clone(), request, params, files);
        c.controller = route.controller.clone();
        c.action = route.action.clone();
        c.route_name = route.name.clone();
        if route.layout.is_some() {
            c.layout = route.layout.clone();
        }
        log::info!(
            "Processing by {}#{} as {}",
            if route.controller.is_empty() { "Closure".into() } else { crate::support::camelize(&route.controller) + "Controller" },
            route.action,
            c.format().extension().to_ascii_uppercase()
        );
        if filtered.as_object().map(|m| !m.is_empty()).unwrap_or(false) {
            log::info!("  Parameters: {filtered}");
        }

        let had_session_cookie = self.load_session(&c);

        let result = if config.security.csrf_protection && !route.skip_csrf && !is_token_authenticated(c.request()) {
            c.verify_authenticity_token()
        } else {
            Ok(())
        };
        let result = match result {
            Ok(()) => self.call_chain(c.clone(), route.handler.clone()).await,
            Err(e) => Err(e),
        };
        let mut response = match result {
            Ok(r) => r,
            Err(e) => self.error_response(Some(&c), c.request(), e),
        };
        self.store_session(&c, &mut response, had_session_cookie);
        {
            let mut s = c.state();
            response.cookies.append(&mut s.cookies_out);
            for (k, v) in s.headers_out.drain(..) {
                response.set_header(&k, v);
            }
        }
        if c.request().method == "HEAD" {
            response.body.clear();
        }
        finish_headers(config, response, c.request_id(), started)
    }

    fn call_chain(&self, c: Context, handler: Handler) -> BoxFuture<Result<Response>> {
        let mut next = handler;
        for mw in self.0.middleware.iter().rev() {
            let mw = mw.clone();
            let inner = next.clone();
            next = Arc::new(move |c: Context| mw(c, inner.clone()));
        }
        next(c)
    }

    /// The decrypted session of a request (without flash), e.g. for WebSocket auth.
    pub fn session_from_request(&self, request: &Request) -> Map<String, Value> {
        let mut s = request
            .cookies()
            .get(&self.0.session_key)
            .and_then(|raw| self.0.cookie_encryptor.decrypt_and_verify::<Map<String, Value>>(raw))
            .unwrap_or_default();
        s.remove("_flash");
        s
    }

    /// Decrypt the session cookie into the request state. Returns whether a cookie was sent.
    fn load_session(&self, c: &Context) -> bool {
        let Some(raw) = c.request().cookies().get(&self.0.session_key).cloned() else { return false };
        if let Some(mut session) = self.0.cookie_encryptor.decrypt_and_verify::<Map<String, Value>>(&raw) {
            let flash = match session.remove("_flash") {
                Some(Value::Object(m)) => m,
                _ => Map::new(),
            };
            let mut s = c.state();
            s.session = session;
            s.flash_in = flash;
        }
        true
    }

    /// Sweep the flash and write the session cookie when anything changed.
    fn store_session(&self, c: &Context, response: &mut Response, had_cookie: bool) {
        let mut s = c.state();
        for (k, v) in response.flash.drain(..) {
            s.flash_next.insert(k, Value::String(v));
            s.flash_touched = true;
        }
        let must_write = s.session_dirty || s.session_reset || !s.flash_in.is_empty() || !s.flash_next.is_empty();
        if !must_write {
            return;
        }
        let mut data = s.session.clone();
        if !s.flash_next.is_empty() {
            data.insert("_flash".into(), Value::Object(s.flash_next.clone()));
        }
        let key = self.0.session_key.clone();
        if data.is_empty() {
            if had_cookie {
                response.cookies.push(SetCookie::removal(key));
            }
            return;
        }
        match self.0.cookie_encryptor.encrypt_and_sign(&data) {
            Ok(value) => {
                if value.len() > 4096 {
                    log::error!("ActionDispatch::Cookies::CookieOverflow: session cookie is {} bytes (max 4096)", value.len());
                }
                let mut cookie = SetCookie::new(key, value);
                cookie.options.secure = self.config().session.secure;
                cookie.options.max_age = self.config().session.max_age;
                response.cookies.push(cookie);
            }
            Err(e) => log::error!("could not write session: {e}"),
        }
    }

    fn error_without_context(&self, request: &Request, err: Error, started: Instant) -> Response {
        let res = self.error_response(None, request, err);
        finish_headers(self.config(), res, "", started)
    }

    /// Turn an error into a response: JSON for API requests, a detailed page in
    /// development, `public/<status>.html` otherwise.
    pub fn error_response(&self, c: Option<&Context>, request: &Request, err: Error) -> Response {
        let err = match err {
            Error::Halt(res) => return *res,
            e => e,
        };
        let status = err.status();
        if status >= 500 {
            log::error!("{} ({}): {err}", err.kind(), status);
        } else {
            log::info!("{} ({}): {err}", err.kind(), status);
        }
        let wants_json = c.map(|c| c.wants_json()).unwrap_or_else(|| request.accepted_format() == crate::http::Format::Json);
        let detailed = self.config().security.expose_detailed_errors;
        if wants_json {
            let mut body = serde_json::json!({ "status": status, "error": status_text(status) });
            if let Some(errors) = err.validation_errors() {
                body["errors"] = errors.to_json();
            } else if status < 500 || detailed {
                body["message"] = Value::String(err.to_string());
            }
            return Response::json(&body).with_status(status);
        }
        if detailed {
            return Response::html(self.debug_page(request, &err, status)).with_status(status);
        }
        let page = self.config().path(format!("public/{status}.html"));
        let body = std::fs::read_to_string(page).unwrap_or_else(|_| default_error_page(status));
        Response::html(body).with_status(status)
    }

    fn debug_page(&self, request: &Request, err: &Error, status: u16) -> String {
        let mut routes = String::new();
        if matches!(err, Error::RoutingError(..)) {
            routes = format!("<h2>Routes</h2><pre>{}</pre>", escape_html(&self.routes().describe()));
        }
        format!(
            "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>{kind} ({status})</title>\
             <style>body{{font-family:system-ui,sans-serif;margin:0}}header{{background:#c52f24;color:#fff;padding:1rem 2rem}}\
             main{{padding:1rem 2rem}}pre{{background:#f4f4f4;padding:1rem;overflow:auto}}</style></head>\
             <body><header><h1>{kind}</h1><p>{status} {text}</p></header><main><h2>{msg}</h2>\
             <p><code>{method} {path}</code></p>{routes}</main></body></html>",
            kind = escape_html(err.kind()),
            text = status_text(status),
            msg = escape_html(&err.to_string()),
            method = escape_html(&request.method),
            path = escape_html(&request.fullpath()),
        )
    }
}

fn default_error_page(status: u16) -> String {
    let message = match status {
        404 => "The page you were looking for doesn't exist.",
        422 => "The change you wanted was rejected.",
        429 => "Too many requests. Please try again later.",
        s if s >= 500 => "We're sorry, but something went wrong.",
        _ => status_text(status),
    };
    format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>{status} {text}</title>\
         <style>body{{font-family:system-ui,sans-serif;text-align:center;margin-top:10vh;color:#333}}</style></head>\
         <body><h1>{status}</h1><p>{message}</p></body></html>",
        text = status_text(status)
    )
}

fn host_allowed(host: &str, allowed: &[String]) -> bool {
    let host = host.rsplit_once(':').filter(|(_, p)| p.chars().all(|c| c.is_ascii_digit())).map(|(h, _)| h).unwrap_or(host);
    let host = host.to_ascii_lowercase();
    allowed.iter().any(|a| {
        let a = a.to_ascii_lowercase();
        match a.strip_prefix('.') {
            Some(domain) => host == domain || host.ends_with(&format!(".{domain}")),
            None => host == a,
        }
    })
}

/// API clients authenticating with a bearer token are not subject to CSRF checks
/// (cookies aren't their credentials).
fn is_token_authenticated(request: &Request) -> bool {
    request.header("authorization").map(|h| h.to_ascii_lowercase().starts_with("bearer ")).unwrap_or(false)
        && request.header("cookie").is_none()
}

fn finish_headers(config: &Config, mut res: Response, request_id: &str, started: Instant) -> Response {
    let defaults = [
        ("x-frame-options", "SAMEORIGIN"),
        ("x-content-type-options", "nosniff"),
        ("x-xss-protection", "0"),
        ("x-permitted-cross-domain-policies", "none"),
        ("referrer-policy", "strict-origin-when-cross-origin"),
    ];
    for (k, v) in defaults {
        if res.header(k).is_none() {
            res.set_header(k, v);
        }
    }
    if config.security.enable_hsts && res.header("strict-transport-security").is_none() {
        res.set_header("strict-transport-security", "max-age=63072000; includeSubDomains");
    }
    if let Some(csp) = &config.security.content_security_policy
        && res.header("content-security-policy").is_none()
    {
        res.set_header("content-security-policy", csp.clone());
    }
    if !request_id.is_empty() {
        res.set_header("x-request-id", request_id);
    }
    let elapsed = started.elapsed();
    res.set_header("x-runtime", format!("{:.6}", elapsed.as_secs_f64()));
    if res.content_type().is_none() && !res.body.is_empty() {
        res.set_header("content-type", "text/html; charset=utf-8");
    }
    log::info!("Completed {} {} in {:.1}ms", res.status, status_text(res.status), elapsed.as_secs_f64() * 1000.0);
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts() {
        let allowed = vec!["example.com".to_string(), ".noolara.dev".to_string()];
        assert!(host_allowed("example.com:3000", &allowed));
        assert!(host_allowed("api.noolara.dev", &allowed));
        assert!(host_allowed("noolara.dev", &allowed));
        assert!(!host_allowed("evil.com", &allowed));
        assert!(!host_allowed("evilnoolara.dev", &allowed));
    }
}
