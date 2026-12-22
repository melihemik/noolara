//! ActionView: Jinja-style templates in `app/views` with implicit layouts, partials,
//! `content_for`, route helpers (`post_path(post)`), form builders and the usual
//! Rails view helpers (`link_to`, `button_to`, `time_ago_in_words`, ...).
//!
//! `c.render("posts/index", ...)` renders `posts/index.html`, or for clients that prefer another
//! format, `posts/index.json` or `posts/index.turbo_stream`. HTML is wrapped in
//! `layouts/<layout>.html`, where the page is available as `{{ content }}` (alias `{{ yield }}`).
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

mod engine;
mod form;
mod globals;
mod helpers;

pub(crate) use engine::write_value;
pub use engine::{Page, ViewEngine};
pub use form::FormBuilder;
pub use minijinja::context;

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
    use crate::config::{Config, Environment};
    use crate::controller::Context;
    use crate::i18n::I18n;
    use std::path::Path;
    use std::sync::Arc;

    fn engine(dir: &Path) -> ViewEngine {
        let mut r = crate::routing::Router::new();
        r.get("/posts/:id", |_c: Context| async { Ok(crate::http::Response::text("")) }).name("post");
        r.get("/posts", |_c: Context| async { Ok(crate::http::Response::text("")) }).name("posts");
        let mut config = Config::defaults(Environment::Development);
        config.root = dir.to_path_buf();
        config.views.path = "views".into();
        config.assets.paths = vec!["assets".into()];
        let assets = Arc::new(crate::app::Assets::new(&config));
        ViewEngine::new(&config, assets, Arc::new(r.build().unwrap()), Arc::new(I18n::new("en")))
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
