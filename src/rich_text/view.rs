//! Texts on pages, in mails and in editors.

use super::attachment::{ATTACHABLE, TAG, What, details_of, for_editor, gallery, render, replace};
use super::content::RichText;
use super::embeds::{Key, Settings};
use crate::app::App;
use crate::record::GlobalId;
use crate::storage::{Blob, image_for};
use crate::support::html::{Element, escape_html, is_harmless_url, write};
use crate::view::{RenderState, fail, to_value};
use crate::{Result, context};
use minijinja::value::{Object, ObjectRepr, Value};
use minijinja::{Error, ErrorKind, Output, State, escape_formatter};
use serde_json::Value as Json;
use std::cell::{Cell, OnceCell};
use std::fmt::Formatter;
use std::sync::Arc;

/// The partials of the framework. An app can have its own of the same names in `app/views`.
pub(crate) const TEMPLATES: &[(&str, &[u8])] = &[
    ("rich_text/_text.html", include_bytes!("templates/_text.html")),
    ("rich_text/_file.html", include_bytes!("templates/_file.html")),
    ("rich_text/_image.html", include_bytes!("templates/_image.html")),
    ("rich_text/_content.html", include_bytes!("templates/_content.html")),
    ("rich_text/_missing.html", include_bytes!("templates/_missing.html")),
];

pub(super) const FILE: &str = "rich_text/file";

type Rendered = Result<String, Error>;

thread_local! {
    /// Whether what a text becomes is part of some JSON.
    static IS_JSON: Cell<bool> = const { Cell::new(false) };
}

struct Restore(bool);

impl Drop for Restore {
    fn drop(&mut self) {
        IS_JSON.set(self.0);
    }
}

/// Write values with texts in them as JSON. As in the answers of an API, there is no `div` around
/// those texts.
pub(crate) fn as_json<T>(write: impl FnOnce() -> T) -> T {
    let _before = Restore(IS_JSON.replace(true));
    write()
}

fn failed(error: crate::Error) -> Error {
    Error::new(ErrorKind::InvalidOperation, error.to_string())
}

fn not_loaded() -> Error {
    let message = "nobody has looked up the files and records in this text: load it with its record, or call `load(db)` on it";
    Error::new(ErrorKind::InvalidOperation, message)
}

/// Turns a text into HTML.
struct Renderer<'a> {
    text: &'a RichText,
    settings: Arc<Settings>,
    /// The page that the text is on. If it isn't on any, attachments get one of their own.
    page: OnceCell<Arc<RenderState>>,
}

impl<'a> Renderer<'a> {
    fn new(text: &'a RichText) -> Self {
        let page = RenderState::current();
        let settings = match &page {
            Some(page) => page.services.rich_text.clone(),
            None => App::current().map(|app| app.rich_text().clone()).unwrap_or_default(),
        };
        Renderer { text, settings, page: page.map(OnceCell::from).unwrap_or_default() }
    }

    fn page(&self) -> Result<&Arc<RenderState>, Error> {
        if self.page.get().is_none() {
            let _ = self.page.set(App::current().map_err(failed)?.views().blank_page());
        }
        self.page.get().ok_or_else(|| failed(crate::Error::msg("there is no page")))
    }

    fn html(&self) -> Rendered {
        let elsewhere = self.page.get().filter(|page| page.is_elsewhere);
        let nodes = render(self.text.nodes(), &mut |element| {
            if element.name == TAG {
                return self.attachment(element, false).map(Some);
            }
            if let Some(attachments) = gallery(element) {
                let attachments = attachments.iter().map(|attachment| self.attachment(attachment, true)).collect::<Result<Vec<_>, _>>()?;
                let (size, attachments) = (attachments.len(), attachments.join("\n"));
                return Ok(Some(format!("<div class=\"attachment-gallery attachment-gallery--{size}\">\n{attachments}\n</div>")));
            }
            if let Some(page) = elsewhere {
                for name in ["href", "src"] {
                    if let Some(path) = element.get(name) {
                        element.set(name, &page.reachable(path));
                    }
                }
            }
            Ok(None)
        })?;
        Ok(write(&self.settings.sanitizer.filter(nodes)))
    }

