//! Finding and rendering templates.

use super::globals::Globals;
use super::tags::error;
use super::value::{Unloaded, merge};
use super::{helpers, to_value};
use crate::app::{Assets, ImportMap};
use crate::cache::MemoryStore;
use crate::config::Config;
use crate::controller::Context;
use crate::error::{Error, Result};
use crate::http::Format;
use crate::i18n::{I18n, Translations};
use crate::monitoring;
use crate::rich_text::{self, TextValue, as_json};
use crate::routing::RouteTable;
use crate::security::{MessageVerifier, sha256_hex};
use crate::support::current::{self, Region};
use crate::support::escape_html;
use crate::support::time::Tz;
use minijinja::value::{Object, Value, ValueKind};
use minijinja::{AutoEscape, Environment, Output, State, UndefinedBehavior, escape_formatter};
use regex::Regex;
use serde::Serialize;
use serde_json::json;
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

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(|e| e.into_inner())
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

    /// The template that an action means: `index` is one of its controller, `posts/index`, or else
    /// one that all controllers have, `application/index`.
    fn template_of(&self, controller: &str, name: &str) -> String {
        if name.contains('/') || controller.is_empty() {
            return name.to_string();
        }
        let own = format!("{controller}/{name}");
        let exists = |name: &str| {
            let has_formats = || !self.templates.formats_of(name, &self.locale, self.variant.as_deref()).is_empty();
            self.templates.files.contains(name) || has_formats()
        };
        [&own, &format!("application/{name}"), name].into_iter().find(|name| exists(name)).unwrap_or(&own).to_string()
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

/// The templates and translations as they are now.
pub(crate) struct Templates {
    pub environment: Environment<'static>,
    i18n: Arc<I18n>,
    dir: PathBuf,
    reload: bool,
    /// All files: `posts/show.html`.
    files: BTreeSet<String>,
    version: OnceLock<String>,
}

impl Templates {
    fn new(dir: &Path, reload: bool, services: &Arc<Services>) -> Self {
        let mut environment = Environment::new();
        let of_app = minijinja::path_loader(dir);
        let of_framework = |name: &str| rich_text::TEMPLATES.iter().find(|(known, _)| *known == name).map(|(_, source)| source.to_string());
        environment.set_loader(move |name| Ok(of_app(name)?.or_else(|| of_framework(name))));
        environment.set_undefined_behavior(UndefinedBehavior::Chainable);
        environment.set_auto_escape_callback(|name| match name.rsplit('.').next().unwrap_or_default() {
            "html" | "turbo_stream" | "xml" | "svg" | "atom" | "rss" => AutoEscape::Html,
            "json" => AutoEscape::Json,
            _ => AutoEscape::None,
        });
        environment.set_keep_trailing_newline(true);
        environment.set_formatter(write_value);
        helpers::register(&mut environment, services);
        for extension in &services.extensions {
            extension(&mut environment);
        }
        let mut files = BTreeSet::new();
        list_files(dir, "", &mut files);
        let i18n = services.translations.get();
        Templates { environment, i18n, dir: dir.to_path_buf(), reload, files, version: OnceLock::new() }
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
            for file in &self.files {
                let path = self.dir.join(file);
                let version = if self.reload { modified(&path) } else { std::fs::read(&path).map(sha256_hex).unwrap_or_default() };
                let _ = writeln!(all, "{file} {version}");
            }
            // Pages also depend on the program itself.
            all.push_str(&std::env::current_exe().map(|program| modified(&program)).unwrap_or_default());
            sha256_hex(all)[..16].to_string()
        })
    }
}

/// Loads and renders templates.
pub struct ViewEngine {
    dir: PathBuf,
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
        ViewEngine {
            dir: config.path(&config.views.path),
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

    /// The templates. They are read again on each call when `views.reload` is on, so that changes
    /// show immediately.
    fn templates(&self) -> Arc<Templates> {
        let new = || Arc::new(Templates::new(&self.dir, self.reload, &self.services));
        if self.reload { new() } else { self.templates.get_or_init(new).clone() }
    }

    /// Changes whenever a template or a translation does, so that pages which browsers have kept can
    /// be told apart from those that look different now.
    pub fn version(&self) -> String {
        self.templates().version().to_string()
    }

    /// Whether there is such a file in `app/views`: `template_exists("posts/show.html")`.
    pub fn template_exists(&self, name: &str) -> bool {
        self.dir.join(name).is_file()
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
        Err(Error::MissingTemplate(format!("{} in {}", looked_for.join(" or "), self.dir.display())))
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
            let name = format!("layouts/{layout}");
            let Some(file) = page.templates.file(&name, layout_format.extension(), &page.locale, page.variant.as_deref()) else {
                let is_optional = layout == self.default_layout || page.request.is_none();
                if is_optional {
                    return Ok(Page { body, format });
                }
                return Err(Error::MissingTemplate(format!("{name}.{} in {}", layout_format.extension(), self.dir.display())));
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

fn list_files(dir: &Path, prefix: &str, files: &mut BTreeSet<String>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(name) = entry.file_name().into_string() else { continue };
        let path = entry.path();
        if path.is_dir() {
            list_files(&path, &format!("{prefix}{name}/"), files);
        } else {
            files.insert(format!("{prefix}{name}"));
        }
    }
}

fn modified(file: &Path) -> String {
    let time = file.metadata().and_then(|metadata| metadata.modified()).ok();
    time.and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok()).map(|time| time.as_nanos().to_string()).unwrap_or_default()
}
