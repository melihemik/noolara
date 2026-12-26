//! The fields of models that hold texts.

use super::content::RichText;
use super::view::TextValue;
use crate::error::{Error, Result};
use crate::http::Param;
use crate::record::key::Place;
use crate::record::validations::{AsText, Length};
use crate::support::Blank;
use crate::view::{offer, report_unloaded};
use serde::{Deserialize, Deserializer, Serialize, Serializer, ser};
use serde_json::Value as Json;
use std::fmt::{Debug, Formatter};
use std::sync::Arc;

/// Text with formatting and files (`has_rich_text :body`).
///
/// ```no_run
/// use noolara::prelude::*;
///
/// #[derive(Model, Debug, Clone, Default, Serialize)]
/// struct Post {
///     id: Id,
///     title: String,
///     #[validates(presence)]
///     body: HasRichText,
/// }
/// impl Model for Post {}
///
/// # async fn demo(db: &Db) -> noolara::Result<()> {
/// let mut post = Post { title: "Hello".into(), body: "<div>Hello <strong>world</strong></div>".into(), ..Default::default() };
/// post.save(db).await?;
///
/// let post = Post::query().includes("body").first_or_err(db).await?;
/// assert_eq!(post.body.get()?.to_plain_text(), "Hello world");
/// # Ok(()) }
/// ```
///
/// The text is in a table of the framework, so there is no column for it. Like an association, it
/// has to be loaded before [`get`](Self::get) and templates know what it is. See
/// [the module](super) for more.
#[derive(Clone)]
pub struct HasRichText {
    /// `None` if it isn't loaded.
    text: Option<RichText>,
    /// `None` if it isn't known.
    stored: Option<Stored>,
}

/// What the database has.
#[derive(Clone, Default)]
struct Stored {
    html: Arc<str>,
    /// Where it has that. `None` for a new record.
    place: Option<Place>,
}

/// The empty text of a new record.
impl Default for HasRichText {
    fn default() -> Self {
        HasRichText { text: Some(RichText::default()), stored: Some(Stored::default()) }
    }
}

impl HasRichText {
    /// The text, which may be empty, or an error if it isn't loaded.
    pub fn get(&self) -> Result<&RichText> {
        self.text.as_ref().ok_or_else(|| {
            Error::msg("HasRichText is not loaded: add `.includes(\"...\")` to the query, or call `record.load(db, \"...\")`")
        })
    }

    /// Write another text when the record is saved. An empty one removes the text.
    pub fn set(&mut self, text: impl Into<RichText>) {
        self.text = Some(text.into());
    }

    pub fn is_loaded(&self) -> bool {
        self.text.is_some()
    }

    /// For `#[serde(skip_serializing_if = "...")]`.
    pub fn is_unloaded(&self) -> bool {
        self.text.is_none()
    }

    /// Whether the next save writes something.
    pub fn has_changes(&self) -> bool {
        match (&self.text, &self.stored) {
            (Some(text), Some(stored)) => text.source() != &*stored.html,
            (text, _) => text.is_some(),
        }
    }

    #[doc(hidden)]
    pub fn unloaded() -> Self {
        HasRichText { text: None, stored: None }
    }

    #[doc(hidden)]
    pub fn assign(&mut self, param: Param<'_>) -> Result<()> {
        match param.value() {
            _ if param.file().is_some() => return Err(Error::BadRequest("expected a text, not a file".into())),
            Json::Null => self.set(""),
            // That's how forms write line breaks.
            Json::String(html) => self.set(html.replace("\r\n", "\n")),
            other => return Err(Error::BadRequest(format!("expected a text, not {other}"))),
        }
        Ok(())
    }

    /// The field is this one, whatever it was before. `None` stands for one of a new record, for
    /// which nothing is stored.
    pub(super) fn move_to(&mut self, place: Option<&Place>) {
        if place.is_none() {
            self.stored = Some(Stored::default());
        } else if self.stored.as_ref().is_some_and(|stored| stored.place.as_ref() != place) {
            self.stored = None;
        }
    }

    /// Whether this field may have to be written.
    pub(super) fn has_changes_in(&self, place: Option<&Place>) -> bool {
        let is_known = |stored: &Stored| stored.place.as_ref() == place;
        match &self.text {
            None => false,
            Some(text) if place.is_none() => !text.source().is_empty(),
            Some(_) => !self.stored.as_ref().is_some_and(is_known) || self.has_changes(),
        }
    }

    /// The text, now that it's loaded. One that isn't saved yet stays.
    pub(super) fn fill(&mut self, stored: RichText, place: Option<Place>) {
        let is_changed = self.has_changes_in(place.as_ref());
        self.stored = Some(Stored { html: stored.source().into(), place });
        if !is_changed {
            self.text = Some(stored);
        }
    }

    pub(super) fn text_mut(&mut self) -> Option<&mut RichText> {
        self.text.as_mut()
    }

