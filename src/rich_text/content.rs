//! The texts themselves.

use super::attachment::{Origin, TAG, What, all, canonical, replace, settled};
use super::embeds::{Embed, Embeddable, Key, check};
use super::plain::plain_text;
use crate::app::App;
use crate::error::Result;
use crate::record::key::saved_key;
use crate::record::validations::{AsText, Length};
use crate::record::{Db, GlobalId};
use crate::support::Blank;
use crate::support::html::{Element, Node, decode, escape_html, parse, write};
use serde::{Deserialize, Deserializer};
use std::any::Any;
use std::collections::BTreeMap;
use std::fmt::{Debug, Formatter};

/// Text with formatting, files and records in it (`ActionText::Content`).
///
/// It's HTML. Whatever a visitor has written, pages only get the harmless part of it:
///
/// ```
/// use noolara::prelude::*;
///
/// let text = RichText::from("<h1>Hi!</h1><div>It's <strong onclick=\"evil()\">me</strong><script>evil()</script></div>");
/// assert_eq!(text.render()?, "<h1>Hi!</h1><div>It&#39;s <strong>me</strong></div>");
/// assert_eq!(text.to_plain_text(), "Hi!\n\nIt's me");
/// # Ok::<(), noolara::Error>(())
/// ```
///
/// Usually it's in a field of a model, see [`HasRichText`](super::HasRichText).
#[derive(Clone, Default)]
pub struct RichText {
    /// In the form that is stored: see [`canonical`].
    html: String,
    /// What is known about the records in it.
    pub(super) embeds: BTreeMap<Key, Embed>,
}

impl RichText {
    /// A text that was stored.
    pub(super) fn stored(html: &str) -> RichText {
        Self::read(html, Origin::Database)
    }

    fn read(html: &str, origin: Origin) -> RichText {
        RichText { html: write(&canonical(parse(html), origin)), embeds: BTreeMap::new() }
    }

    /// Text without formatting. Its lines stay lines.
    ///
    /// ```
    /// # use noolara::rich_text::RichText;
    /// assert_eq!(RichText::from_plain_text("1 < 2\nand so on").source(), "<div>1 &lt; 2<br>and so on</div>");
    /// ```
    pub fn from_plain_text(text: &str) -> RichText {
        if text.is_empty() {
            return RichText::default();
        }
        let lines: Vec<String> = text.lines().map(escape_html).collect();
        RichText { html: format!("<div>{}</div>", lines.join("<br>")), embeds: BTreeMap::new() }
    }

    /// The HTML that is stored. It's **not for pages**: it may do harm, and it only has names where
    /// files and records are. [`render`](Self::render) is what makes HTML for pages.
    pub fn source(&self) -> &str {
        &self.html
    }

    /// Change the HTML that is stored.
    ///
    /// ```
    /// # use noolara::rich_text::RichText;
    /// let mut text = RichText::from("<div>Visit http://example.com</div>");
    /// text.edit(|html| html.replace("http://", "https://"));
    /// assert_eq!(text.source(), "<div>Visit https://example.com</div>");
    /// ```
    ///
    /// Files and records in it stay what they are. This also means that nothing may get into it
    /// that somebody else has written: they could show records that they aren't supposed to see.
    /// Such HTML has to become a text first, for [`append`](Self::append).
    pub fn edit(&mut self, change: impl FnOnce(&str) -> String) {
        self.html = Self::stored(&change(&self.html)).html;
    }

    /// Put another text at the end.
    pub fn append(&mut self, other: impl Into<RichText>) {
        let other = other.into();
        self.html.push_str(&other.html);
        self.embeds.extend(other.embeds);
    }

