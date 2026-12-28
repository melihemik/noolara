//! Internationalization (`I18n.t`, `I18n.l`) with locale files in
//! `config/locales/*.{yml,yaml,toml,json}`. English and Turkish defaults are built in.
//!
//! In development, the files are read again as soon as they change.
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

mod translations;

use crate::app::Root;
use crate::error::{Error, Result};
use crate::security::sha256_hex;
use crate::support::{current, humanize};
use chrono::{DateTime, Datelike, TimeZone, Timelike};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::fmt::Display;
use std::future::Future;
use std::path::Path;
use std::sync::OnceLock;
pub(crate) use translations::{Setup, Translations};

const BUILT_IN: [&str; 2] = [include_str!("locales/en.yml"), include_str!("locales/tr.yml")];

/// A translation store.
#[derive(Debug, Clone)]
pub struct I18n {
    default_locale: String,
    available: Vec<String>,
    store: HashMap<String, Value>,
    fingerprint: OnceLock<String>,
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
        let mut i18n =
            I18n { default_locale: default_locale.to_string(), available: Vec::new(), store: HashMap::new(), fingerprint: OnceLock::new() };
        for locale in BUILT_IN {
            i18n.add_document(serde_yaml::from_str(locale).expect("built-in locales parse"));
        }
        i18n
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
        self.fingerprint.take();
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
        self.load(&Root::Dir(dir.into()))
    }

    pub(crate) fn load(&mut self, root: &Root) -> Result<()> {
        for name in root.list() {
            let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension);
            let Some(file) = root.find(&name).filter(|_| ["yml", "yaml", "toml", "json"].contains(&extension)) else { continue };
            let mistake = |e: &dyn Display| Error::Config(format!("{}: {e}", file.place(&name)));
            let text = file.read_text().map_err(|e| mistake(&e))?;
            self.add_document(match extension {
                "toml" => serde_json::to_value(text.parse::<toml::Table>().map_err(|e| mistake(&e))?)?,
                "json" => serde_json::from_str(&text).map_err(|e| mistake(&e))?,
                _ => serde_yaml::from_str(&text).map_err(|e| mistake(&e))?,
            });
        }
        Ok(())
    }

    /// Something that is different for other translations.
    pub(crate) fn fingerprint(&self) -> &str {
        self.fingerprint.get_or_init(|| {
            let sorted: BTreeMap<_, _> = self.store.iter().collect();
            sha256_hex(serde_json::to_string(&sorted).unwrap_or_default())
        })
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
    pub(crate) fn first_of(&self, locale: &str, keys: &[String], vars: &[(&str, &str)]) -> Option<String> {
        [locale, &self.default_locale, "en"].iter().find_map(|locale| keys.iter().find_map(|key| self.find(locale, key, vars)))
    }

    /// The message of a validation error. Like in Rails, there can be one for an attribute of a
    /// model (`activerecord.errors.models.post.attributes.title.blank`), for a model
    /// (`activerecord.errors.models.post.blank`), for an attribute of any model
    /// (`errors.attributes.title.blank`) and in general (`errors.messages.blank`).
    pub fn error_message(&self, locale: &str, model: Option<&str>, attribute: &str, kind: &str, vars: &[(&str, &str)]) -> String {
        let mut keys = Vec::with_capacity(5);
        for model in model.into_iter().flat_map(names_of) {
            keys.push(format!("activerecord.errors.models.{model}.attributes.{attribute}.{kind}"));
            keys.push(format!("activerecord.errors.models.{model}.{kind}"));
        }
        keys.push(format!("activerecord.errors.messages.{kind}"));
        keys.push(format!("errors.attributes.{attribute}.{kind}"));
        keys.push(format!("errors.messages.{kind}"));
        self.first_of(locale, &keys, vars).unwrap_or_else(|| kind.replace('_', " "))
    }

    /// The name of an attribute for people: `activerecord.attributes.post.title`, or "Title".
    ///
    /// Models with a namespace are called `shop/product`. If there is nothing under this name, it's
    /// that of a `product`, here and for all the other texts about models.
    pub fn human_attribute_name(&self, locale: &str, model: Option<&str>, attribute: &str) -> String {
        let models = model.into_iter().flat_map(names_of);
        let mut keys: Vec<String> = models.map(|model| format!("activerecord.attributes.{model}.{attribute}")).collect();
        keys.push(format!("attributes.{attribute}"));
        self.first_of(locale, &keys, &[]).unwrap_or_else(|| humanize(&attribute.replace('.', "_")))
    }

    /// The name of a model for people: `activerecord.models.post` (with `one` and `other`), or
    /// "Post".
    pub fn human_model_name(&self, locale: &str, model: &str, count: i64) -> String {
        let count = count.to_string();
        let keys: Vec<String> = names_of(model).map(|model| format!("activerecord.models.{model}")).collect();
        let own = names_of(model).last().unwrap_or_default();
        self.first_of(locale, &keys, &[("count", &count)]).unwrap_or_else(|| humanize(own))
    }

    /// `I18n.t(key, **vars)` – a "translation missing" marker when not found.
    pub fn t(&self, locale: &str, key: &str, vars: &[(&str, &str)]) -> String {
        self.translate(locale, key, vars).unwrap_or_else(|| format!("translation missing: {locale}.{key}"))
    }

    /// Translate with a default value.
    pub fn t_or(&self, locale: &str, key: &str, default: &str, vars: &[(&str, &str)]) -> String {
        self.translate(locale, key, vars).unwrap_or_else(|| interpolate(default, vars))
    }

    /// `I18n.l(time, format: :short)`: a format from `time.formats`, or a pattern like
    /// `"%d %B %Y"`. Months and days have their names in the language.
    ///
    /// ```
    /// use noolara::i18n::I18n;
    /// use noolara::prelude::*;
    ///
    /// let time = "2026-12-24T18:30:00Z".parse::<DateTime<Utc>>().unwrap();
    /// assert_eq!(I18n::new("tr").localize("tr", &time, "%-d %B %H:%M"), "24 Aralık 18:30");
    /// let there = time.with_timezone(&Tz::Europe__Istanbul);
    /// assert_eq!(I18n::new("tr").localize("tr", &there, "%-d %B %H:%M"), "24 Aralık 21:30");
    /// ```
    pub fn localize<Z: TimeZone<Offset: Display>>(&self, locale: &str, time: &DateTime<Z>, format: &str) -> String {
        self.write_time(locale, time, "time", format)
    }

    /// `I18n.l(date, format:)` using `date.formats`.
    pub fn localize_date<Z: TimeZone<Offset: Display>>(&self, locale: &str, time: &DateTime<Z>, format: &str) -> String {
        self.write_time(locale, time, "date", format)
    }

    fn write_time<Z: TimeZone<Offset: Display>>(&self, locale: &str, time: &DateTime<Z>, kind: &str, format: &str) -> String {
        if format.contains('%') {
            return self.strftime(locale, time, format);
        }
        match self.translate(locale, &format!("{kind}.formats.{format}"), &[]) {
            Some(pattern) => self.strftime(locale, time, &pattern),
            None => format!("translation missing: {locale}.{kind}.formats.{format}"),
        }
    }

    /// Like `strftime`, with names from the translations. A pattern that makes no sense is
    /// returned as it is.
    fn strftime<Z: TimeZone<Offset: Display>>(&self, locale: &str, time: &DateTime<Z>, pattern: &str) -> String {
        let (month, day) = (time.month() as usize, time.weekday().num_days_from_sunday() as usize);
        let named =
            |key: &str, index: usize| self.lookup_value(locale, &format!("date.{key}")).and_then(|names| names.get(index)?.as_str());
        let mut out = String::new();
        let mut rest = pattern;
        while let Some(position) = rest.find('%') {
            out.push_str(&rest[..position]);
            let specifier = &rest[position + 1..];
            // `%^B` is in capitals.
            let (upcase, specifier) = specifier.strip_prefix('^').map_or((false, specifier), |rest| (true, rest));
            let name = match specifier.chars().next() {
                Some('B') => named("month_names", month),
                Some('b' | 'h') => named("abbr_month_names", month),
                Some('A') => named("day_names", day),
                Some('a') => named("abbr_day_names", day),
                Some('p' | 'P') => self.lookup_value(locale, if time.hour() < 12 { "time.am" } else { "time.pm" }).and_then(Value::as_str),
                _ => None,
            };
            let first = specifier.chars().next().map_or(0, char::len_utf8);
            match name {
                Some(name) if upcase || specifier.starts_with('p') => out.push_str(&name.to_uppercase()),
                Some(name) => out.push_str(name),
                None => {
                    // `%-d` has a flag before the letter.
                    let flags = specifier.chars().take_while(|c| matches!(c, '-' | '_' | '0'..='9' | '.' | ':' | '+' | '#')).count();
                    let length = specifier.chars().nth(flags).map_or(specifier.len(), |c| flags + c.len_utf8());
                    match format_time(time, &format!("%{}", &specifier[..length])) {
                        Some(text) => out.push_str(&text),
                        None => return pattern.to_string(),
                    }
                    rest = &specifier[length..];
                    continue;
                }
            }
            rest = &specifier[first..];
        }
        out + rest
    }

    /// `["a", "b", "c"].to_sentence`: "a, b, and c".
    pub fn to_sentence(&self, locale: &str, items: &[String]) -> String {
        let connector = |name: &str| self.translate(locale, &format!("support.array.{name}"), &[]).unwrap_or_else(|| ", ".into());
        match items {
            [] => String::new(),
            [one] => one.clone(),
            [one, two] => format!("{one}{}{two}", connector("two_words_connector")),
            [first @ .., last] => format!("{}{}{last}", first.join(&connector("words_connector")), connector("last_word_connector")),
        }
    }
}