    /// Whether it's unclear if the text differs from the one in the database.
    pub(super) fn needs_comparison(&self) -> bool {
        self.text.is_some() && self.stored.is_none()
    }

    /// It's in the database now.
    pub(super) fn mark_saved(&mut self, place: Place) {
        self.stored = self.text.as_ref().map(|text| Stored { html: text.source().into(), place: Some(place) });
    }
}

impl Debug for HasRichText {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match &self.text {
            Some(text) => f.debug_tuple("HasRichText").field(&text.source()).finish(),
            None => f.write_str("HasRichText(not loaded)"),
        }
    }
}

impl PartialEq for HasRichText {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text
    }
}

impl<T: Into<RichText>> From<T> for HasRichText {
    fn from(text: T) -> Self {
        HasRichText { text: Some(text.into()), stored: None }
    }
}

impl Blank for HasRichText {
    fn is_blank(&self) -> bool {
        self.text.as_ref().is_none_or(Blank::is_blank)
    }
}

impl Length for HasRichText {
    fn length(&self) -> Option<usize> {
        self.text.as_ref()?.length()
    }
}

impl AsText for HasRichText {
    fn as_text(&self) -> Option<String> {
        self.text.as_ref()?.as_text()
    }
}

/// From HTML. `null` is what stands for one that isn't loaded.
impl<'de> Deserialize<'de> for HasRichText {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Option::<RichText>::deserialize(deserializer)?.map_or_else(Self::unloaded, Self::from))
    }
}

/// As HTML for pages.
impl Serialize for RichText {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if offer::<S>(|| TextValue::of_text(self.clone())) {
            return serializer.serialize_unit();
        }
        serializer.serialize_str(&self.render().map_err(ser::Error::custom)?)
    }
}

impl Serialize for HasRichText {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match &self.text {
            Some(text) => text.serialize(serializer),
            None => {
                report_unloaded::<S>();
                serializer.serialize_none()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::{Id, Model};
    use noolara_macros::Model;

    #[derive(Model, Debug, Clone, Default)]
    struct Post {
        id: Id,
    }
    impl Model for Post {}

    #[test]
    fn what_has_changed() {
        let new = HasRichText::default();
        assert!(new.is_loaded() && !new.has_changes() && new.is_blank());

        let mut field = HasRichText::unloaded();
        assert!(!field.has_changes() && field.is_blank() && field.length().is_none());
        assert_eq!(format!("{field:?}"), "HasRichText(not loaded)");
        assert!(field.get().unwrap_err().to_string().starts_with("HasRichText is not loaded"));
        let place = |id: i64| Place::new(&Post { id: id.into() }, "body");
        field.set("<p>new");
        assert!(field.has_changes() && field.needs_comparison());
        field.fill(RichText::stored("<p>old</p>"), Some(place(1)));
        assert_eq!((field.get().unwrap().source(), field.has_changes()), ("<p>new</p>", true));
        field.set("<p>old</p>");
        assert!(!field.has_changes());
        field.set("<p>newer</p>");
        field.mark_saved(place(1));
        assert!(!field.has_changes() && field.length() == Some(5));

        let mut other = HasRichText::unloaded();
        other.fill(RichText::stored("<p>old</p>"), Some(place(2)));
        assert_eq!((other.has_changes(), format!("{other:?}")), (false, "HasRichText(\"<p>old</p>\")".to_string()));
        assert!(HasRichText::from("").has_changes(), "that may clear a text");
        let read = |json: &str| serde_json::from_str::<HasRichText>(json).unwrap();
        assert!(read("null").is_unloaded() && read("\"<p>x\"") == "<p>x</p>".into());
    }

    #[test]
    fn copies() {
        let (first, second) = (Post { id: 1.into() }, Post { id: 2.into() });
        let (here, there, title) = (Place::new(&first, "body"), Place::new(&second, "body"), Place::new(&first, "title"));
        let mut field = HasRichText::unloaded();
        field.fill(RichText::stored("<p>x</p>"), Some(here.clone()));
        assert!(!field.has_changes_in(Some(&here)));
        assert!([Some(&there), Some(&title), None].into_iter().all(|place| field.has_changes_in(place)));

        let mut copy = field.clone();
        copy.move_to(Some(&here));
        assert!(!copy.needs_comparison());
        copy.move_to(Some(&there));
        assert!(copy.needs_comparison());
        copy.fill(RichText::stored("<p>y</p>"), Some(there.clone()));
        assert_eq!((copy.get().unwrap().source(), copy.has_changes()), ("<p>x</p>", true));
        field.move_to(None);
        assert!(!field.needs_comparison() && field.has_changes());

        // An empty one, too.
        assert!(HasRichText::default().has_changes_in(Some(&here)) && !HasRichText::default().has_changes_in(None));
        assert!(!HasRichText::unloaded().has_changes_in(Some(&here)));
    }
}
