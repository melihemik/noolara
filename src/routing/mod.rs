//! The routing DSL (`config/routes.rb`): `root`, verbs, `resources`, `resource`,
//! `namespace`, `scope`, `member`/`collection`, redirects, named routes and path helpers.
//!
//! ```no_run
//! use noolara::prelude::*;
//!
//! struct PostsController;
//! impl Controller for PostsController {}
//! impl Resource for PostsController {
//!     async fn index(c: Context) -> noolara::Result<Response> { c.render("posts/index", ()) }
//! }
//! struct CommentsController;
//! impl Controller for CommentsController {}
//! impl Resource for CommentsController {}
//!
//! async fn about(_c: Context) -> noolara::Result<Response> { Ok(Response::text("about")) }
//! async fn publish(_c: Context) -> noolara::Result<Response> { Ok(Response::redirect("/posts")) }
//!
//! fn routes(r: &mut Router) {
//!     r.root(about);
//!     r.get("/about", about).name("about");
//!     r.resources_with::<PostsController>("posts", ResourceOptions::default(), |r| {
//!         r.resources::<CommentsController>("comments");
//!         r.member(|m| { m.post("publish", publish); });
//!     });
//!     r.namespace("admin", |r| { r.resources::<PostsController>("posts"); });
//! }
//! ```

use crate::controller::{Context, Controller, Resource};
use crate::error::{Error, Result};
use crate::http::Response;
use crate::support::{pluralize, singularize};
use regex::Regex;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// A boxed, `Send` future.
pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// A request handler.
pub type Handler = Arc<dyn Fn(Context) -> BoxFuture<Result<Response>> + Send + Sync>;

/// Turn an `async fn(Context) -> Result<Response>` into a [`Handler`].
pub fn handler<F, Fut>(f: F) -> Handler
where
    F: Fn(Context) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Response>> + Send + 'static,
{
    Arc::new(move |c| Box::pin(f(c)))
}

#[derive(Debug, Clone, PartialEq)]
enum Segment {
    Static(String),
    Param(String),
    Glob(String),
}

fn parse_pattern(pattern: &str) -> Vec<Segment> {
    pattern
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| {
            if let Some(p) = s.strip_prefix(':') {
                Segment::Param(p.to_string())
            } else if let Some(g) = s.strip_prefix('*') {
                Segment::Glob(if g.is_empty() { "path".into() } else { g.to_string() })
            } else {
                Segment::Static(s.to_string())
            }
        })
        .collect()
}

/// A single route.
#[derive(Clone)]
pub struct Route {
    pub method: String,
    pub pattern: String,
    segments: Vec<Segment>,
    pub name: Option<String>,
    pub controller: String,
    pub action: String,
    pub handler: Handler,
    pub skip_csrf: bool,
    pub layout: Option<String>,
    constraints: Vec<(String, Regex)>,
    defaults: Vec<(String, String)>,
}

impl std::fmt::Debug for Route {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {} => {}#{}", self.method, self.pattern, self.controller, self.action)
    }
}

