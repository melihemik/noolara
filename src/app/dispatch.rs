//! What happens to a request, from the first check to the last header.

use super::databases::Migrations;
use super::{App, cors};
use crate::controller::{Context, Target, request_id, settle};
use crate::error::{Error, Result, catch_panic};
use crate::http::freshness::{is_fresh, parse_http_date};
use crate::http::url::{decode, host_of};
use crate::http::{Body, Params, Request, Response, status_text};
use crate::monitoring::{self, fault, milliseconds};
use crate::routing::{Handler, handler};
use crate::security::sha256_hex;
use crate::support::{current, lock};
use crate::view::PageRequest;
use log::Level;
use serde_json::{Value, json};
use std::borrow::Cow;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Unless the response or `[security.headers]` has something else to say.
const USUAL_HEADERS: [(&str, &str); 5] = [
    ("x-frame-options", "SAMEORIGIN"),
    ("x-content-type-options", "nosniff"),
    ("x-xss-protection", "0"),
    ("x-permitted-cross-domain-policies", "none"),
    ("referrer-policy", "strict-origin-when-cross-origin"),
];

/// What was asked, and what went wrong.
struct Processed {
    c: Context,
    failure: Option<Error>,
}

/// Where the button on the page about pending migrations leads.
pub(super) const MIGRATE_PATH: &str = "/noolara/migrate";

impl App {
    /// Answer a request like the server does, just without a network.
    ///
    /// ```
    /// # use noolara::prelude::*;
    /// # tokio::runtime::Runtime::new().unwrap().block_on(async {
    /// let app = Application::with_config(Config::defaults(Environment::Test))
    ///     .routes(|r| {
    ///         r.root(|_c: Context| async { Ok(Response::text("Hello")) });
    ///     })
    ///     .build()
    ///     .await?;
    /// let response = app.handle(Request::new("GET", "/")).await;
    /// assert_eq!((response.status, response.body_string()), (200, "Hello".into()));
    /// # Ok::<(), noolara::Error>(())
    /// # }).unwrap();
    /// ```
    pub async fn handle(&self, request: Request) -> Response {
        self.respond(request, Ok(())).await
    }

    /// Answer a request that can't be read, for example because its body is too large.
    pub(crate) async fn refuse(&self, request: Request, error: Error) -> Response {
        self.respond(request, Err(error)).await
    }

    async fn respond(&self, request: Request, readable: Result<()>) -> Response {
        let id = request_id(&request).into();
        let readable = readable.and(self.0.translations.refresh());
        // In a box, so that callers don't need much room for it, such as tests with many requests.
        Box::pin(self.scope_for(Some(id), None, self.answer(Arc::new(request), readable))).await
    }

    async fn answer(&self, request: Arc<Request>, readable: Result<()>) -> Response {
        let started = Instant::now();
        if let Some(id) = request.header("x-turbo-request-id") {
            current::set(PageRequest(id.to_string()));
        }
        let mut early = self.redirect_or_block(&request).or_else(|| cors::preflight(&self.config().cors, &request));
        if early.is_none() {
            early = self.static_file(&request).await;
        }
        let (response, processed) = match early {
            Some(response) => (response, None),
            None => {
                let (response, processed) = self.process(request.clone(), readable).await;
                (response, Some(processed))
            }
        };

        let mut response = self.finish(&request, response);
        let elapsed = started.elapsed();
        response.set_header("x-runtime", format!("{:.6}", elapsed.as_secs_f64()));
        let Some(Processed { c, failure }) = processed else { return response };
        let status = response.status;
        log::log!(self.log_level(&request), "Completed {status} {} in {}", status_text(status), current::summary(elapsed));
        if self.config().server.timing {
            response.set_header("server-timing", timing(elapsed));
        }
        if let Some(location) = response.location().filter(|_| response.is_redirect()) {
            monitoring::publish("redirect_to.controller", Instant::now(), None, || json!({ "location": location, "status": status }));
        }
        monitoring::publish("process_action.controller", started, failure.as_ref(), || self.describe(&c, status));
        response
    }

