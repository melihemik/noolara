//! Forms (`form_with`, and `ActionView::Helpers::FormBuilder`).
//!
//! ```text
//! {% call(f) form_with(model=post) %}
//!   {{ f.error_messages() }}
//!   {{ f.label("title") }} {{ f.text_field("title", required=true) }}
//!   {{ f.label("body") }} {{ f.text_area("body", rows=5) }}
//!   {{ f.collection_select("author_id", authors, "id", "name", prompt=true) }}
//!   {% call(c) f.fields_for("comments") %}
//!     {{ c.text_field("body") }} {{ c.check_box("_destroy") }}
//!   {% endcall %}
//!   {{ f.submit() }}
//! {% endcall %}
//! ```
//!
//! The record tells what the parameters are called (`post[title]`), where the form is sent
//! (`posts_path()` or `post_path(post)`) and what is in the fields. The errors are those of the
//! template's variable `errors`.

use super::super::engine::RenderState;
use super::super::tags::{Attributes, block, element, error, hidden_input, html_of, is_nothing, safe, text_of, void_element};
use super::super::value::{Struct, Unloaded};
use super::date_selects::{date_selects, pieces_of};
use super::dates::Moment;
use super::options::{self, Choices, collection, pluck};
use super::urls::{direct_uploads_url, file_url_template, url_of};
use crate::i18n::names_of;
use crate::record::Errors;
use crate::rich_text::TextValue;
use crate::storage::FileValue;
use crate::support::time::Tz;
use crate::support::{escape_html, humanize, singularize};
use chrono::Timelike;
use minijinja::value::{Enumerator, Kwargs, Object, Rest, Value, ValueKind, from_args};
use minijinja::{Environment, Error, ErrorKind, State};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// The helpers that write an `<input>`, and its type.
const INPUTS: [(&str, &str); 19] = [
    ("text_field", "text"),
    ("email_field", "email"),
    ("password_field", "password"),
    ("number_field", "number"),
    ("range_field", "range"),
    ("date_field", "date"),
    ("datetime_field", "datetime-local"),
    ("datetime_local_field", "datetime-local"),
    ("time_field", "time"),
    ("month_field", "month"),
    ("week_field", "week"),
    ("url_field", "url"),
    ("telephone_field", "tel"),
    ("phone_field", "tel"),
    ("search_field", "search"),
    ("color_field", "color"),
    ("hidden_field", "hidden"),
    ("file_field", "file"),
    ("image_submit", "image"),
];

pub(super) fn register(env: &mut Environment<'static>) {
    env.add_function("form_with", form_with);
    env.add_function("fields", fields);
    env.add_function("fields_for", |state: &State, args: Rest<Value>| -> Result<Value, Error> {
        let (scope, object, kwargs): (String, Option<Value>, Kwargs) = from_args(&args)?;
        let object = object.unwrap_or_default();
        let errors = errors_of(state, &kwargs, &object)?;
        let model = translated(state, &object, model_of(&object))?;
        FormBuilder { scope, model, object, errors, ..FormBuilder::empty(Form::default()) }.show(state, &kwargs)
    });
    env.add_function("form_tag", |state: &State, args: Rest<Value>| -> Result<Value, Error> {
        let (url, kwargs): (Option<Value>, Kwargs) = from_args(&args)?;
        let form = Form::new(state, url, "post", &kwargs)?;
        match block(state, &kwargs, &[])? {
            Some(content) => Ok(safe(form.write(&content))),
            None => Ok(safe(form.start())),
        }
    });
    env.add_function("authenticity_token", |state: &State| -> Result<String, Error> {
        Ok(RenderState::of(state)?.authenticity_token().unwrap_or_default())
    });
    env.add_function("hidden_authenticity_token", |state: &State| -> Result<Value, Error> {
        let token = RenderState::of(state)?.authenticity_token();
        Ok(safe(token.map(|token| hidden_input("authenticity_token", &token)).unwrap_or_default()))
    });

    // Fields without a form: `text_field_tag("q", params.q)`.
    for (name, kind) in INPUTS.into_iter().filter(|(_, kind)| *kind != "file") {
        env.add_function(format!("{name}_tag"), move |state: &State, name: String, value: Option<Value>, kwargs: Kwargs| {
            input(&*RenderState::of(state)?, kind, &name, &id_for(&name), &value.unwrap_or_default(), &kwargs).map(safe)
        });
    }
    env.add_function("file_field_tag", |state: &State, name: String, kwargs: Kwargs| {
        file_input(&*RenderState::of(state)?, &name, &id_for(&name), &kwargs).map(safe)
    });
    env.add_function("text_area_tag", |name: String, content: Option<Value>, kwargs: Kwargs| {
        text_area(&name, &id_for(&name), &content.unwrap_or_default(), &kwargs).map(safe)
    });
    for helper in ["rich_text_area_tag", "rich_textarea_tag"] {
        env.add_function(helper, |state: &State, name: String, content: Option<Value>, kwargs: Kwargs| {
            let (page, id) = (RenderState::of(state)?, id_for(&name));
            rich_text_area(&page, &name, &id, &format!("{id}_trix_input"), &content.unwrap_or_default(), &kwargs).map(safe)
        });
    }
    env.add_function("check_box_tag", |name: String, value: Option<Value>, checked: Option<bool>, kwargs: Kwargs| {
        button_of("checkbox", &name, &id_for(&name), &value.unwrap_or_else(|| "1".into()), checked.unwrap_or_default(), &kwargs).map(safe)
    });
    env.add_function("radio_button_tag", |name: String, value: Value, checked: Option<bool>, kwargs: Kwargs| {
        let id = format!("{}_{}", id_for(&name), id_part(&value));
        button_of("radio", &name, &id, &value, checked.unwrap_or_default(), &kwargs).map(safe)
    });
    env.add_function("select_tag", |state: &State, args: Rest<Value>| -> Result<Value, Error> {
        let (name, choices, kwargs): (String, Option<Value>, Kwargs) = from_args(&args)?;
        let choices = Choices::of(state, choices.as_ref(), &kwargs)?;
        select(state, name.trim_end_matches("[]"), &id_for(&name), choices, &Value::UNDEFINED, &kwargs).map(safe)
    });
    for helper in ["date_select", "time_select", "datetime_select"] {
        let pieces = pieces_of(helper).unwrap_or_default();
        env.add_function(format!("{helper}_tag"), move |state: &State, name: String, value: Option<Value>, kwargs: Kwargs| {
            let (id, about) = (id_for(&name), humanize(&name));
            date_selects(state, pieces.clone(), (&name, &id, &about), &value.unwrap_or_default(), &kwargs).map(safe)
        });
    }
    env.add_function("label_tag", |state: &State, args: Rest<Value>| -> Result<Value, Error> {
        let (name, text, kwargs): (String, Option<Value>, Kwargs) = from_args(&args)?;
        let content = block(state, &kwargs, &[])?.or(text.as_ref().map(html_of)).unwrap_or_else(|| escape_html(&humanize(&name)));
        Ok(safe(element("label", &Attributes::new([("for", id_for(&name))]).with(&kwargs, &[])?, &content)))
    });
    env.add_function("submit_tag", |state: &State, text: Option<Value>, kwargs: Kwargs| -> Result<Value, Error> {
        FormBuilder::empty(Form::default()).submit(&*RenderState::of(state)?, text, &kwargs)
    });
    env.add_function("button_tag", |state: &State, args: Rest<Value>| FormBuilder::empty(Form::default()).button(state, &args));
    env.add_function("field_set_tag", |state: &State, args: Rest<Value>| -> Result<Value, Error> {
        let (legend, kwargs): (Option<Value>, Kwargs) = from_args(&args)?;
        let legend = legend.map(|legend| element("legend", &Attributes::default(), &html_of(&legend))).unwrap_or_default();
        let content = block(state, &kwargs, &[])?.unwrap_or_default();
        Ok(safe(element("fieldset", &Attributes::default().with(&kwargs, &[])?, &(legend + &content))))
    });
    options::register(env);
}

