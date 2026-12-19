//! `form_with(model:)` – a form builder object usable from templates.
//!
//! ```text
//! {% set f = form_with(model=post, scope="post", url=post_path(post) if post.id else posts_path(), errors=errors) %}
//! {{ f.start() }}
//!   {{ f.error_messages() }}
//!   {{ f.label("title") }} {{ f.text_field("title", placeholder="Title") }}
//!   {{ f.text_area("body", rows=5) }}
//!   {{ f.check_box("published") }}
//!   {{ f.select("status", ["draft", "published"]) }}
//!   {{ f.submit() }}
//! {{ f.end() }}
//! ```

use crate::support::{escape_html, humanize};
use minijinja::value::{Kwargs, Object, Value, from_args};
use minijinja::{Error, ErrorKind, State};
use std::sync::Arc;

#[derive(Debug)]
pub struct FormBuilder {
    pub(crate) scope: String,
    pub(crate) model: Value,
    pub(crate) errors: Value,
    pub(crate) url: String,
    pub(crate) method: String,
    pub(crate) csrf_token: Option<String>,
    pub(crate) multipart: bool,
    pub(crate) html_attrs: String,
    pub(crate) model_name: String,
}

pub(crate) fn attrs_from_kwargs(kwargs: &Kwargs, skip: &[&str]) -> Result<String, Error> {
    let mut out = String::new();
    for key in kwargs.args() {
        if skip.contains(&key) {
            continue;
        }
        let v: Value = kwargs.get(key)?;
        let name = key.replace('_', "-");
        if v.is_undefined() || v.is_none() {
            continue;
        }
        if v.kind() == minijinja::value::ValueKind::Bool {
            if v.is_true() {
                out.push_str(&format!(" {name}"));
            }
            continue;
        }
        let s = v.to_string();
        out.push_str(&format!(" {name}=\"{}\"", escape_html(&s)));
    }
    Ok(out)
}

fn safe(s: String) -> Value {
    Value::from_safe_string(s)
}

impl FormBuilder {
    fn field_name(&self, attr: &str) -> String {
        if self.scope.is_empty() { attr.to_string() } else { format!("{}[{attr}]", self.scope) }
    }

    fn field_id(&self, attr: &str) -> String {
        if self.scope.is_empty() { attr.to_string() } else { format!("{}_{attr}", self.scope) }
    }

    fn value_of(&self, attr: &str) -> Value {
        self.model.get_attr(attr).unwrap_or(Value::UNDEFINED)
    }

    fn value_str(&self, attr: &str) -> String {
        let v = self.value_of(attr);
        if v.is_undefined() || v.is_none() { String::new() } else { v.to_string() }
    }

