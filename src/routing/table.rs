//! The finished routes: recognizing requests and building paths.

use super::pattern::{Matcher, Path, PathParams, Pattern};
use super::{Condition, Handler};
use crate::controller::Layout;
use crate::error::{Error, Result};
use crate::http::Request;
use crate::http::url::{encode_segment, with_query};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

/// What stands for the application in the names of routes, where there are engines.
pub(crate) const MAIN_APP: &str = "main_app";

/// An engine that is [mounted](super::Router::mount).
#[derive(Debug, Clone)]
pub(crate) struct Mount {
    /// What the names of its routes begin with. Usually it's that of the engine.
    pub name: String,
    pub engine: String,
    /// The dynamic segments in front of it: `tenant` for `/:tenant/shop`.
    pub params: Vec<String>,
}

/// A single route.
#[derive(Clone)]
pub struct Route {
    /// `GET`, `POST`, ..., or `ANY`.
    pub method: String,
    /// As it was written, with the scopes around it: `/posts/:id`.
    pub path: String,
    /// `post`, or `shop.product` in an [engine](super::Router::mount) that is mounted as `shop`.
    pub name: Option<String>,
    pub controller: String,
    pub action: String,
    pub handler: Handler,
    pub skip_csrf: bool,
    pub(crate) layout: Layout,
    pub(super) pattern: Pattern,
    pub(super) matcher: Matcher,
    pub(super) constraints: Vec<(String, String)>,
    pub(super) defaults: PathParams,
    pub(super) conditions: Vec<Condition>,
}

impl std::fmt::Debug for Route {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {} => {}#{}", self.method, self.path, self.controller, self.action)
    }
}

impl Route {
    fn accepts(&self, method: &str) -> bool {
        self.method == method || self.method == "ANY" || (method == "HEAD" && self.method == "GET")
    }

    fn matches(&self, request: &Request, path: &Path) -> Option<PathParams> {
        let mut params = self.matcher.matches(path)?;
        if !self.conditions.iter().all(|condition| (condition.check)(request)) {
            return None;
        }
        for (key, value) in &self.defaults {
            if !params.iter().any(|(known, _)| known == key) {
                params.push((key.clone(), value.clone()));
            }
        }
        Some(params)
    }

    /// Names of the dynamic segments.
    pub fn param_names(&self) -> Vec<String> {
        self.pattern.params().into_iter().map(String::from).collect()
    }

    /// `posts#show {id: /\d+/}`
    pub(crate) fn target(&self) -> String {
        let mut target = format!("{}#{}", self.controller, self.action);
        let constraints = self.constraints.iter().map(|(name, pattern)| format!("{name}: /{pattern}/"));
        let limits: Vec<String> = constraints.chain(self.conditions.iter().filter_map(|c| c.label.clone())).collect();
        if !limits.is_empty() {
            target.push_str(&format!(" {{{}}}", limits.join(", ")));
        }
        target
    }
}

/// A matched route.
pub struct RouteMatch<'a> {
    pub route: &'a Route,
    /// The dynamic segments, the `format` and the route's defaults.
    pub params: Vec<(String, String)>,
}

/// What a path helper is given: `post_path(post, format="pdf", page=2)`.
#[derive(Debug, Clone, Default)]
pub struct PathArgs {
    /// Values for the dynamic segments in order, and possibly one more for the format.
    pub positional: Vec<String>,
    /// Values by name. `anchor` and `format` have their usual meaning, and what isn't part of the
    /// path goes to the query string.
    pub named: Vec<(String, String)>,
    /// Values for segments that aren't given, such as the locale (`default_url_options`).
    pub defaults: Vec<(String, String)>,
}

pub(super) type DirectUrl = Arc<dyn Fn(&[String]) -> String + Send + Sync>;

/// The compiled route table, shared by the app, views and helpers.
#[derive(Clone, Default)]
pub struct RouteTable {
    routes: Vec<Route>,
    by_name: HashMap<String, usize>,
    direct: HashMap<String, DirectUrl>,
    mounts: Vec<Mount>,
}