/// The name of an object's model, `blog_post`, or nothing.
fn model_of(object: &Value) -> String {
    Struct::of(object).map(|record| record.model()).unwrap_or_default()
}

/// What translations call the model: `shop/blog_post` if it's one of an engine.
fn translated(state: &State, object: &Value, model: String) -> Result<String, Error> {
    let namespace = Struct::of(object).and_then(|record| record.namespace);
    namespace.map_or_else(|| Ok(RenderState::of(state)?.model_name(state.name(), &model)), |namespace| Ok(format!("{namespace}/{model}")))
}

/// Whether an object is in the database.
fn is_saved(object: &Value) -> bool {
    match Struct::of(object) {
        Some(record) => record.id().is_some(),
        None => object.get_attr("id").is_ok_and(|id| !is_nothing(&id)),
    }
}

/// `form_with(model=post)`, `form_with(model=["admin", post])`, or without a record
/// `form_with(url=search_path(), method="get")`. Further arguments are attributes of the form.
///
/// With `{% call(f) form_with(...) %}` it's the whole form. Without a block it returns the
/// builder, and `{{ f.start() }}` and `{{ f.end() }}` write the tags.
fn form_with(state: &State, args: Rest<Value>) -> Result<Value, Error> {
    let (kwargs,): (Kwargs,) = from_args(&args)?;
    let model: Value = kwargs.get::<Option<Value>>("model")?.unwrap_or_default();
    // Of `["admin", post]` the last one is meant.
    let object = match model.kind() {
        ValueKind::Seq => model.try_iter()?.last().unwrap_or_default(),
        _ => model.clone(),
    };
    let mut url = kwargs.get::<Option<Value>>("url")?;
    if url.is_none() && Struct::of(&object).is_some() {
        url = Some(url_of(state, &model)?.into());
    }
    let method = if is_saved(&object) { "patch" } else { "post" };
    let form = Form::new(state, url, method, &kwargs)?;

    let model = kwargs.get::<Option<String>>("model_name")?.unwrap_or_else(|| model_of(&object));
    let scope = kwargs.get::<Option<String>>("scope")?.unwrap_or_else(|| model.clone());
    let model = translated(state, &object, if model.is_empty() { scope.clone() } else { model })?;
    let errors = errors_of(state, &kwargs, &object)?;
    let builder = FormBuilder { scope, model, object, errors, ..FormBuilder::empty(form) };
    if kwargs.get::<Option<Value>>("caller")?.is_none() {
        return Ok(Value::from_object(builder));
    }
    let form = builder.form.clone();
    let content = block(state, &kwargs, &[Value::from_object(builder)])?.unwrap_or_default();
    Ok(safe(form.write(&content)))
}

/// Fields of a record without a form: `{% call(f) fields(model=post) %}`.
fn fields(state: &State, args: Rest<Value>) -> Result<Value, Error> {
    let (kwargs,): (Kwargs,) = from_args(&args)?;
    let object = kwargs.get::<Option<Value>>("model")?.unwrap_or_default();
    let model = model_of(&object);
    let scope = kwargs.get::<Option<String>>("scope")?.unwrap_or_else(|| model.clone());
    let model = translated(state, &object, model)?;
    let errors = errors_of(state, &kwargs, &object)?;
    FormBuilder { scope, model, object, errors, ..FormBuilder::empty(Form::default()) }.show(state, &kwargs)
}

/// The errors for a form: the argument `errors`, the variable `errors` of the template if it's
/// about the same model, or else the field `errors` of the object.
fn errors_of(state: &State, kwargs: &Kwargs, object: &Value) -> Result<Arc<Errors>, Error> {
    let model = model_of(object);
    let given: Option<Value> = kwargs.get("errors")?;
    let is_given = given.is_some();
    let candidates = [given, state.lookup("errors"), object.get_attr("errors").ok()];
    for value in candidates.into_iter().flatten().filter(|value| !is_nothing(value)) {
        if let Some(errors) = value.downcast_object::<Errors>() {
            if is_given || model.is_empty() || errors.model().is_none_or(|about| names_of(about).any(|name| name == model)) {
                return Ok(errors);
            }
        } else if value.kind() == ValueKind::Map {
            // Messages without validations: {"title": ["is too funny"]}.
            let mut errors = Errors::of_model(translated(state, object, model)?, "");
            for attribute in value.try_iter()? {
                let messages = value.get_item(&attribute)?;
                let messages = if messages.as_str().is_some() { vec![messages] } else { messages.try_iter()?.collect() };
                messages.iter().for_each(|message| errors.add(&attribute.to_string(), message.to_string()));
            }
            return Ok(Arc::new(errors));
        }
    }
    Ok(Arc::default())
}

/// The tag around the fields.
#[derive(Debug, Default)]
struct Form {
    attributes: Attributes,
    /// Hidden fields at the start.
    hidden: String,
    /// In front of ids, if there are several forms for the same model.
    namespace: Option<String>,
    is_multipart: AtomicBool,
    /// Whether the tag was written already.
    is_started: AtomicBool,
}

/// What `form_with` uses itself.
const FORM_OPTIONS: [&str; 12] = [
    "model",
    "scope",
    "url",
    "method",
    "errors",
    "multipart",
    "model_name",
    "namespace",
    "html",
    "authenticity_token",
    "enforce_utf8",
    "local",
];

