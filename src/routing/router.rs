//! Drawing routes: verbs, scopes, namespaces and names.

use super::pattern::{Pattern, unanchored};
use super::resources::ResourceInfo;
use super::table::{DirectUrl, MAIN_APP, Mount};
use super::{Condition, Handler, Route, RouteTable, handler};
use crate::app::Engine;
use crate::controller::{Context, Controller, Layout, modules_of_controllers, settle, wrap_action};
use crate::error::{Error, Result};
use crate::http::url::encode_segment;
use crate::http::{Format, Request, Response};
use crate::support::{parameterize_with, transliterate};
use std::any::TypeId;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;

/// What surrounds the action of a route.
#[derive(Clone)]
enum Layer {
    Controller(ControllerInfo),
    /// The border of an engine, by its number among the mounted ones.
    Engine(usize),
}

impl Layer {
    fn controller(&self) -> Option<&ControllerInfo> {
        match self {
            Layer::Controller(controller) => Some(controller),
            Layer::Engine(_) => None,
        }
    }

    fn around(&self, inner: Handler) -> Handler {
        match *self {
            Layer::Controller(ControllerInfo { wrap, .. }) => wrap(inner),
            Layer::Engine(mount) => Arc::new(move |mut c| {
                c.enter(mount);
                inner(c)
            }),
        }
    }
}

/// A controller whose filters surround routes.
#[derive(Clone)]
pub(super) struct ControllerInfo {
    id: TypeId,
    /// `blog::controllers::posts_controller::PostsController`
    path: &'static str,
    name: String,
    wrap: fn(Handler) -> Handler,
    skip_csrf: bool,
    layout: Layout,
}

impl ControllerInfo {
    pub fn of<C: Controller>() -> Self {
        ControllerInfo {
            id: TypeId::of::<C>(),
            path: std::any::type_name::<C>(),
            name: C::controller_name(),
            wrap: wrap_action::<C>,
            skip_csrf: C::skip_forgery_protection(),
            layout: C::layout(),
        }
    }
}

/// How routes are named when they aren't given a name.
#[derive(Clone)]
pub(super) enum Naming {
    /// `about` for `/about`.
    Path,
    /// `publish_post` for `publish` among the members of `posts`.
    Before(String),
    /// Not at all.
    Nothing,
}

/// Everything that surrounds the routes being drawn.
#[derive(Clone)]
pub(super) struct Frame {
    pub path: String,
    /// What names start with: `admin_`.
    pub prefix: String,
    pub naming: Naming,
    /// The outermost first.
    layers: Vec<Layer>,
    /// The engine that is being drawn, and which of the mounted ones it is.
    engine: Option<(String, usize)>,
    pub constraints: Vec<(String, String)>,
    pub defaults: Vec<(String, String)>,
    pub conditions: Vec<Condition>,
    pub skip_csrf: bool,
    pub resource: Option<ResourceInfo>,
    /// Path and prefix around the outermost resource.
    pub outside: Option<(String, String)>,
    /// Whether the members of nested resources are found there.
    pub shallow: bool,
}

impl Frame {
    /// The controllers around the routes, the outermost first.
    fn controllers(&self) -> impl DoubleEndedIterator<Item = &ControllerInfo> {
        self.layers.iter().filter_map(Layer::controller)
    }

    /// Filters run once, even if the same controller is given twice.
    pub fn add_controller(&mut self, mut controller: ControllerInfo) {
        if self.controllers().all(|known| known.id != controller.id) {
            controller.name = self.of_engine(controller.name);
            self.layers.push(Layer::Controller(controller));
        }
    }

    /// What a controller is called here: `shop/products` for `products` in the engine `shop`.
    fn of_engine(&self, controller: String) -> String {
        match &self.engine {
            Some((engine, _)) if !controller.strip_prefix(engine.as_str()).is_some_and(|rest| rest.starts_with('/')) => {
                format!("{engine}/{controller}")
            }
            _ => controller,
        }
    }

    /// The number of the engine that is being drawn.
    fn mount(&self) -> Option<usize> {
        self.engine.as_ref().map(|(_, mount)| *mount)
    }
}

