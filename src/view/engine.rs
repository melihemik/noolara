//! Finding and rendering templates.

use super::globals::{Globals, NAMES};
use super::json::as_json;
use super::tags::error;
use super::value::{Unloaded, merge};
use super::{helpers, to_value};
use crate::app::{Assets, Content, Files, ImportMap, Installed, Root};
use crate::cache::MemoryStore;
use crate::config::Config;
use crate::controller::Context;
use crate::error::{Error, Result};
use crate::http::Format;
use crate::i18n::{I18n, Translations};
use crate::monitoring;
use crate::rich_text::{self, TextValue};
use crate::routing::{Mount, RouteTable};
use crate::security::{MessageVerifier, sha256_hex};
use crate::support::current::{self, Region};
use crate::support::time::Tz;
use crate::support::{escape_html, lock};
use minijinja::value::{Object, Value, ValueKind};
use minijinja::{AutoEscape, Environment, Output, State, UndefinedBehavior, escape_formatter};
use regex::Regex;
use serde::Serialize;
use serde_json::json;
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock};
use std::time::{Instant, SystemTime};

/// How deep partials may render partials, before it looks like they'll never stop.
const MAX_DEPTH: usize = 64;

/// Adds functions, filters and tests of the app to templates.
pub(crate) type Extension = Arc<dyn Fn(&mut Environment<'static>) + Send + Sync>;

/// What helpers need to know about the page that is being rendered. Templates have it in the
/// variable `__noolara`.
pub(crate) struct RenderState {
    pub services: Arc<Services>,
    pub templates: Arc<Templates>,
    /// Nothing for mails and other pages that aren't rendered for a request.
    pub request: Option<Context>,
    pub locale: String,
    /// Where the clocks are that times are shown on.
    pub zone: Tz,
    /// `phone`, for templates like `show+phone.html`.
    pub variant: Option<String>,
    /// `https://example.com`, for URLs.
    pub base_url: String,
    /// Whether it's shown elsewhere, as mails and feeds are. Paths lead nowhere there.
    pub is_elsewhere: bool,
    /// The variables that partials see as well. The page itself isn't among them: it would keep
    /// itself alive, with everything that was rendered.
    pub base: OnceLock<Value>,
    content_for: Mutex<HashMap<String, String>>,
    /// The values of each `cycle`, and which one is next.
    cycles: Mutex<HashMap<String, (Vec<Value>, usize)>>,
    depth: Mutex<usize>,
}

impl Object for RenderState {}

impl std::fmt::Debug for RenderState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<noolara>")
    }
}

thread_local! {
    /// The pages that are being rendered. The last one is the innermost.
    static PAGES: RefCell<Vec<Arc<RenderState>>> = const { RefCell::new(Vec::new()) };
}

/// Makes a page the current one while its templates are rendered.
struct Current;

impl Current {
    fn new(page: &Arc<RenderState>) -> Current {
        PAGES.with_borrow_mut(|pages| pages.push(page.clone()));
        Current
    }
}

impl Drop for Current {
    fn drop(&mut self) {
        let page = PAGES.with_borrow_mut(Vec::pop);
        drop(page);
    }
}

impl RenderState {
    /// The page that a template belongs to.
    pub fn of(state: &State) -> std::result::Result<Arc<RenderState>, minijinja::Error> {
        let page = state.lookup("__noolara").and_then(|page| page.downcast_object::<RenderState>());
        page.ok_or_else(|| error("this only works in templates of the app"))
    }

    /// The page that is being rendered, for values that become text without knowing where.
    pub fn current() -> Option<Arc<RenderState>> {
        PAGES.with_borrow(|pages| pages.last().cloned())
    }

    /// The token for forms. The session only starts if a page asks for it.
    pub fn authenticity_token(&self) -> Option<String> {
        self.request.as_ref().map(|c| c.authenticity_token())
    }

    /// The nonce for scripts, if the content security policy wants one.
    pub fn csp_nonce(&self) -> Option<String> {
        let c = self.request.as_ref()?;
        let policy = c.config().security.content_security_policy.as_deref().unwrap_or_default();
        policy.contains("{nonce}").then(|| c.csp_nonce())
    }

