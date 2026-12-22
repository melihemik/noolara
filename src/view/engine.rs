//! Finding and rendering templates.

use super::globals::Globals;
use super::helpers;
use crate::app::Assets;
use crate::config::Config;
use crate::controller::Context;
use crate::error::{Error, Result};
use crate::http::Format;
use crate::i18n::I18n;
use crate::routing::RouteTable;
use crate::security::{MessageVerifier, sha256_hex};
use crate::support::{current, escape_html};
use minijinja::value::{Object, Value, merge_maps};
use minijinja::{AutoEscape, Environment, ErrorKind, Output, State, UndefinedBehavior, context, escape_formatter};
use serde::Serialize;
use std::collections::HashMap;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Instant, SystemTime};

/// What helpers need to know about the page that is being rendered. Templates have it in the
/// variable `__noolara`.
#[derive(Default)]
pub(crate) struct RenderState {
    /// Nothing for mails and other pages that aren't rendered for a request.
    pub request: Option<Context>,
    pub locale: String,
    /// `https://example.com`, for URLs.
    pub base_url: String,
    pub content_for: Mutex<HashMap<String, String>>,
    /// The variables that partials see as well.
    pub base: Mutex<Value>,
    pub cycle: Mutex<HashMap<String, usize>>,
}

impl Object for RenderState {}

impl std::fmt::Debug for RenderState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<noolara>")
    }
}

impl RenderState {
    pub fn of(state: &State) -> Option<Arc<RenderState>> {
        state.lookup("__noolara").and_then(|v| v.downcast_object::<RenderState>())
    }

    /// The token for forms. The session only starts if a page asks for it.
    pub fn authenticity_token(&self) -> Option<String> {
        self.request.as_ref().map(|c| c.authenticity_token())
    }
}

/// Write the value of `{{ ... }}`: nothing for `none`, and in HTML only what is needed escaped, so
/// that addresses stay legible.
pub(crate) fn write_value(out: &mut Output, state: &State, value: &Value) -> std::result::Result<(), minijinja::Error> {
    match (state.auto_escape(), value.as_str()) {
        (AutoEscape::Json, _) => escape_formatter(out, state, value),
        _ if value.is_none() => Ok(()),
        (AutoEscape::Html, Some(text)) if !value.is_safe() => out.write_str(&escape_html(text)).map_err(minijinja::Error::from),
        _ => escape_formatter(out, state, value),
    }
}

/// A rendered template and its format.
#[derive(Debug, Clone, PartialEq)]
pub struct Page {
    pub body: String,
    pub format: Format,
}

/// What helpers are made from.
pub(crate) struct Services {
    pub routes: Arc<RouteTable>,
    pub i18n: Arc<I18n>,
    pub assets: Arc<Assets>,
    /// Signs the names of streams for `turbo_stream_from`.
    pub stream_signer: OnceLock<MessageVerifier>,
}

/// Loads and renders templates.
pub struct ViewEngine {
    views_dir: PathBuf,
    reload: bool,
    environment: OnceLock<Arc<Environment<'static>>>,
    version: OnceLock<String>,
    services: Arc<Services>,
    /// The layout that doesn't have to exist.
    default_layout: String,
    /// For URLs in pages that aren't rendered for a request.
    default_base_url: String,
}

impl ViewEngine {
    pub(crate) fn new(config: &Config, assets: Arc<Assets>, routes: Arc<RouteTable>, i18n: Arc<I18n>) -> Self {
        let host = config.mailer.default_url_host.trim_end_matches('/');
        ViewEngine {
            views_dir: config.path(&config.views.path),
            reload: config.views.reload,
            environment: OnceLock::new(),
            version: OnceLock::new(),
            services: Arc::new(Services { routes, i18n, assets, stream_signer: OnceLock::new() }),
            default_layout: config.views.default_layout.clone(),
            default_base_url: if host.contains("://") { host.to_string() } else { format!("https://{host}") },
        }
    }

    pub(crate) fn set_stream_signer(&self, verifier: MessageVerifier) {
        let _ = self.services.stream_signer.set(verifier);
    }

    pub fn views_dir(&self) -> &Path {
        &self.views_dir
    }

