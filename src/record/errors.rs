//! Validation messages by attribute (`ActiveModel::Errors`).

use crate::i18n::interpolate;
use crate::support::current;
use serde::Serialize;
use serde::ser::SerializeMap;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ErrorEntry {
    pub attribute: String,
    /// What is wrong in a form for programs: `blank`, `too_short`, `taken`, ...
    pub kind: String,
    pub message: String,
    /// Which of the associated records it is about, for attributes like `comments.body`. The
    /// first is 0.
    pub position: Option<usize>,
}

/// The validation errors of a record.
///
/// Messages come from the translations of the current request: see
/// [`I18n::error_message`](crate::i18n::I18n::error_message) for where they are looked up.
///
/// ```
/// use noolara::record::Errors;
/// let mut errors = Errors::new();
/// errors.add_kind("title", "blank");
/// errors.add("published_at", "is on a weekend");
/// errors.add("base", "Nothing works today");
/// assert_eq!(errors.full_messages(), ["Title can't be blank", "Published at is on a weekend", "Nothing works today"]);
/// ```
#[derive(Debug, Clone, Default)]
pub struct Errors {
    /// The model the errors are about, for messages and names of its own.
    model: Option<String>,
    context: String,
    entries: Vec<ErrorEntry>,
}

impl Errors {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn of_model(name: String, context: &str) -> Self {
        Errors { model: Some(name), context: context.to_string(), entries: Vec::new() }
    }

    /// The model that the errors are about: `"blog_post"`.
    pub(crate) fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    /// What the record is validated for: `"create"`, `"update"`, or the context given to
    /// [`Record::save_in`](crate::record::Record::save_in).
    pub fn context(&self) -> &str {
        &self.context
    }

    /// Add a message of your own. The attribute `"base"` stands for the record as a whole.
    pub fn add(&mut self, attribute: &str, message: impl Into<String>) {
        self.push(ErrorEntry { attribute: attribute.into(), kind: "invalid".into(), message: message.into(), position: None });
    }

    /// Add an error by its kind, with the message from the translations:
    /// `errors.add_kind("title", "blank")`.
    pub fn add_kind(&mut self, attribute: &str, kind: &str) {
        self.add_kind_with(attribute, kind, &[]);
    }

    /// Like [`Errors::add_kind`], with values for the message:
    /// `errors.add_kind_with("title", "too_short", &[("count", "3")])`.
    pub fn add_kind_with(&mut self, attribute: &str, kind: &str, values: &[(&str, &str)]) {
        let (i18n, locale) = current::translations();
        let message = i18n.error_message(&locale, self.model.as_deref(), attribute, kind, values);
        self.push(ErrorEntry { attribute: attribute.into(), kind: kind.into(), message, position: None });
    }

    /// Add an error with the message of the validation, or the usual one.
    pub(crate) fn report(&mut self, attribute: &str, kind: &str, message: Option<&str>, values: &[(&str, &str)]) {
        let Some(message) = message else { return self.add_kind_with(attribute, kind, values) };
        self.push(ErrorEntry { attribute: attribute.into(), kind: kind.into(), message: interpolate(message, values), position: None });
    }

    pub fn push(&mut self, error: ErrorEntry) {
        self.entries.push(error);
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Messages for one attribute: `errors[:title]`.
    pub fn on(&self, attribute: &str) -> Vec<String> {
        self.entries.iter().filter(|e| e.attribute == attribute).map(|e| e.message.clone()).collect()
    }

    /// Whether the attribute has any error.
    pub fn includes(&self, attribute: &str) -> bool {
        self.entries.iter().any(|e| e.attribute == attribute)
    }

    /// Whether the attribute has an error of the given kind (`errors.of_kind?`).
    pub fn has_kind(&self, attribute: &str, kind: &str) -> bool {
        self.entries.iter().any(|e| e.attribute == attribute && e.kind == kind)
    }

    pub fn iter(&self) -> std::slice::Iter<'_, ErrorEntry> {
        self.entries.iter()
    }

    /// The attributes that have errors, in order of first appearance.
    pub fn attributes(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for e in &self.entries {
            if !out.contains(&e.attribute) {
                out.push(e.attribute.clone());
            }
        }
        out
    }

    pub(crate) fn human_attribute_name(&self, attribute: &str) -> String {
        let (i18n, locale) = current::translations();
        i18n.human_attribute_name(&locale, self.model.as_deref(), attribute)
    }