    /// The engine that a template is from, which is where it means what it says.
    pub fn engine_of(&self, template: &str) -> Option<&str> {
        self.services.engine_of(template)
    }

    /// Where that is mounted, for the names of routes.
    pub fn mount_of(&self, template: &str) -> Option<usize> {
        self.engine_of(template).and_then(|engine| self.mount_called(engine))
    }

    /// Where an engine is mounted: preferably where the request has come to.
    pub fn mount_called(&self, engine: &str) -> Option<usize> {
        self.services.routes.mount_of(engine, self.request.as_ref().and_then(Context::mount))
    }

    /// What translations call a model that is meant by a template: `shop/product` in an engine.
    /// It can also be just `product` in the translations.
    pub fn model_name(&self, template: &str, model: &str) -> String {
        let engine = self.engine_of(template).filter(|_| !model.is_empty() && !model.contains('/'));
        engine.map_or(model.to_string(), |engine| format!("{engine}/{model}"))
    }

    /// The engine that the request is for.
    fn engine_here(&self) -> Option<&str> {
        let mount = self.request.as_ref().and_then(Context::mount)?;
        self.services.routes.mounts().get(mount).map(|mount| mount.engine.as_str())
    }

    /// The template that an action means: `index` is one of its controller, `posts/index`, or else
    /// one that all controllers have, `application/index`. Those of the same engine come first.
    fn template_of(&self, controller: &str, name: &str) -> String {
        let engine = self.engine_here();
        let is_whole = name.contains('/') || controller.is_empty();
        let mut names = if is_whole { Vec::new() } else { vec![format!("{controller}/{name}")] };
        for name in if is_whole { vec![name.to_string()] } else { vec![format!("application/{name}"), name.to_string()] } {
            names.extend(engine.and_then(|engine| own_name(engine, &name)));
            names.push(name);
        }
        let exists = |name: &&String| {
            let has_formats = || !self.templates.formats_of(name, &self.locale, self.variant.as_deref()).is_empty();
            self.templates.files.contains(*name) || has_formats()
        };
        names.iter().find(exists).unwrap_or(&names[0]).clone()
    }

    /// The file of a layout. Pages of an engine have the layout of the app if it has none of its own.
    fn layout_file(&self, engine: Option<&str>, layout: &str, extension: &str) -> Option<String> {
        let name = format!("{LAYOUTS}{layout}");
        let mut names = engine.and_then(|engine| own_name(engine, &name)).into_iter().chain([name]);
        names.find_map(|name| self.templates.file(&name, extension, &self.locale, self.variant.as_deref()))
    }

    /// The URL for a path.
    pub fn absolute(&self, path: String) -> String {
        if path.starts_with('/') && !path.starts_with("//") { format!("{}{path}", self.base_url) } else { path }
    }

    /// The path itself, or in mails and feeds its URL.
    pub fn reachable(&self, path: String) -> String {
        if self.is_elsewhere { self.absolute(path) } else { path }
    }