    /// What those who watch the app are told about a request.
    fn describe(&self, c: &Context, status: u16) -> Value {
        let done = current::statistics();
        json!({
            "controller": c.controller_name(),
            "action": c.action_name(),
            "method": c.method(),
            "path": c.path(),
            "format": c.format().extension(),
            "params": c.params().filtered(&self.config().security.filter_parameters),
            "status": status,
            "queries": done.queries,
            "query_time": milliseconds(done.query_time),
            "view_time": milliseconds(done.view_time),
        })
    }

    /// Requests of load balancers would fill the log.
    fn log_level(&self, request: &Request) -> Level {
        if self.config().security.probe_paths.contains(&request.path) { Level::Debug } else { Level::Info }
    }

    /// Read the parameters, find the action and let it answer.
    async fn process(&self, mut request: Arc<Request>, readable: Result<()>) -> (Response, Processed) {
        let level = self.log_level(&request);
        let mut problem = readable.err();
        let is_unread = self.storage().receives(&request) || self.mailboxes().receives(&request);
        let (mut params, mut body) = read_params(&request, is_unread, &mut problem).await;
        if let Some(method) = overridden_method(&request, &body) {
            Arc::make_mut(&mut request).method = method;
        }
        let filters = &self.config().security.filter_parameters;
        log::log!(
            level,
            "Started {} \"{}\" for {} at {}",
            request.method,
            filtered_path(&request, filters),
            request.remote_ip.as_deref().unwrap_or("-"),
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S %z")
        );

        let mut of_path = Params::new();
        let (target, action) = match problem {
            Some(error) => (Target::default(), failing(error)),
            None => self.find_action(&request, &mut of_path),
        };
        if request.is_json()
            && let Some(name) = target.subject().filter(|name| !params.contains_key(name))
        {
            body.wrap(name);
        }
        params.merge(body);
        params.merge(of_path);
        let c = Context::for_target(self.clone(), request, params, target);
        for (key, value) in [("request_id", c.request_id()), ("method", c.method()), ("path", c.path())] {
            current::add_context(key, value.into());
        }
        if !c.action_name().is_empty() {
            current::add_context("controller", c.controller_name().into());
            current::add_context("action", c.action_name().into());
            log::log!(level, "Processing by {}#{} as {}", c.controller_name(), c.action_name(), c.format().extension().to_uppercase());
        }
        if !c.params().is_empty() {
            log::log!(level, "  Parameters: {}", c.params().filtered(filters));
        }

        let result = match self.begin(&c).await {
            Ok(()) => self.run_action(&c, action).await,
            Err(e) => Err(e),
        };
        let (response, failure) = self.conclude(&c, result).await;
        (response, Processed { c, failure })
    }

    /// Do what comes before every action.
    async fn begin(&self, c: &Context) -> Result<()> {
        self.check_migrations(c).await?;
        let session = self.load_session(c).await;
        self.choose_databases(c);
        // The migrations that are going to run may create the table for it.
        let is_migrating = c.path() == MIGRATE_PATH && self.config().env.is_development();
        if is_migrating { Ok(()) } else { session }
    }

    /// The action for a request, and the parameters in its path. If there is none, an action that
    /// fails takes its place, so that middleware sees such requests too.
    fn find_action(&self, request: &Request, params: &mut Params) -> (Target, Handler) {
        if let Some(action) = self.storage().find(request) {
            return action;
        }
        if let Some(preview) = crate::mailer::preview::find(self, request) {
            return preview;
        }
        if let Some(mail) = self.mailboxes().find(request) {
            return mail;
        }
        if request.path == MIGRATE_PATH && request.method == "POST" && self.config().env.is_development() {
            return (Target::default(), settle(handler(run_migrations)));
        }
        if let Some(found) = self.routes().recognize(request) {
            for (key, value) in found.params {
                params.insert(key, Value::String(value));
            }
            return (found.route.into(), found.route.handler.clone());
        }
        let allowed = self.routes().allowed_methods(request);
        let action = if allowed.is_empty() {
            failing(Error::RoutingError(request.method.clone(), request.path.clone()))
        } else if request.method == "OPTIONS" {
            handler(move |_| {
                let allowed = allowed.join(", ");
                async move { Ok(Response::no_content().with_header("allow", allowed)) }
            })
        } else {
            failing(Error::MethodNotAllowed(request.method.clone(), allowed))
        };
        (Target::default(), action)
    }