    /// The template environment. It's a new one on each call when `views.reload` is on, so that
    /// changes show immediately.
    pub fn environment(&self) -> Arc<Environment<'static>> {
        if self.reload {
            Arc::new(self.new_environment())
        } else {
            self.environment.get_or_init(|| Arc::new(self.new_environment())).clone()
        }
    }

    fn new_environment(&self) -> Environment<'static> {
        let mut env = Environment::new();
        env.set_loader(minijinja::path_loader(self.views_dir.clone()));
        env.set_undefined_behavior(UndefinedBehavior::Chainable);
        env.set_auto_escape_callback(|name| match name.rsplit('.').next().unwrap_or_default() {
            "html" | "turbo_stream" | "xml" | "svg" | "atom" | "rss" => AutoEscape::Html,
            "json" => AutoEscape::Json,
            _ => AutoEscape::None,
        });
        env.set_keep_trailing_newline(true);
        env.set_formatter(write_value);
        helpers::register(&mut env, &self.services);
        env
    }

    /// Changes whenever a template does, so that pages which browsers have kept can be told apart
    /// from those that look different now.
    pub fn version(&self) -> String {
        if self.reload { self.version_by(modified) } else { self.version.get_or_init(|| self.version_by(content)).clone() }
    }

    fn version_by(&self, of_file: fn(&Path) -> String) -> String {
        let mut files = Vec::new();
        list_files(&self.views_dir, &mut files);
        files.sort();
        let mut all = String::new();
        // Pages also depend on the program itself.
        for file in files.iter().map(PathBuf::as_path).chain(std::env::current_exe().as_deref().ok()) {
            let version = if file.starts_with(&self.views_dir) { of_file(file) } else { modified(file) };
            let _ = writeln!(all, "{} {version}", file.display());
        }
        sha256_hex(all)[..16].to_string()
    }

    /// Whether there is such a file in `app/views`: `template_exists("posts/show.html")`.
    pub fn template_exists(&self, name: &str) -> bool {
        self.views_dir.join(name).is_file()
    }

    /// The template file for the first of the formats that there is one for.
    fn find(&self, env: &Environment, name: &str, formats: &[Format]) -> Result<(String, Format)> {
        if let Some(extension) = extension_of(name)
            && exists(env, name)?
        {
            return Ok((name.to_string(), Format::from_extension(extension)));
        }
        for format in formats.iter().filter(|format| **format != Format::Any) {
            let file = format!("{name}.{}", format.extension());
            if exists(env, &file)? {
                return Ok((file, format.clone()));
            }
        }
        let others = self.formats_of(name);
        if formats.contains(&Format::Any)
            && let Some(extension) = others.first()
        {
            return Ok((format!("{name}.{extension}"), Format::from_extension(extension)));
        }
        if !others.is_empty() && formats.first() != Some(&Format::Html) {
            let wanted = formats.first().map_or("html", |format| format.extension());
            return Err(Error::Status(406, format!("{name} is not available as {wanted}, only as {}", others.join(", "))));
        }
        let mut looked_for: Vec<String> = formats.iter().map(|format| format!("{name}.{}", format.extension())).collect();
        looked_for.dedup();
        Err(Error::MissingTemplate(format!("{} in {}", looked_for.join(" or "), self.views_dir.display())))
    }

    /// The extensions of all templates of this name, `html` first.
    fn formats_of(&self, name: &str) -> Vec<String> {
        let path = self.views_dir.join(name);
        let (Some(dir), Some(stem)) = (path.parent(), path.file_name().and_then(|stem| stem.to_str())) else { return Vec::new() };
        let files = std::fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|entry| entry.file_name().into_string().ok());
        let extensions = files.filter_map(|file| file.strip_prefix(stem)?.strip_prefix('.').map(String::from));
        let mut extensions: Vec<String> = extensions.collect();
        extensions.sort_by_key(|extension| (extension != "html", extension.clone()));
        extensions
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
        let state = RenderState { request: Some(c.clone()), locale: c.locale(), base_url: c.request().base_url(), ..Default::default() };
        let globals = Value::from_object(Globals::new(c.clone()));
        let page = self.render_in(state, formats, template, data, globals, layout, &Format::Html);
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
        let state = RenderState { locale: locale.to_string(), base_url: self.default_base_url.clone(), ..Default::default() };
        let format = Format::Other(format.to_string());
        let globals = context! { locale => locale };
        self.render_in(state, std::slice::from_ref(&format), template, data, globals, layout, &format).map(|page| page.body)
    }

    fn render_in<S: Serialize>(
        &self,
        state: RenderState,
        formats: &[Format],
        template: &str,
        data: &S,
        globals: Value,
        layout: Option<&str>,
        layout_format: &Format,
    ) -> Result<Page> {
        let env = self.environment();
        let (file, format) = self.find(&env, template, formats)?;
        let state = Arc::new(state);
        let variables = merge_maps([context! { __noolara => Value::from_dyn_object(state.clone()) }, Value::from_serialize(data), globals]);
        *state.base.lock().unwrap_or_else(|e| e.into_inner()) = variables.clone();
        let body = env.get_template(&file)?.render(&variables)?;

        let Some(layout) = layout.filter(|_| format == *layout_format) else { return Ok(Page { body, format }) };
        let layout_file = format!("layouts/{layout}.{}", layout_format.extension());
        let is_optional = layout == self.default_layout || state.request.is_none();
        if is_optional && !exists(&env, &layout_file)? {
            return Ok(Page { body, format });
        }
        let content = Value::from_safe_string(body);
        let variables = merge_maps([context! { content => content.clone(), r#yield => content }, variables]);
        Ok(Page { body: env.get_template(&layout_file)?.render(variables)?, format })
    }

    /// Render an inline template (useful in tests and for small snippets). It's HTML.
    pub fn render_str<S: Serialize>(&self, source: &str, data: &S) -> Result<String> {
        let env = self.environment();
        let state = RenderState { locale: current::locale(), base_url: self.default_base_url.clone(), ..Default::default() };
        let variables = merge_maps([context! { __noolara => Value::from_object(state) }, Value::from_serialize(data)]);
        Ok(env.render_named_str("inline.html", source, variables)?)
    }
}

/// The extension of a template whose name has one: `posts/show.pdf`.
fn extension_of(name: &str) -> Option<&str> {
    name.rsplit('/').next()?.split_once('.').map(|(_, extension)| extension)
}

/// Whether there is a template. One with mistakes in it is an error, or it would seem to be
/// missing.
pub(super) fn exists(env: &Environment, name: &str) -> Result<bool, minijinja::Error> {
    match env.get_template(name) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::TemplateNotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn list_files(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() { list_files(&path, files) } else { files.push(path) }
    }
}

fn modified(file: &Path) -> String {
    let time = file.metadata().and_then(|metadata| metadata.modified()).ok();
    time.and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok()).map(|time| time.as_nanos().to_string()).unwrap_or_default()
}

fn content(file: &Path) -> String {
    std::fs::read(file).map(sha256_hex).unwrap_or_default()
}