impl Form {
    fn new(state: &State, url: Option<Value>, method: &str, kwargs: &Kwargs) -> Result<Self, Error> {
        let page = RenderState::of(state)?;
        let method = kwargs.get::<Option<String>>("method")?.unwrap_or_else(|| method.to_string()).to_ascii_lowercase();
        let mut attributes = Attributes::default();
        match url {
            // `url=false` leaves it out.
            Some(url) if url.kind() == ValueKind::Bool => {}
            Some(url) => attributes.set_text("action", &url_of(state, &url)?.into()),
            // The form is sent to the page that it is on.
            None => {
                let here = page.request.as_ref().map(|c| c.request().fullpath()).unwrap_or_default();
                attributes.set_text("action", &here.into());
            }
        }
        attributes.set_text("accept-charset", &"UTF-8".into());
        attributes.set_text("method", &if method == "get" { "get" } else { "post" }.into());
        if let Some(html) = kwargs.get::<Option<Value>>("html")? {
            attributes.set_all(&html)?;
        }
        let mut hidden = String::new();
        if !["get", "post"].contains(&method.as_str()) {
            hidden.push_str(&hidden_input("_method", &method));
        }
        let token = match kwargs.get::<Option<Value>>("authenticity_token")? {
            Some(token) if token.as_str().is_some() => Some(token.to_string()),
            Some(token) if !token.is_true() => None,
            _ if method == "get" => None,
            _ => page.authenticity_token(),
        };
        hidden.push_str(&token.map(|token| hidden_input("authenticity_token", &token)).unwrap_or_default());
        Ok(Form {
            attributes: attributes.with(kwargs, &FORM_OPTIONS)?,
            hidden,
            namespace: kwargs.get("namespace")?,
            is_multipart: kwargs.get::<Option<bool>>("multipart")?.unwrap_or_default().into(),
            is_started: AtomicBool::default(),
        })
    }

    fn start(&self) -> String {
        self.is_started.store(true, Ordering::Relaxed);
        let mut attributes = self.attributes.clone();
        if self.is_multipart.load(Ordering::Relaxed) {
            attributes.set_default("enctype", "multipart/form-data");
        }
        format!("<form{attributes}>{}", self.hidden)
    }

    fn write(&self, content: &str) -> String {
        self.start() + content + "</form>"
    }
}

/// `f` in `{% call(f) form_with(model=post) %}`: writes fields for a record.
#[derive(Debug)]
struct FormBuilder {
    form: Arc<Form>,
    /// The record, or undefined for a form without one.
    object: Value,
    /// The name of its model, for translations: `blog_post`, or `shop/product`.
    model: String,
    /// In front of the names of all fields: `post`, or `post[comments_attributes][0]`.
    scope: String,
    errors: Arc<Errors>,
    /// Which of the associated records it is.
    index: Option<Value>,
    /// Whether saving the form destroys the record.
    is_destroyed: bool,
    /// Whether the key of the record is in the form.
    has_id: AtomicBool,
}

impl FormBuilder {
    fn empty(form: Form) -> Self {
        FormBuilder {
            form: Arc::new(form),
            object: Value::UNDEFINED,
            model: String::new(),
            scope: String::new(),
            errors: Arc::default(),
            index: None,
            is_destroyed: false,
            has_id: AtomicBool::default(),
        }
    }

    /// The content of the block, or the builder itself if there is none.
    fn show(self, state: &State, kwargs: &Kwargs) -> Result<Value, Error> {
        let builder = Value::from_object(self);
        Ok(block(state, kwargs, std::slice::from_ref(&builder))?.map_or(builder, safe))
    }

    /// `post[title]`
    fn name(&self, attribute: &str) -> String {
        if self.scope.is_empty() {
            return attribute.to_string();
        }
        // Of `settings[color]` the first part is the attribute.
        let (first, rest) = attribute.split_at(attribute.find('[').unwrap_or(attribute.len()));
        format!("{}[{first}]{rest}", self.scope)
    }

    /// `post_title`
    fn id(&self, attribute: &str) -> String {
        let id = id_for(&self.name(attribute));
        self.form.namespace.as_ref().map_or_else(|| id.clone(), |namespace| format!("{namespace}_{id}"))
    }

    /// What the field for an attribute shows.
    fn value(&self, attribute: &str) -> Result<Value, Error> {
        self.attribute(attribute).and_then(in_field)
    }

    fn attribute(&self, attribute: &str) -> Result<Value, Error> {
        if attribute == "_destroy" {
            return Ok(self.is_destroyed.into());
        }
        if let Some(record) = Struct::of(&self.object) {
            if let Some(written) = record.refused(attribute) {
                return Ok(written);
            }
            if let Some(model) = attribute.strip_suffix("_type").and_then(|parent| record.unsaved(parent)?.model) {
                return Ok(model.into());
            }
            if let Some(value) = record.field(attribute) {
                // `user_id: i64` is zero as long as nobody has been chosen.
                let is_unset = value.as_i64() == Some(0) || value.as_str() == Some("00000000-0000-0000-0000-000000000000");
                return Ok(if is_unset && attribute.ends_with("_id") { Value::from(()) } else { value.clone() });
            }
            if let Some(ids) = record.ids(attribute) {
                return ids;
            }
        }
        let mut value = self.object.clone();
        for name in attribute.split(['[', ']']).filter(|name| !name.is_empty()) {
            value = value.get_attr(name).unwrap_or_default();
        }
        Ok(value)
    }

    /// The names that errors about an attribute may have: `author_id` is wrong if the `author`
    /// is.
    fn names_of(&self, attribute: &str) -> Vec<String> {
        let association = attribute.strip_suffix("_id").map(String::from);
        let associations = attribute.strip_suffix("_ids").map(crate::support::pluralize);
        [Some(attribute.to_string()), association, associations].into_iter().flatten().collect()
    }

    /// Mark a field if there is something wrong with it.
    fn mark(&self, page: &RenderState, attribute: &str, html: String) -> Value {
        let is_wrong = page.services.mark_errors && self.names_of(attribute).iter().any(|name| self.errors.includes(name));
        safe(if is_wrong { format!("<div class=\"field_with_errors\">{html}</div>") } else { html })
    }