impl Route {
    fn matches(&self, method: &str, parts: &[&str]) -> Option<Vec<(String, String)>> {
        if self.method != method && !(method == "HEAD" && self.method == "GET") && self.method != "ANY" {
            return None;
        }
        let mut params = Vec::new();
        let mut i = 0;
        for seg in &self.segments {
            match seg {
                Segment::Static(s) => {
                    if parts.get(i) != Some(&s.as_str()) {
                        return None;
                    }
                    i += 1;
                }
                Segment::Param(p) => {
                    let v = parts.get(i)?;
                    // Like Rails, dynamic segments stop at dots (`/posts/1.json`) unless
                    // the parameter has an explicit constraint.
                    if v.is_empty() || (v.contains('.') && !self.constraints.iter().any(|(n, _)| n == p)) {
                        return None;
                    }
                    params.push((p.clone(), decode(v)));
                    i += 1;
                }
                Segment::Glob(p) => {
                    let rest = parts[i.min(parts.len())..].iter().map(|s| decode(s)).collect::<Vec<_>>().join("/");
                    params.push((p.clone(), rest));
                    i = parts.len();
                }
            }
        }
        if i != parts.len() {
            return None;
        }
        for (name, re) in &self.constraints {
            let v = params.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str()).unwrap_or("");
            if !re.is_match(v) {
                return None;
            }
        }
        for (k, v) in &self.defaults {
            if !params.iter().any(|(pk, _)| pk == k) {
                params.push((k.clone(), v.clone()));
            }
        }
        Some(params)
    }

    /// Fill the pattern's dynamic segments with `args` (in order).
    pub fn build_path(&self, args: &[String]) -> Result<String> {
        let mut it = args.iter();
        let mut out = String::new();
        for seg in &self.segments {
            out.push('/');
            match seg {
                Segment::Static(s) => out.push_str(s),
                Segment::Param(p) | Segment::Glob(p) => {
                    let v = it
                        .next()
                        .ok_or_else(|| Error::msg(format!("missing :{p} for route {}", self.name.as_deref().unwrap_or(&self.pattern))))?;
                    out.push_str(&encode(v));
                }
            }
        }
        if out.is_empty() {
            out.push('/');
        }
        Ok(out)
    }

    /// Names of the dynamic segments.
    pub fn param_names(&self) -> Vec<String> {
        self.segments
            .iter()
            .filter_map(|s| match s {
                Segment::Param(p) | Segment::Glob(p) => Some(p.clone()),
                _ => None,
            })
            .collect()
    }
}

fn decode(s: &str) -> String {
    percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned()
}

fn encode(s: &str) -> String {
    use percent_encoding::{AsciiSet, CONTROLS, utf8_percent_encode};
    const SEG: &AsciiSet =
        &CONTROLS.add(b' ').add(b'"').add(b'#').add(b'<').add(b'>').add(b'?').add(b'`').add(b'{').add(b'}').add(b'/').add(b'%');
    utf8_percent_encode(s, SEG).to_string()
}

/// The compiled route table, shared by the app, views and helpers.
#[derive(Clone, Default)]
pub struct RouteTable {
    routes: Vec<Route>,
    by_name: HashMap<String, usize>,
}

/// A matched route.
pub struct RouteMatch<'a> {
    pub route: &'a Route,
    pub params: Vec<(String, String)>,
    pub format: Option<String>,
}

impl RouteTable {
    fn new(routes: Vec<Route>) -> Self {
        let mut by_name = HashMap::new();
        for (i, r) in routes.iter().enumerate() {
            if let Some(n) = &r.name {
                by_name.entry(n.clone()).or_insert(i);
            }
        }
        RouteTable { routes, by_name }
    }

    pub fn routes(&self) -> &[Route] {
        &self.routes
    }

    pub fn get(&self, name: &str) -> Option<&Route> {
        self.by_name.get(name).map(|i| &self.routes[*i])
    }

