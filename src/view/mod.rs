//! ActionView: Jinja-style templates in `app/views` with implicit layouts, partials,
//! `content_for`, route helpers (`post_path(post)`), form builders and the usual
//! Rails view helpers (`link_to`, `button_to`, `time_ago_in_words`, ...).
//!
//! Template lookup for `c.render("posts/index", ...)` tries
//! `posts/index.<format>` (e.g. `index.html`) and then `posts/index`. The result is
//! wrapped in `layouts/<layout>.html`, where the page body is available as `{{ content }}`
//! (alias `{{ yield }}`).
//!
//! ```text
//! {# app/views/posts/index.html #}
//! {{ provide("title", "Posts") }}
//! <h1>{{ t("posts.title") }}</h1>
//! {% for post in posts %}
//!   {{ render("post", post=post) }}            {# app/views/posts/_post.html #}
//! {% endfor %}
//! {{ link_to("New post", new_post_path(), class="button") }}
//! ```

mod form;
mod helpers;

pub use form::FormBuilder;

use crate::controller::Context;
use crate::error::{Error, Result};
use crate::i18n::I18n;
use crate::routing::RouteTable;
use minijinja::value::{Object, Value, merge_maps};
use minijinja::{AutoEscape, Environment, UndefinedBehavior};
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

pub use minijinja::context;

/// Per-render state available to helpers through the `__noolara` variable.
#[derive(Debug, Default)]
pub struct RenderState {
    pub(crate) content_for: Mutex<HashMap<String, String>>,
    pub(crate) csrf_token: Option<String>,
    pub(crate) locale: String,
    pub(crate) base: Mutex<Value>,
    pub(crate) cycle: Mutex<HashMap<String, usize>>,
}

impl Object for RenderState {}

impl RenderState {
    pub(crate) fn from_state(state: &minijinja::State) -> Option<Arc<RenderState>> {
        state.lookup("__noolara").and_then(|v| v.downcast_object::<RenderState>())
    }
}

/// Loads and renders templates.
pub struct ViewEngine {
    views_dir: PathBuf,
    asset_dirs: Vec<PathBuf>,
    reload: bool,
    cached: RwLock<Option<Arc<Environment<'static>>>>,
    routes: Arc<RouteTable>,
    i18n: Arc<I18n>,
    digests: Arc<Mutex<HashMap<String, String>>>,
    stream_signer: Arc<std::sync::OnceLock<crate::security::MessageVerifier>>,
}

impl ViewEngine {
    pub fn new(views_dir: PathBuf, asset_dirs: Vec<PathBuf>, reload: bool, routes: Arc<RouteTable>, i18n: Arc<I18n>) -> Self {
        ViewEngine {
            views_dir,
            asset_dirs,
            reload,
            cached: RwLock::new(None),
            routes,
            i18n,
            digests: Arc::new(Mutex::new(HashMap::new())),
            stream_signer: Arc::new(std::sync::OnceLock::new()),
        }
    }

    /// Verifier used by `turbo_stream_from` to sign stream names.
    pub(crate) fn set_stream_signer(&self, verifier: crate::security::MessageVerifier) {
        let _ = self.stream_signer.set(verifier);
    }

    pub fn views_dir(&self) -> &Path {
        &self.views_dir
    }