    /// The text for an attribute: `helpers.label.post.title`, `activerecord.attributes.post.title`
    /// or "Title".
    fn text_for(&self, page: &RenderState, kind: &str, attribute: &str) -> String {
        let (i18n, locale) = (page.i18n(), &page.locale);
        let model = (!self.model.is_empty()).then_some(self.model.as_str());
        let keys: Vec<String> = self.keys(|model| format!("helpers.{kind}.{model}.{attribute}")).collect();
        i18n.first_of(locale, &keys, &[]).unwrap_or_else(|| i18n.human_attribute_name(locale, model, attribute))
    }

    /// Where translations have something for this model.
    fn keys(&self, key: impl Fn(&str) -> String) -> impl Iterator<Item = String> {
        names_of(&self.model).filter(|model| !model.is_empty()).map(key)
    }

    fn label(&self, state: &State, page: &RenderState, args: &[Value]) -> Result<Value, Error> {
        let (attribute, text, kwargs): (String, Option<Value>, Kwargs) = from_args(args)?;
        let mut id = self.id(&attribute);
        let value: Option<Value> = kwargs.get("value")?;
        if let Some(value) = &value {
            id = format!("{id}_{}", id_part(value));
        }
        let content = match (block(state, &kwargs, &[])?, text, value) {
            (Some(content), ..) => content,
            (None, Some(text), _) => html_of(&text),
            (None, None, Some(value)) => escape_html(&self.text_for_value(page, &attribute, &value)),
            (None, None, None) => escape_html(&self.text_for(page, "label", &attribute)),
        };
        let label = Attributes::new([("for", id)]).with(&kwargs, &["value"])?;
        Ok(self.mark(page, &attribute, element("label", &label, &content)))
    }

    /// The name of one value: `activerecord.attributes.post.status.draft`, or "Draft".
    fn text_for_value(&self, page: &RenderState, attribute: &str, value: &Value) -> String {
        let keys = ["helpers.label", "activerecord.attributes"];
        let keys: Vec<String> =
            keys.iter().flat_map(|scope| self.keys(move |model| format!("{scope}.{model}.{attribute}.{value}"))).collect();
        page.i18n().first_of(&page.locale, &keys, &[]).unwrap_or_else(|| humanize(&value.to_string()))
    }

    fn input(&self, page: &RenderState, kind: &str, args: &[Value]) -> Result<Value, Error> {
        let (attribute, kwargs): (String, Kwargs) = from_args(args)?;
        let kwargs = self.with_placeholder(page, &attribute, kwargs)?;
        if kind == "file" {
            let html = self.file_field(page, &attribute, &kwargs)?;
            return Ok(self.mark(page, &attribute, html));
        }
        // Passwords aren't shown again.
        let value = if kind == "password" { Value::UNDEFINED } else { self.value(&attribute)? };
        let html = input(page, kind, &self.name(&attribute), &self.id(&attribute), &value, &kwargs)?;
        if attribute == "id" {
            self.has_id.store(true, Ordering::Relaxed);
        }
        Ok(if kind == "hidden" { safe(html) } else { self.mark(page, &attribute, html) })
    }

    /// `file_field("photos", multiple=true, direct_upload=true)`. Files that were uploaded before
    /// the form had errors don't have to be chosen again.
    fn file_field(&self, page: &RenderState, attribute: &str, kwargs: &Kwargs) -> Result<String, Error> {
        let is_late = self.form.is_started.load(Ordering::Relaxed) && !self.form.is_multipart.load(Ordering::Relaxed);
        if is_late {
            return Err(error("a form with files needs form_with(..., multipart=true)"));
        }
        self.form.is_multipart.store(true, Ordering::Relaxed);
        let mut name = self.name(attribute);
        if kwargs.get::<Option<bool>>("multiple")?.unwrap_or_default() && !name.ends_with("[]") {
            name.push_str("[]");
        }
        let mut html = String::new();
        for file in self.uploaded_files(attribute).iter().filter_map(FileValue::of) {
            let signed_id = file.signed_id().map_err(|e| error(e.to_string()))?;
            html.push_str(&hidden_input(&name, &signed_id));
        }
        html.push_str(&file_input(page, &name, &self.id(attribute), kwargs)?);
        Ok(html)
    }

    fn uploaded_files(&self, attribute: &str) -> Vec<Value> {
        Struct::of(&self.object).and_then(|record| record.unsaved(attribute).map(|changes| changes.uploads.clone())).unwrap_or_default()
    }

    /// `placeholder=true` is the name of the attribute, or its translation in
    /// `helpers.placeholder`.
    fn with_placeholder(&self, page: &RenderState, attribute: &str, kwargs: Kwargs) -> Result<Kwargs, Error> {
        if !kwargs.get::<Option<Value>>("placeholder")?.is_some_and(|value| value.kind() == ValueKind::Bool && value.is_true()) {
            return Ok(kwargs);
        }
        let text = self.text_for(page, "placeholder", attribute);
        let others = kwargs.args().filter(|name| *name != "placeholder").map(|name| Ok((name, kwargs.get::<Value>(name)?)));
        let others = others.collect::<Result<Vec<_>, Error>>()?;
        Ok(others.into_iter().chain([("placeholder", text.into())]).collect())
    }

    fn check_box(&self, page: &RenderState, args: &[Value]) -> Result<Value, Error> {
        let (attribute, checked, unchecked, kwargs): (String, Option<Value>, Option<Value>, Kwargs) = from_args(args)?;
        let is_multiple = kwargs.get::<Option<bool>>("multiple")?.unwrap_or_default();
        let checked = checked.unwrap_or_else(|| "1".into());
        let (mut name, mut id) = (self.name(&attribute), self.id(&attribute));
        if is_multiple {
            name.push_str("[]");
            id = format!("{id}_{}", id_part(&checked));
        }
        let mut html = String::new();
        // Browsers send nothing for a box that isn't checked.
        if kwargs.get::<Option<bool>>("include_hidden")?.unwrap_or(!is_multiple) {
            html = hidden_twin(&name, &unchecked.unwrap_or_else(|| "0".into()), &kwargs)?;
        }
        let is_checked = options::includes(&self.value(&attribute)?, &checked);
        html.push_str(&button_of("checkbox", &name, &id, &checked, is_checked, &kwargs)?);
        Ok(self.mark(page, &attribute, html))
    }

    fn radio_button(&self, page: &RenderState, args: &[Value]) -> Result<Value, Error> {
        let (attribute, value, kwargs): (String, Value, Kwargs) = from_args(args)?;
        let id = format!("{}_{}", self.id(&attribute), id_part(&value));
        let is_checked = text_of(&self.value(&attribute)?) == text_of(&value);
        let html = button_of("radio", &self.name(&attribute), &id, &value, is_checked, &kwargs)?;
        Ok(self.mark(page, &attribute, html))
    }