    pub fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = self.by_name.keys().cloned().collect();
        v.sort();
        v
    }

    /// Find the route for a method and path. A trailing `.json`-style extension is
    /// treated as the `format` parameter when the full path doesn't match.
    pub fn recognize(&self, method: &str, path: &str) -> Option<RouteMatch<'_>> {
        let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        for r in &self.routes {
            if let Some(params) = r.matches(method, &parts) {
                return Some(RouteMatch { route: r, params, format: None });
            }
        }
        let last = parts.last()?;
        let (stem, ext) = last.rsplit_once('.')?;
        if stem.is_empty() || ext.is_empty() || ext.len() > 12 {
            return None;
        }
        let mut stripped = parts.clone();
        *stripped.last_mut()? = stem;
        for r in &self.routes {
            if let Some(params) = r.matches(method, &stripped) {
                return Some(RouteMatch { route: r, params, format: Some(ext.to_string()) });
            }
        }
        None
    }

    /// Methods allowed for a path (for 405 responses / OPTIONS).
    pub fn allowed_methods(&self, path: &str) -> Vec<String> {
        let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        let mut out: Vec<String> = Vec::new();
        for r in &self.routes {
            if r.matches(&r.method, &parts).is_some() && !out.contains(&r.method) {
                out.push(r.method.clone());
            }
        }
        out
    }

    /// `post_path(1)` -> `/posts/1`. Extra query parameters can be appended with [`with_query`].
    pub fn path(&self, name: &str, args: &[String]) -> Result<String> {
        let route = self.get(name).ok_or_else(|| Error::msg(format!("undefined route helper `{name}_path`")))?;
        let needed = route.param_names().len();
        let path = route.build_path(&args[..needed.min(args.len())])?;
        if args.len() > needed {
            // Remaining argument is treated as the format: post_path(1, "json") -> /posts/1.json
            return Ok(format!("{path}.{}", args[needed]));
        }
        Ok(path)
    }

    /// A human-readable table like `rails routes`.
    pub fn describe(&self) -> String {
        let rows: Vec<(String, String, String, String)> = self
            .routes
            .iter()
            .map(|r| (r.name.clone().unwrap_or_default(), r.method.clone(), r.pattern.clone(), format!("{}#{}", r.controller, r.action)))
            .collect();
        let w0 = rows.iter().map(|r| r.0.len()).max().unwrap_or(0).max(6);
        let w1 = rows.iter().map(|r| r.1.len()).max().unwrap_or(0).max(4);
        let w2 = rows.iter().map(|r| r.2.len()).max().unwrap_or(0).max(11);
        let mut out = format!("{:>w0$} {:<w1$} {:<w2$} {}\n", "Prefix", "Verb", "URI Pattern", "Controller#Action");
        let mut last_name = String::new();
        for (name, verb, pattern, target) in rows {
            let shown = if name == last_name { String::new() } else { name.clone() };
            if !name.is_empty() {
                last_name = name;
            }
            out.push_str(&format!("{shown:>w0$} {verb:<w1$} {pattern:<w2$} {target}\n"));
        }
        out
    }
}

/// Append query parameters to a path.
pub fn with_query(path: &str, query: &[(&str, &str)]) -> String {
    if query.is_empty() {
        return path.to_string();
    }
    let qs: String = form_urlencoded::Serializer::new(String::new()).extend_pairs(query.iter()).finish();
    format!("{path}{}{qs}", if path.contains('?') { "&" } else { "?" })
}

type Wrapper = Arc<dyn Fn(Handler, &str) -> Handler + Send + Sync>;

#[derive(Clone)]
struct ControllerInfo {
    name: String,
    wrap: Wrapper,
    skip_csrf: bool,
    layout: Option<String>,
}

#[derive(Clone)]
struct ResourceInfo {
    singular: String,
    plural: String,
    member_path: String,
    collection_path: String,
    outer_name_prefix: String,
    controller: Option<ControllerInfo>,
}

#[derive(Clone)]
enum Naming {
    Prefix(String),
    Member(String),
    Collection(String),
}

#[derive(Clone)]
struct Frame {
    path: String,
    absolute: bool,
    naming: Naming,
    controller: Option<ControllerInfo>,
    resource: Option<ResourceInfo>,
}

/// Options for `resources` / `resource`.
#[derive(Debug, Clone, Default)]
pub struct ResourceOptions {
    only: Option<Vec<String>>,
    except: Vec<String>,
    path: Option<String>,
    param: Option<String>,
}

impl ResourceOptions {
    /// `only: [:index, :show]`
    pub fn only(mut self, actions: &[&str]) -> Self {
        self.only = Some(actions.iter().map(|s| s.to_string()).collect());
        self
    }
    /// `except: [:destroy]`
    pub fn except(mut self, actions: &[&str]) -> Self {
        self.except = actions.iter().map(|s| s.to_string()).collect();
        self
    }
    /// `path: "articles"` – URL segment differs from the resource name.
    pub fn path(mut self, path: &str) -> Self {
        self.path = Some(path.to_string());
        self
    }
    /// `param: :slug` – name of the identifier segment (default `id`).
    pub fn param(mut self, param: &str) -> Self {
        self.param = Some(param.to_string());
        self
    }

    fn includes(&self, action: &str) -> bool {
        self.only.as_ref().map(|o| o.iter().any(|a| a == action)).unwrap_or(true) && !self.except.iter().any(|a| a == action)
    }
}

/// Handle to the route just added, for chaining options.
pub struct RouteRef<'a> {
    route: &'a mut Route,
    prefix: String,
    used_names: &'a mut HashMap<String, ()>,
}

