//! Translations.

use super::super::engine::RenderState;
use super::super::tags::{Attributes, element, html_of, safe, text_of};
use crate::support::{escape_html, humanize};
use minijinja::value::{Kwargs, Value};
use minijinja::{Environment, Error, State};

pub(super) fn register(env: &mut Environment<'static>) {
    env.add_function("t", translate);
    env.add_function("translate", translate);
    env.add_filter("t", translate);
    env.add_function("human_model_name", |state: &State, model: String, count: Option<i64>| -> Result<String, Error> {
        let page = RenderState::of(state)?;
        Ok(page.i18n().human_model_name(&page.locale, &page.model_name(state.name(), &model), count.unwrap_or(1)))
    });
    env.add_function("human_attribute_name", |state: &State, model: String, attribute: String| -> Result<String, Error> {
        let page = RenderState::of(state)?;
        Ok(page.i18n().human_attribute_name(&page.locale, Some(&page.model_name(state.name(), &model)), &attribute))
    });
}

/// `t("posts.count", count=3)`, with `default`, `scope` and `locale` if needed.
///
/// * `t(".title")` in `posts/index.html` is `posts.index.title`, and in `posts/_form.html`
///   `posts.form.title`.
/// * A key that ends with `_html` is HTML. The values in it are escaped.
/// * A list is a list: `{% for step in t("help.steps") %}`.
fn translate(state: &State, key: String, kwargs: Kwargs) -> Result<Value, Error> {
    let page = RenderState::of(state)?;
    let i18n = page.i18n();
    let mut key = match key.strip_prefix('.') {
        Some(rest) => {
            let template = state.name().split(['.', '+']).next().unwrap_or_default();
            format!("{}.{rest}", template.replace('/', ".").replace("._", ".").trim_start_matches('_'))
        }
        None => key,
    };
    if let Some(scope) = kwargs.get::<Option<String>>("scope")? {
        key = format!("{scope}.{key}");
    }
    let locale = kwargs.get::<Option<String>>("locale")?.unwrap_or_else(|| page.locale.clone());
    let default: Option<Value> = kwargs.get("default")?;

    let last = key.rsplit('.').next().unwrap_or_default();
    let is_html = last == "html" || last.ends_with("_html");
    let mut values = Vec::new();
    for name in kwargs.args().filter(|name| !["scope", "locale", "default"].contains(name)) {
        let value: Value = kwargs.get(name)?;
        values.push((name, if is_html { html_of(&value) } else { text_of(&value) }));
    }
    let values: Vec<(&str, &str)> = values.iter().map(|(name, value)| (*name, value.as_str())).collect();

    if let Some(text) = i18n.translate(&locale, &key, &values) {
        return Ok(if is_html { safe(text) } else { text.into() });
    }
    if let Some(list) = i18n.lookup_value(&locale, &key).filter(|value| value.is_array() || value.is_object()) {
        return Ok(super::super::to_value(list));
    }
    if let Some(default) = default {
        return Ok(match default.as_str() {
            Some(text) if !default.is_safe() => crate::i18n::interpolate(text, &values).into(),
            _ => default,
        });
    }
    log::debug!("translation missing: {locale}.{key}");
    let title = format!("translation missing: {locale}.{key}");
    let marker = Attributes::new([("class", "translation_missing"), ("title", title.as_str())]);
    Ok(safe(element("span", &marker, &escape_html(&humanize(last)))))
}