    /// In development there is a page about migrations that haven't run yet, instead of errors
    /// about missing tables.
    async fn check_migrations(&self, c: &Context) -> Result<()> {
        let is_known = self.0.migrated.load(Ordering::Relaxed) || self.0.migrations.values().all(Migrations::is_empty);
        if is_known || !self.config().env.is_development() || c.path() == MIGRATE_PATH {
            return Ok(());
        }
        let pending = self.pending_migrations().await?;
        if pending.is_empty() {
            self.0.migrated.store(true, Ordering::Relaxed);
            return Ok(());
        }
        Err(Error::PendingMigrations(pending))
    }

    /// Run the middleware around the action. A panic only ends this request.
    async fn run_action(&self, c: &Context, action: Handler) -> Result<Response> {
        let chain = self.0.middleware.iter().rev().fold(action, |next, middleware| {
            let middleware = middleware.clone();
            Arc::new(move |c| middleware(c, next.clone()))
        });
        catch_panic(async { chain(c.clone()).await }).await
    }

    /// What an action did to the session, cookies and headers only counts if it succeeded.
    async fn conclude(&self, c: &Context, result: Result<Response>) -> (Response, Option<Error>) {
        let result = match result {
            Err(Error::Halt(response)) => Ok(*response),
            result => result,
        };
        let result = match result {
            Ok(response) => self.deliver(c, response).await,
            failed => failed,
        };
        let error = match result {
            Ok(response) => return (response, None),
            Err(error) => error,
        };
        if error.status() >= 500 {
            self.report(&error, "controller");
        }
        c.discard_changes();
        if let Err(problem) = self.load_session(c).await {
            log::debug!("the page about the error has no session: {problem}");
        }
        let page = self.error_response(c, &error);
        let page = self.deliver(c, page).await.unwrap_or_else(|error| {
            fault(Some(self.clone()), "controller", "the error page could not be sent", &error);
            Response::text(status_text(500)).with_status(500)
        });
        (page, Some(error))
    }

    /// Add the session, cookies and headers of the context to a response.
    async fn deliver(&self, c: &Context, mut response: Response) -> Result<Response> {
        let security = &self.config().security;
        if let Some(location) = response.location()
            && response.local_redirect
            && host_of(location).is_some_and(|host| host != c.request().host_name())
        {
            return Err(Error::UnsafeRedirect(location.to_string()));
        }
        self.store_session(c, &mut response).await?;
        let (cookies, headers) = {
            let mut state = c.state();
            (std::mem::take(&mut state.cookies_out), std::mem::take(&mut state.headers_out))
        };
        response.cookies.extend(cookies);
        if security.force_ssl {
            response.cookies.iter_mut().for_each(|cookie| cookie.options.secure = true);
        }
        for (name, value) in headers {
            match name.as_str() {
                "vary" => value.split(',').for_each(|header| response.add_vary(header.trim())),
                // They describe the page that was meant to be shown.
                "etag" | "last-modified" if !response.is_success() && response.status != 304 => {}
                _ => response.set_header(&name, value),
            }
        }

        let name =
            if security.content_security_policy_report_only { "content-security-policy-report-only" } else { "content-security-policy" };
        // The page that the client has came with the right one.
        if let Some(policy) = &security.content_security_policy
            && response.status != 304
            && response.header(name).is_none()
        {
            let nonce = if policy.contains("{nonce}") { c.csp_nonce() } else { String::new() };
            response.set_header(name, policy.replace("{nonce}", &nonce));
        }
        Ok(response)
    }

