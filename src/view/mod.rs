//! ActionView: templates in `app/views` with layouts, partials, forms and helpers.
//!
//! `c.render("posts/index", ...)` renders `posts/index.html`, or for clients that prefer another
//! format, `posts/index.json` or `posts/index.turbo_stream`. HTML is wrapped in
//! `layouts/application.html`, where the page is `{{ content }}` (or `{{ yield }}`). A page that
//! begins with `{% extends "layouts/plain.html" %}` has its layout already.
//!
//! ```text
//! {# app/views/posts/index.html #}
//! {{ provide("title", "Posts") }}
//! <h1>{{ t(".title") }}</h1>
//! {{ render(posts) }}                          {# app/views/posts/_post.html for each #}
//! {{ link_to("New post", new_post_path(), class="button") }}
//! ```
//!
//! The templates are Jinja ([minijinja]), with helpers in place of Ruby's blocks:
//! `{% call form_with(...) %}...{% endcall %}`. Everything is escaped that isn't known to be HTML.
//!
//! # Variants of templates
//!
//! `about.tr.html` is `about.html` in Turkish, and `about+phone.html` is for phones, after
//! [`Context::set_variant("phone")`](crate::controller::Context::set_variant).
//!
//! # Helpers
//!
//! | | |
//! | --- | --- |
//! | Pages | `render`, `content_for`, `provide`, `has_content_for`, `cache`, `cache_if`, `cycle`, `debug` |
//! | Links | `post_path(post)`, `post_url(post)`, `url_for`, `link_to`, `link_to_if`, `link_to_unless`, `link_to_unless_current`, `button_to`, `mail_to`, `phone_to`, `sms_to`, `current_page`, `back_url` |
//! | Forms | `form_with`, `fields`, `fields_for`, `options_for_select`, `text_field_tag` and the like |
//! | Tags | `tag.div("...", class="...")`, `class_names`, `dom_id`, `dom_class` |
//! | Assets | `stylesheet_link_tag`, `javascript_importmap_tags`, `javascript_include_tag`, `javascript_tag`, `image_tag`, `picture_tag`, `video_tag`, `audio_tag`, `favicon_link_tag`, `preload_link_tag`, `auto_discovery_link_tag`, `asset_path`, `asset_url` |
//! | Text | `truncate`, `truncate_words`, `simple_format`, `highlight`, `excerpt`, `word_wrap`, `sanitize`, `strip_tags`, `strip_links`, `to_sentence`, `pluralize`, `safe_join`, `escape_once`, `forceescape` |
//! | Numbers | `number_to_currency`, `number_with_delimiter`, `number_with_precision`, `number_to_percentage`, `number_to_human`, `number_to_human_size`, `number_to_phone` |
//! | Dates | `l`, `time_ago_in_words`, `distance_of_time_in_words`, `time_tag`, `strftime` |
//! | Languages | `t`, `human_model_name`, `human_attribute_name` |
//! | Turbo | `turbo_frame_tag`, `turbo_stream_from`, `turbo_stream.append(...)`, `turbo_refreshes_with` |
//! | Security | `csrf_meta_tags`, `csp_meta_tag`, `csp_nonce`, `authenticity_token` |
//!
//! Those for text, numbers and dates are filters as well: `{{ post.title | truncate(20) }}`.
//! [`Application::helpers`](crate::app::Application::helpers) adds your own.
//!
//! Times are shown, and expected in forms, as [the clocks of the reader](crate::support::time#time-zones)
//! have them.
//!
//! # Variables
//!
//! Besides those given to `render`, there are `notice`, `alert`, `flash`, `params`, `session`,
//! `request`, `current_path`, `controller_name`, `action_name`, `locale`, `time_zone`, `format`,
//! `env`, `app_name`, and what [`Context::assign`](crate::controller::Context::assign) has set.

mod engine;
mod globals;
mod helpers;
mod json;
mod tags;
mod turbo;
mod value;

pub use crate::context;
pub(crate) use engine::{Extension, RenderState, Services, render_own};
pub use engine::{Page, ViewEngine};
pub(crate) use json::{as_page, is_json};
pub(crate) use turbo::PageRequest;
pub use turbo::TurboStream;
pub(crate) use value::{Unsaved, fail, merge, offer, offer_key_of_several, report_key, report_unloaded, report_unsaved};
pub use value::{to_value, variables};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, Environment};
    use crate::controller::Context;
    use crate::i18n::Translations;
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
        let services = Services {
            routes: Arc::new(r.build().unwrap()),
            engines: Vec::new(),
            translations: Arc::new(Translations::new(&config, Vec::new()).unwrap()),
            assets: Arc::new(crate::app::Assets::new(&config, &[])),
            import_map: crate::app::ImportMap::new(&config, &[]).unwrap(),
            fragments: Some(Arc::default()),
            stream_signer: crate::security::MessageVerifier::new("secret"),
            cable_path: "/cable".into(),
            mark_errors: true,
            strict_loading: true,
            rich_text: Arc::default(),
            extensions: Vec::new(),
        };
        ViewEngine::new(&config, services)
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