/// Options for [`Router::scope_with`]: what the routes inside have in common.
///
/// ```
/// use noolara::prelude::*;
/// # async fn page(_c: Context) -> noolara::Result<Response> { Ok(Response::text("")) }
/// # let mut r = Router::new();
/// // `/about` and `/tr/about`
/// let locale = ScopeOptions::default().path("(/:locale)").constraint("locale", "en|tr");
/// r.scope_with(locale, |r| {
///     r.get("/about", page);
/// });
/// // `https://api.example.com/v1/status`, named `api_status`
/// let api = ScopeOptions::default().subdomain("api").path("/v1").name("api").default_param("format", "json");
/// r.scope_with(api, |r| {
///     r.get("/status", page);
/// });
/// # r.build().unwrap();
/// ```
#[derive(Clone, Default)]
pub struct ScopeOptions {
    path: String,
    name: Option<String>,
    constraints: Vec<(String, String)>,
    defaults: Vec<(String, String)>,
    conditions: Vec<Condition>,
    skip_csrf: bool,
}

impl ScopeOptions {
    /// Put this in front of the paths.
    pub fn path(mut self, path: &str) -> Self {
        self.path = path.to_string();
        self
    }

    /// `as: "admin"` – put `admin_` in front of the names.
    pub fn name(mut self, name: &str) -> Self {
        self.name = Some(name.to_string());
        self
    }

    /// `constraints: { id: /\d+/ }`, for the routes that have this segment.
    pub fn constraint(mut self, param: &str, pattern: &str) -> Self {
        self.constraints.push((param.to_string(), unanchored(pattern).to_string()));
        self
    }

    /// `defaults: { format: "json" }`
    pub fn default_param(mut self, key: &str, value: &str) -> Self {
        self.defaults.push((key.to_string(), value.to_string()));
        self
    }

    /// Only for requests to this host: `admin.example.com`.
    pub fn host(mut self, host: &str) -> Self {
        self.conditions.push(Condition::host(host));
        self
    }

    /// Only for requests to this subdomain: `api` for `api.example.com`.
    pub fn subdomain(mut self, subdomain: &str) -> Self {
        self.conditions.push(Condition::subdomain(subdomain));
        self
    }

    /// Only for requests that this accepts (`constraints: ->(request) { ... }`).
    pub fn when(mut self, check: impl Fn(&Request) -> bool + Send + Sync + 'static) -> Self {
        self.conditions.push(Condition::new(None, check));
        self
    }

    /// Disable CSRF verification (webhooks).
    pub fn skip_csrf(mut self) -> Self {
        self.skip_csrf = true;
        self
    }
}

/// A route that is still being drawn.
struct Draft {
    method: String,
    path: String,
    pattern: Pattern,
    /// Without the name of the engine that it's in.
    name: Option<String>,
    mount: Option<usize>,
    controller: String,
    action: String,
    handler: Handler,
    skip_csrf: bool,
    layout: Layout,
    constraints: Vec<(String, String)>,
    defaults: Vec<(String, String)>,
    conditions: Vec<Condition>,
}

/// The routes just added, for further options.
pub struct RouteRef<'a> {
    router: &'a mut Router,
    from: usize,
}

impl RouteRef<'_> {
    fn each(self, change: impl Fn(&mut Draft)) -> Self {
        self.router.routes[self.from..].iter_mut().for_each(change);
        self
    }

    /// `as: :name`: `admin_name` in a namespace, and `name_post` for the members of a resource.
    pub fn name(self, name: &str) -> Self {
        let name = match &self.router.frame().naming {
            Naming::Before(resource) => format!("{name}_{resource}"),
            _ => format!("{}{name}", self.router.frame().prefix),
        };
        if let Some(draft) = self.router.routes.get_mut(self.from)
            && let Some(automatic) = draft.name.replace(name.clone())
        {
            self.router.names.remove(&(draft.mount, automatic));
        }
        self.router.take_name(name);
        self
    }

    /// Label shown by `routes` (e.g. `"pages#about"`).
    pub fn to(self, target: &str) -> Self {
        let (controller, action) = target.split_once('#').unwrap_or((target, ""));
        let controller = self.router.frame().of_engine(controller.into());
        self.each(|draft| (draft.controller, draft.action) = (controller.clone(), action.into()))
    }

    /// `constraints: { id: /\d+/ }`: the whole segment must match.
    pub fn constraint(self, param: &str, pattern: &str) -> Self {
        self.each(|draft| draft.constraints.push((param.into(), unanchored(pattern).into())))
    }

    /// `defaults: { format: "json" }`
    pub fn default_param(self, key: &str, value: &str) -> Self {
        self.each(|draft| draft.defaults.push((key.into(), value.into())))
    }

    /// Only for requests to this host.
    pub fn host(self, host: &str) -> Self {
        self.condition(Condition::host(host))
    }

    /// Only for requests to this subdomain.
    pub fn subdomain(self, subdomain: &str) -> Self {
        self.condition(Condition::subdomain(subdomain))
    }

    /// Only for requests that this accepts (`constraints: ->(request) { ... }`).
    pub fn when(self, check: impl Fn(&Request) -> bool + Send + Sync + 'static) -> Self {
        self.condition(Condition::new(None, check))
    }

    fn condition(self, condition: Condition) -> Self {
        self.each(|draft| draft.conditions.push(condition.clone()))
    }

    /// Disable CSRF verification for this route (e.g. webhooks).
    pub fn skip_csrf(self) -> Self {
        self.each(|draft| draft.skip_csrf = true)
    }
}