    /// The headers that all responses have, and no body where there must be none.
    fn finish(&self, request: &Request, mut response: Response) -> Response {
        let security = &self.config().security;
        cors::allow(&self.config().cors, request, &mut response);
        let own = security.headers.iter().map(|(name, value)| (name.as_str(), value.as_str()));
        let is_own = |name: &str| security.headers.keys().any(|own| own.eq_ignore_ascii_case(name));
        for (name, value) in USUAL_HEADERS.into_iter().filter(|(name, _)| !is_own(name)).chain(own) {
            if response.header(name).is_none() {
                response.set_header(name, value);
            }
        }
        if security.enable_hsts && request.is_ssl() && response.header("strict-transport-security").is_none() {
            response.set_header("strict-transport-security", "max-age=63072000; includeSubDomains");
        }
        if let Some(id) = current::id() {
            response.set_header("x-request-id", &*id);
        }
        if !response.cookies.is_empty() && is_cached_by_others(&response) {
            log::warn!("Cookies are left out of {} because its response is public: other visitors would get them too", request.path);
            response.cookies.clear();
        }

        if response.content_type().is_none() && !response.body.is_empty() {
            response.set_header("content-type", "text/html; charset=utf-8");
        }
        revalidate(request, &mut response);
        if matches!(response.status, 100..200 | 204 | 304) {
            response.body = Body::empty();
            response.headers.retain(|(name, _)| !matches!(name.as_str(), "content-type" | "content-length" | "content-encoding"));
        } else if request.method == "HEAD" {
            // As for GET, but without the body.
            if let Some(size) = response.body.size() {
                response.set_header("content-length", size.to_string());
            }
            response.body = Body::empty();
        }
        response.headers.retain(|(_, value)| !value.is_empty());
        response
    }
}

fn is_cached_by_others(response: &Response) -> bool {
    response.header("cache-control").is_some_and(|value| value.split(',').any(|item| item.trim().eq_ignore_ascii_case("public")))
}

/// Tag the page with a hash of its content. If the client has this version already, it isn't sent
/// again (`Rack::ETag` and `Rack::ConditionalGet`).
fn revalidate(request: &Request, response: &mut Response) {
    let has = |response: &Response, name: &str| response.header(name).is_some_and(|value| !value.is_empty());
    let is_stored = !response.header("cache-control").is_some_and(|value| value.contains("no-store"));
    if matches!(response.status, 200 | 201)
        && is_stored
        && !has(response, "etag")
        && !has(response, "last-modified")
        && let Some(body) = response.body.as_bytes().filter(|body| !body.is_empty())
    {
        let etag = format!("W/\"{}\"", &sha256_hex(body)[..32]);
        response.set_header("etag", etag);
    }
    if response.header("cache-control").is_none() {
        let is_tagged = has(response, "etag") || has(response, "last-modified");
        response.set_header("cache-control", if is_tagged { "max-age=0, private, must-revalidate" } else { "no-cache" });
    }
    let modified = response.header("last-modified").and_then(parse_http_date);
    if request.is_get() && response.status == 200 && is_fresh(request, response.header("etag"), modified) {
        response.status = 304;
    }
}

/// What browsers show in their developer tools: `total;dur=12.3, sql;dur=1.2;desc="4 queries"`.
fn timing(elapsed: std::time::Duration) -> String {
    let done = current::statistics();
    let mut parts = vec![format!("total;dur={}", milliseconds(elapsed))];
    if done.queries > 0 {
        let queries = if done.queries == 1 { "query" } else { "queries" };
        parts.push(format!("sql;dur={};desc=\"{} {queries}\"", milliseconds(done.query_time), done.queries));
    }
    if !done.view_time.is_zero() {
        parts.push(format!("views;dur={}", milliseconds(done.view_time)));
    }
    parts.join(", ")
}

/// The parameters of the query string and of the body, as far as they can be read. Files and mails
/// have none.
async fn read_params(request: &Request, is_unread: bool, problem: &mut Option<Error>) -> (Params, Params) {
    let query = request.query_params().unwrap_or_else(|e| {
        problem.get_or_insert(e);
        Params::new()
    });
    if problem.is_some() || is_unread {
        return (query, Params::new());
    }
    match request.parse_body().await {
        Ok(body) => (query, body),
        Err(e) => {
            *problem = Some(e);
            (query, Params::new())
        }
    }
}

