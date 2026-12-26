//! Text with formatting, pictures and files (Action Text).
//!
//! A model says which texts it has, and an editor in the form writes them:
//!
//! ```no_run
//! use noolara::prelude::*;
//!
//! #[derive(Model, Debug, Clone, Default, Serialize)]
//! struct Post {
//!     id: Id,
//!     title: String,
//!     #[validates(presence)]
//!     body: HasRichText,
//! }
//! impl Model for Post {}
//!
//! async fn show(c: Context) -> Result<Response> {
//!     let post = Post::query().includes("body").find(c.db()?, c.id()?).await?;
//!     c.render("posts/show", context! { post })
//! }
//!
//! async fn update(c: Context) -> Result<Response> {
//!     let mut post = Post::query().includes("body").find(c.db()?, c.id()?).await?;
//!     let params = c.params().expect("post", &["title", "body"])?;
//!     if post.update(c.db()?, &params).await.is_ok() {
//!         return Ok(c.redirect_to(c.path_for("post", &[&post.id])?));
//!     }
//!     c.render_status(422, "posts/edit", context! { post })
//! }
//! ```
//!
//! The texts are in a table of the framework, so models need no columns for them. Like
//! associations, they have to be loaded: `Post::query().includes("body")`.
//!
//! # In templates
//!
//! ```text
//! {{ post.body }}
//! {{ post.body.plain_text | truncate(200) }}
//! {% for photo in post.body.files %}{{ image_tag(photo.variant(resize_to_fill=[100, 100])) }}{% endfor %}
//!
//! {% call(f) form_with(model=post) %}
//!   {{ f.label("body") }} {{ f.rich_text_area("body") }}
//! {% endcall %}
//! ```
//!
//! What visitors have written can't do any harm: pages only get tags and attributes that are known
//! to be harmless, whatever is in the database. [`sanitize_rich_text`] can allow others. In
//! templates for text, such as those of mails, `{{ post.body }}` is the text without formatting.
//! Feeds need nothing special either: `<content type="html">{{ post.body }}</content>`.
//!
//! # The editor
//!
//! `noolara generate rich_text` prepares an app for the editor [Trix](https://trix-editor.org),
//! and so does the first scaffold with a field `body:rich_text`. These lines are what matters:
//!
//! ```js
//! // app/javascript/application.js
//! import "trix"
//! import "@rails/actiontext"
//! ```
//!
//! ```text
//! {# app/views/layouts/application.html #}
//! {{ stylesheet_link_tag("trix") }}
//! ```
//!
//! If there is a [`content_security_policy`], it has to allow `img-src 'self' blob: data:`. The
//! pictures on the buttons need it, and those that are still on their way to the server.
//!
//! Other editors work as well if they write HTML into a field of the form, `f.text_area("body")`
//! for example.
//!
//! # Files
//!
//! Files that somebody drags into the editor go to the [storage](crate::storage) at once, while
//! the text is still being written. They belong to the text as soon as it's saved, and they are
//! deleted when they are no longer in it. Those of texts that nobody saves are cleaned up by
//! `noolara storage:purge_unattached`.
//!
//! Pages show pictures at a reasonable size if the feature `images` is on, and the names of all
//! other files. They do so with the partial `rich_text/_file.html`, which an app can replace by
//! one of its own. The same goes for `_image.html` (pictures of other sites), `_text.html` (around
//! each text), `_content.html` (HTML that scripts have put into the editor) and `_missing.html`.
//!
//! # Records
//!
//! There can also be records in a text, such as people that somebody mentions. See [`Embeddable`].
//!
//! # Encryption and other databases
//!
//! With `#[encrypts]` above the field, the database only has the encrypted text, see
//! [encryption](crate::record::encryption). The texts of records in
//! [other databases](crate::record::db) are in the main one, where files are, too. They are
//! written after the record.
//!
//! # Searching
//!
//! A text is HTML in another table. To find records by their texts, keep the words in a column:
//!
//! ```no_run
//! # use noolara::prelude::*;
//! #[derive(Model, Debug, Clone, Default)]
//! struct Post {
//!     id: Id,
//!     body: HasRichText,
//!     words: String,
//! }
//! impl Model for Post {
//!     async fn before_save(&mut self, _db: &Db) -> Result<()> {
//!         if self.body.has_changes() {
//!             self.words = self.body.get()?.to_plain_text();
//!         }
//!         Ok(())
//!     }
//! }
//! ```
//!
//! # Tests
//!
//! Fixtures of texts are in `tests/fixtures/action_text/rich_texts.yml`:
//!
//! ```yaml
//! first_body:
//!   record: first (Post)
//!   name: body
//!   body: <p>Hello <strong>world</strong></p>
//! ```
//!
//! [`sanitize_rich_text`]: crate::app::Application::sanitize_rich_text
//! [`content_security_policy`]: crate::config::SecurityConfig::content_security_policy

mod attachment;
mod content;
mod embeds;
mod field;
mod migrations;
mod plain;
mod records;
mod view;

pub use content::RichText;
pub use embeds::Embeddable;
pub(crate) use embeds::{Settings, sgid_of};
pub use field::HasRichText;
pub use migrations::migrations;
#[doc(hidden)]
pub use records::{RichTextOptions, text_of};
pub(crate) use records::{destroy, has_changes, preload, prepare, prepare_changes, reset, save};
pub(crate) use view::{TEMPLATES, TextValue, as_json};

/// What stands for a file or a record that is gone.
const MISSING: &str = "☒";