    /// One attachment on a page.
    fn attachment(&self, attachment: &Element, in_gallery: bool) -> Rendered {
        let caption = attachment.get("caption").filter(|caption| !caption.trim().is_empty());
        match self.text.what(attachment) {
            What::File(blob) => {
                let (width, height) = if in_gallery { (800, 600) } else { (1024, 768) };
                let extension = blob.filename.rsplit_once('.').map(|(_, extension)| extension.to_lowercase());
                let extension = extension.filter(|extension| extension.chars().all(|c| c.is_ascii_alphanumeric()));
                let image = image_for(blob, width, height);
                self.partial(FILE, context! { file => blob, image, extension, caption, in_gallery })
            }
            What::Record(record) => self.partial(&record.partial, [(record.variable.as_str(), record.value.clone())].into_iter().collect()),
            What::Content(html) => {
                let content = Value::from_safe_string(self.settings.sanitizer.clean(&html));
                self.partial("rich_text/content", context! { content, caption })
            }
            What::Image(url) => {
                let url = self.page()?.reachable(url);
                let size = |name| attachment.get(name).filter(|size| size.parse::<u32>().is_ok());
                let (width, height) = (size("width"), size("height"));
                self.partial("rich_text/image", context! { url, width, height, caption, in_gallery })
            }
            What::Missing => {
                let filename = attachment.get("filename");
                self.partial("rich_text/missing", context! { filename, caption })
            }
            What::Unknown => Err(not_loaded()),
        }
    }

    fn partial(&self, name: &str, variables: Value) -> Rendered {
        let page = self.page()?;
        let _before = Restore(IS_JSON.replace(false));
        // The line break at the end of the file would be a space between the words around it.
        page.render_partial(name, variables).map(|html| html.trim().to_string())
    }

    /// The way back into the editor, which has its own description of attachments.
    fn for_editor(&self) -> Rendered {
        let nodes = render(self.text.nodes(), &mut |element| match element.name == TAG {
            true => self.for_editor_of(element).map(Some),
            false => Ok(None),
        })?;
        Ok(write(&self.settings.sanitizer.filter(nodes)))
    }

    fn for_editor_of(&self, attachment: &Element) -> Rendered {
        let mut details = details_of(attachment);
        let is_harmful = |name: &str| details.get(name).and_then(Json::as_str).is_some_and(|url| !is_harmless_url(url, name == "url"));
        let harmful: Vec<&str> = ["url", "href"].into_iter().filter(|name| is_harmful(name)).collect();
        harmful.into_iter().for_each(|name| drop(details.shift_remove(name)));
        if let Some(key) = Key::of(attachment) {
            details.insert("sgid".into(), signed(&key)?.into());
        }
        match self.text.what(attachment) {
            What::File(blob) => {
                let image = image_for(blob, 1024, 768);
                details.insert("previewable".into(), image.is_some().into());
                let url = image.map(|image| image.to_string());
                details.insert("url".into(), url.map_or_else(|| blob.url().map_err(failed), Ok)?.into());
            }
            What::Record(_) | What::Content(_) => {
                details.insert("content".into(), self.attachment(attachment, false)?.into());
            }
            What::Image(_) => {}
            What::Missing => {
                details.shift_remove("url");
                details.insert("content".into(), self.attachment(attachment, false)?.into());
            }
            What::Unknown => return Err(not_loaded()),
        }
        Ok(for_editor(details))
    }
}

/// The name of a record that a browser may send back.
fn signed(key: &Key) -> Rendered {
    let app = App::current().map_err(failed)?;
    GlobalId::new(&app, &key.model, &key.id).sign_with(&app, ATTACHABLE, None).map_err(failed)
}