/// `time.strftime(pattern)`. None if there is a mistake in the pattern.
pub(crate) fn format_time<Z: TimeZone<Offset: Display>>(time: &DateTime<Z>, pattern: &str) -> Option<String> {
    use std::fmt::Write;
    let mut out = String::new();
    write!(out, "{}", time.format(pattern)).ok().map(|()| out)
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

/// Run something in another language (`I18n.with_locale`), for example to write to somebody who
/// speaks another one than the visitor.
///
/// ```
/// use noolara::i18n;
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
///
/// i18n::with_locale("tr", async {
///     assert_eq!(i18n::locale(), "tr");
/// })
/// .await;
/// assert_eq!(i18n::locale(), "en");
/// # });
/// ```
pub async fn with_locale<F: Future>(locale: &str, work: F) -> F::Output {
    current::with_locale(locale, work).await
}

/// The same as [`with_locale`] for code that isn't async, such as the functions of a mailer.
///
/// ```no_run
/// # use noolara::prelude::*;
/// use noolara::i18n::in_locale;
///
/// # struct User { email: String, locale: String }
/// fn welcome(user: &User) -> noolara::Result<Mail> {
///     in_locale(&user.locale, || Ok(Mail::render("user_mailer/welcome", context! {})?.to(&user.email)))
/// }
/// ```
pub fn in_locale<T>(locale: &str, work: impl FnOnce() -> T) -> T {
    current::in_locale(locale, work)
}

/// A message from `errors.messages` in the current locale.
pub(crate) fn error_message(kind: &str, vars: &[(&str, &str)]) -> String {
    let (i18n, locale) = current::translations();
    i18n.error_message(&locale, None, "base", kind, vars)
}

/// What translations can call a model: `shop/product`, and then `product`.
pub(crate) fn names_of(model: &str) -> impl Iterator<Item = &str> {
    std::iter::once(model).chain(model.rsplit_once('/').map(|(_, name)| name))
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
        let t = chrono::Utc.with_ymd_and_hms(2026, 12, 19, 10, 30, 0).unwrap();
        assert_eq!(i.localize_date("tr", &t, "long"), "19 Aralık 2026");
        assert_eq!(i.localize_date("en", &t, "long"), "December 19, 2026");
        assert_eq!(i.localize("tr", &t, "short"), "19 Ara 10:30");
        assert_eq!(i.localize("tr", &t, "%a"), "Cmt");
        assert_eq!(i.localize("en", &t, "%-I:%M %p %P, %^b %%B%% %3f %Y"), "10:30 AM am, DEC %B% 000 2026");
        assert_eq!(i.localize("en", &t, "%Q %d"), "%Q %d", "no such thing");
        assert_eq!(i.localize("en", &t, "shrot"), "translation missing: en.time.formats.shrot");
        let words = |n: usize| ["a", "b", "c"][..n].iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!((i.to_sentence("en", &words(3)), i.to_sentence("tr", &words(3))), ("a, b, and c".into(), "a, b ve c".into()));
        assert_eq!(
            (i.to_sentence("en", &words(2)), i.to_sentence("en", &words(1)), i.to_sentence("en", &[])),
            ("a and b".into(), "a".into(), "".into())
        );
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