    /// The template environment (rebuilt per call when `reload` is on).
    pub fn environment(&self) -> Arc<Environment<'static>> {
        if self.reload {
            self.digests.lock().unwrap().clear();
            return Arc::new(self.build_env());
        }
        if let Some(env) = self.cached.read().unwrap().as_ref() {
            return env.clone();
        }
        let env = Arc::new(self.build_env());
        *self.cached.write().unwrap() = Some(env.clone());
        env
    }

    fn build_env(&self) -> Environment<'static> {
        let mut env = Environment::new();
        env.set_loader(minijinja::path_loader(self.views_dir.clone()));
        env.set_undefined_behavior(UndefinedBehavior::Chainable);
        env.set_auto_escape_callback(|name| {
            if name.ends_with(".html") || name.ends_with(".turbo_stream") || name.ends_with(".xml") || name.ends_with(".svg") {
                AutoEscape::Html
            } else if name.ends_with(".json") {
                AutoEscape::Json
            } else {
                AutoEscape::None
            }
        });
        env.set_keep_trailing_newline(true);
        helpers::register(
            &mut env,
            self.routes.clone(),
            self.i18n.clone(),
            self.asset_dirs.clone(),
            self.digests.clone(),
            self.stream_signer.clone(),
        );
        env
    }

    /// Find the first existing template among `<name>.<ext>` candidates and `<name>`.
    pub fn resolve(&self, env: &Environment<'static>, name: &str, exts: &[&str]) -> Result<String> {
        let mut tried = Vec::new();
        for ext in exts {
            let candidate = format!("{name}.{ext}");
            if env.get_template(&candidate).is_ok() {
                return Ok(candidate);
            }
            tried.push(candidate);
        }
        if Path::new(name).extension().is_some() && env.get_template(name).is_ok() {
            return Ok(name.to_string());
        }
        tried.push(name.to_string());
        Err(Error::MissingTemplate(format!("{} (looked in {})", tried.join(", "), self.views_dir.display())))
    }

    pub fn template_exists(&self, name: &str) -> bool {
        self.environment().get_template(name).is_ok()
    }

    fn render_core(
        &self,
        template: &str,
        exts: &[&str],
        data: Value,
        globals: Value,
        state: Arc<RenderState>,
        layout: Option<&str>,
        layout_exts: &[&str],
    ) -> Result<String> {
        let env = self.environment();
        let name = self.resolve(&env, template, exts)?;
        let state_value = Value::from_dyn_object(state.clone());
        let ctx = merge_maps([context! { __noolara => state_value.clone() }, data, globals]);
        *state.base.lock().unwrap() = ctx.clone();
        let body = env.get_template(&name)?.render(ctx.clone())?;
        let Some(layout) = layout else { return Ok(body) };
        let layout_name = format!("layouts/{layout}");
        let layout_template = match self.resolve(&env, &layout_name, layout_exts) {
            Ok(n) => n,
            Err(_) => return Ok(body),
        };
        let safe_body = Value::from_safe_string(body);
        let lctx = merge_maps([context! { content => safe_body.clone(), r#yield => safe_body }, ctx]);
        Ok(env.get_template(&layout_template)?.render(lctx)?)
    }

    /// Render a template for a controller action, wrapped in `layout`.
    pub fn render_with_layout<S: Serialize>(&self, c: &Context, template: &str, data: &S, layout: Option<&str>) -> Result<String> {
        let format = c.format().extension().to_string();
        let mut exts: Vec<&str> = vec![format.as_str()];
        if format != "html" {
            exts.push("html");
        }
        let globals = view_globals(c);
        let state = Arc::new(RenderState { csrf_token: Some(c.authenticity_token()), locale: c.locale(), ..Default::default() });
        // Turbo streams and JSON never get the HTML layout.
        let layout = if format == "html" { layout } else { None };
        self.render_core(template, &exts, Value::from_serialize(data), globals, state, layout, &["html"])
    }

    /// Render outside a request (mailers, jobs). `ext` is e.g. `"html"` or `"text"`.
    pub fn render_standalone<S: Serialize>(
        &self,
        template: &str,
        ext: &str,
        data: &S,
        layout: Option<&str>,
        locale: &str,
    ) -> Result<String> {
        let state = Arc::new(RenderState { locale: locale.to_string(), ..Default::default() });
        let globals = context! { locale => locale, flash => context!{}, params => context!{} };
        self.render_core(template, &[ext], Value::from_serialize(data), globals, state, layout, &[ext])
    }

    /// Render an inline template string (useful in tests and for small snippets).
    pub fn render_str<S: Serialize>(&self, source: &str, data: &S) -> Result<String> {
        let env = self.environment();
        let state = Value::from_object(RenderState::default());
        Ok(env.render_str(source, context! { __noolara => state, ..Value::from_serialize(data) })?)
    }
}

/// Variables available in every template rendered for a request.
fn view_globals(c: &Context) -> Value {
    let request = context! {
        method => c.method(),
        path => c.path(),
        fullpath => c.request().fullpath(),
        url => c.request().url(),
        host => c.request().host.clone(),
        scheme => c.request().scheme.clone(),
        xhr => c.request().is_xhr(),
        request_id => c.request_id(),
    };
    let assigns = Value::from_serialize(&c.state().assigns);
    context! {
        flash => Value::from_serialize(c.flash_messages()),
        notice => c.flash_get("notice"),
        alert => c.flash_get("alert"),
        params => Value::from_serialize(c.params()),
        request => request,
        controller_name => c.controller_name(),
        action_name => c.action_name(),
        current_path => c.path(),
        locale => c.locale(),
        env => c.config().env.as_str(),
        app_name => c.config().app_name.clone(),
        ..assigns
    }
}

/// Turbo Stream actions (`turbo_stream.append`, `replace`, ...).
///
/// ```
/// use noolara::view::TurboStream;
/// let html = TurboStream::new().append("messages", "<p>Hi</p>").remove("message_1").to_html();
/// assert!(html.contains(r#"<turbo-stream action="append" target="messages"><template><p>Hi</p></template></turbo-stream>"#));
/// ```
#[derive(Debug, Clone, Default)]
pub struct TurboStream {
    parts: Vec<String>,
}

impl TurboStream {
    pub fn new() -> Self {
        Self::default()
    }

    fn action(mut self, action: &str, target: &str, html: Option<&str>) -> Self {
        let target = crate::support::escape_html(target);
        let part = match html {
            Some(h) => format!("<turbo-stream action=\"{action}\" target=\"{target}\"><template>{h}</template></turbo-stream>"),
            None => format!("<turbo-stream action=\"{action}\" target=\"{target}\"></turbo-stream>"),
        };
        self.parts.push(part);
        self
    }

    pub fn append(self, target: &str, html: &str) -> Self {
        self.action("append", target, Some(html))
    }
    pub fn prepend(self, target: &str, html: &str) -> Self {
        self.action("prepend", target, Some(html))
    }
    pub fn replace(self, target: &str, html: &str) -> Self {
        self.action("replace", target, Some(html))
    }
    pub fn update(self, target: &str, html: &str) -> Self {
        self.action("update", target, Some(html))
    }
    pub fn before(self, target: &str, html: &str) -> Self {
        self.action("before", target, Some(html))
    }
    pub fn after(self, target: &str, html: &str) -> Self {
        self.action("after", target, Some(html))
    }
    pub fn remove(self, target: &str) -> Self {
        self.action("remove", target, None)
    }

    pub fn to_html(&self) -> String {
        self.parts.join("\n")
    }

    /// As a response with the Turbo Stream content type.
    pub fn into_response(self) -> crate::http::Response {
        crate::http::Response::html(self.to_html()).with_content_type(crate::http::Format::TurboStream.mime())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine(dir: &Path) -> ViewEngine {
        let mut r = crate::routing::Router::new();
        r.get("/posts/:id", |_c: Context| async { Ok(crate::http::Response::text("")) }).name("post");
        r.get("/posts", |_c: Context| async { Ok(crate::http::Response::text("")) }).name("posts");
        ViewEngine::new(dir.join("views"), vec![dir.join("assets")], true, Arc::new(r.build()), Arc::new(I18n::new("en")))
    }

    #[test]
    fn standalone_rendering_with_layout_partials_and_helpers() {
        let dir = tempfile::tempdir().unwrap();
        let v = dir.path().join("views");
        std::fs::create_dir_all(v.join("posts")).unwrap();
        std::fs::create_dir_all(v.join("layouts")).unwrap();
        std::fs::create_dir_all(dir.path().join("assets")).unwrap();
        std::fs::write(dir.path().join("assets/application.css"), "body{}").unwrap();
        std::fs::write(
            v.join("layouts/application.html"),
            "<title>{{ content_for('title') or 'App' }}</title>{{ stylesheet_link_tag('application') }}<main>{{ content }}</main>",
        )
        .unwrap();
        std::fs::write(
            v.join("posts/index.html"),
            "{{ provide('title', 'Posts') }}{% for post in posts %}{{ render('post', post=post) }}{% endfor %}{{ render('post', collection=posts) }}",
        )
        .unwrap();
        std::fs::write(v.join("posts/_post.html"), "<a href=\"{{ post_path(post) }}\">{{ post.title | truncate(8) }}</a>").unwrap();
        let e = engine(dir.path());
        let posts = vec![serde_json::json!({"id": 1, "title": "<b>Hello world</b>"})];
        let html = e.render_standalone("posts/index", "html", &context! { posts }, Some("application"), "en").unwrap();
        assert!(html.starts_with("<title>Posts</title><link rel=\"stylesheet\" href=\"/assets/application.css?v="), "{html}");
        assert!(html.contains("<a href=\"/posts/1\">&lt;b&gt;He...</a><a href=\"/posts/1\">"), "{html}");

        let out = e
            .render_str(
                "{{ link_to('Posts', posts_path(page=2), class='nav') }}|{{ 3 | pluralize('comment') }}|{{ number_to_currency(1234.5) }}|{{ 'hello_world' | humanize }}|{{ simple_format('a\nb') }}",
                &(),
            )
            .unwrap();
        assert_eq!(out, "<a href=\"/posts?page=2\" class=\"nav\">Posts</a>|3 comments|$1,234.50|Hello world|<p>a\n<br>b</p>");
    }

    #[test]
    fn turbo_stream_builder() {
        let r = TurboStream::new().replace("post_1", "<div></div>").into_response();
        assert_eq!(r.content_type(), Some("text/vnd.turbo-stream.html; charset=utf-8"));
    }
}