impl RichText {
    /// The text as HTML for a page, without anything that could do harm.
    ///
    /// Templates do that themselves for `{{ post.body }}`, and put a `<div class="trix-content">`
    /// around it, which is what style sheets are about.
    ///
    /// If there are files or records in the text, this needs an app, and they have to be
    /// [loaded](Self::load).
    pub fn render(&self) -> Result<String> {
        Ok(Renderer::new(self).html()?)
    }
}

/// A text as templates know it: `post.body`, `post.body.plain_text`, `post.body.links`,
/// `post.body.files`, and `post.body.html` without the `div` around it.
#[derive(Debug)]
pub(crate) struct TextValue(RichText);

impl TextValue {
    pub fn of_text(text: RichText) -> Value {
        Value::from_object(TextValue(text))
    }

    pub fn of(value: &Value) -> Option<Arc<TextValue>> {
        value.downcast_object::<TextValue>()
    }

    pub fn plain_text(&self) -> String {
        self.0.to_plain_text()
    }

    fn html(&self) -> Rendered {
        Renderer::new(&self.0).html()
    }

    /// The HTML with the `div` around it.
    fn for_page(&self) -> Rendered {
        if self.0.source().is_empty() {
            return Ok(String::new());
        }
        let renderer = Renderer::new(&self.0);
        let content = Value::from_safe_string(renderer.html()?);
        renderer.partial("rich_text/text", context! { content })
    }

    /// Write it into a template. Not all of them are for pages.
    pub fn write(&self, out: &mut Output, state: &State) -> Result<(), Error> {
        let text = match state.name().rsplit('.').next().unwrap_or_default() {
            "html" | "turbo_stream" => self.for_page()?,
            // For elements with `type="html"`.
            "xml" | "atom" | "rss" => escape_html(&self.html()?),
            "svg" => escape_html(&self.plain_text()),
            "json" => return escape_formatter(out, state, &self.html()?.into()),
            _ => self.plain_text(),
        };
        out.write_str(&text).map_err(Error::from)
    }

    /// What the editor starts with.
    pub fn for_editor(&self) -> Rendered {
        Renderer::new(&self.0).for_editor()
    }

    /// The HTML that is stored, for other fields of a form. Files and records in it have names that
    /// may come back.
    pub fn for_form(&self) -> Rendered {
        if !self.0.has_attachments() {
            return Ok(self.0.source().to_string());
        }
        let (mut nodes, mut result) = (self.0.nodes(), Ok(()));
        replace(&mut nodes, &mut |attachment| {
            let mut name = || -> Result<(), Error> {
                let Some(key) = Key::of(attachment) else { return Ok(()) };
                if let What::File(blob) = self.0.what(attachment) {
                    attachment.set("url", &blob.url().map_err(failed)?);
                }
                attachment.remove("gid");
                attachment.set("sgid", &signed(&key)?);
                Ok(())
            };
            if result.is_ok() {
                result = name();
            }
        });
        result.map(|()| write(&nodes))
    }
}

impl Object for TextValue {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Plain
    }

    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        Some(match key.as_str()? {
            "plain_text" => self.plain_text().into(),
            "html" => self.html().map_or_else(Value::from, Value::from_safe_string),
            "links" => self.0.links().into(),
            "files" => self.0.embedded::<Blob>().into_iter().map(to_value).collect(),
            _ => return None,
        })
    }

    fn is_true(self: &Arc<Self>) -> bool {
        use crate::support::Blank;
        !self.0.is_blank()
    }

    /// The same HTML that pages show, so that `{{ post.body | safe }}` can't do harm.
    fn render(self: &Arc<Self>, f: &mut Formatter<'_>) -> std::fmt::Result {
        match if IS_JSON.get() { self.html() } else { self.for_page() } {
            Ok(html) => f.write_str(&html),
            // An error here would be a panic. The template fails at the end instead.
            Err(error) => {
                fail(error);
                Ok(())
            }
        }
    }
}