    /// Put a file or a record at the end.
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # async fn f(db: &Db, file: UploadedFile) -> Result<()> {
    /// let photo = App::current()?.storage().upload(db, file).await?;
    /// let mut text = RichText::from("<div>Look at this:</div>");
    /// text.embed(&photo)?;
    /// # Ok(()) }
    /// ```
    ///
    /// Inside of a text there can be an [`Embeddable::attachment_html`].
    pub fn embed<T: Embeddable>(&mut self, record: &T) -> Result<()> {
        let app = App::current()?;
        check::<T>(&app)?;
        let id = saved_key(record.id_value(), T::model_name(), "embed")?;
        let (key, embed) = (Key { model: T::model_name().into(), id: id.to_string() }, Embed::of(record));
        let attachment = settled(&app, &key, &embed, &Element::new(TAG));
        self.html.push_str(&write(&[Node::Element(attachment)]));
        self.embeds.insert(key, embed);
        Ok(())
    }

    /// Find the files and records that are in the text. Fields have done that already.
    pub async fn load(&mut self, db: &Db) -> Result<()> {
        super::embeds::load(db, &mut [self]).await
    }

    /// The text for people who can't see formatting, for example in a mail or a list of search
    /// results (`to_plain_text`).
    ///
    /// ```
    /// # use noolara::rich_text::RichText;
    /// let text = RichText::from("<div>To do:</div><ul><li>Buy <em>milk</em></li><li>Sleep</li></ul>");
    /// assert_eq!(text.to_plain_text(), "To do:\n\n• Buy milk\n• Sleep");
    /// ```
    pub fn to_plain_text(&self) -> String {
        plain_text(self)
    }

    /// Where the links in the text lead.
    pub fn links(&self) -> Vec<String> {
        fn collect(nodes: &[Node], links: &mut Vec<String>) {
            for node in nodes {
                let Node::Element(element) = node else { continue };
                if let Some(target) = element.get("href").filter(|target| element.name == "a" && !links.contains(target)) {
                    links.push(target);
                }
                collect(&element.children, links);
            }
        }
        let mut links = Vec::new();
        collect(&self.nodes(), &mut links);
        links
    }

    /// The records of a model that are in the text, or the files of
    /// [`Blob`](crate::storage::Blob). One that is there twice is twice among them.
    ///
    /// ```no_run
    /// use noolara::prelude::*;
    ///
    /// # #[derive(Model, Clone, Debug, Default)] struct Post { id: Id, body: HasRichText }
    /// # impl Model for Post {}
    /// # fn f(post: &Post) -> Result<()> {
    /// for photo in post.body.get()?.embedded::<Blob>().iter().filter(|file| file.is_image()) {
    ///     println!("{}: {}", photo.filename, photo.url()?);
    /// }
    /// # Ok(()) }
    /// ```
    pub fn embedded<T: Embeddable>(&self) -> Vec<&T> {
        let find = |attachment: &Element| match self.embeds.get(&Key::of(attachment)?)? {
            Embed::File(blob) => (&**blob as &dyn Any).downcast_ref(),
            Embed::Record(record) => record.record.downcast_ref(),
            Embed::Missing => None,
        };
        self.attachments().iter().filter_map(find).collect()
    }

    pub(super) fn nodes(&self) -> Vec<Node> {
        parse(&self.html)
    }

    pub(super) fn has_attachments(&self) -> bool {
        self.html.contains(&format!("<{TAG}"))
    }

    pub(super) fn attachments(&self) -> Vec<Element> {
        if self.has_attachments() { all(self.nodes()) } else { Vec::new() }
    }