    fn select(&self, state: &State, page: &RenderState, attribute: &str, choices: Choices, kwargs: &Kwargs) -> Result<Value, Error> {
        let html = select(state, &self.name(attribute), &self.id(attribute), choices, &self.value(attribute)?, kwargs)?;
        Ok(self.mark(page, attribute, html))
    }

    /// `collection_check_boxes("tag_ids", tags, "id", "name")`: a box and a label for each, or
    /// what the block makes of `b.check_box()`, `b.label()`, `b.text`, `b.value` and `b.object`.
    fn collection_buttons(self: &Arc<Self>, state: &State, page: &RenderState, kind: &'static str, args: &[Value]) -> Result<Value, Error> {
        let (attribute, records, value_key, text_key, kwargs): (String, Value, String, String, Kwargs) = from_args(args)?;
        let is_multiple = kind == "checkbox";
        let name = format!("{}{}", self.name(&attribute), if is_multiple { "[]" } else { "" });
        let current = kwargs.get::<Option<Value>>("checked")?.map_or_else(|| self.value(&attribute), Ok)?;
        let mut html = String::new();
        if kwargs.get::<Option<bool>>("include_hidden")?.unwrap_or(true) {
            // So that choosing nothing can be told from not having been asked.
            html = hidden_twin(&name, &"".into(), &kwargs)?;
        }
        let no_kwargs = Kwargs::from_iter(None::<(&str, Value)>);
        for object in collection(&records)? {
            let (value, text) = (pluck(&object, &value_key)?, pluck(&object, &text_key)?);
            let id = format!("{}_{}", self.id(&attribute), id_part(&value));
            let is_checked = options::includes(&current, &value);
            let attributes = Attributes::default().with(&kwargs, &["checked", "include_hidden"])?;
            let button = Arc::new(ChoiceButton { kind, name: name.clone(), id, is_checked, value, text, object, attributes });
            html.push_str(&match block(state, &kwargs, &[Value::from_dyn_object(button.clone())])? {
                Some(content) => content,
                None => button.button(&no_kwargs)? + &button.label(None, None, &no_kwargs)?,
            });
        }
        Ok(self.mark(page, &attribute, html))
    }

    fn submit(&self, page: &RenderState, text: Option<Value>, kwargs: &Kwargs) -> Result<Value, Error> {
        let text = text.filter(|text| !is_nothing(text)).unwrap_or_else(|| self.submit_text(page).into());
        let button = Attributes::new([("type", "submit"), ("name", "commit")]);
        Ok(safe(format!("<input{}>", {
            let mut button = button;
            button.set_text("value", &text);
            button.with(kwargs, &[])?
        })))
    }

    /// "Create Post", or `helpers.submit.post.create`.
    fn submit_text(&self, page: &RenderState) -> String {
        let (i18n, locale) = (page.i18n(), &page.locale);
        let action = match () {
            _ if self.object.is_undefined() => "submit",
            _ if is_saved(&self.object) => "update",
            _ => "create",
        };
        let model = i18n.human_model_name(locale, &self.model, 1);
        let of_model = self.keys(|model| format!("helpers.submit.{model}.{action}"));
        let keys: Vec<String> = of_model.chain([format!("helpers.submit.{action}")]).collect();
        i18n.first_of(locale, &keys, &[("model", &model)]).unwrap_or_default().trim().to_string()
    }

    /// `<button type="submit">`, with content from a text or a block.
    fn button(&self, state: &State, args: &[Value]) -> Result<Value, Error> {
        let (text, kwargs): (Option<Value>, Kwargs) = from_args(args)?;
        let page = RenderState::of(state)?;
        let content = block(state, &kwargs, &[])?.or(text.as_ref().map(html_of)).unwrap_or_else(|| escape_html(&self.submit_text(&page)));
        let button = Attributes::new([("name", "button"), ("type", "submit")]).with(&kwargs, &[])?;
        Ok(safe(element("button", &button, &content)))
    }

    /// Fields for associated records: `fields_for("comments")`, `fields_for("author")`. The block
    /// is there once for each record.
    ///
    /// Without a block it's a list of builders: `{% for c in f.fields_for("comments") %}`, and
    /// `{{ c.hidden_id() }}` has to be part of each.
    ///
    /// New records of a form come from the action, or from a script that copies a template:
    /// `fields_for("comments", {}, child_index="NEW")`.
    fn fields_for(self: &Arc<Self>, state: &State, args: &[Value]) -> Result<Value, Error> {
        let (association, object, kwargs): (String, Option<Value>, Kwargs) = from_args(args)?;
        let is_given = object.is_some();
        let object = object.map_or_else(|| self.value(&association), Ok)?;
        let unsaved = Struct::of(&self.object);
        let unsaved = unsaved.as_ref().and_then(|record| record.unsaved(&association)).and_then(|changes| changes.destroyed.as_ref());
        let index: Option<Value> = kwargs.get("child_index")?;

        let nested = |object: Value, index: Option<Value>, position: Option<usize>| {
            let is_record = Struct::of(&object).is_some() || index.is_some();
            let mut model = model_of(&object);
            if model.is_empty() {
                model = singularize(&association);
            }
            // Anything else than records are plain parameters: `post[settings][color]`.
            let mut scope = self.name(&if is_record { format!("{association}_attributes") } else { association.clone() });
            if let Some(index) = &index {
                scope.push_str(&format!("[{index}]"));
            }
            let model = translated(state, &object, model)?;
            let key = Struct::of(&object).and_then(|record| record.id().map(|id| id.to_string()));
            let is_destroyed = unsaved.is_some_and(|keys| match position {
                Some(_) => key.is_some_and(|key| keys.contains(&key)),
                None => true,
            });
            Ok(Value::from_object(FormBuilder {
                form: self.form.clone(),
                errors: Arc::new(self.errors.of_child(&association, position, Some(model.clone()))),
                object,
                model,
                scope,
                index,
                is_destroyed,
                has_id: AtomicBool::default(),
            }))
        };
        Unloaded::check(&object)?;
        let builders: Vec<Value> = match object.kind() {
            ValueKind::Seq | ValueKind::Iterable => {
                let all = object.try_iter()?.enumerate();
                let numbered = |(position, object): (usize, Value)| {
                    let index = index.as_ref().map_or_else(|| position.into(), |index| index.clone());
                    nested(object, Some(index), Some(position))
                };
                all.map(numbered).collect::<Result<_, Error>>()?
            }
            // There is no such record.
            ValueKind::None if !is_given => Vec::new(),
            _ => vec![nested(object, index, None)?],
        };
        if kwargs.get::<Option<Value>>("caller")?.is_none() {
            return Ok(builders.into());
        }
        let includes_id = kwargs.get::<Option<bool>>("include_id")?.unwrap_or(true);
        let mut html = String::new();
        for builder in builders {
            html.push_str(&block(state, &kwargs, std::slice::from_ref(&builder))?.unwrap_or_default());
            if let Some(builder) = builder.downcast_object::<FormBuilder>()
                && includes_id
                && !builder.has_id.load(Ordering::Relaxed)
            {
                html.push_str(&builder.hidden_id());
            }
        }
        Ok(safe(html))
    }