    pub fn content_for(&self) -> MutexGuard<'_, HashMap<String, String>> {
        lock(&self.content_for)
    }

    pub fn cycles(&self) -> MutexGuard<'_, HashMap<String, (Vec<Value>, usize)>> {
        lock(&self.cycles)
    }

    /// Translate with the language of the page.
    pub fn translate(&self, key: &str, vars: &[(&str, &str)]) -> String {
        self.i18n().t(&self.locale, key, vars)
    }

    pub fn i18n(&self) -> &I18n {
        &self.templates.i18n
    }

    /// How templates tell their helpers which page they belong to.
    fn variable(self: &Arc<Self>) -> Value {
        crate::context! { __noolara => Value::from_dyn_object(self.clone()) }
    }

    /// Render a partial for HTML: `posts/post` is in `posts/_post.html`.
    pub fn render_partial(self: &Arc<Self>, name: &str, locals: Value) -> std::result::Result<String, minijinja::Error> {
        let name = match name.rsplit_once('/') {
            Some((dir, name)) => format!("{dir}/_{name}"),
            None => format!("_{name}"),
        };
        let file = self.templates.file(&name, "html", &self.locale, self.variant.as_deref());
        self.render_template(&file.unwrap_or_else(|| format!("{name}.html")), locals)
    }

    /// Render a template with these variables, and those that the page was rendered with.
    pub fn render_template(self: &Arc<Self>, file: &str, locals: Value) -> std::result::Result<String, minijinja::Error> {
        let template = self.templates.environment.get_template(file)?;
        let _current = Current::new(self);
        *lock(&self.depth) += 1;
        let result = if *lock(&self.depth) > MAX_DEPTH {
            Err(error(format!("{file} is rendered inside of {MAX_DEPTH} other partials: does it render itself?")))
        } else {
            let variables = merge([self.variable(), locals, self.base.get().cloned().unwrap_or_default()]);
            Unloaded::watch(file, self.services.strict_loading, || template.render(variables))
        };
        *lock(&self.depth) -= 1;
        result
    }
}

/// Write the value of `{{ ... }}`: nothing for `none`, `true` and `false` in small letters, and in
/// HTML only what is needed escaped, so that addresses stay legible.
fn write_value(out: &mut Output, state: &State, value: &Value) -> std::result::Result<(), minijinja::Error> {
    Unloaded::check(value)?;
    if let Some(text) = TextValue::of(value) {
        return text.write(out, state);
    }
    let is_html = matches!(state.auto_escape(), AutoEscape::Html) && !value.is_safe();
    let written = match value.kind() {
        _ if matches!(state.auto_escape(), AutoEscape::Json) => return as_json(|| escape_formatter(out, state, value)),
        ValueKind::None => Ok(()),
        ValueKind::Bool => out.write_str(if value.is_true() { "true" } else { "false" }),
        ValueKind::String if is_html => out.write_str(&escape_html(value.as_str().unwrap_or_default())),
        ValueKind::Undefined | ValueKind::Number => return escape_formatter(out, state, value),
        _ if is_html => out.write_str(&escape_html(&value.to_string())),
        _ => return escape_formatter(out, state, value),
    };
    written.map_err(minijinja::Error::from)
}

/// Render a page of the framework itself.
pub(crate) fn render_own(name: &str, source: &str, data: Value) -> Result<String> {
    let mut environment = Environment::new();
    environment.set_formatter(write_value);
    Ok(environment.render_named_str(name, source, data)?)
}

/// A rendered template and its format.
#[derive(Debug, Clone, PartialEq)]
pub struct Page {
    pub body: String,
    pub format: Format,
}

/// What helpers work with.
pub(crate) struct Services {
    pub routes: Arc<RouteTable>,
    pub engines: Vec<Installed>,
    pub translations: Arc<Translations>,
    pub assets: Arc<Assets>,
    pub import_map: ImportMap,
    /// Kept parts of pages.
    pub fragments: Option<Arc<MemoryStore>>,
    /// Signs the names of streams for `turbo_stream_from`.
    pub stream_signer: MessageVerifier,
    /// Where pages connect to for them.
    pub cable_path: String,
    /// Whether fields with errors are put into `<div class="field_with_errors">`.
    pub mark_errors: bool,
    /// Whether templates fail that ask for something that isn't loaded.
    pub strict_loading: bool,
    pub rich_text: Arc<rich_text::Settings>,
    pub extensions: Vec<Extension>,
}

impl Services {
    /// The engine that a template belongs to by its name, also if the app has a version of its own:
    /// `shop` for `shop/products/index.html` and `layouts/shop/application.html`.
    fn engine_of(&self, template: &str) -> Option<&str> {
        let (rest, ends) = match template.strip_prefix(LAYOUTS) {
            Some(rest) => (rest, &['/', '.', '+'][..]),
            None => (template, &['/'][..]),
        };
        let first = &rest[..rest.find(ends)?];
        self.engines.iter().map(|engine| engine.name.as_str()).find(|name| *name == first)
    }
}

