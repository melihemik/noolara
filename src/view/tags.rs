//! Writing HTML tags.

use super::json::as_json;
use crate::rich_text::TextValue;
use crate::support::escape_html;
use crate::support::html::VOID_TAGS;
use minijinja::value::{Kwargs, Object, ObjectRepr, Value, ValueKind, from_args};
use minijinja::{Error, ErrorKind, State};
use std::fmt::{Display, Formatter};
use std::sync::Arc;

pub(super) fn error(message: impl Into<String>) -> Error {
    Error::new(ErrorKind::InvalidOperation, message.into())
}

/// HTML that isn't escaped any more.
pub(super) fn safe(html: impl Into<String>) -> Value {
    Value::from_safe_string(html.into())
}

/// Whether a value is `none`, or a variable that doesn't exist.
pub(super) fn is_nothing(value: &Value) -> bool {
    value.is_none() || value.is_undefined()
}

/// A value as text, with nothing for `none`. A text with formatting loses it, so what this returns
/// is never HTML that somebody else has cleaned.
pub(super) fn text_of(value: &Value) -> String {
    if let Some(text) = TextValue::of(value) {
        return text.plain_text();
    }
    match value.kind() {
        ValueKind::Undefined | ValueKind::None => String::new(),
        ValueKind::Bool => value.is_true().to_string(),
        _ => value.to_string(),
    }
}

/// Whether a value is HTML that isn't escaped any more.
pub(super) fn is_html(value: &Value) -> bool {
    value.is_safe() || TextValue::of(value).is_some()
}

/// A value as HTML. What is HTML already stays as it is.
pub(super) fn html_of(value: &Value) -> String {
    if is_html(value) { value.to_string() } else { escape_html(&text_of(value)) }
}

/// A value for a helper that expects HTML, whether it's known to be harmless or not.
pub(super) fn markup_of(value: &Value) -> String {
    if is_html(value) { value.to_string() } else { text_of(value) }
}

/// What is between `{% call helper() %}` and `{% endcall %}`, if it is called that way.
pub(super) fn block(state: &State, kwargs: &Kwargs, arguments: &[Value]) -> Result<Option<String>, Error> {
    let Some(caller) = kwargs.get::<Option<Value>>("caller")? else { return Ok(None) };
    // A block doesn't have to take what it's given: `{% call form_with(url=path) %}`.
    let taken = caller.get_attr("arguments").ok().and_then(|names| names.len()).unwrap_or(arguments.len());
    let content = caller.call(state, &arguments[..arguments.len().min(taken)])?;
    Ok(Some(content.to_string()))
}

/// These say `true` or `false` instead of being there or not.
const NOT_BOOLEAN: [&str; 4] = ["contenteditable", "draggable", "spellcheck", "writingsuggestions"];

/// The attributes of a tag, each of them once.
#[derive(Debug, Clone, Default)]
pub(super) struct Attributes {
    /// With escaped values. Some have none: `<input required>`.
    list: Vec<(String, Option<String>)>,
}

impl Attributes {
    pub fn new<V: Into<Value>>(attributes: impl IntoIterator<Item = (&'static str, V)>) -> Self {
        let mut all = Attributes::default();
        for (name, value) in attributes {
            all.put(name.to_string(), escaped(&value.into()));
        }
        all
    }

    /// Add the named arguments of a helper, apart from those that it uses itself.
    ///
    /// `_` stands for `-`: `data_turbo_frame="modal"`. Lists and conditions make up classes,
    /// `class=["card", {"active": post.active}]`, and maps groups of attributes,
    /// `data={"controller": "menu"}`.
    pub fn with(mut self, kwargs: &Kwargs, used: &[&str]) -> Result<Self, Error> {
        for name in kwargs.args().filter(|name| *name != "caller" && !used.contains(name)) {
            self.set(name, &kwargs.get::<Value>(name)?)?;
        }
        Ok(self)
    }

    /// Give an attribute a value, or take it away with `none` or `false`.
    pub fn set(&mut self, name: &str, value: &Value) -> Result<(), Error> {
        let name = name.trim_end_matches('_').replace('_', "-");
        let is_valid = |c: char| !c.is_whitespace() && !c.is_control() && !matches!(c, '"' | '\'' | '>' | '<' | '/' | '=');
        if name.is_empty() || !name.chars().all(is_valid) {
            return Err(error(format!("an attribute can't be called {name:?}")));
        }
        let is_text = name.starts_with("data-") || name.starts_with("aria-") || NOT_BOOLEAN.contains(&name.as_str());
        match value.kind() {
            ValueKind::Undefined | ValueKind::None => self.list.retain(|(known, _)| *known != name),
            ValueKind::Bool if is_text => self.put(name, Some(text_of(value))),
            ValueKind::Bool if value.is_true() => self.put(name, None),
            ValueKind::Bool => self.list.retain(|(known, _)| *known != name),
            _ if name == "class" => {
                let classes = class_names(std::slice::from_ref(value))?;
                self.put(name, Some(escape_html(&classes)));
            }
            ValueKind::Map if name == "data" || name == "aria" => {
                for key in value.try_iter()? {
                    self.set(&format!("{name}-{key}"), &value.get_item(&key)?)?;
                }
            }
            ValueKind::Seq | ValueKind::Iterable if !name.starts_with("data-") => {
                let words = value.try_iter()?.map(|word| text_of(&word)).collect::<Vec<_>>();
                self.put(name, Some(escape_html(&words.join(" "))));
            }
            ValueKind::Seq | ValueKind::Iterable | ValueKind::Map => self.put(name, Some(escape_html(&json(value)?))),
            _ => self.put(name, escaped(value)),
        }
        Ok(())
    }

    /// Set an attribute to the text of a value, also to `true` or `false`.
    pub fn set_text(&mut self, name: &str, value: &Value) {
        self.put(name.to_string(), escaped(value));
    }

    /// Set the attributes of a map.
    pub fn set_all(&mut self, attributes: &Value) -> Result<(), Error> {
        for name in attributes.try_iter()? {
            self.set(&name.to_string(), &attributes.get_item(&name)?)?;
        }
        Ok(())
    }

    /// These and other attributes, which replace those of the same name.
    pub fn and(mut self, others: &Attributes) -> Self {
        others.list.iter().for_each(|(name, value)| self.put(name.clone(), value.clone()));
        self
    }

    /// Set an attribute unless there is one.
    pub fn set_default(&mut self, name: &str, value: &str) {
        if !self.has(name) {
            self.put(name.to_string(), Some(escape_html(value)));
        }
    }

    pub fn has(&self, name: &str) -> bool {
        self.list.iter().any(|(known, _)| known == name)
    }

    fn put(&mut self, name: String, value: Option<String>) {
        match self.list.iter_mut().find(|(known, _)| *known == name) {
            Some(attribute) => attribute.1 = value,
            None => self.list.push((name, value)),
        }
    }
}

fn escaped(value: &Value) -> Option<String> {
    // HTML has its references already, but may have quotes.
    Some(if value.is_safe() { value.to_string().replace('"', "&quot;") } else { escape_html(&text_of(value)) })
}

impl Display for Attributes {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        for (name, value) in &self.list {
            match value {
                Some(value) => write!(f, " {name}=\"{value}\"")?,
                None => write!(f, " {name}")?,
            }
        }
        Ok(())
    }
}