    /// The key of the record, so that it is changed instead of a new one made.
    fn hidden_id(&self) -> String {
        self.has_id.store(true, Ordering::Relaxed);
        let id = Struct::of(&self.object).and_then(|record| record.id().map(|id| id.to_string()));
        let field = |id: String| {
            let mut input = Attributes::new([("type", "hidden"), ("name", &self.name("id")), ("id", &self.id("id"))]);
            input.set_default("value", &id);
            input.set_default("autocomplete", "off");
            void_element("input", &input)
        };
        id.map(field).unwrap_or_default()
    }

    /// `<span class="error">Title can't be blank</span>`, or nothing.
    fn error_for(&self, attribute: &str, kwargs: &Kwargs) -> Result<Value, Error> {
        let messages: Vec<String> = self.names_of(attribute).iter().flat_map(|name| self.errors.full_messages_for(name)).collect();
        if messages.is_empty() {
            return Ok(safe(""));
        }
        let attributes = Attributes::new([("class", "error")]).with(kwargs, &[])?;
        Ok(safe(element("span", &attributes, &escape_html(&messages.join(", ")))))
    }

    /// A list of everything that is wrong.
    fn error_messages(&self, page: &RenderState, kwargs: &Kwargs) -> Result<Value, Error> {
        if self.errors.is_empty() {
            return Ok(safe(""));
        }
        let (i18n, locale) = (page.i18n(), &page.locale);
        let mut model = i18n.human_model_name(locale, &self.model, 1);
        if locale.starts_with("en") {
            // It is in the middle of the sentence.
            model = model.to_lowercase();
        }
        let count = self.errors.len().to_string();
        let of_model = self.keys(|model| format!("errors.template.header.{model}"));
        let keys: Vec<String> = of_model.chain(["errors.template.header".to_string()]).collect();
        let header = i18n.first_of(locale, &keys, &[("count", &count), ("model", &model)]).unwrap_or_default();
        let items: String = self.errors.full_messages().iter().map(|message| format!("<li>{}</li>", escape_html(message))).collect();
        let attributes = Attributes::new([("id", "error_explanation")]).with(kwargs, &[])?;
        Ok(safe(element("div", &attributes, &format!("<h2>{}</h2><ul>{items}</ul>", escape_html(&header)))))
    }
}

impl Object for FormBuilder {
    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        match key.as_str()? {
            "object" => Some(self.object.clone()),
            "object_name" => Some(self.scope.as_str().into()),
            "index" => self.index.clone(),
            _ => None,
        }
    }

    fn enumerate(self: &Arc<Self>) -> Enumerator {
        Enumerator::NonEnumerable
    }

    fn call_method(self: &Arc<Self>, state: &State<'_, '_>, method: &str, args: &[Value]) -> Result<Value, Error> {
        let page = &RenderState::of(state)?;
        if let Some((_, kind)) = INPUTS.iter().find(|(name, _)| *name == method) {
            return self.input(page, kind, args);
        }
        if let Some(pieces) = pieces_of(method) {
            let (attribute, kwargs): (String, Kwargs) = from_args(args)?;
            let (name, id, about) = (self.name(&attribute), self.id(&attribute), self.text_for(page, "label", &attribute));
            let html = date_selects(state, pieces, (&name, &id, &about), &self.value(&attribute)?, &kwargs)?;
            return Ok(self.mark(page, &attribute, html));
        }
        match method {
            "start" | "open" => Ok(safe(self.form.start())),
            "end" | "close" => Ok(safe("</form>")),
            "label" => self.label(state, page, args),
            "text_area" | "textarea" => {
                let (attribute, kwargs): (String, Kwargs) = from_args(args)?;
                let kwargs = self.with_placeholder(page, &attribute, kwargs)?;
                let html = text_area(&self.name(&attribute), &self.id(&attribute), &self.value(&attribute)?, &kwargs)?;
                Ok(self.mark(page, &attribute, html))
            }
            "rich_text_area" | "rich_textarea" => {
                let (attribute, kwargs): (String, Kwargs) = from_args(args)?;
                let kwargs = self.with_placeholder(page, &attribute, kwargs)?;
                let (id, value) = (self.id(&attribute), self.attribute(&attribute)?);
                let record = Struct::of(&self.object).and_then(|record| record.id().map(|id| format!("_{id}"))).unwrap_or_default();
                let input = format!("{id}_trix_input_{}{record}", names_of(&self.model).last().unwrap_or_default());
                let html = rich_text_area(page, &self.name(&attribute), &id, input.trim_end_matches('_'), &value, &kwargs)?;
                Ok(self.mark(page, &attribute, html))
            }
            "check_box" | "checkbox" => self.check_box(page, args),
            "radio_button" => self.radio_button(page, args),
            "select" => {
                let (attribute, choices, kwargs): (String, Option<Value>, Kwargs) = from_args(args)?;
                let choices = Choices::of(state, choices.as_ref(), &kwargs)?;
                self.select(state, page, &attribute, choices, &kwargs)
            }
            "collection_select" => {
                let (attribute, records, value, text, kwargs): (String, Value, String, String, Kwargs) = from_args(args)?;
                self.select(state, page, &attribute, Choices::of_collection(&records, &value, &text)?, &kwargs)
            }
            "grouped_collection_select" => {
                let (args, kwargs): (&[Value], Kwargs) = from_args(args)?;
                let [attribute, groups, names @ ..] = args else {
                    return Err(error("grouped_collection_select needs an attribute, the groups, and four names"));
                };
                let names = names.iter().map(text_of).collect::<Vec<_>>();
                let [items, label, value, text] = names.as_slice() else {
                    return Err(error("the names are those of a group's items and label, and of an item's value and text"));
                };
                self.select(state, page, &text_of(attribute), Choices::of_groups(groups, items, label, value, text)?, &kwargs)
            }
            "weekday_select" => {
                let (attribute, kwargs): (String, Kwargs) = from_args(args)?;
                self.select(state, page, &attribute, Choices::of_weekdays(page, &kwargs)?, &kwargs)
            }
            "time_zone_select" => {
                let (attribute, kwargs): (String, Kwargs) = from_args(args)?;
                self.select(state, page, &attribute, Choices::of_time_zones(&kwargs)?, &kwargs)
            }
            "collection_check_boxes" => self.collection_buttons(state, page, "checkbox", args),
            "collection_radio_buttons" => self.collection_buttons(state, page, "radio", args),
            "submit" => {
                let (text, kwargs): (Option<Value>, Kwargs) = from_args(args)?;
                self.submit(page, text, &kwargs)
            }
            "button" => self.button(state, args),
            "fields_for" => self.fields_for(state, args),
            "hidden_id" => Ok(safe(self.hidden_id())),
            "uploaded_files" => from_args::<(String,)>(args).map(|(attribute,)| self.uploaded_files(&attribute).into()),
            "error_messages" => from_args::<(Kwargs,)>(args).and_then(|(kwargs,)| self.error_messages(page, &kwargs)),
            "error_for" => from_args::<(String, Kwargs)>(args).and_then(|(attribute, kwargs)| self.error_for(&attribute, &kwargs)),
            "errors_for" | "errors" => {
                let (attribute,): (String,) = from_args(args)?;
                Ok(self.names_of(&attribute).iter().flat_map(|name| self.errors.on(name)).collect::<Vec<_>>().into())
            }
            "field_name" => {
                let (attribute, kwargs): (String, Kwargs) = from_args(args)?;
                let end = if kwargs.get::<Option<bool>>("multiple")?.unwrap_or_default() { "[]" } else { "" };
                Ok((self.name(&attribute) + end).into())
            }
            "field_id" => from_args::<(String,)>(args).map(|(attribute,)| self.id(&attribute).into()),
            "value" => from_args::<(String,)>(args).and_then(|(attribute,)| self.value(&attribute)),
            _ => Err(Error::new(ErrorKind::UnknownMethod, format!("forms have no {method}"))),
        }
    }
}