const LAYOUTS: &str = "layouts/";

/// The whole name of what an engine calls like this: its `products/index` is `shop/products/index`,
/// and its `layouts/plain` is `layouts/shop/plain`. None if the name is whole already.
pub(super) fn own_name(engine: &str, name: &str) -> Option<String> {
    let (dir, rest) = name.strip_prefix(LAYOUTS).map_or(("", name), |layout| (LAYOUTS, layout));
    let is_whole = rest.strip_prefix(engine).is_some_and(|rest| rest.starts_with('/'));
    (!is_whole).then(|| format!("{dir}{engine}/{rest}"))
}

/// The templates and translations as they are now.
pub(crate) struct Templates {
    pub environment: Environment<'static>,
    i18n: Arc<I18n>,
    roots: Arc<[Root]>,
    reload: bool,
    /// All files: `posts/show.html`.
    files: Arc<BTreeSet<String>>,
    version: OnceLock<String>,
}

impl Templates {
    fn new(roots: &Arc<[Root]>, reload: bool, services: &Arc<Services>) -> Self {
        let mut environment = Environment::new();
        let files: Arc<BTreeSet<String>> = Arc::new(roots.iter().flat_map(Root::list).collect());
        let sources = roots.clone();
        environment.set_loader(move |name| {
            let source = find_in(&sources, name).map(|file| file.read_text()).transpose();
            source.map_err(|e| error(format!("{name} can't be read")).with_source(e))
        });
        // `{% include "shared/menu.html" %}` in an engine is the one of the engine, if it has that.
        let (known, engines) = (files.clone(), services.clone());
        environment.set_path_join_callback(move |name, parent| {
            let own = engines.engine_of(parent).and_then(|engine| own_name(engine, name));
            // A layout can be put into the one of the app that has the same name.
            own.filter(|own| own != parent && known.contains(own)).map_or(Cow::Borrowed(name), Cow::Owned)
        });
        environment.set_undefined_behavior(UndefinedBehavior::Chainable);
        environment.set_auto_escape_callback(|name| match name.rsplit('.').next().unwrap_or_default() {
            "html" | "turbo_stream" | "xml" | "svg" | "atom" | "rss" => AutoEscape::Html,
            "json" => AutoEscape::Json,
            _ => AutoEscape::None,
        });
        environment.set_keep_trailing_newline(true);
        environment.set_formatter(write_value);
        helpers::register(&mut environment);
        // The names of routes belong to the app.
        helpers::register_routes(&mut environment, services);
        for extension in &services.extensions {
            extension(&mut environment);
        }
        let i18n = services.translations.get();
        Templates { environment, i18n, roots: roots.clone(), reload, files, version: OnceLock::new() }
    }

    /// The file of a template. `about` is `about.tr+phone.html`, `about.tr.html`,
    /// `about+phone.html` or `about.html`.
    pub fn file(&self, name: &str, extension: &str, locale: &str, variant: Option<&str>) -> Option<String> {
        // Plain text goes by both names.
        let extensions = if ["text", "txt"].contains(&extension) { vec!["text", "txt"] } else { vec![extension] };
        let variants = variant.map(|variant| format!("+{variant}")).into_iter().chain([String::new()]).collect::<Vec<_>>();
        for locale in [format!(".{locale}"), String::new()] {
            for variant in &variants {
                let mut files = extensions.iter().map(|extension| format!("{name}{locale}{variant}.{extension}"));
                if let Some(file) = files.find(|file| self.files.contains(file)) {
                    return Some(file);
                }
            }
        }
        None
    }

    /// Whether a template says itself what goes around it: `{% extends "layouts/plain.html" %}`.
    fn extends(&self, file: &str) -> bool {
        static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)\{#.*?#\}|\{%[-+]?\s*extends\s").expect("valid pattern"));
        let template = self.environment.get_template(file);
        let is_extending = |source: &str| source.contains("extends") && TAG.find_iter(source).any(|tag| tag.as_str().starts_with("{%"));
        template.is_ok_and(|template| is_extending(template.source()))
    }

