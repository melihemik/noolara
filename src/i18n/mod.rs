//! Internationalization (`I18n.t`, `I18n.l`) with locale files in
//! `config/locales/*.{yml,yaml,toml,json}`. English and Turkish defaults are built in.
//!
//! ```
//! use noolara::i18n::I18n;
//! let mut i18n = I18n::new("en");
//! i18n.add_translations("en", serde_json::json!({
//!     "greeting": "Hello, %{name}!",
//!     "inbox": {"one": "1 message", "other": "%{count} messages"}
//! }));
//! assert_eq!(i18n.t("en", "greeting", &[("name", "Ada")]), "Hello, Ada!");
//! assert_eq!(i18n.t("en", "inbox", &[("count", "3")]), "3 messages");
//! assert_eq!(i18n.t("tr", "date.formats.default", &[]), "%d.%m.%Y");
//! ```

use crate::error::{Error, Result};
use crate::support::{current, humanize};
use chrono::{DateTime, Datelike, Utc};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::path::Path;

const BUILT_IN: [&str; 2] = [include_str!("locales/en.yml"), include_str!("locales/tr.yml")];

/// A translation store.
#[derive(Debug, Clone)]
pub struct I18n {
    default_locale: String,
    available: Vec<String>,
    store: HashMap<String, Value>,
}

fn deep_merge(base: &mut Value, overlay: Value) {
    match (base, overlay) {
        (Value::Object(b), Value::Object(o)) => {
            for (k, v) in o {
                match b.get_mut(&k) {
                    Some(existing) => deep_merge(existing, v),
                    None => {
                        b.insert(k, v);
                    }
                }
            }
        }
        (b, o) => *b = o,
    }
}

impl I18n {
    /// A store with the built-in English and Turkish translations.
    pub fn new(default_locale: &str) -> Self {
        let mut i = I18n { default_locale: default_locale.to_string(), available: Vec::new(), store: HashMap::new() };
        for locale in BUILT_IN {
            i.add_document(serde_yaml::from_str(locale).expect("built-in locales parse"));
        }
        i
    }

    pub fn default_locale(&self) -> &str {
        &self.default_locale
    }

    pub fn set_default_locale(&mut self, locale: &str) {
        self.default_locale = locale.to_string();
    }

    /// Restrict accepted locales (e.g. for `?locale=` switching).
    pub fn set_available_locales(&mut self, locales: Vec<String>) {
        self.available = locales;
    }

    pub fn available_locales(&self) -> Vec<String> {
        if self.available.is_empty() {
            let mut v: Vec<String> = self.store.keys().cloned().collect();
            v.sort();
            v
        } else {
            self.available.clone()
        }
    }

    pub fn is_available(&self, locale: &str) -> bool {
        self.available_locales().iter().any(|l| l == locale)
    }

    /// Merge translations for one locale.
    pub fn add_translations(&mut self, locale: &str, tree: Value) {
        let entry = self.store.entry(locale.to_string()).or_insert_with(|| Value::Object(Map::new()));
        deep_merge(entry, tree);
    }

    /// Merge a document whose top-level keys are locales (`{"en": {...}, "tr": {...}}`).
    pub fn add_document(&mut self, doc: Value) {
        if let Value::Object(m) = doc {
            for (locale, tree) in m {
                self.add_translations(&locale, tree);
            }
        }
    }