    fn error_list(&self, attr: &str) -> Vec<String> {
        match self.errors.get_attr(attr) {
            Ok(v) if !v.is_undefined() && !v.is_none() => v.try_iter().map(|it| it.map(|m| m.to_string()).collect()).unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    fn has_error(&self, attr: &str) -> bool {
        !self.error_list(attr).is_empty()
    }

    fn wrap(&self, attr: &str, html: String) -> String {
        if self.has_error(attr) { format!("<div class=\"field_with_errors\">{html}</div>") } else { html }
    }

    fn input(&self, kind: &str, attr: &str, kwargs: &Kwargs) -> Result<Value, Error> {
        let extra = attrs_from_kwargs(kwargs, &["value"])?;
        let value = match kwargs.get::<Option<Value>>("value")? {
            Some(v) => v.to_string(),
            None if kind == "password" => String::new(),
            None => {
                let raw = self.value_str(attr);
                // datetime-local inputs want `YYYY-MM-DDTHH:MM`
                if kind == "datetime-local" && raw.len() >= 16 { raw[..16].replace(' ', "T") } else { raw }
            }
        };
        let html = format!(
            "<input type=\"{kind}\" name=\"{}\" id=\"{}\" value=\"{}\"{extra}>",
            escape_html(&self.field_name(attr)),
            escape_html(&self.field_id(attr)),
            escape_html(&value)
        );
        Ok(safe(self.wrap(attr, html)))
    }

    fn start(&self) -> String {
        let (form_method, hidden_method) = match self.method.to_ascii_lowercase().as_str() {
            "get" => ("get", None),
            "post" => ("post", None),
            other => ("post", Some(other.to_string())),
        };
        let mut html = format!(
            "<form action=\"{}\" method=\"{form_method}\" accept-charset=\"UTF-8\"{}{}>",
            escape_html(&self.url),
            if self.multipart { " enctype=\"multipart/form-data\"" } else { "" },
            self.html_attrs
        );
        if let Some(m) = hidden_method {
            html.push_str(&format!("<input type=\"hidden\" name=\"_method\" value=\"{}\" autocomplete=\"off\">", escape_html(&m)));
        }
        if form_method != "get"
            && let Some(t) = &self.csrf_token
        {
            html.push_str(&format!(
                "<input type=\"hidden\" name=\"authenticity_token\" value=\"{}\" autocomplete=\"off\">",
                escape_html(t)
            ));
        }
        html
    }

    fn is_persisted(&self) -> bool {
        let id = self.value_of("id");
        !(id.is_undefined() || id.is_none())
    }
}

impl Object for FormBuilder {
    fn call_method(self: &Arc<Self>, _state: &State<'_, '_>, method: &str, args: &[Value]) -> Result<Value, Error> {
        match method {
            "start" | "open" => Ok(safe(self.start())),
            "end" | "close" => Ok(safe("</form>".into())),
            "label" => {
                let (attr, text, kwargs): (&str, Option<&str>, Kwargs) = from_args(args)?;
                let extra = attrs_from_kwargs(&kwargs, &[])?;
                let text = text.map(String::from).unwrap_or_else(|| humanize(attr));
                let html = format!("<label for=\"{}\"{extra}>{}</label>", escape_html(&self.field_id(attr)), escape_html(&text));
                Ok(safe(self.wrap(attr, html)))
            }
            "text_field"
            | "email_field"
            | "password_field"
            | "number_field"
            | "date_field"
            | "datetime_field"
            | "datetime_local_field"
            | "time_field"
            | "url_field"
            | "telephone_field"
            | "phone_field"
            | "search_field"
            | "color_field"
            | "range_field"
            | "hidden_field" => {
                let (attr, kwargs): (&str, Kwargs) = from_args(args)?;
                let kind = match method {
                    "text_field" => "text",
                    "email_field" => "email",
                    "password_field" => "password",
                    "number_field" => "number",
                    "date_field" => "date",
                    "datetime_field" | "datetime_local_field" => "datetime-local",
                    "time_field" => "time",
                    "url_field" => "url",
                    "telephone_field" | "phone_field" => "tel",
                    "search_field" => "search",
                    "color_field" => "color",
                    "range_field" => "range",
                    _ => "hidden",
                };
                if kind == "hidden" {
                    let extra = attrs_from_kwargs(&kwargs, &["value"])?;
                    let value = kwargs.get::<Option<Value>>("value")?.map(|v| v.to_string()).unwrap_or_else(|| self.value_str(attr));
                    return Ok(safe(format!(
                        "<input type=\"hidden\" name=\"{}\" id=\"{}\" value=\"{}\" autocomplete=\"off\"{extra}>",
                        escape_html(&self.field_name(attr)),
                        escape_html(&self.field_id(attr)),
                        escape_html(&value)
                    )));
                }
                self.input(kind, attr, &kwargs)
            }
            "file_field" => {
                let (attr, kwargs): (&str, Kwargs) = from_args(args)?;
                let extra = attrs_from_kwargs(&kwargs, &[])?;
                Ok(safe(self.wrap(
                    attr,
                    format!(
                        "<input type=\"file\" name=\"{}\" id=\"{}\"{extra}>",
                        escape_html(&self.field_name(attr)),
                        escape_html(&self.field_id(attr))
                    ),
                )))
            }
            "text_area" | "textarea" => {
                let (attr, kwargs): (&str, Kwargs) = from_args(args)?;
                let extra = attrs_from_kwargs(&kwargs, &["value"])?;
                let value = kwargs.get::<Option<Value>>("value")?.map(|v| v.to_string()).unwrap_or_else(|| self.value_str(attr));
                Ok(safe(self.wrap(
                    attr,
                    format!(
                        "<textarea name=\"{}\" id=\"{}\"{extra}>\n{}</textarea>",
                        escape_html(&self.field_name(attr)),
                        escape_html(&self.field_id(attr)),
                        escape_html(&value)
                    ),
                )))
            }
            "check_box" | "checkbox" => {
                let (attr, kwargs): (&str, Kwargs) = from_args(args)?;
                let extra = attrs_from_kwargs(&kwargs, &[])?;
                let v = self.value_of(attr);
                let checked = v.is_true() && v.as_str().map(|s| s != "0" && s != "false").unwrap_or(true);
                let name = escape_html(&self.field_name(attr));
                Ok(safe(self.wrap(
                    attr,
                    format!(
                        "<input name=\"{name}\" type=\"hidden\" value=\"0\" autocomplete=\"off\"><input type=\"checkbox\" value=\"1\" name=\"{name}\" id=\"{}\"{}{extra}>",
                        escape_html(&self.field_id(attr)),
                        if checked { " checked" } else { "" }
                    ),
                )))
            }
            "radio_button" => {
                let (attr, value, kwargs): (&str, Value, Kwargs) = from_args(args)?;
                let extra = attrs_from_kwargs(&kwargs, &[])?;
                let v = value.to_string();
                let checked = self.value_str(attr) == v;
                Ok(safe(format!(
                    "<input type=\"radio\" value=\"{}\" name=\"{}\" id=\"{}_{}\"{}{extra}>",
                    escape_html(&v),
                    escape_html(&self.field_name(attr)),
                    escape_html(&self.field_id(attr)),
                    escape_html(&crate::support::parameterize_with(&v, "_")),
                    if checked { " checked" } else { "" }
                )))
            }
            "select" => {
                let (attr, options, kwargs): (&str, Value, Kwargs) = from_args(args)?;
                let include_blank: Option<Value> = kwargs.get("include_blank")?;
                let prompt: Option<String> = kwargs.get("prompt")?;
                let extra = attrs_from_kwargs(&kwargs, &["include_blank", "prompt"])?;
                let current = self.value_str(attr);
                let mut html = format!(
                    "<select name=\"{}\" id=\"{}\"{extra}>",
                    escape_html(&self.field_name(attr)),
                    escape_html(&self.field_id(attr))
                );
                if let Some(p) = prompt {
                    html.push_str(&format!("<option value=\"\">{}</option>", escape_html(&p)));
                } else if let Some(b) = include_blank {
                    let label = if b.as_str().is_some() { b.to_string() } else { String::new() };
                    html.push_str(&format!("<option value=\"\">{}</option>", escape_html(&label)));
                }
                for opt in options.try_iter()? {
                    let (label, value) = if let Ok(mut pair) = opt.try_iter().map(|i| i.collect::<Vec<_>>()) {
                        if opt.as_str().is_none() && pair.len() == 2 {
                            let v = pair.pop().unwrap_or_default();
                            (pair.pop().unwrap_or_default().to_string(), v.to_string())
                        } else {
                            (opt.to_string(), opt.to_string())
                        }
                    } else {
                        (opt.to_string(), opt.to_string())
                    };
                    let selected = if value == current { " selected" } else { "" };
                    html.push_str(&format!("<option value=\"{}\"{selected}>{}</option>", escape_html(&value), escape_html(&label)));
                }
                html.push_str("</select>");
                Ok(safe(self.wrap(attr, html)))
            }
            "submit" => {
                let (text, kwargs): (Option<&str>, Kwargs) = from_args(args)?;
                let extra = attrs_from_kwargs(&kwargs, &[])?;
                let text = text
                    .map(String::from)
                    .unwrap_or_else(|| format!("{} {}", if self.is_persisted() { "Update" } else { "Create" }, self.model_name));
                Ok(safe(format!(
                    "<input type=\"submit\" name=\"commit\" value=\"{}\" data-disable-with=\"{}\"{extra}>",
                    escape_html(&text),
                    escape_html(&text)
                )))
            }
            "errors" | "errors_for" => {
                let (attr,): (&str,) = from_args(args)?;
                Ok(Value::from(self.error_list(attr)))
            }
            "error_for" => {
                let (attr,): (&str,) = from_args(args)?;
                let list = self.error_list(attr);
                if list.is_empty() {
                    return Ok(safe(String::new()));
                }
                Ok(safe(format!("<span class=\"error\">{} {}</span>", escape_html(&humanize(attr)), escape_html(&list.join(", ")))))
            }
            "error_messages" => {
                let mut items = Vec::new();
                if let Ok(iter) = self.errors.try_iter() {
                    for attr in iter {
                        let a = attr.to_string();
                        for m in self.error_list(&a) {
                            let full = if a == "base" { m } else { format!("{} {m}", humanize(&a)) };
                            items.push(format!("<li>{}</li>", escape_html(&full)));
                        }
                    }
                }
                if items.is_empty() {
                    return Ok(safe(String::new()));
                }
                let n = items.len();
                Ok(safe(format!(
                    "<div id=\"error_explanation\"><h2>{} prohibited this {} from being saved:</h2><ul>{}</ul></div>",
                    crate::support::pluralize_count(n as i64, "error"),
                    escape_html(&self.model_name.to_lowercase()),
                    items.join("")
                )))
            }
            "field_name" => {
                let (attr,): (&str,) = from_args(args)?;
                Ok(Value::from(self.field_name(attr)))
            }
            "field_id" => {
                let (attr,): (&str,) = from_args(args)?;
                Ok(Value::from(self.field_id(attr)))
            }
            "value" => {
                let (attr,): (&str,) = from_args(args)?;
                Ok(self.value_of(attr))
            }
            _ => Err(Error::new(ErrorKind::UnknownMethod, format!("form builder has no method `{method}`"))),
        }
    }
}