    /// The extensions of all templates of this name, `html` first.
    fn formats_of(&self, name: &str, locale: &str, variant: Option<&str>) -> Vec<String> {
        let files = self.files.range(name.to_string()..).take_while(|file| file.starts_with(name));
        let extensions: BTreeSet<&str> =
            files.filter_map(|file| file[name.len()..].rsplit_once('.').map(|(_, extension)| extension)).collect();
        let exists = |extension: &&str| self.file(name, extension, locale, variant).is_some();
        let mut extensions: Vec<String> = extensions.into_iter().filter(exists).map(String::from).collect();
        extensions.sort_by_key(|extension| extension != "html");
        extensions
    }

    /// Changes whenever a template or a translation does.
    pub fn version(&self) -> &str {
        self.version.get_or_init(|| {
            let mut all = self.i18n.fingerprint().to_string();
            for file in self.files.iter() {
                let version = match find_in(&self.roots, file) {
                    Some(content) if self.reload => nanos(content.modified()),
                    content => content.and_then(|content| content.read().ok()).map(sha256_hex).unwrap_or_default(),
                };
                let _ = writeln!(all, "{file} {version}");
            }
            // Pages also depend on the program itself.
            let program = std::env::current_exe().ok().and_then(|program| Content::File(program).modified());
            all.push_str(&nanos(program));
            sha256_hex(all)[..16].to_string()
        })
    }
}

/// Loads and renders templates.
pub struct ViewEngine {
    dir: PathBuf,
    /// Where templates are: in the directory of the app, in its engines, and in the framework.
    roots: Arc<[Root]>,
    reload: bool,
    templates: OnceLock<Arc<Templates>>,
    services: Arc<Services>,
    /// The layout that doesn't have to exist.
    default_layout: String,
    /// For URLs in pages that aren't rendered for a request.
    default_base_url: String,
    env: String,
    app_name: String,
}

impl ViewEngine {
    pub(crate) fn new(config: &Config, services: Services) -> Self {
        let dir = config.path(&config.views.path);
        let of_engines = services.engines.iter().rev().map(|engine| engine.files.root("app/views"));
        let of_framework = Files::embedded(rich_text::TEMPLATES).root("");
        ViewEngine {
            roots: [config.files_in(&config.views.path)].into_iter().chain(of_engines).chain([of_framework]).collect(),
            dir,
            reload: config.views.reload,
            templates: OnceLock::new(),
            services: Arc::new(services),
            default_layout: config.views.default_layout.clone(),
            default_base_url: config.default_base_url(),
            env: config.env.to_string(),
            app_name: config.app_name.clone(),
        }
    }

    pub fn views_dir(&self) -> &Path {
        &self.dir
    }

    /// The names of engines are variables in templates, and can't be those of something else.
    pub(crate) fn check_mounts(&self, routes: &RouteTable) -> Result<()> {
        if routes.mounts().is_empty() {
            return Ok(());
        }
        let mut environment = Environment::new();
        helpers::register(&mut environment);
        self.services.extensions.iter().for_each(|extension| extension(&mut environment));
        let known: BTreeSet<&str> = environment.globals().map(|(name, _)| name).chain(NAMES).collect();
        match routes.mounts().iter().find(|mount| known.contains(mount.name.as_str())) {
            Some(Mount { name, engine, .. }) => {
                let hint = format!("give it another name: r.mount(\"/...\", {engine}::engine()).name(\"...\")");
                Err(Error::Config(format!("templates know `{name}` as something else than the engine {engine}; {hint}")))
            }
            None => Ok(()),
        }
    }

    /// The templates. They are read again on each call when `views.reload` is on, so that changes
    /// show immediately.
    fn templates(&self) -> Arc<Templates> {
        let new = || Arc::new(Templates::new(&self.roots, self.reload, &self.services));
        if self.reload { new() } else { self.templates.get_or_init(new).clone() }
    }