/// An engine that was just [mounted](Router::mount), to say more about it.
pub struct Mounted<'r> {
    router: &'r mut Router,
    mount: usize,
}

impl Mounted<'_> {
    /// `as: "outlet"` – what its routes are found by from outside: `outlet.products_path()` in
    /// templates, and `c.path_for("outlet.products", &[])`. Without this it's the name of the engine.
    pub fn name(self, name: &str) {
        self.router.mounts[self.mount].name = name.to_string();
    }
}

/// The names of routes, each with the engine that it's in.
type Names = HashSet<(Option<usize>, String)>;

/// The route builder.
pub struct Router {
    routes: Vec<Draft>,
    frames: Vec<Frame>,
    names: Names,
    direct: HashMap<(Option<usize>, String), DirectUrl>,
    mounts: Vec<Mount>,
    /// Those that were mounted, for the application that has their other parts.
    engines: Vec<Engine>,
    pub(super) errors: Vec<String>,
}

impl Default for Router {
    fn default() -> Self {
        Self::new()
    }
}

/// Where a function is, a module or a type, and what it's called. Closures have no name, and
/// neither have functions that are made for a certain type.
fn split_name(function: &'static str) -> Option<(&'static str, &'static str)> {
    if function.contains("{{closure}}") {
        return None;
    }
    // The actions of a resource belong to its trait:
    // `<blog::controllers::PostsController as noolara::controller::Resource>::index`.
    if let Some((owner, action)) = function.strip_prefix('<').and_then(|function| function.rsplit_once(">::")) {
        return owner.split_once(" as ").map(|(owner, _)| (owner, action));
    }
    (!function.contains('<')).then(|| function.rsplit_once("::").unwrap_or(("-", function)))
}

pub(super) fn join_path(a: &str, b: &str) -> String {
    let (a, b) = (a.trim_end_matches('/'), b.trim_start_matches('/'));
    match b {
        "" if a.is_empty() => "/".into(),
        "" => a.to_string(),
        // An optional part brings its own slash: `(/:locale)`.
        _ if b.starts_with('(') => format!("{a}{b}"),
        _ => format!("{a}/{b}"),
    }
}