/// A value for scripts.
pub(super) fn json(value: &Value) -> Result<String, Error> {
    as_json(|| serde_json::to_string(value)).map_err(|e| Error::new(ErrorKind::BadSerialization, e.to_string()))
}

/// `class_names("card", {"active": true, "large": false}, ["a"])`: "card active a".
pub(super) fn class_names(values: &[Value]) -> Result<String, Error> {
    let mut names: Vec<String> = Vec::new();
    let mut add = |text: &str| {
        for name in text.split_whitespace() {
            if !names.iter().any(|known| known == name) {
                names.push(name.to_string());
            }
        }
    };
    for value in values {
        match value.kind() {
            ValueKind::Undefined | ValueKind::None | ValueKind::Bool => {}
            ValueKind::Map => {
                for name in value.try_iter()? {
                    if value.get_item(&name)?.is_true() {
                        add(&name.to_string());
                    }
                }
            }
            ValueKind::Seq | ValueKind::Iterable => add(&class_names(&value.try_iter()?.collect::<Vec<_>>())?),
            _ => add(&value.to_string()),
        }
    }
    Ok(names.join(" "))
}

/// `<a href="/">Home</a>`, with content that is HTML.
pub(super) fn element(name: &str, attributes: &Attributes, content: &str) -> String {
    format!("<{name}{attributes}>{content}</{name}>")
}

/// `<img src="/logo.png">`
pub(super) fn void_element(name: &str, attributes: &Attributes) -> String {
    format!("<{name}{attributes}>")
}

pub(super) fn hidden_input(name: &str, value: &str) -> String {
    void_element("input", &Attributes::new([("type", "hidden"), ("name", name), ("value", value), ("autocomplete", "off")]))
}

/// `tag.p("Hi", class="lead")`, or `tag("p", "Hi")` (`tag` and `content_tag`).
#[derive(Debug)]
pub(super) struct Tag;

impl Tag {
    fn write(state: &State, name: &str, args: &[Value]) -> Result<Value, Error> {
        let (content, kwargs): (Option<Value>, Kwargs) = from_args(args)?;
        let name = name.replace('_', "-");
        if !name.starts_with(|c: char| c.is_ascii_alphabetic()) || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err(error(format!("a tag can't be called {name:?}")));
        }
        let attributes = Attributes::default().with(&kwargs, &[])?;
        if VOID_TAGS.contains(&name.as_str()) {
            return Ok(safe(void_element(&name, &attributes)));
        }
        let content = match block(state, &kwargs, &[])? {
            Some(content) => content,
            None => content.as_ref().map(html_of).unwrap_or_default(),
        };
        Ok(safe(element(&name, &attributes, &content)))
    }
}

impl Object for Tag {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Plain
    }

    fn call(self: &Arc<Self>, state: &State<'_, '_>, args: &[Value]) -> Result<Value, Error> {
        match args.split_first() {
            Some((name, rest)) if name.as_str().is_some() => Self::write(state, &name.to_string(), rest),
            _ => Err(error("tag needs a name: tag(\"p\", \"Text\")")),
        }
    }

    fn call_method(self: &Arc<Self>, state: &State<'_, '_>, method: &str, args: &[Value]) -> Result<Value, Error> {
        if method == "attributes" {
            let (kwargs,): (Kwargs,) = from_args(args)?;
            return Ok(safe(Attributes::default().with(&kwargs, &[])?.to_string().trim_start()));
        }
        Self::write(state, method, args)
    }
}