    /// Changes whenever a template or a translation does, so that pages which browsers have kept can
    /// be told apart from those that look different now.
    pub fn version(&self) -> String {
        self.templates().version().to_string()
    }

    /// Whether there is such a file in `app/views` of the app or of one of its
    /// [engines](crate::app::engine): `template_exists("posts/show.html")`.
    pub fn template_exists(&self, name: &str) -> bool {
        self.source(name).is_some()
    }

    /// The file of a template.
    pub(crate) fn source(&self, name: &str) -> Option<Content> {
        find_in(&self.roots, name)
    }

    /// Where a template of this name would have to be, for messages.
    pub(crate) fn place_of(&self, template: &str) -> String {
        let engine = self.services.engine_of(template).map(|engine| format!("app/views of the engine {engine} or "));
        format!("{}{}", engine.unwrap_or_default(), self.dir.display())
    }

    /// The template file for the first of the formats that there is one for.
    fn find(&self, page: &RenderState, name: &str, formats: &[Format]) -> Result<(String, Format)> {
        let templates = &page.templates;
        let (locale, variant) = (page.locale.as_str(), page.variant.as_deref());
        if let Some((_, extension)) = name.rsplit('/').next().and_then(|file| file.rsplit_once('.'))
            && templates.files.contains(name)
        {
            return Ok((name.to_string(), Format::from_extension(extension)));
        }
        for format in formats.iter().filter(|format| **format != Format::Any) {
            if let Some(file) = templates.file(name, format.extension(), locale, variant) {
                return Ok((file, format.clone()));
            }
        }
        let others = templates.formats_of(name, locale, variant);
        if formats.contains(&Format::Any)
            && let Some(extension) = others.first()
            && let Some(file) = templates.file(name, extension, locale, variant)
        {
            return Ok((file, Format::from_extension(extension)));
        }
        if !others.is_empty() && formats.first() != Some(&Format::Html) {
            let wanted = formats.first().map_or("html", |format| format.extension());
            return Err(Error::Status(406, format!("{name} is not available as {wanted}, only as {}", others.join(", "))));
        }
        let mut looked_for: Vec<String> = formats.iter().map(|format| format!("{name}.{}", format.extension())).collect();
        looked_for.dedup();
        Err(Error::MissingTemplate(format!("{} in {}", looked_for.join(" or "), self.place_of(name))))
    }

    fn page(&self, request: Option<&Context>, region: Region) -> RenderState {
        RenderState {
            services: self.services.clone(),
            templates: self.templates(),
            locale: region.locale,
            zone: region.zone,
            variant: request.and_then(|c| c.variant()),
            base_url: request.map_or_else(|| self.default_base_url.clone(), |c| c.request().base_url()),
            is_elsewhere: false,
            request: request.cloned(),
            base: OnceLock::new(),
            content_for: Mutex::default(),
            cycles: Mutex::default(),
            depth: Mutex::default(),
        }
    }

    /// Render a template of one of these formats for a request. The layout is only for HTML.
    pub fn render_for<S: Serialize>(
        &self,
        c: &Context,
        formats: &[Format],
        template: &str,
        data: &S,
        layout: Option<&str>,
    ) -> Result<Page> {
        let started = Instant::now();
        let globals = Value::from_object(Globals::new(c.clone()));
        let page = self.page(Some(c), c.region());
        let template = page.template_of(c.controller_name(), template);
        let page = self.render_in(page, formats, &template, data, globals, layout, &Format::Html);
        current::count_view(started.elapsed());
        page
    }

    /// Render outside of a request, for mails and jobs: `format` is `"html"` or `"text"`, for
    /// example.
    pub fn render_standalone<S: Serialize>(
        &self,
        template: &str,
        format: &str,
        data: &S,
        layout: Option<&str>,
        locale: &str,
    ) -> Result<String> {
        let region = Region { locale: locale.to_string(), ..current::region() };
        self.render_alone(self.page(None, region), template, format, data, layout)
    }