    /// Load every locale file in a directory (recursively).
    pub fn load_dir(&mut self, dir: &Path) -> Result<()> {
        if !dir.exists() {
            return Ok(());
        }
        let mut entries: Vec<_> = std::fs::read_dir(dir)?.filter_map(|e| e.ok()).map(|e| e.path()).collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                self.load_dir(&path)?;
                continue;
            }
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            let raw = std::fs::read_to_string(&path)?;
            let doc: Value = match ext {
                "yml" | "yaml" => serde_yaml::from_str(&raw).map_err(|e| Error::Config(format!("{}: {e}", path.display())))?,
                "toml" => {
                    let t: toml::Value = toml::from_str(&raw).map_err(|e| Error::Config(format!("{}: {e}", path.display())))?;
                    serde_json::to_value(t)?
                }
                "json" => serde_json::from_str(&raw)?,
                _ => continue,
            };
            self.add_document(doc);
        }
        Ok(())
    }

    fn lookup(&self, locale: &str, key: &str) -> Option<&Value> {
        let mut cur = self.store.get(locale)?;
        for part in key.split('.') {
            cur = match cur {
                Value::Object(m) => m.get(part)?,
                Value::Array(a) => a.get(part.parse::<usize>().ok()?)?,
                _ => return None,
            };
        }
        Some(cur)
    }

    /// Raw lookup with fallback to the default locale.
    pub fn lookup_value(&self, locale: &str, key: &str) -> Option<&Value> {
        self.lookup(locale, key).or_else(|| self.lookup(&self.default_locale, key))
    }

    /// Translate, returning `None` when missing.
    pub fn translate(&self, locale: &str, key: &str, vars: &[(&str, &str)]) -> Option<String> {
        self.find(locale, key, vars).or_else(|| self.find(&self.default_locale, key, vars))
    }

    /// Translate in exactly this locale.
    fn find(&self, locale: &str, key: &str, vars: &[(&str, &str)]) -> Option<String> {
        let template = match self.lookup(locale, key)? {
            Value::String(s) => s.clone(),
            Value::Object(forms) => {
                // Pluralization: pick zero/one/other based on `count`.
                let count = vars.iter().find(|(k, _)| *k == "count").and_then(|(_, v)| v.parse::<f64>().ok())?;
                let form = if count == 0.0 && forms.contains_key("zero") {
                    "zero"
                } else if count == 1.0 {
                    "one"
                } else {
                    "other"
                };
                forms.get(form).or_else(|| forms.get("other"))?.as_str()?.to_string()
            }
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            _ => return None,
        };
        Some(interpolate(&template, vars))
    }

    /// The first of several keys that is translated: all of them in the locale itself, then in
    /// the default locale, then in English.
    fn first_of(&self, locale: &str, keys: &[String], vars: &[(&str, &str)]) -> Option<String> {
        [locale, &self.default_locale, "en"].iter().find_map(|locale| keys.iter().find_map(|key| self.find(locale, key, vars)))
    }

    /// The message of a validation error. Like in Rails, there can be one for an attribute of a
    /// model (`activerecord.errors.models.post.attributes.title.blank`), for a model
    /// (`activerecord.errors.models.post.blank`), for an attribute of any model
    /// (`errors.attributes.title.blank`) and in general (`errors.messages.blank`).
    pub fn error_message(&self, locale: &str, model: Option<&str>, attribute: &str, kind: &str, vars: &[(&str, &str)]) -> String {
        let mut keys = Vec::with_capacity(5);
        if let Some(model) = model {
            keys.push(format!("activerecord.errors.models.{model}.attributes.{attribute}.{kind}"));
            keys.push(format!("activerecord.errors.models.{model}.{kind}"));
        }
        keys.push(format!("activerecord.errors.messages.{kind}"));
        keys.push(format!("errors.attributes.{attribute}.{kind}"));
        keys.push(format!("errors.messages.{kind}"));
        self.first_of(locale, &keys, vars).unwrap_or_else(|| kind.replace('_', " "))
    }

    /// The name of an attribute for people: `activerecord.attributes.post.title`, or "Title".
    pub fn human_attribute_name(&self, locale: &str, model: Option<&str>, attribute: &str) -> String {
        let mut keys: Vec<String> = model.map(|model| format!("activerecord.attributes.{model}.{attribute}")).into_iter().collect();
        keys.push(format!("attributes.{attribute}"));
        self.first_of(locale, &keys, &[]).unwrap_or_else(|| humanize(&attribute.replace('.', "_")))
    }

    /// The name of a model for people: `activerecord.models.post` (with `one` and `other`), or
    /// "Post".
    pub fn human_model_name(&self, locale: &str, model: &str, count: i64) -> String {
        let count = count.to_string();
        self.first_of(locale, &[format!("activerecord.models.{model}")], &[("count", &count)]).unwrap_or_else(|| humanize(model))
    }

    /// `I18n.t(key, **vars)` – a "translation missing" marker when not found.
    pub fn t(&self, locale: &str, key: &str, vars: &[(&str, &str)]) -> String {
        self.translate(locale, key, vars).unwrap_or_else(|| format!("translation missing: {locale}.{key}"))
    }

    /// Translate with a default value.
    pub fn t_or(&self, locale: &str, key: &str, default: &str, vars: &[(&str, &str)]) -> String {
        self.translate(locale, key, vars).unwrap_or_else(|| interpolate(default, vars))
    }

    /// `I18n.l(time, format: :short)` – localized `strftime` with month/day names.
    pub fn localize(&self, locale: &str, time: &DateTime<Utc>, format: &str) -> String {
        let fmt = self.translate(locale, &format!("time.formats.{format}"), &[]).unwrap_or_else(|| format.to_string());
        self.strftime(locale, time, &fmt)
    }

    /// `I18n.l(date, format:)` using `date.formats.*`.
    pub fn localize_date(&self, locale: &str, time: &DateTime<Utc>, format: &str) -> String {
        let fmt = self.translate(locale, &format!("date.formats.{format}"), &[]).unwrap_or_else(|| format.to_string());
        self.strftime(locale, time, &fmt)
    }

    fn strftime(&self, locale: &str, time: &DateTime<Utc>, format: &str) -> String {
        let (month, day) = (time.month() as usize, time.weekday().num_days_from_sunday() as usize);
        let names =
            [("%B", "month_names", month), ("%b", "abbr_month_names", month), ("%A", "day_names", day), ("%a", "abbr_day_names", day)];
        let mut format = format.to_string();
        for (specifier, key, index) in names {
            let name = self.lookup_value(locale, &format!("date.{key}")).and_then(|names| names.get(index)?.as_str());
            if let Some(name) = name {
                format = format.replace(specifier, name);
            }
        }
        time.format(&format).to_string()
    }
}