/// `b` in `{% call(b) f.collection_check_boxes("tag_ids", tags, "id", "name") %}`.
#[derive(Debug)]
struct ChoiceButton {
    kind: &'static str,
    name: String,
    id: String,
    is_checked: bool,
    value: Value,
    text: Value,
    object: Value,
    attributes: Attributes,
}

impl ChoiceButton {
    fn button(&self, kwargs: &Kwargs) -> Result<String, Error> {
        let mut button = Attributes::new([("type", self.kind), ("name", &self.name), ("id", &self.id)]);
        button.set_text("value", &self.value);
        button.set("checked", &self.is_checked.into())?;
        Ok(format!("<input{}>", button.and(&self.attributes).with(kwargs, &[])?))
    }

    fn label(&self, block: Option<String>, text: Option<Value>, kwargs: &Kwargs) -> Result<String, Error> {
        let label = Attributes::new([("for", self.id.as_str())]).with(kwargs, &[])?;
        Ok(element("label", &label, &block.unwrap_or_else(|| html_of(text.as_ref().unwrap_or(&self.text)))))
    }
}

impl Object for ChoiceButton {
    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        match key.as_str()? {
            "object" => Some(self.object.clone()),
            "value" => Some(self.value.clone()),
            "text" => Some(self.text.clone()),
            "checked" => Some(self.is_checked.into()),
            "id" => Some(self.id.as_str().into()),
            _ => None,
        }
    }

    fn call_method(self: &Arc<Self>, state: &State<'_, '_>, method: &str, args: &[Value]) -> Result<Value, Error> {
        match method {
            "check_box" | "radio_button" => from_args::<(Kwargs,)>(args).and_then(|(kwargs,)| self.button(&kwargs)).map(safe),
            "label" => {
                let (text, kwargs): (Option<Value>, Kwargs) = from_args(args)?;
                self.label(block(state, &kwargs, &[])?, text, &kwargs).map(safe)
            }
            _ => Err(ErrorKind::UnknownMethod.into()),
        }
    }
}

/// The id of a field: `post_comments_attributes_0_body` for `post[comments_attributes][0][body]`.
fn id_for(name: &str) -> String {
    let is_kept = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | ':' | '.');
    let id = name.replace(']', "").replace(|c: char| !is_kept(c), "_");
    id.trim_end_matches('_').to_string()
}

/// The part of an id that stands for a value.
fn id_part(value: &Value) -> String {
    let text = text_of(value).replace(|c: char| c.is_whitespace() || c == '.', "_");
    text.chars().filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_')).collect::<String>().to_lowercase()
}

/// A hidden field for when nothing is chosen in the one with the same name.
fn hidden_twin(name: &str, value: &Value, kwargs: &Kwargs) -> Result<String, Error> {
    let mut hidden = Attributes::new([("type", "hidden"), ("name", name)]);
    hidden.set_text("value", value);
    hidden.set_text("autocomplete", &"off".into());
    for name in ["disabled", "form"] {
        if let Some(value) = kwargs.get::<Option<Value>>(name)?.filter(|value| value.as_str().is_some() || value.kind() == ValueKind::Bool)
        {
            hidden.set(name, &value)?;
        }
    }
    Ok(void_element("input", &hidden))
}

/// A value the way that inputs of this kind want it, with times on the clocks of the page.
fn written(kind: &str, value: &Value, zone: Tz) -> Value {
    let pattern = match kind {
        "date" => "%Y-%m-%d",
        "month" => "%Y-%m",
        "week" => "%G-W%V",
        "time" => "%H:%M",
        "datetime-local" => "%Y-%m-%dT%H:%M",
        _ => return value.clone(),
    };
    let Ok(Some(moment)) = Moment::of(value) else { return value.clone() };
    let time = moment.in_zone(zone);
    let has_seconds = ["time", "datetime-local"].contains(&kind) && time.second() != 0;
    time.format(&format!("{pattern}{}", if has_seconds { ":%S" } else { "" })).to_string().into()
}

/// `<input>`, with the value of the argument `value` or this one.
fn input(page: &RenderState, kind: &str, name: &str, id: &str, value: &Value, kwargs: &Kwargs) -> Result<String, Error> {
    let mut input = Attributes::new([("type", kind), ("name", name), ("id", id)]);
    let value = in_field(kwargs.get::<Option<Value>>("value")?.unwrap_or_else(|| value.clone()))?;
    if !is_nothing(&value) {
        input.set_text("value", &written(kind, &value, page.zone));
    }
    if kind == "hidden" {
        input.set_default("autocomplete", "off");
    }
    // `within=[1, 10]` is short for both.
    let range = kwargs.get::<Option<Value>>("within")?.map(|range| range.try_iter().map(|ends| ends.collect::<Vec<_>>())).transpose()?;
    let range = range.unwrap_or_default();
    for (name, end) in [("min", range.first()), ("max", range.last())] {
        if let Some(limit) = kwargs.get::<Option<Value>>(name)?.as_ref().or(end) {
            input.set_text(name, &written(kind, limit, page.zone));
        }
    }
    Ok(void_element("input", &input.with(kwargs, &["value", "min", "max", "within"])?))
}