    /// Render a part of a mail, or nothing if it has no such template.
    pub(crate) fn render_mail(&self, template: &str, format: &str, data: &Value, region: &Region) -> Result<Option<String>> {
        let page = RenderState { is_elsewhere: true, ..self.page(None, region.clone()) };
        if page.templates.file(template, format, &page.locale, None).is_none() {
            return Ok(None);
        }
        self.render_alone(page, template, format, data, Some("mailer")).map(Some)
    }

    fn render_alone<S: Serialize>(
        &self,
        page: RenderState,
        template: &str,
        format: &str,
        data: &S,
        layout: Option<&str>,
    ) -> Result<String> {
        let format = Format::Other(format.to_string());
        let globals = self.globals(&page);
        self.render_in(page, std::slice::from_ref(&format), template, data, globals, layout, &format).map(|page| page.body)
    }

    /// A page without a template, for values that become HTML outside of one.
    pub(crate) fn blank_page(&self) -> Arc<RenderState> {
        let page = self.page(None, current::region());
        let _ = page.base.set(self.globals(&page));
        Arc::new(page)
    }

    /// The variables of all pages that aren't rendered for a request.
    fn globals(&self, page: &RenderState) -> Value {
        crate::context! { locale => page.locale, time_zone => page.zone, env => self.env, app_name => self.app_name }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_in<S: Serialize>(
        &self,
        mut page: RenderState,
        formats: &[Format],
        template: &str,
        data: &S,
        globals: Value,
        layout: Option<&str>,
        layout_format: &Format,
    ) -> Result<Page> {
        let (file, format) = self.find(&page, template, formats)?;
        page.is_elsewhere |= ["atom", "rss"].contains(&format.extension());
        let page = Arc::new(page);
        let render = |event: &'static str, file: &str, variables: Value| {
            let started = Instant::now();
            let body = page.render_template(file, variables).map_err(Error::from);
            monitoring::publish(event, started, body.as_ref().err(), || json!({ "template": file }));
            body
        };
        // Messages of validations are made when a template asks for them.
        current::in_locale(&page.locale.clone(), || {
            let _ = page.base.set(merge([to_value(data), globals]));
            let body = render("render_template.view", &file, Value::UNDEFINED)?;

            let has_layout = format == *layout_format && !page.templates.extends(&file);
            let Some(layout) = layout.filter(|_| has_layout) else { return Ok(Page { body, format }) };
            // It's the controller that has a layout, whatever it shows. Mails have none.
            let engine = if page.request.is_some() { page.engine_here() } else { self.services.engine_of(&file) };
            let extension = layout_format.extension();
            let Some(file) = page.layout_file(engine, layout, extension) else {
                let is_optional = layout == self.default_layout || page.request.is_none();
                if is_optional {
                    return Ok(Page { body, format });
                }
                let name = format!("{LAYOUTS}{layout}");
                let name = engine.and_then(|engine| own_name(engine, &name)).unwrap_or(name);
                return Err(Error::MissingTemplate(format!("{name}.{extension} in {}", self.place_of(&name))));
            };
            let content = Value::from_safe_string(body);
            let body = render("render_layout.view", &file, crate::context! { content => content, r#yield => content })?;
            Ok(Page { body, format })
        })
    }

    /// Render an inline template (useful in tests and for small snippets). It's HTML.
    pub fn render_str<S: Serialize>(&self, source: &str, data: &S) -> Result<String> {
        let page = Arc::new(self.page(None, current::region()));
        let base = merge([to_value(data), self.globals(&page)]);
        let _ = page.base.set(base.clone());
        let _current = Current::new(&page);
        let render = || page.templates.environment.render_named_str("inline.html", source, merge([page.variable(), base]));
        Ok(Unloaded::watch("inline.html", self.services.strict_loading, render)?)
    }
}

fn find_in(roots: &[Root], name: &str) -> Option<Content> {
    roots.iter().find_map(|root| root.find(name))
}

fn nanos(time: Option<SystemTime>) -> String {
    let since = time.and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok());
    since.map(|time| time.as_nanos().to_string()).unwrap_or_default()
}