impl RouteRef<'_> {
    /// `as: :name` (the current namespace prefix is prepended).
    pub fn name(self, name: &str) -> Self {
        let full = format!("{}{name}", self.prefix);
        self.used_names.insert(full.clone(), ());
        self.route.name = Some(full);
        self
    }

    /// Label shown by `routes` (e.g. `"pages#about"`).
    pub fn to(self, target: &str) -> Self {
        if let Some((c, a)) = target.split_once('#') {
            self.route.controller = c.to_string();
            self.route.action = a.to_string();
        }
        self
    }

    /// `constraints: { id: /\d+/ }`
    pub fn constraint(self, param: &str, pattern: &str) -> Self {
        let re = Regex::new(&format!("^(?:{pattern})$")).expect("valid route constraint regex");
        self.route.constraints.push((param.to_string(), re));
        self
    }

    /// `defaults: { format: "json" }`
    pub fn default_param(self, key: &str, value: &str) -> Self {
        self.route.defaults.push((key.to_string(), value.to_string()));
        self
    }

    /// Disable CSRF verification for this route (e.g. webhooks).
    pub fn skip_csrf(self) -> Self {
        self.route.skip_csrf = true;
        self
    }
}

/// The route builder.
pub struct Router {
    routes: Vec<Route>,
    frames: Vec<Frame>,
    used_names: HashMap<String, ()>,
}

impl Default for Router {
    fn default() -> Self {
        Self::new()
    }
}

fn join_path(a: &str, b: &str) -> String {
    let a = a.trim_end_matches('/');
    let b = b.trim_start_matches('/');
    if b.is_empty() { if a.is_empty() { "/".into() } else { a.to_string() } } else { format!("{a}/{b}") }
}

fn label_from_type_name<H>() -> (String, String) {
    let full = std::any::type_name::<H>();
    if full.contains("{{closure}}") || full.contains('<') {
        return ("-".into(), "closure".into());
    }
    let parts: Vec<&str> = full.split("::").collect();
    let action = parts.last().copied().unwrap_or("-").to_string();
    let controller = if parts.len() >= 2 { parts[parts.len() - 2].trim_end_matches("_controller").to_string() } else { "-".into() };
    (controller, action)
}

impl Router {
    pub fn new() -> Self {
        Router {
            routes: Vec::new(),
            frames: vec![Frame {
                path: String::new(),
                absolute: true,
                naming: Naming::Prefix(String::new()),
                controller: None,
                resource: None,
            }],
            used_names: HashMap::new(),
        }
    }

    fn current_path(&self) -> String {
        let mut path = String::new();
        for f in &self.frames {
            path = if f.absolute { f.path.clone() } else { join_path(&path, &f.path) };
        }
        path
    }

    fn current_prefix(&self) -> String {
        match &self.frames.last().expect("root frame").naming {
            Naming::Prefix(p) => p.clone(),
            _ => self
                .frames
                .iter()
                .rev()
                .find_map(|f| match &f.naming {
                    Naming::Prefix(p) => Some(p.clone()),
                    _ => None,
                })
                .unwrap_or_default(),
        }
    }

    fn current_controller(&self) -> Option<ControllerInfo> {
        self.frames.iter().rev().find_map(|f| f.controller.clone())
    }

    fn auto_name(&self, path: &str) -> Option<String> {
        let segs = parse_pattern(path);
        let statics: Vec<&str> = segs
            .iter()
            .filter_map(|s| match s {
                Segment::Static(s) => Some(s.as_str()),
                _ => None,
            })
            .collect();
        match &self.frames.last()?.naming {
            Naming::Member(base) | Naming::Collection(base) => {
                let action = statics.join("_");
                if action.is_empty() { None } else { Some(format!("{action}_{base}")) }
            }
            Naming::Prefix(prefix) => {
                if statics.len() != segs.len() || statics.is_empty() {
                    return None;
                }
                let base = statics.iter().map(|s| s.replace(['-', '.'], "_")).collect::<Vec<_>>().join("_");
                Some(format!("{prefix}{base}"))
            }
        }
    }