/// Translate in the locale of the current request or job, for code without a `Context`:
/// `i18n::t("mail.welcome", &[("name", "Ada")])`.
pub fn t(key: &str, vars: &[(&str, &str)]) -> String {
    let (i18n, locale) = current::translations();
    i18n.t(&locale, key, vars)
}

/// The locale of the current request or job.
pub fn locale() -> String {
    current::translations().1
}

/// A message from `errors.messages` in the current locale.
pub(crate) fn error_message(kind: &str, vars: &[(&str, &str)]) -> String {
    let (i18n, locale) = current::translations();
    i18n.error_message(&locale, None, "base", kind, vars)
}

/// Replace `%{name}` placeholders.
pub fn interpolate(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = template.to_string();
    for (k, v) in vars {
        out = out.replace(&format!("%{{{k}}}"), v);
    }
    out
}

/// Pick the best locale from an `Accept-Language` header.
pub fn negotiate_locale(header: &str, available: &[String]) -> Option<String> {
    let mut langs: Vec<(String, f32)> = header
        .split(',')
        .filter_map(|part| {
            let mut it = part.trim().split(';');
            let tag = it.next()?.trim().to_lowercase();
            let q = it.find_map(|p| p.trim().strip_prefix("q=").and_then(|q| q.parse::<f32>().ok())).unwrap_or(1.0);
            Some((tag, q))
        })
        .collect();
    langs.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    for (tag, _) in langs {
        if let Some(l) = available.iter().find(|l| l.to_lowercase() == tag) {
            return Some(l.clone());
        }
        let primary = tag.split('-').next().unwrap_or("");
        if let Some(l) = available.iter().find(|l| l.to_lowercase() == primary) {
            return Some(l.clone());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn translations() {
        let mut i = I18n::new("en");
        i.add_document(serde_yaml::from_str("tr:\n  hello: \"Merhaba %{name}\"\nen:\n  hello: \"Hello %{name}\"\n  only_en: x").unwrap());
        assert_eq!(i.t("tr", "hello", &[("name", "Melih")]), "Merhaba Melih");
        assert_eq!(i.t("tr", "only_en", &[]), "x");
        assert_eq!(i.t("en", "nope", &[]), "translation missing: en.nope");
        assert_eq!(i.t("tr", "helpers.submit.create", &[("model", "Yazı")]), "Yazı Oluştur");
        let t = Utc.with_ymd_and_hms(2026, 12, 19, 10, 30, 0).unwrap();
        assert_eq!(i.localize_date("tr", &t, "long"), "19 Aralık 2026");
        assert_eq!(i.localize_date("en", &t, "long"), "December 19, 2026");
        assert_eq!(i.localize("tr", &t, "short"), "19 Ara 10:30");
        assert_eq!(i.localize("tr", &t, "%a"), "Cmt");
    }

    #[test]
    fn names_and_messages_of_models() {
        let mut i = I18n::new("en");
        let blank = |i: &I18n, locale, attribute| i.error_message(locale, Some("post"), attribute, "blank", &[]);
        i.add_document(serde_json::json!({
            "en": {"activerecord": {"errors": {"models": {"post": {"attributes": {"title": {"blank": "needs some words"}}}}}}},
            "tr": {"activerecord": {
                "models": {"post": {"one": "Yazı", "other": "Yazılar"}},
                "attributes": {"post": {"title": "Başlık"}},
            }},
        }));
        assert_eq!(blank(&i, "en", "title"), "needs some words");
        assert_eq!(blank(&i, "en", "body"), "can't be blank");
        assert_eq!(blank(&i, "tr", "title"), "boş bırakılamaz", "a general message in the locale beats a special one in another");
        assert_eq!(i.error_message("tr", None, "title", "too_short", &[("count", "3")]), "çok kısa (en az 3 karakter olmalı)");
        assert_eq!(i.error_message("en", None, "title", "too_short", &[("count", "1")]), "is too short (minimum is 1 character)");
        assert_eq!(i.error_message("de", None, "x", "not_a_palindrome", &[]), "not a palindrome");
        assert_eq!(i.human_attribute_name("tr", Some("post"), "title"), "Başlık");
        assert_eq!(i.human_attribute_name("en", Some("post"), "published_at"), "Published at");
        assert_eq!((i.human_model_name("tr", "post", 2), i.human_model_name("en", "blog_post", 1)), ("Yazılar".into(), "Blog post".into()));
    }

    #[test]
    fn locale_files_and_negotiation() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("tr.toml"), "[tr.posts]\ncreated = \"Yazı oluşturuldu\"\n").unwrap();
        std::fs::write(dir.path().join("en.yml"), "en:\n  posts:\n    created: Post created\n").unwrap();
        let mut i = I18n::new("en");
        i.load_dir(dir.path()).unwrap();
        assert_eq!(i.t("tr", "posts.created", &[]), "Yazı oluşturuldu");
        assert_eq!(i.t("en", "posts.created", &[]), "Post created");
        let avail = vec!["en".to_string(), "tr".to_string()];
        assert_eq!(negotiate_locale("tr-TR,tr;q=0.9,en;q=0.8", &avail).as_deref(), Some("tr"));
        assert_eq!(negotiate_locale("de;q=0.9, en;q=0.5", &avail).as_deref(), Some("en"));
        assert_eq!(negotiate_locale("de", &avail), None);
    }
}