/// HTML forms can only send GET and POST, so the method that they mean is in a hidden field:
/// `<input type="hidden" name="_method" value="delete">`.
fn overridden_method(request: &Request, body: &Params) -> Option<String> {
    if request.method != "POST" {
        return None;
    }
    let field = if request.is_form() { body.get_str("_method") } else { None };
    let method = field.or_else(|| request.header("x-http-method-override").map(String::from))?.to_ascii_uppercase();
    ["PUT", "PATCH", "DELETE"].contains(&method.as_str()).then_some(method)
}

/// An action that only has an error to tell.
fn failing(error: Error) -> Handler {
    let error = Mutex::new(Some(error));
    handler(move |_| {
        let error = lock(&error).take();
        async move { Err(error.unwrap_or_else(|| Error::msg("a middleware has called the action twice"))) }
    })
}

/// The button on the page about pending migrations.
async fn run_migrations(c: Context) -> Result<Response> {
    let app = c.app();
    app.migrate().await?;
    for (name, _) in app.databases().all() {
        app.update_schema(name).await.iter().for_each(|line| log::info!("{line}"));
    }
    Ok(c.redirect_back("/"))
}

/// The path with its query string, but without the values of parameters like `token`.
pub(super) fn filtered_path(request: &Request, filters: &[String]) -> String {
    let is_secret = |name: &str| {
        let name = decode(name).to_lowercase();
        filters.iter().any(|filter| name.contains(&filter.to_lowercase()))
    };
    let hide = |pair| match str::split_once(pair, '=') {
        Some((name, _)) if is_secret(name) => Cow::Owned(format!("{name}=[FILTERED]")),
        _ => Cow::Borrowed(pair),
    };
    let query: Vec<_> = request.query.split('&').filter(|pair| !pair.is_empty()).map(hide).collect();
    if query.is_empty() { request.path.clone() } else { format!("{}?{}", request.path, query.join("&")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_stay_out_of_the_log() {
        let filters = ["passw".to_string(), "token".into()];
        let path = |uri: &str| filtered_path(&Request::new("GET", uri), &filters);
        assert_eq!(path("/a?page=2&user[Password]=x&reset%54oken=y&q"), "/a?page=2&user[Password]=[FILTERED]&reset%54oken=[FILTERED]&q");
        assert_eq!(path("/a"), "/a");
    }

    #[test]
    fn methods_of_forms() {
        let method = |request: Request, body: &str| overridden_method(&request, &Params::parse_query(body));
        let form = |method: &str| Request::new(method, "/").with_header("content-type", "application/x-www-form-urlencoded");
        assert_eq!(method(form("POST"), "_method=patch").as_deref(), Some("PATCH"));
        assert_eq!(method(form("POST"), "_method=get"), None);
        assert_eq!(method(form("GET"), "_method=delete"), None);
        assert_eq!(method(Request::new("POST", "/"), "_method=delete"), None, "not from a form");
        assert_eq!(method(Request::new("POST", "/").with_header("x-http-method-override", "PUT"), "").as_deref(), Some("PUT"));
    }

    #[test]
    fn revalidation() {
        let mut page = Response::html("<p>1</p>");
        revalidate(&Request::new("GET", "/"), &mut page);
        let etag = page.header("etag").unwrap().to_string();
        assert_eq!((page.status, page.header("cache-control")), (200, Some("max-age=0, private, must-revalidate")));
        let again = |method: &str| Request::new(method, "/").with_header("if-none-match", &etag);
        for (method, body, status) in
            [("GET", "<p>1</p>", 304), ("HEAD", "<p>1</p>", 304), ("GET", "<p>2</p>", 200), ("POST", "<p>1</p>", 200)]
        {
            let mut page = Response::html(body);
            revalidate(&again(method), &mut page);
            assert_eq!(page.status, status, "{method} {body}");
        }
        let mut secret = Response::html("x").with_header("cache-control", "no-store");
        revalidate(&Request::new("GET", "/"), &mut secret);
        assert_eq!(secret.header("etag"), None);
        let mut redirect = Response::redirect("/");
        revalidate(&Request::new("GET", "/"), &mut redirect);
        assert_eq!((redirect.header("etag"), redirect.header("cache-control")), (None, Some("no-cache")));
    }
}