/// `direct_upload=true`: the script `@rails/activestorage` sends the files to the service, before
/// it sends the form. `service="amazon"` is needed if it isn't the usual one.
fn file_input(page: &RenderState, name: &str, id: &str, kwargs: &Kwargs) -> Result<String, Error> {
    let mut input = Attributes::new([("type", "file"), ("name", name), ("id", id)]);
    let service: Option<String> = kwargs.get("service")?;
    if kwargs.get::<Option<bool>>("direct_upload")?.unwrap_or_default() {
        input.set_default("data-direct-upload-url", &direct_uploads_url(page, service.as_deref())?);
    }
    Ok(void_element("input", &input.with(kwargs, &["direct_upload", "service"])?))
}

/// A value as a field has it: of a text with formatting, that's the HTML that is stored.
fn in_field(value: Value) -> Result<Value, Error> {
    match TextValue::of(&value) {
        Some(text) => text.for_form().map(Value::from),
        None => Ok(value),
    }
}

/// The editor for [texts with formatting](crate::rich_text), and the hidden field `input` with the
/// HTML that the form sends. Files go to the storage at once, or to `service="amazon"` if that
/// isn't the usual one.
fn rich_text_area(page: &RenderState, name: &str, id: &str, input: &str, value: &Value, kwargs: &Kwargs) -> Result<String, Error> {
    let value = kwargs.get::<Option<Value>>("value")?.unwrap_or_else(|| value.clone());
    Unloaded::check(&value)?;
    // A visitor's text that isn't in such a field is the editor's own HTML already.
    let html = TextValue::of(&value).map_or_else(|| Ok(text_of(&value)), |text| text.for_editor())?;
    let hidden = [("type", "hidden"), ("name", name), ("id", input), ("value", &html), ("autocomplete", "off")];
    let mut editor = Attributes::new([("id", id), ("input", input)]);
    let service: Option<String> = kwargs.get("service")?;
    editor.set_default("data-direct-upload-url", &direct_uploads_url(page, service.as_deref())?);
    editor.set_default("data-blob-url-template", &file_url_template(page)?);
    let mut editor = editor.with(kwargs, &["value", "service"])?;
    editor.set_default("class", "trix-content");
    Ok(void_element("input", &Attributes::new(hidden)) + &element("trix-editor", &editor, ""))
}

fn text_area(name: &str, id: &str, value: &Value, kwargs: &Kwargs) -> Result<String, Error> {
    let value = in_field(kwargs.get::<Option<Value>>("value")?.unwrap_or_else(|| value.clone()))?;
    let mut area = Attributes::new([("name", name), ("id", id)]);
    if let Some(size) = kwargs.get::<Option<String>>("size")?
        && let Some((columns, rows)) = size.split_once('x')
    {
        area.set_default("cols", columns);
        area.set_default("rows", rows);
    }
    // Browsers skip the first line break.
    Ok(element("textarea", &area.with(kwargs, &["value", "size"])?, &format!("\n{}", html_of(&value))))
}

/// A check box or a radio button. `checked` among the arguments decides over what the record says.
fn button_of(kind: &str, name: &str, id: &str, value: &Value, is_checked: bool, kwargs: &Kwargs) -> Result<String, Error> {
    let mut button = Attributes::new([("type", kind), ("name", name), ("id", id)]);
    button.set_text("value", value);
    button.set("checked", &is_checked.into())?;
    Ok(void_element("input", &button.with(kwargs, &["multiple", "include_hidden"])?))
}

/// What a `<select>` uses itself. `disabled` can be a list of choices.
const SELECT_OPTIONS: [&str; 8] = ["prompt", "include_blank", "include_hidden", "selected", "disabled", "multiple", "start", "priority"];

pub(super) fn select(state: &State, name: &str, id: &str, choices: Choices, value: &Value, kwargs: &Kwargs) -> Result<String, Error> {
    let is_multiple = kwargs.get::<Option<bool>>("multiple")?.unwrap_or_default();
    let selected = kwargs.get::<Option<Value>>("selected")?.unwrap_or_else(|| value.clone());
    let disabled: Option<Value> = kwargs.get("disabled")?;
    let (is_disabled, disabled) = match disabled {
        Some(all) if all.kind() == ValueKind::Bool => (all.is_true(), Value::UNDEFINED),
        some => (false, some.unwrap_or_default()),
    };
    let mut select = Attributes::new([("name", format!("{name}{}", if is_multiple { "[]" } else { "" })), ("id", id.to_string())]);
    select.set("multiple", &is_multiple.into())?;
    select.set("disabled", &is_disabled.into())?;

    let prompt = match kwargs.get::<Option<Value>>("prompt")? {
        Some(prompt) if prompt.kind() == ValueKind::Bool => {
            prompt.is_true().then(|| RenderState::of(state).map(|page| page.translate("helpers.select.prompt", &[]).into())).transpose()?
        }
        prompt => prompt,
    };
    let blank: Option<Value> = kwargs.get("include_blank")?;
    // Without an empty choice, browsers would take the first one for what the visitor wants.
    let is_required = kwargs.get::<Option<bool>>("required")?.unwrap_or_default() && !is_multiple && !kwargs.has("size");
    let blank = blank.or((is_required && prompt.is_none()).then(|| Value::from(true)));
    let mut content = String::new();
    if let Some(blank) = blank.filter(Value::is_true) {
        content.push_str(&match blank.as_str() {
            Some(_) => format!("<option value=\"\">{}</option>", html_of(&blank)),
            None => "<option value=\"\" label=\" \"></option>".to_string(),
        });
    }
    if let Some(prompt) = prompt.filter(|_| text_of(&selected).is_empty()) {
        content.push_str(&format!("<option value=\"\">{}</option>", html_of(&prompt)));
    }
    content.push_str(&choices.write(&selected, &disabled)?);

    let html = element("select", &select.with(kwargs, &SELECT_OPTIONS)?, &content);
    if is_multiple && kwargs.get::<Option<bool>>("include_hidden")?.unwrap_or(true) {
        // Browsers send nothing if nothing is selected.
        return Ok(hidden_twin(&format!("{name}[]"), &"".into(), kwargs)? + &html);
    }
    Ok(html)
}