impl RouteTable {
    pub(super) fn new(routes: Vec<Route>, direct: HashMap<String, DirectUrl>, mounts: Vec<Mount>) -> Self {
        let mut by_name = HashMap::new();
        for (index, route) in routes.iter().enumerate() {
            if let Some(name) = &route.name {
                by_name.entry(name.clone()).or_insert(index);
            }
        }
        RouteTable { routes, by_name, direct, mounts }
    }

    pub fn routes(&self) -> &[Route] {
        &self.routes
    }

    pub fn get(&self, name: &str) -> Option<&Route> {
        self.by_name.get(name).map(|index| &self.routes[*index])
    }

    /// The engines that are mounted.
    pub(crate) fn mounts(&self) -> &[Mount] {
        &self.mounts
    }

    /// Where an engine is mounted: preferably here, if it's more than once.
    pub(crate) fn mount_of(&self, engine: &str, here: Option<usize>) -> Option<usize> {
        let is_it = |mount: &usize| self.mounts.get(*mount).is_some_and(|mount| mount.engine == engine);
        here.filter(is_it).or_else(|| (0..self.mounts.len()).find(is_it))
    }

    /// The whole name of a route. Inside of an engine, `products` is one of its own (`shop.products`)
    /// before it's one of the application, for which `main_app.products` stands.
    fn whole_name<'a>(&self, name: &'a str, mount: Option<usize>) -> Cow<'a, str> {
        if let Some(name) = name.strip_prefix(MAIN_APP).and_then(|rest| rest.strip_prefix('.')) {
            return name.into();
        }
        let own = mount.and_then(|mount| self.mounts.get(mount)).map(|mount| format!("{}.{name}", mount.name));
        let is_known = |name: &String| self.by_name.contains_key(name) || self.direct.contains_key(name);
        own.filter(is_known).map_or(name.into(), Cow::from)
    }

    /// The names of all path helpers.
    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.by_name.keys().chain(self.direct.keys()).cloned().collect();
        names.sort();
        names
    }

    /// The first route for a request. An extension such as `.json` is its `format` parameter.
    pub fn recognize(&self, request: &Request) -> Option<RouteMatch<'_>> {
        let path = Path::new(&request.path);
        self.routes
            .iter()
            .filter(|route| route.accepts(&request.method))
            .find_map(|route| route.matches(request, &path).map(|params| RouteMatch { route, params }))
    }

    /// The methods with which a request would find a route (for `Allow` headers).
    pub fn allowed_methods(&self, request: &Request) -> Vec<&'static str> {
        let path = Path::new(&request.path);
        let found: Vec<&Route> = self.routes.iter().filter(|route| route.matches(request, &path).is_some()).collect();
        let methods = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"];
        methods.into_iter().filter(|method| found.iter().any(|route| route.accepts(method))).collect()
    }

    /// `post_path(1)`: `/posts/1`.
    pub fn path(&self, name: &str, args: &[String]) -> Result<String> {
        self.build_path(name, &PathArgs { positional: args.to_vec(), ..Default::default() })
    }

    /// `post_path(1, format="pdf", page=2)`: `/posts/1.pdf?page=2`. The names of routes in engines
    /// begin with that of the engine: `shop.product`.
    pub fn build_path(&self, name: &str, args: &PathArgs) -> Result<String> {
        self.build_path_in(None, name, args)
    }

    /// The same for something that is in an engine.
    pub(crate) fn build_path_in(&self, mount: Option<usize>, name: &str, args: &PathArgs) -> Result<String> {
        let whole = self.whole_name(name, mount);
        let name = whole.as_ref();
        if let Some(direct) = self.direct.get(name) {
            return Ok(with_query(&direct(&args.positional), &args.named));
        }
        let route = self.get(name).ok_or_else(|| self.undefined(name))?;
        let (values, mut format) = route.assign(name, args)?;
        let value = |param: &str| values.iter().find(|(known, _)| known == param).map(|(_, value)| value.clone());
        let mut path = route.pattern.build(&value).map_err(|missing| Error::msg(format!("{name}_path: `{missing}` is missing")))?;

        let mut query = Vec::new();
        let mut anchor = None;
        for (key, value) in &args.named {
            match key.as_str() {
                _ if values.iter().any(|(known, _)| known == key) => {}
                "format" => format = Some(value.clone()),
                "anchor" => anchor = Some(value),
                _ => query.push((key, value)),
            }
        }
        if let Some(format) = format {
            path.push_str(&format!(".{}", encode_segment(&format)));
        }
        path = with_query(&path, &query);
        if let Some(anchor) = anchor {
            path.push_str(&format!("#{}", encode_segment(anchor)));
        }
        Ok(path)
    }

    fn undefined(&self, name: &str) -> Error {
        let in_engines = self.mounts.iter().map(|mount| format!("{}.{name}", mount.name));
        let known = in_engines.into_iter().find(|name| self.get(name).is_some() || self.direct.contains_key(name));
        let hint = known.map(|name| format!("; that of the engine is `{name}_path`")).unwrap_or_default();
        Error::msg(format!("undefined route helper `{name}_path`{hint}"))
    }

    /// A human-readable table like `rails routes`.
    pub fn describe(&self) -> String {
        describe(&self.routes.iter().collect::<Vec<_>>())
    }
}