    pub(super) fn what(&self, attachment: &Element) -> What<'_> {
        What::is(attachment, Key::of(attachment).and_then(|key| self.embeds.get(&key)))
    }

    /// Whether somebody has to look up what is in the text.
    pub(super) fn is_open(&self) -> bool {
        self.attachments().iter().any(|attachment| matches!(self.what(attachment), What::Unknown))
    }

    /// Give attachments that came with a token of a browser the name of their record.
    pub(super) fn verify(&mut self, app: &App) {
        if !self.html.contains(" sgid=\"") {
            return;
        }
        let mut nodes = self.nodes();
        replace(&mut nodes, &mut |attachment| {
            let Some(token) = attachment.get("sgid") else { return };
            attachment.remove("sgid");
            if let Some(id) = GlobalId::verify_with(app, super::attachment::ATTACHABLE, &token) {
                attachment.set("gid", &id.to_string());
            }
        });
        self.html = write(&nodes);
    }

    /// Leave out what a browser has said about records, now that they are known.
    pub(super) fn settle(&mut self, app: &App) {
        if !self.has_attachments() {
            return;
        }
        let mut nodes = self.nodes();
        replace(&mut nodes, &mut |attachment| {
            if let Some(key) = Key::of(attachment)
                && let Some(embed) = self.embeds.get(&key)
            {
                *attachment = settled(app, &key, embed, attachment);
            }
        });
        self.html = write(&nodes);
    }
}

/// HTML, for example from an editor or an import.
impl From<&str> for RichText {
    fn from(html: &str) -> Self {
        Self::read(html, Origin::Outside)
    }
}
impl From<String> for RichText {
    fn from(html: String) -> Self {
        html.as_str().into()
    }
}
impl From<&String> for RichText {
    fn from(html: &String) -> Self {
        html.as_str().into()
    }
}

impl Debug for RichText {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("RichText").field(&self.html).finish()
    }
}

impl PartialEq for RichText {
    fn eq(&self, other: &Self) -> bool {
        self.html == other.html
    }
}

/// Without words and pictures.
impl Blank for RichText {
    fn is_blank(&self) -> bool {
        const VISIBLE: [&str; 9] = [TAG, "img", "hr", "iframe", "video", "audio", "embed", "object", "svg"];
        fn is_blank(nodes: &[Node]) -> bool {
            nodes.iter().all(|node| match node {
                Node::Text(text) => decode(text).trim().is_empty(),
                Node::Element(element) => !VISIBLE.contains(&element.name.as_str()) && is_blank(&element.children),
                Node::Html(_) => false,
            })
        }
        self.html.is_empty() || is_blank(&self.nodes())
    }
}

/// The number of characters without formatting.
impl Length for RichText {
    fn length(&self) -> Option<usize> {
        Some(self.to_plain_text().chars().count())
    }
}

impl AsText for RichText {
    fn as_text(&self) -> Option<String> {
        Some(self.to_plain_text())
    }
}

/// From HTML.
impl<'de> Deserialize<'de> for RichText {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default().into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn html_and_text() {
        let text = RichText::from("<div>a<b>b</div>");
        assert_eq!((text.source(), format!("{text:?}")), ("<div>a<b>b</b></div>", "RichText(\"<div>a<b>b</b></div>\")".to_string()));
        assert_eq!(text, RichText::from("<div>a<b>b</b></div>"));
        assert_eq!(RichText::from_plain_text(""), RichText::default());
        assert_eq!(RichText::from_plain_text("a\r\n\nb\n").source(), "<div>a<br><br>b</div>");
        let mut text: RichText = serde_json::from_str("\"<p>x\"").unwrap();
        text.append("<p>y");
        assert_eq!((text.source(), text.length()), ("<p>x</p><p>y</p>", Some(4)));
        let links = RichText::from("<a href=\"/a?b=1&amp;c\">x</a><p><a href='/d'><b>y</b></a></p><a>z</a><a href=\"/d\">z</a>").links();
        assert_eq!(links, ["/a?b=1&c", "/d"]);
    }

    #[test]
    fn blank_texts() {
        for blank in ["", " ", "<div><br></div>", "<p>&nbsp;</p>\n", "<script>x</script>", "<ul><li></li></ul>"] {
            assert!(RichText::from(blank).is_blank(), "{blank}");
        }
        for present in ["x", "<img src=\"/a.png\">", "<div><action-text-attachment sgid=\"x\"></action-text-attachment></div>"] {
            assert!(!RichText::from(present).is_blank(), "{present}");
        }
    }
}