macro_rules! verbs {
    ($($(#[$doc:meta])* $name:ident => $method:literal,)*) => {$(
        $(#[$doc])*
        pub fn $name<F, Fut>(&mut self, path: &str, f: F) -> RouteRef<'_>
        where
            F: Fn(Context) -> Fut + Send + Sync + 'static,
            Fut: Future<Output = Result<Response>> + Send + 'static,
        {
            self.match_via(&[$method], path, f)
        }
    )*};
}

impl Router {
    pub fn new() -> Self {
        let root = Frame {
            path: String::new(),
            prefix: String::new(),
            naming: Naming::Path,
            layers: Vec::new(),
            engine: None,
            constraints: Vec::new(),
            defaults: Vec::new(),
            conditions: Vec::new(),
            skip_csrf: false,
            resource: None,
            outside: None,
            shallow: false,
        };
        Router {
            routes: Vec::new(),
            frames: vec![root],
            names: HashSet::new(),
            direct: HashMap::new(),
            mounts: Vec::new(),
            engines: Vec::new(),
            errors: Vec::new(),
        }
    }

    pub(super) fn frame(&self) -> &Frame {
        self.frames.last().expect("there is always a frame")
    }

    /// Draw routes in a frame that differs from the current one.
    pub(super) fn within(&mut self, change: impl FnOnce(&mut Frame), draw: impl FnOnce(&mut Router)) {
        let mut frame = self.frame().clone();
        change(&mut frame);
        self.frames.push(frame);
        draw(self);
        self.frames.pop();
    }

    fn automatic_name(&self, pattern: &Pattern) -> Option<String> {
        let words: Vec<String> = pattern.fixed_segments().map(|s| parameterize_with(&transliterate(s), "_")).collect();
        let name = words.join("_");
        let name = match &self.frame().naming {
            _ if name.is_empty() => return None,
            Naming::Before(resource) => format!("{name}_{resource}"),
            Naming::Path if pattern.is_fixed() => format!("{}{name}", self.frame().prefix),
            Naming::Path | Naming::Nothing => return None,
        };
        self.is_free(&name).then_some(name)
    }

    /// Whether nothing else in the same engine has this name.
    fn is_free(&self, name: &str) -> bool {
        !self.names.contains(&(self.frame().mount(), name.to_string()))
    }

    fn take_name(&mut self, name: String) {
        let mount = self.frame().mount();
        if !self.names.insert((mount, name.clone())) {
            self.errors.push(format!("two routes are named `{name}`"));
        }
    }

    /// `(controller, action)` for a function: `PagesController::about`, `pages::about` and
    /// `pages_controller::about` are `pages#about`. Closures have no name.
    fn label_of<H>(&mut self, path: &str, action: &str) -> (String, String) {
        let around = self.frame().controllers().last().map(|controller| controller.name.clone());
        let Some((owner, action)) = split_name(std::any::type_name::<H>()) else {
            return (around.unwrap_or_else(|| "-".into()), action.to_string());
        };
        let action = action.to_string();
        if let Some(own) = self.frame().controllers().find(|controller| controller.path == owner) {
            return (own.name.clone(), action);
        }
        let last = owner.rsplit("::").next().unwrap_or(owner);
        if last.ends_with("Controller") {
            self.errors.push(format!(
                "{}: {last}::{action} has to be inside of `r.controller::<{last}>(|r| {{ ... }})`, because the filters and the layout of {last} don't apply otherwise",
                join_path(&self.frame().path, path)
            ));
        }
        // A module with functions can be a controller too.
        let modules = modules_of_controllers(owner).filter(|modules| !modules.is_empty()).map(|modules| modules.join("/"));
        let module = modules.or(around).unwrap_or_else(|| last.to_string());
        (self.frame().of_engine(module.trim_end_matches("_controller").to_string()), action)
    }

    /// Add a route to the current frame. Without a name it gets one if possible. The label says
    /// which action it leads to; without a controller, it's one of the innermost.
    pub(super) fn add(&mut self, method: &str, path: &str, handler: Handler, label: (&str, &str), name: Option<String>) -> RouteRef<'_> {
        let from = self.routes.len();
        let full = join_path(&self.frame().path, path);
        let parsed = Pattern::parse(&full).and_then(|full| Ok((full, Pattern::parse(path)?)));
        let (pattern, own) = parsed.unwrap_or_else(|e| {
            self.errors.push(format!("{method} {full}: {e}"));
            Default::default()
        });
        let name = name.filter(|name| self.is_free(name)).or_else(|| self.automatic_name(&own));
        if let Some(name) = &name {
            self.take_name(name.clone());
        }

        let frame = self.frame();
        let known = pattern.params();
        let constraints = frame.constraints.iter().filter(|(param, _)| known.contains(&param.as_str())).cloned().collect();
        let draft = Draft {
            method: method.to_string(),
            path: full,
            name,
            mount: frame.mount(),
            controller: match (label.0, frame.controllers().last()) {
                ("", Some(controller)) => controller.name.clone(),
                (name, _) => name.to_string(),
            },
            action: label.1.to_string(),
            handler: frame.layers.iter().rev().fold(settle(handler), |inner, layer| layer.around(inner)),
            skip_csrf: frame.skip_csrf || frame.controllers().any(|c| c.skip_csrf),
            layout: frame.controllers().rev().map(|c| c.layout).find(|layout| *layout != Layout::Inherit).unwrap_or_default(),
            constraints,
            defaults: frame.defaults.clone(),
            conditions: frame.conditions.clone(),
            pattern,
        };
        self.routes.push(draft);
        RouteRef { router: self, from }
    }

    verbs! {
        get => "GET",
        post => "POST",
        put => "PUT",
        patch => "PATCH",
        delete => "DELETE",
        /// Respond to any HTTP method (`match via: :all`).
        any => "ANY",
    }

    /// `match "/search", via: [:get, :post]`
    pub fn match_via<F, Fut>(&mut self, methods: &[&str], path: &str, f: F) -> RouteRef<'_>
    where
        F: Fn(Context) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Response>> + Send + 'static,
    {
        let (controller, action) = self.label_of::<F>(path, &path.trim_matches('/').replace('/', "_"));
        let from = self.routes.len();
        let handler = handler(f);
        for method in methods {
            self.add(&method.to_ascii_uppercase(), path, handler.clone(), (&controller, &action), None);
        }
        RouteRef { router: self, from }
    }

    /// `root "pages#home"`
    ///
    /// ```
    /// # use noolara::prelude::*;
    /// # struct PagesController;
    /// # impl Controller for PagesController {}
    /// # impl PagesController {
    /// #     async fn home(_c: Context) -> Result<Response> { Ok(Response::text("")) }
    /// #     async fn about(_c: Context) -> Result<Response> { Ok(Response::text("")) }
    /// # }
    /// # let mut r = Router::new();
    /// r.controller::<PagesController>(|r| {
    ///     r.root(PagesController::home);
    ///     r.get("/about", PagesController::about);
    /// });
    /// # assert_eq!(r.build().unwrap().describe().matches("pages#").count(), 2);
    /// ```
    pub fn root<F, Fut>(&mut self, f: F) -> RouteRef<'_>
    where
        F: Fn(Context) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Response>> + Send + 'static,
    {
        let (controller, action) = self.label_of::<F>("/", "root");
        let name = format!("{}root", self.frame().prefix);
        self.add("GET", "/", handler(f), (&controller, &action), Some(name))
    }

    /// `get "/old/:id", to: redirect("/new/:id")` (301).
    pub fn redirect(&mut self, from: &str, to: &str) -> RouteRef<'_> {
        self.redirect_with_status(from, to, 301)
    }

    /// `get "/old", to: redirect("/new", status: 302)`
    pub fn redirect_with_status(&mut self, from: &str, to: &str, status: u16) -> RouteRef<'_> {
        let full = join_path(&self.frame().path, from);
        let mut params: Vec<String> = Pattern::parse(&full).unwrap_or_default().params().into_iter().map(String::from).collect();
        // `:post_id` before `:post`
        params.sort_by_key(|param| std::cmp::Reverse(param.len()));
        let target = to.to_string();
        let redirect = handler(move |c: Context| {
            let mut location = target.clone();
            for param in &params {
                let value = c.param(param).unwrap_or_default();
                // Without empty segments, or `/:path` could lead to `//another.site`.
                let segments: Vec<String> = value.split('/').filter(|s| !s.is_empty()).map(encode_segment).collect();
                for placeholder in [format!(":{param}"), format!("*{param}"), format!("%{{{param}}}")] {
                    location = location.replace(&placeholder, &segments.join("/"));
                }
            }
            async move { Ok(Response::redirect(location).with_status(status)) }
        });
        self.add("GET", from, redirect, ("redirect", to), None)
    }

    /// Rails 7.1's `/up` health check: 200 when the app boots (and the database answers).
    pub fn health_check(&mut self, path: &str) -> RouteRef<'_> {
        let check = handler(|c: Context| async move {
            if let Some(db) = c.app().database() {
                db.scalar::<i64>("SELECT 1", &[]).await?;
            }
            Ok(Response::html("<!DOCTYPE html><html><body style=\"background-color: green\"></body></html>"))
        });
        self.add("GET", path, check, ("noolara/health", "show"), Some("health_check".into()))
    }

    /// The files that make a site an app that can be installed and can show notifications
    /// (`rails/pwa#manifest`, `rails/pwa#service_worker`): `app/views/pwa/manifest.json` at
    /// `/manifest.json`, and `app/views/pwa/service-worker.js` at `/service-worker.js`.
    ///
    /// The layout has to mention the first with
    /// `<link rel="manifest" href="{{ pwa_manifest_path() }}">`, and a script of a page the second
    /// with `navigator.serviceWorker.register("/service-worker.js")`. Browsers ask for the manifest
    /// without cookies, so this doesn't belong into a controller that wants people to sign in.
    pub fn pwa(&mut self) {
        let mut add = |path: &str, action: &'static str, template: &'static str, format: Format, mime: &'static str| {
            let show = handler(move |c: Context| {
                let page = c.app().views().render_for(&c, std::slice::from_ref(&format), template, &(), None);
                async move { Ok(Response::html(page?.body).with_content_type(mime)) }
            });
            let name = format!("{}pwa_{action}", self.frame().prefix);
            self.add("GET", path, show, ("noolara/pwa", action), Some(name));
        };
        add("/manifest.json", "manifest", "pwa/manifest", Format::Json, "application/manifest+json");
        add("/service-worker.js", "service_worker", "pwa/service-worker", Format::Other("js".into()), "text/javascript; charset=utf-8");
    }

    /// A helper for a URL that has no route here (`direct :docs do ... end`).
    ///
    /// ```
    /// # let mut r = noolara::routing::Router::new();
    /// r.direct("docs", |args| format!("https://docs.example.com/{}", args.join("/")));
    /// assert_eq!(r.build().unwrap().path("docs", &["setup".into()]).unwrap(), "https://docs.example.com/setup");
    /// ```
    pub fn direct(&mut self, name: &str, url: impl Fn(&[String]) -> String + Send + Sync + 'static) {
        let name = format!("{}{name}", self.frame().prefix);
        self.take_name(name.clone());
        self.direct.insert((self.frame().mount(), name), Arc::new(url));
    }

    /// Group routes under a path and name prefix (`namespace :admin`).
    pub fn namespace(&mut self, name: &str, draw: impl FnOnce(&mut Router)) {
        self.scope_with(ScopeOptions::default().path(name).name(&name.replace(['-', '/'], "_")), draw);
    }

    /// Group routes under a path prefix only (`scope "/api"`).
    pub fn scope(&mut self, path: &str, draw: impl FnOnce(&mut Router)) {
        self.scope_with(ScopeOptions::default().path(path), draw);
    }

    /// Group routes that have more in common than a path, see [`ScopeOptions`].
    pub fn scope_with(&mut self, options: ScopeOptions, draw: impl FnOnce(&mut Router)) {
        let change = |frame: &mut Frame| {
            frame.path = join_path(&frame.path, &options.path);
            if let Some(name) = &options.name {
                frame.prefix.push_str(&format!("{name}_"));
            }
            frame.constraints.extend(options.constraints);
            frame.defaults.extend(options.defaults);
            frame.conditions.extend(options.conditions);
            frame.skip_csrf |= options.skip_csrf;
        };
        self.within(change, draw);
    }

    /// Surround the routes inside with the filters, layout and `rescue_from` of a controller, as
    /// if their controllers inherited from it. Plain functions become its actions.
    ///
    /// ```
    /// use noolara::prelude::*;
    ///
    /// struct AdminController;
    /// impl Controller for AdminController {
    ///     async fn before_action(c: &mut Context) -> noolara::Result<()> {
    ///         if c.session_get::<bool>("admin").is_none() { return Err(Error::Forbidden) }
    ///         Ok(())
    ///     }
    /// }
    /// # struct PostsController;
    /// # impl Controller for PostsController {}
    /// # impl Resource for PostsController {}
    /// # async fn dashboard(_c: Context) -> noolara::Result<Response> { Ok(Response::text("")) }
    /// # let mut r = Router::new();
    /// r.controller::<AdminController>(|r| {
    ///     r.get("/dashboard", dashboard);
    ///     r.resources::<PostsController>("posts");
    /// });
    /// ```
    pub fn controller<C: Controller>(&mut self, draw: impl FnOnce(&mut Router)) {
        self.within(|frame| frame.add_controller(ControllerInfo::of::<C>()), draw);
    }

    /// Append routes from another function, e.g. those of a library.
    pub fn draw(&mut self, draw: impl FnOnce(&mut Router)) {
        draw(self);
    }

    /// Put an [engine](crate::app::engine) here: a part of the application that comes from somewhere
    /// else (`mount Shop::Engine => "/shop"`).
    ///
    /// ```
    /// # use noolara::prelude::*;
    /// # mod shop { pub fn engine() -> noolara::app::Engine { noolara::app::Engine::new("shop") } }
    /// # mod dashboard { pub fn engine() -> noolara::app::Engine { noolara::app::Engine::new("dashboard") } }
    /// # struct AdminController;
    /// # impl Controller for AdminController {}
    /// # let mut r = Router::new();
    /// r.mount("/shop", shop::engine());
    /// // Only for those who get past the filters of this controller.
    /// r.controller::<AdminController>(|r| {
    ///     r.mount("/jobs", dashboard::engine());
    /// });
    /// # r.build().unwrap();
    /// ```
    ///
    /// Everything that is around it applies to its routes too: paths, conditions and controllers.
    pub fn mount(&mut self, path: &str, mut engine: Engine) -> Mounted<'_> {
        let mount = self.mounts.len();
        let (name, path) = (engine.name().to_string(), join_path(&self.frame().path, path));
        let params = Pattern::parse(&path).unwrap_or_default().params().into_iter().map(String::from).collect();
        self.mounts.push(Mount { name: name.clone(), engine: name.clone(), params });
        let change = |frame: &mut Frame| {
            frame.path = path;
            frame.prefix.clear();
            frame.naming = Naming::Path;
            frame.layers.push(Layer::Engine(mount));
            frame.engine = Some((name, mount));
            (frame.resource, frame.outside, frame.shallow) = (None, None, false);
        };
        let draw = engine.take_routes();
        self.within(change, |r| draw.into_iter().for_each(|draw| draw(r)));
        self.engines.push(engine);
        Mounted { router: self, mount }
    }

    /// The engines that were mounted since this was called the last time.
    pub(crate) fn take_engines(&mut self) -> Vec<Engine> {
        std::mem::take(&mut self.engines)
    }

    /// Finish drawing. All mistakes are reported at once.
    pub fn build(mut self) -> Result<RouteTable> {
        self.check_mounts();
        // `shop.products` for `products` in the engine that is mounted as `shop`.
        let whole = |mount: Option<usize>, name: String| match mount {
            Some(mount) => format!("{}.{name}", self.mounts[mount].name),
            None => name,
        };
        let mut routes = Vec::with_capacity(self.routes.len());
        for draft in self.routes {
            let matcher = match draft.pattern.matcher(&draft.constraints) {
                Ok(matcher) => matcher,
                Err(e) => {
                    self.errors.push(format!("{} {}: {e}", draft.method, draft.path));
                    continue;
                }
            };
            routes.push(Route {
                method: draft.method,
                path: draft.path,
                name: draft.name.map(|name| whole(draft.mount, name)),
                controller: draft.controller,
                action: draft.action,
                handler: draft.handler,
                skip_csrf: draft.skip_csrf,
                layout: draft.layout,
                pattern: draft.pattern,
                matcher,
                constraints: draft.constraints,
                defaults: draft.defaults,
                conditions: draft.conditions,
            });
        }
        if !self.errors.is_empty() {
            return Err(Error::Config(format!("the routes have mistakes:\n  {}", self.errors.join("\n  "))));
        }
        let direct = self.direct.into_iter().map(|((mount, name), url)| (whole(mount, name), url)).collect();
        Ok(RouteTable::new(routes, direct, self.mounts))
    }

    /// The names of engines are variables in templates, and each needs one of its own.
    fn check_mounts(&mut self) {
        for (at, mount) in self.mounts.iter().enumerate() {
            let Mount { name, engine, .. } = mount;
            if !is_engine_name(name) {
                self.errors.push(format!("the engine {engine} can't be mounted as `{name}`: its name has to be like `help_desk`"));
            } else if self.mounts[..at].iter().any(|other| other.name == *name) {
                let example = format!("r.mount(\"/...\", ...).name(\"other_{name}\")");
                self.errors.push(format!("two engines are mounted as `{name}`; give one of them another name: {example}"));
            }
        }
    }
}

/// Whether an engine can have this name: it's a variable in templates, and a directory among them.
pub(crate) fn is_engine_name(name: &str) -> bool {
    let is_plain = name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    is_plain && name.starts_with(|c: char| c.is_ascii_lowercase()) && ![MAIN_APP, "layouts", "application"].contains(&name)
}