    fn add(&mut self, method: &str, path: &str, h: Handler, controller: String, action: String, name: Option<String>) -> RouteRef<'_> {
        let full = join_path(&self.current_path(), path);
        let ctrl = self.current_controller();
        let (handler, controller, skip_csrf, layout) = match &ctrl {
            Some(info) => ((info.wrap)(h, &action), info.name.clone(), info.skip_csrf, info.layout.clone()),
            None => (h, controller, false, None),
        };
        let name = name.or_else(|| self.auto_name(path)).filter(|n| !self.used_names.contains_key(n));
        if let Some(n) = &name {
            self.used_names.insert(n.clone(), ());
        }
        self.routes.push(Route {
            method: method.to_string(),
            segments: parse_pattern(&full),
            pattern: full,
            name,
            controller,
            action,
            handler,
            skip_csrf,
            layout,
            constraints: Vec::new(),
            defaults: Vec::new(),
        });
        let prefix = self.current_prefix();
        RouteRef { route: self.routes.last_mut().expect("just pushed"), prefix, used_names: &mut self.used_names }
    }

    fn verb<F, Fut>(&mut self, method: &str, path: &str, f: F) -> RouteRef<'_>
    where
        F: Fn(Context) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Response>> + Send + 'static,
    {
        let (controller, mut action) = label_from_type_name::<F>();
        if action == "closure" {
            action = path.trim_matches('/').replace('/', "_");
        }
        self.add(method, path, handler(f), controller, action, None)
    }

    pub fn get<F, Fut>(&mut self, path: &str, f: F) -> RouteRef<'_>
    where
        F: Fn(Context) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Response>> + Send + 'static,
    {
        self.verb("GET", path, f)
    }

    pub fn post<F, Fut>(&mut self, path: &str, f: F) -> RouteRef<'_>
    where
        F: Fn(Context) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Response>> + Send + 'static,
    {
        self.verb("POST", path, f)
    }

    pub fn put<F, Fut>(&mut self, path: &str, f: F) -> RouteRef<'_>
    where
        F: Fn(Context) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Response>> + Send + 'static,
    {
        self.verb("PUT", path, f)
    }

    pub fn patch<F, Fut>(&mut self, path: &str, f: F) -> RouteRef<'_>
    where
        F: Fn(Context) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Response>> + Send + 'static,
    {
        self.verb("PATCH", path, f)
    }

    pub fn delete<F, Fut>(&mut self, path: &str, f: F) -> RouteRef<'_>
    where
        F: Fn(Context) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Response>> + Send + 'static,
    {
        self.verb("DELETE", path, f)
    }

    /// Respond to any HTTP method (`match via: :all`).
    pub fn any<F, Fut>(&mut self, path: &str, f: F) -> RouteRef<'_>
    where
        F: Fn(Context) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Response>> + Send + 'static,
    {
        self.verb("ANY", path, f)
    }

    /// `root "pages#home"`
    pub fn root<F, Fut>(&mut self, f: F) -> RouteRef<'_>
    where
        F: Fn(Context) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Response>> + Send + 'static,
    {
        let (controller, action) = label_from_type_name::<F>();
        let name = format!("{}root", self.current_prefix());
        self.add("GET", "/", handler(f), controller, action, Some(name))
    }

    /// `get "/old", to: redirect("/new")` (301).
    pub fn redirect(&mut self, from: &str, to: &str) -> RouteRef<'_> {
        let target = to.to_string();
        let h = handler(move |c: Context| {
            let mut t = target.clone();
            for (k, v) in c.params().iter() {
                if let Some(s) = crate::http::params::value_to_string(v) {
                    t = t.replace(&format!(":{k}"), &s);
                }
            }
            async move { Ok(Response::redirect(t).with_status(301)) }
        });
        self.add("GET", from, h, "redirect".into(), to.to_string(), None)
    }

    /// Rails 7.1's `/up` health check: 200 when the app boots (and the database answers).
    pub fn health_check(&mut self, path: &str) -> RouteRef<'_> {
        let h = handler(|c: Context| async move {
            if let Some(db) = c.app().db() {
                db.scalar::<i64>("SELECT 1", &[]).await?;
            }
            Ok(Response::html("<!DOCTYPE html><html><body style=\"background-color: green\"></body></html>"))
        });
        self.add("GET", path, h, "noolara/health".into(), "show".into(), Some("health_check".into()))
    }

    /// Group routes under a path and name prefix (`namespace :admin`).
    pub fn namespace(&mut self, name: &str, f: impl FnOnce(&mut Router)) {
        let prefix = format!("{}{name}_", self.current_prefix());
        self.frames.push(Frame {
            path: format!("/{name}"),
            absolute: false,
            naming: Naming::Prefix(prefix),
            controller: None,
            resource: None,
        });
        f(self);
        self.frames.pop();
    }

    /// Group routes under a path prefix only (`scope "/api"`).
    pub fn scope(&mut self, path: &str, f: impl FnOnce(&mut Router)) {
        let prefix = self.current_prefix();
        self.frames.push(Frame {
            path: path.to_string(),
            absolute: false,
            naming: Naming::Prefix(prefix),
            controller: None,
            resource: None,
        });
        f(self);
        self.frames.pop();
    }

    /// Route plain handlers through controller `C`'s filters, layout and rescue handler.
    pub fn controller<C: Controller>(&mut self, f: impl FnOnce(&mut Router)) {
        let prefix = self.current_prefix();
        self.frames.push(Frame {
            path: String::new(),
            absolute: false,
            naming: Naming::Prefix(prefix),
            controller: Some(controller_info::<C>()),
            resource: None,
        });
        f(self);
        self.frames.pop();
    }

    /// The seven RESTful routes for a resource.
    pub fn resources<C: Resource>(&mut self, name: &str) {
        self.resources_with::<C>(name, ResourceOptions::default(), |_| {});
    }

    /// `resources` with options and nested routes.
    pub fn resources_with<C: Resource>(&mut self, name: &str, opts: ResourceOptions, nested: impl FnOnce(&mut Router)) {
        let plural = name.to_string();
        let singular = singularize(name);
        let seg = opts.path.clone().unwrap_or_else(|| plural.clone());
        let param = opts.param.clone().unwrap_or_else(|| "id".into());
        let prefix = self.current_prefix();
        let base = self.current_path();
        let collection_path = join_path(&base, &seg);
        let member_path = join_path(&collection_path, &format!(":{param}"));

        self.frames.push(Frame {
            path: String::new(),
            absolute: false,
            naming: Naming::Prefix(prefix.clone()),
            controller: Some(controller_info::<C>()),
            resource: None,
        });
        let coll = format!("/{seg}");
        let member = format!("/{seg}/:{param}");
        let plural_name = format!("{prefix}{plural}");
        let singular_name = format!("{prefix}{singular}");
        if opts.includes("index") {
            self.add("GET", &coll, handler(C::index), String::new(), "index".into(), Some(plural_name.clone()));
        }
        if opts.includes("create") {
            let n = (!opts.includes("index")).then(|| plural_name.clone());
            self.add("POST", &coll, handler(C::create), String::new(), "create".into(), n);
        }
        if opts.includes("new") {
            self.add("GET", &format!("{coll}/new"), handler(C::new), String::new(), "new".into(), Some(format!("new_{singular_name}")));
        }
        if opts.includes("edit") {
            self.add(
                "GET",
                &format!("{member}/edit"),
                handler(C::edit),
                String::new(),
                "edit".into(),
                Some(format!("edit_{singular_name}")),
            );
        }
        if opts.includes("show") {
            self.add("GET", &member, handler(C::show), String::new(), "show".into(), Some(singular_name.clone()));
        }
        let member_named = opts.includes("show");
        if opts.includes("update") {
            let n = (!member_named).then(|| singular_name.clone());
            self.add("PATCH", &member, handler(C::update), String::new(), "update".into(), n);
            self.add("PUT", &member, handler(C::update), String::new(), "update".into(), None);
        }
        if opts.includes("destroy") {
            let n = (!member_named && !opts.includes("update")).then(|| singular_name.clone());
            self.add("DELETE", &member, handler(C::destroy), String::new(), "destroy".into(), n);
        }
        self.frames.pop();

        // Nested scope: /posts/:post_id/... named post_...
        self.frames.push(Frame {
            path: format!("/{seg}/:{singular}_id"),
            absolute: false,
            naming: Naming::Prefix(format!("{prefix}{singular}_")),
            controller: None,
            resource: Some(ResourceInfo {
                singular: singular.clone(),
                plural: plural.clone(),
                member_path,
                collection_path,
                outer_name_prefix: prefix,
                controller: Some(controller_info::<C>()),
            }),
        });
        nested(self);
        self.frames.pop();
    }

    /// A singular resource (`resource :profile`): no index, no `:id`.
    pub fn resource<C: Resource>(&mut self, name: &str) {
        self.resource_with::<C>(name, ResourceOptions::default(), |_| {});
    }

    pub fn resource_with<C: Resource>(&mut self, name: &str, opts: ResourceOptions, nested: impl FnOnce(&mut Router)) {
        let prefix = self.current_prefix();
        let seg = opts.path.clone().unwrap_or_else(|| name.to_string());
        let base_path = join_path(&self.current_path(), &seg);
        self.frames.push(Frame {
            path: String::new(),
            absolute: false,
            naming: Naming::Prefix(prefix.clone()),
            controller: Some(controller_info::<C>()),
            resource: None,
        });
        let p = format!("/{seg}");
        let n = format!("{prefix}{name}");
        if opts.includes("new") {
            self.add("GET", &format!("{p}/new"), handler(C::new), String::new(), "new".into(), Some(format!("new_{n}")));
        }
        if opts.includes("edit") {
            self.add("GET", &format!("{p}/edit"), handler(C::edit), String::new(), "edit".into(), Some(format!("edit_{n}")));
        }
        if opts.includes("show") {
            self.add("GET", &p, handler(C::show), String::new(), "show".into(), Some(n.clone()));
        }
        if opts.includes("update") {
            self.add("PATCH", &p, handler(C::update), String::new(), "update".into(), None);
            self.add("PUT", &p, handler(C::update), String::new(), "update".into(), None);
        }
        if opts.includes("destroy") {
            self.add("DELETE", &p, handler(C::destroy), String::new(), "destroy".into(), None);
        }
        if opts.includes("create") {
            self.add("POST", &p, handler(C::create), String::new(), "create".into(), None);
        }
        self.frames.pop();
        self.frames.push(Frame {
            path: format!("/{seg}"),
            absolute: false,
            naming: Naming::Prefix(format!("{prefix}{name}_")),
            controller: None,
            resource: Some(ResourceInfo {
                singular: name.to_string(),
                plural: pluralize(name),
                member_path: base_path.clone(),
                collection_path: base_path,
                outer_name_prefix: prefix,
                controller: Some(controller_info::<C>()),
            }),
        });
        nested(self);
        self.frames.pop();
    }

    fn resource_info(&self) -> ResourceInfo {
        self.frames.iter().rev().find_map(|f| f.resource.clone()).expect("member/collection must be called inside resources_with")
    }

    /// Routes acting on one member: `/posts/:id/publish` named `publish_post`.
    pub fn member(&mut self, f: impl FnOnce(&mut Router)) {
        let info = self.resource_info();
        self.frames.push(Frame {
            path: info.member_path.clone(),
            absolute: true,
            naming: Naming::Member(format!("{}{}", info.outer_name_prefix, info.singular)),
            controller: info.controller.clone(),
            resource: None,
        });
        f(self);
        self.frames.pop();
    }

    /// Routes acting on the collection: `/posts/search` named `search_posts`.
    pub fn collection(&mut self, f: impl FnOnce(&mut Router)) {
        let info = self.resource_info();
        self.frames.push(Frame {
            path: info.collection_path.clone(),
            absolute: true,
            naming: Naming::Collection(format!("{}{}", info.outer_name_prefix, info.plural)),
            controller: info.controller.clone(),
            resource: None,
        });
        f(self);
        self.frames.pop();
    }

    /// Finish building.
    pub fn build(self) -> RouteTable {
        RouteTable::new(self.routes)
    }

    /// Append routes from another router (e.g. engines / mounted apps).
    pub fn draw(&mut self, f: impl FnOnce(&mut Router)) {
        f(self);
    }
}

