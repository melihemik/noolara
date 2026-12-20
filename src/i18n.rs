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
use chrono::{DateTime, Datelike, Utc};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::path::Path;

const BUILTIN_EN: &str = r#"
en:
  date:
    formats:
      default: "%Y-%m-%d"
      short: "%b %d"
      long: "%B %d, %Y"
    month_names: [~, January, February, March, April, May, June, July, August, September, October, November, December]
    day_names: [Sunday, Monday, Tuesday, Wednesday, Thursday, Friday, Saturday]
  time:
    formats:
      default: "%a, %d %b %Y %H:%M:%S %z"
      short: "%d %b %H:%M"
      long: "%B %d, %Y %H:%M"
  number:
    currency:
      unit: "$"
      separator: "."
      delimiter: ","
      unit_after: false
  helpers:
    submit:
      create: "Create %{model}"
      update: "Update %{model}"
      submit: "Save %{model}"
    select:
      prompt: "Please select"
  errors:
    format: "%{attribute} %{message}"
    messages:
      blank: "can't be blank"
      present: "must be blank"
      invalid: "is invalid"
      taken: "has already been taken"
      inclusion: "is not included in the list"
      exclusion: "is reserved"
      accepted: "must be accepted"
      not_a_number: "is not a number"
      confirmation: "doesn't match %{attribute}"
      too_short: "is too short (minimum is %{count} characters)"
      too_long: "is too long (maximum is %{count} characters)"
"#;

const BUILTIN_TR: &str = r#"
tr:
  date:
    formats:
      default: "%d.%m.%Y"
      short: "%d %b"
      long: "%d %B %Y"
    month_names: [~, Ocak, Şubat, Mart, Nisan, Mayıs, Haziran, Temmuz, Ağustos, Eylül, Ekim, Kasım, Aralık]
    day_names: [Pazar, Pazartesi, Salı, Çarşamba, Perşembe, Cuma, Cumartesi]
  time:
    formats:
      default: "%d %B %Y %A %H:%M:%S"
      short: "%d %b %H:%M"
      long: "%d %B %Y, %H:%M"
  number:
    currency:
      unit: "₺"
      separator: ","
      delimiter: "."
      unit_after: true
  helpers:
    submit:
      create: "%{model} Oluştur"
      update: "%{model} Güncelle"
      submit: "%{model} Kaydet"
    select:
      prompt: "Lütfen seçiniz"
  errors:
    format: "%{attribute} %{message}"
    messages:
      blank: "boş bırakılamaz"
      present: "boş bırakılmalıdır"
      invalid: "geçersiz"
      taken: "zaten kullanılmakta"
      inclusion: "kabul edilen bir kelime değil"
      exclusion: "kullanılamaz"
      accepted: "kabul edilmeli"
      not_a_number: "geçerli bir sayı değil"
      confirmation: "%{attribute} ile eşleşmiyor"
      too_short: "çok kısa (en az %{count} karakter olmalı)"
      too_long: "çok uzun (en fazla %{count} karakter olmalı)"
"#;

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
        for src in [BUILTIN_EN, BUILTIN_TR] {
            let v: Value = serde_yaml::from_str(src).expect("built-in locales parse");
            i.add_document(v);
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
        let value = self.lookup_value(locale, key)?;
        let template = match value {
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

    fn strftime(&self, locale: &str, time: &DateTime<Utc>, fmt: &str) -> String {
        let name =
            |key: &str, idx: usize| -> Option<String> { self.lookup_value(locale, key)?.as_array()?.get(idx)?.as_str().map(String::from) };
        let month = name("date.month_names", time.month() as usize);
        let day = name("date.day_names", time.weekday().num_days_from_sunday() as usize);
        let mut f = fmt.to_string();
        if let Some(m) = &month {
            f = f.replace("%B", m).replace("%b", &m.chars().take(3).collect::<String>());
        }
        if let Some(d) = &day {
            f = f.replace("%A", d).replace("%a", &d.chars().take(3).collect::<String>());
        }
        time.format(&f).to_string()
    }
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