    fn full_message(&self, error: &ErrorEntry) -> String {
        if error.attribute == "base" {
            return error.message.clone();
        }
        let (i18n, locale) = current::translations();
        let attribute = self.human_attribute_name(&error.attribute);
        i18n.t_or(&locale, "errors.format", "%{attribute} %{message}", &[("attribute", &attribute), ("message", &error.message)])
    }

    /// `["Title can't be blank", "Body is too short (minimum is 10 characters)"]`
    pub fn full_messages(&self) -> Vec<String> {
        self.entries.iter().map(|e| self.full_message(e)).collect()
    }

    pub fn full_messages_for(&self, attribute: &str) -> Vec<String> {
        self.entries.iter().filter(|e| e.attribute == attribute).map(|e| self.full_message(e)).collect()
    }

    /// The errors of an associated record, with the names that its attributes have there:
    /// `comments.body` of the second comment is `body`.
    pub(crate) fn of_child(&self, association: &str, position: Option<usize>, model: Option<String>) -> Errors {
        let entries = self.entries.iter().filter(|error| position.is_none() || error.position == position);
        let own = entries.filter_map(|error| {
            let attribute = error.attribute.strip_prefix(association)?.strip_prefix('.')?;
            Some(ErrorEntry { attribute: attribute.into(), position: None, ..error.clone() })
        });
        Errors { model, context: self.context.clone(), entries: own.collect() }
    }

    /// Take back what has been said about an attribute.
    pub fn remove(&mut self, attribute: &str) {
        self.entries.retain(|error| error.attribute != attribute);
    }

    /// Drop all errors about an attribute except for the first one.
    pub(crate) fn keep_first(&mut self, attribute: &str) {
        let mut is_first = true;
        self.entries.retain(|error| error.attribute != attribute || std::mem::take(&mut is_first));
    }

    /// Append all errors of `other`.
    pub fn merge(&mut self, other: Errors) {
        self.entries.extend(other.entries);
    }

    /// Errors as JSON: `{"title": ["can't be blank"]}`.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or_default()
    }
}

impl PartialEq for Errors {
    fn eq(&self, other: &Self) -> bool {
        self.entries == other.entries
    }
}

impl IntoIterator for Errors {
    type Item = ErrorEntry;
    type IntoIter = std::vec::IntoIter<ErrorEntry>;
    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

impl<'a> IntoIterator for &'a Errors {
    type Item = &'a ErrorEntry;
    type IntoIter = std::slice::Iter<'a, ErrorEntry>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl Serialize for Errors {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        if crate::view::offer::<S>(|| minijinja::Value::from_object(self.clone())) {
            return s.serialize_unit();
        }
        let attributes = self.attributes();
        let mut map = s.serialize_map(Some(attributes.len()))?;
        for attribute in attributes {
            map.serialize_entry(&attribute, &self.on(&attribute))?;
        }
        map.end()
    }
}

impl std::fmt::Display for Errors {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.full_messages().join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::I18n;

    #[test]
    fn messages() {
        let mut e = Errors::new();
        e.add_kind("title", "blank");
        e.add_kind("author_id", "required");
        e.add("base", "Something went wrong");
        assert_eq!(e.full_messages(), ["Title can't be blank", "Author must exist", "Something went wrong"]);
        assert_eq!(e.on("title"), ["can't be blank"]);
        assert!(e.has_kind("title", "blank") && !e.has_kind("title", "taken"));
        assert_eq!(e.to_json()["author_id"][0], "must exist");
    }

    #[tokio::test]
    async fn messages_follow_the_locale() {
        let mut i18n = I18n::new("en");
        i18n.add_translations("tr", serde_json::json!({"activerecord": {"attributes": {"post": {"title": "Başlık"}}}}));
        let region = current::Region { locale: "tr".into(), ..Default::default() };
        current::scope_with(current::Surroundings { i18n: i18n.into(), region, ..Default::default() }, async {
            let mut e = Errors::of_model("post".into(), "create");
            e.add_kind_with("title", "too_short", &[("count", "3")]);
            e.report("title", "blank", Some("%{count} kere boş"), &[("count", "2")]);
            assert_eq!(e.full_messages(), ["Başlık çok kısa (en az 3 karakter olmalı)", "Başlık 2 kere boş"]);
        })
        .await;
    }
}