const COLUMNS: [&str; 4] = ["Prefix", "Verb", "URI Pattern", "Controller#Action"];

fn cells(route: &Route) -> [String; 4] {
    [route.name.clone().unwrap_or_default(), route.method.clone(), route.path.clone(), route.target()]
}

pub(crate) fn describe(routes: &[&Route]) -> String {
    let mut rows = vec![COLUMNS.map(String::from)];
    rows.extend(routes.iter().map(|route| cells(route)));
    let width = |column: usize| rows.iter().map(|row| row[column].chars().count()).max().unwrap_or(0);
    let (name_width, method_width, path_width) = (width(0), width(1), width(2));
    let line =
        |[name, method, path, target]: &[String; 4]| format!("{name:>name_width$} {method:<method_width$} {path:<path_width$} {target}\n");
    rows.iter().map(line).collect()
}

/// One below the other (`rails routes --expanded`).
pub(crate) fn describe_expanded(routes: &[&Route]) -> String {
    let mut text = String::new();
    for (at, route) in routes.iter().enumerate() {
        text.push_str(&format!("--[ Route {} ]{}\n", at + 1, "-".repeat(40)));
        for (column, cell) in COLUMNS.iter().zip(cells(route)) {
            text.push_str(format!("{column:<18}| {cell}").trim_end());
            text.push('\n');
        }
    }
    text
}

impl Route {
    /// Which value goes to which segment, and the format if there is one argument more.
    fn assign(&self, name: &str, args: &PathArgs) -> Result<(PathParams, Option<String>)> {
        let given = |values: &PathParams, param: &str| values.iter().any(|(known, _)| known == param);
        let required = self.pattern.required_params();
        let params = self.pattern.params();
        let open: Vec<&str> = params.iter().copied().filter(|param| !given(&args.named, param)).collect();

        // With fewer arguments than segments, optional ones and those with a default go without.
        let count = args.positional.len();
        let is_needed = |param: &&str| required.contains(param) && !given(&args.defaults, param);
        let needed = open.iter().filter(|param| is_needed(param)).count();
        let mut spare = count.saturating_sub(needed);
        let takes_argument = |param: &&&str| {
            if count >= open.len() || is_needed(param) {
                return true;
            }
            let takes = spare > 0 && !given(&args.defaults, param);
            spare -= usize::from(takes);
            takes
        };
        let takers: Vec<&str> = open.iter().filter(takes_argument).copied().collect();
        if count > takers.len() + 1 {
            return Err(Error::msg(format!("{name}_path takes {} arguments, not {count}", takers.len())));
        }

        let positional = takers.iter().zip(&args.positional).map(|(param, value)| (param.to_string(), value.clone()));
        let named = args.named.iter().chain(&args.defaults).filter(|(param, _)| params.contains(&param.as_str())).cloned();
        let mut values: PathParams = Vec::new();
        for (param, value) in positional.chain(named) {
            if !value.is_empty() && !given(&values, &param) {
                values.push((param, value));
            }
        }
        Ok((values, args.positional.get(takers.len()).cloned()))
    }
}
