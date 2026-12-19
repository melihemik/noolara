//! `ActiveModel::Errors`: validation messages keyed by attribute.

use crate::support::inflector::humanize;
use serde::Serialize;
use serde::ser::SerializeMap;

#[derive(Debug, Clone, PartialEq)]
pub struct ErrorEntry {
    pub attribute: String,
    /// Machine-readable kind (`blank`, `too_short`, `taken`, ...), usable as an i18n key.
    pub kind: String,
    pub message: String,
}

/// A collection of validation errors.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Errors {
    entries: Vec<ErrorEntry>,
}

impl Errors {
    pub fn new() -> Self {
        Self::default()
    }

    /// `errors.add(:title, "is invalid")`. Use `"base"` for errors not tied to an attribute.
    pub fn add(&mut self, attribute: &str, message: impl Into<String>) {
        self.add_kind(attribute, "invalid", message);
    }

    pub fn add_kind(&mut self, attribute: &str, kind: &str, message: impl Into<String>) {
        self.entries.push(ErrorEntry { attribute: attribute.to_string(), kind: kind.to_string(), message: message.into() });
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

    /// Whether the attribute has an error of the given kind.
    pub fn has_kind(&self, attribute: &str, kind: &str) -> bool {
        self.entries.iter().any(|e| e.attribute == attribute && e.kind == kind)
    }

    pub fn iter(&self) -> impl Iterator<Item = &ErrorEntry> {
        self.entries.iter()
    }

    /// Attribute names that have errors, in order of first appearance.
    pub fn attributes(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for e in &self.entries {
            if !out.contains(&e.attribute) {
                out.push(e.attribute.clone());
            }
        }
        out
    }

    fn full_message(e: &ErrorEntry) -> String {
        if e.attribute == "base" { e.message.clone() } else { format!("{} {}", humanize(&e.attribute), e.message) }
    }

    /// `["Title can't be blank", "Body is too short (minimum is 10 characters)"]`
    pub fn full_messages(&self) -> Vec<String> {
        self.entries.iter().map(Self::full_message).collect()
    }

    pub fn full_messages_for(&self, attribute: &str) -> Vec<String> {
        self.entries.iter().filter(|e| e.attribute == attribute).map(Self::full_message).collect()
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

impl Serialize for Errors {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let attrs = self.attributes();
        let mut map = s.serialize_map(Some(attrs.len()))?;
        for a in attrs {
            map.serialize_entry(&a, &self.on(&a))?;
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

    #[test]
    fn messages() {
        let mut e = Errors::new();
        e.add_kind("title", "blank", "can't be blank");
        e.add_kind("author_id", "blank", "must exist");
        e.add("base", "Something went wrong");
        assert_eq!(e.full_messages(), vec!["Title can't be blank", "Author must exist", "Something went wrong"]);
        assert_eq!(e.on("title"), vec!["can't be blank"]);
        assert!(e.has_kind("title", "blank"));
        assert_eq!(e.to_json()["author_id"][0], "must exist");
    }
}