fn controller_info<C: Controller>() -> ControllerInfo {
    let wrap: Wrapper = Arc::new(|inner: Handler, action: &str| crate::controller::wrap_action::<C>(inner, action.to_string()));
    ControllerInfo { name: C::controller_name(), wrap, skip_csrf: C::skip_forgery_protection(), layout: C::layout().map(String::from) }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Posts;
    impl Controller for Posts {}
    impl Resource for Posts {}
    struct Comments;
    impl Controller for Comments {}
    impl Resource for Comments {}
    struct Profile;
    impl Controller for Profile {}
    impl Resource for Profile {}

    async fn page(_c: Context) -> Result<Response> {
        Ok(Response::text("x"))
    }

    fn table() -> RouteTable {
        let mut r = Router::new();
        r.root(page);
        r.get("/about", page);
        r.get("/files/*path", page).name("file");
        r.get("/users/:id", page).name("user").constraint("id", r"\d+");
        r.resources_with::<Posts>("posts", ResourceOptions::default(), |r| {
            r.resources_with::<Comments>("comments", ResourceOptions::default().only(&["index", "create", "destroy"]), |_| {});
            r.member(|m| {
                m.post("publish", page);
            });
            r.collection(|c| {
                c.get("search", page);
            });
        });
        r.resource::<Profile>("profile");
        r.namespace("admin", |r| {
            r.root(page);
            r.resources_with::<Posts>("posts", ResourceOptions::default().only(&["index"]), |_| {});
        });
        r.scope("/api/v1", |r| {
            r.get("/status", page).name("api_status");
        });
        r.build()
    }

    #[test]
    fn names_and_paths() {
        let t = table();
        let names = t.names();
        for n in [
            "root",
            "about",
            "file",
            "user",
            "posts",
            "new_post",
            "edit_post",
            "post",
            "post_comments",
            "post_comment",
            "publish_post",
            "search_posts",
            "profile",
            "new_profile",
            "edit_profile",
            "admin_root",
            "admin_posts",
            "api_status",
        ] {
            assert!(names.contains(&n.to_string()), "missing {n} in {names:?}");
        }
        assert_eq!(t.path("post", &["5".into()]).unwrap(), "/posts/5");
        assert_eq!(t.path("post_comments", &["5".into()]).unwrap(), "/posts/5/comments");
        assert_eq!(t.path("post_comment", &["5".into(), "9".into()]).unwrap(), "/posts/5/comments/9");
        assert_eq!(t.path("publish_post", &["5".into()]).unwrap(), "/posts/5/publish");
        assert_eq!(t.path("search_posts", &[]).unwrap(), "/posts/search");
        assert_eq!(t.path("admin_posts", &[]).unwrap(), "/admin/posts");
        assert_eq!(t.path("root", &[]).unwrap(), "/");
        assert_eq!(t.path("post", &["1".into(), "json".into()]).unwrap(), "/posts/1.json");
        assert_eq!(t.path("file", &["a b".into()]).unwrap(), "/files/a%20b");
        assert!(t.path("post", &[]).is_err());
        assert_eq!(with_query("/posts", &[("page", "2"), ("q", "a b")]), "/posts?page=2&q=a+b");
    }

    #[test]
    fn recognition() {
        let t = table();
        let m = t.recognize("GET", "/posts/new").unwrap();
        assert_eq!(m.route.action, "new");
        let m = t.recognize("GET", "/posts/42").unwrap();
        assert_eq!((m.route.action.as_str(), m.params[0].1.as_str()), ("show", "42"));
        assert_eq!(m.route.controller, "posts");
        let m = t.recognize("HEAD", "/posts/42.json").unwrap();
        assert_eq!(m.format.as_deref(), Some("json"));
        let m = t.recognize("DELETE", "/posts/1/comments/2").unwrap();
        assert_eq!(m.params, vec![("post_id".into(), "1".into()), ("id".into(), "2".into())]);
        assert!(t.recognize("GET", "/posts/1/comments/2").is_none(), "show was excluded");
        assert_eq!(t.recognize("GET", "/files/a/b/c.txt").unwrap().params[0].1, "a/b/c.txt");
        assert!(t.recognize("GET", "/users/abc").is_none());
        assert!(t.recognize("GET", "/users/12").is_some());
        assert_eq!(t.recognize("POST", "/posts/3/publish").unwrap().route.name.as_deref(), Some("publish_post"));
        assert_eq!(t.allowed_methods("/posts/1"), vec!["GET", "PATCH", "PUT", "DELETE"]);
        let listing = t.describe();
        assert!(listing.contains("Controller#Action"));
        assert!(listing.contains("/posts/:post_id/comments/:id"));
    }
}
