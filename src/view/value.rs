//! Values for templates.
//!
//! A struct looks like a map to a template. Here it also keeps its name, so that helpers know
//! what a record is called and where it is found: `link_to(post.title, post)`, `dom_id(post)`.

use super::json::is_json;
use crate::record::associations::is_ids_param;
use crate::record::key::Refused;
use crate::record::{self, Errors};
use crate::support::{lock, pluralize, underscore};
use minijinja::value::{DynObject, Enumerator, Object, ObjectRepr, Value, from_args, merge_maps};
use minijinja::{Error, ErrorKind, State};
use serde::ser::{self, Serialize, Serializer};
use std::any::type_name;
use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::fmt::Display;
use std::sync::{Arc, Mutex};

/// The variables of a template.
///
/// ```
/// use noolara::view::context;
/// # let post = "a post";
/// # let defaults = context! { page => 1 };
/// let variables = context! { post, title => "Posts", ..defaults };
/// assert_eq!(variables.get_attr("title").unwrap().as_str(), Some("Posts"));
/// ```
#[macro_export]
macro_rules! context {
    ($($name:ident $(=> $value:expr)?),* $(, ..$others:expr)* $(,)?) => {
        $crate::view::variables([$((stringify!($name), $crate::context!(@ $name $($value)?))),*], [$($crate::view::to_value(&$others)),*])
    };
    ($(..$others:expr),+ $(,)?) => {
        $crate::view::variables([], [$($crate::view::to_value(&$others)),*])
    };
    (@ $name:ident) => { $crate::view::to_value(&$name) };
    (@ $name:ident $value:expr) => { $crate::view::to_value(&$value) };
}

#[doc(hidden)]
pub fn variables(named: impl IntoIterator<Item = (&'static str, Value)>, others: impl IntoIterator<Item = Value>) -> Value {
    let named = named.into_iter().map(|(name, value)| (name.trim_start_matches("r#"), value)).collect::<Value>();
    merge(std::iter::once(named).chain(others))
}

/// The variables of several maps. If more than one has the same variable, the first one counts.
pub(crate) fn merge(maps: impl IntoIterator<Item = Value>) -> Value {
    // For `merge_maps` it is the last one.
    let mut maps: Vec<Value> = maps.into_iter().collect();
    maps.reverse();
    merge_maps(maps)
}

/// Turn something into a value for templates, as `context!` does.
pub fn to_value<T: Serialize + ?Sized>(value: &T) -> Value {
    convert(value).unwrap_or_else(|e| Error::new(ErrorKind::BadSerialization, e.0).into())
}

thread_local! {
    /// What a type wants to be in templates instead of what it is serialized to.
    static OFFERED: RefCell<Option<Value>> = const { RefCell::new(None) };
    /// Set after the primary key of a record.
    static KEY: RefCell<Option<Key>> = const { RefCell::new(None) };
    /// Set after an association that a form has changed.
    static UNSAVED: RefCell<Option<Unsaved>> = const { RefCell::new(None) };
    /// Set after something that isn't loaded.
    static UNLOADED: Cell<bool> = const { Cell::new(false) };
    /// What the template that is being rendered wanted to know, but can't.
    static ASKED: RefCell<Option<String>> = const { RefCell::new(None) };
    /// What went wrong while a value became text, where nobody could be told.
    static FAILED: RefCell<Option<Error>> = const { RefCell::new(None) };
}

/// Let the template fail that is being rendered, once it's through.
pub(crate) fn fail(error: Error) {
    FAILED.with_borrow_mut(|failed| {
        failed.get_or_insert(error);
    });
}

/// What a form has changed about associated records, but isn't saved yet. If the owner is invalid,
/// the form has to show it again.
#[derive(Debug, Default)]
pub(crate) struct Unsaved {
    /// The keys of the records that were chosen instead: `tag_ids`.
    pub ids: Option<Vec<Value>>,
    /// The keys of the records that will be destroyed. The key of a single one doesn't matter.
    pub destroyed: Option<Vec<String>>,
    /// The name of the model of a parent that was assigned. The record's type column may not have it
    /// yet.
    pub model: Option<&'static str>,
    /// Files that are uploaded already, but don't belong to the record yet.
    pub uploads: Vec<Value>,
}

/// An association that isn't loaded, or files. Whatever a template does with it is an error that
/// tells how to load it, except for asking whether there is something: see
/// [`watch`](Self::watch).
#[derive(Debug)]
pub(crate) struct Unloaded {
    /// `"blog_post"`
    model: String,
    field: &'static str,
}

impl Unloaded {
    /// An error if this is something that isn't loaded.
    pub fn check(value: &Value) -> Result<(), Error> {
        value.downcast_object::<Unloaded>().map_or(Ok(()), |unloaded| Err(unloaded.error()))
    }

    /// Render a template. If it asks for something that isn't loaded, that is an error, or a
    /// warning in the log.
    pub fn watch(template: &str, is_strict: bool, render: impl FnOnce() -> Result<String, Error>) -> Result<String, Error> {
        static KNOWN: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
        let (outer, outer_failure) = (ASKED.take(), FAILED.take());
        let result = render();
        let asked = ASKED.replace(outer).filter(|_| result.is_ok()).map(|question| format!("{question} (in {template})"));
        if let Some(error) = FAILED.replace(outer_failure).filter(|_| result.is_ok()) {
            return Err(error);
        }
        match asked {
            Some(message) if is_strict => return Err(Error::new(ErrorKind::InvalidOperation, message)),
            Some(message) if lock(&KNOWN).insert(message.clone()) => log::warn!("{message}"),
            _ => {}
        }
        result
    }

    fn message(&self) -> String {
        let Unloaded { model, field } = self;
        format!("`{field}` of a {model} isn't loaded: add `.includes(\"{field}\")` to the query")
    }

    fn error(&self) -> Error {
        Error::new(ErrorKind::InvalidOperation, self.message())
    }

    fn ask(&self) {
        ASKED.with_borrow_mut(|asked| {
            asked.get_or_insert_with(|| self.message());
        });
    }
}

impl Object for Unloaded {
    fn get_value(self: &Arc<Self>, _: &Value) -> Option<Value> {
        Some(self.error().into())
    }

    /// Whoever looks at the first item gets the error. It's also what decides whether two values
    /// are the same.
    fn enumerate(self: &Arc<Self>) -> Enumerator {
        self.ask();
        let mut first = Some(Value::from(self.error()));
        Enumerator::Iter(Box::new(std::iter::from_fn(move || first.take())))
    }

    fn is_true(self: &Arc<Self>) -> bool {
        self.ask();
        false
    }

    fn call_method(self: &Arc<Self>, _: &State<'_, '_>, _: &str, _: &[Value]) -> Result<Value, Error> {
        Err(self.error())
    }
}

/// What the primary key of a record knows about it.
#[derive(Debug, Default)]
struct Key {
    /// What `to_param` returned when the record was loaded or saved, if that isn't just its key.
    param: Option<Arc<str>>,
    /// The namespace of the model, which is known once the record was loaded or saved.
    namespace: Option<&'static str>,
    /// Parameters that don't fit their attributes.
    refused: Vec<Refused>,
}

/// Whether this is the serializer that makes values for templates.
fn is_for_templates<S>() -> bool {
    type_name::<S>() == type_name::<ForTemplates>()
}

/// Called by the primary key of a record, so that templates know which field it is.
pub(crate) fn report_key<S: Serializer>(param: Option<&Arc<str>>, namespace: Option<&'static str>, refused: &[Refused]) {
    if is_for_templates::<S>() {
        KEY.set(Some(Key { param: param.cloned(), namespace, refused: refused.to_vec() }));
    }
}

/// A primary key of several columns. In a template it's what stands for the record in a URL, such as
/// `3_XYZ`, and `product.id[1]` is one of its parts. In JSON it's a list.
#[derive(Debug)]
struct KeyOfSeveral {
    text: String,
    parts: Vec<Value>,
}

impl Object for KeyOfSeveral {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        if is_json() { ObjectRepr::Seq } else { ObjectRepr::Plain }
    }

    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        self.parts.get(key.as_usize()?).cloned()
    }

    fn enumerate(self: &Arc<Self>) -> Enumerator {
        Enumerator::Seq(self.parts.len())
    }

    fn custom_cmp(self: &Arc<Self>, other: &DynObject) -> Option<std::cmp::Ordering> {
        other.downcast_ref::<Self>().map(|other| self.text.cmp(&other.text))
    }

    fn render(self: &Arc<Self>, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

/// [`offer`] a key, if it's one of several columns.
pub(crate) fn offer_key_of_several<S: Serializer, K: Serialize>(key: &K) -> bool {
    type_name::<K>().starts_with('(')
        && offer::<S>(|| {
            let parts: Vec<Value> = to_value(key).try_iter().map(Iterator::collect).unwrap_or_default();
            let text = record::Value::Tuple(parts.iter().map(|part| part.to_string().into()).collect()).to_string();
            Value::from_object(KeyOfSeveral { text, parts })
        })
}

/// Called by an association that has changes.
pub(crate) fn report_unsaved<S: Serializer>(changes: impl FnOnce() -> Unsaved) {
    if is_for_templates::<S>() {
        UNSAVED.set(Some(changes()));
    }
}

/// Called by an association that isn't loaded.
pub(crate) fn report_unloaded<S: Serializer>() {
    if is_for_templates::<S>() {
        UNLOADED.set(true);
    }
}

/// Offer an object to templates. If this is true, whatever is serialized then is ignored.
pub(crate) fn offer<S: Serializer>(object: impl FnOnce() -> Value) -> bool {
    if is_for_templates::<S>() {
        OFFERED.set(Some(object()));
    }
    is_for_templates::<S>()
}

fn convert<T: Serialize + ?Sized>(value: &T) -> Result<Value, Invalid> {
    if type_name::<T>().trim_start_matches('&') == type_name::<Value>() {
        // It is one already, and gets through this unchanged.
        return Ok(Value::from_serialize(value));
    }
    let converted = value.serialize(ForTemplates);
    let offered = OFFERED.take();
    Ok(offered.unwrap_or(converted?))
}

/// A struct, which may well be a record.
#[derive(Debug, Default)]
pub(crate) struct Struct {
    /// `"BlogPost"`
    name: &'static str,
    fields: Vec<(&'static str, Value)>,
    /// The field with the primary key.
    key: &'static str,
    param: Option<Arc<str>>,
    /// `"shop"`
    pub namespace: Option<&'static str>,
    refused: Vec<Refused>,
    /// Associations and what is about to change.
    unsaved: Vec<(&'static str, Unsaved)>,
}

impl Struct {
    pub fn of(value: &Value) -> Option<Arc<Struct>> {
        value.downcast_object::<Struct>()
    }

    /// `"blog_post"`
    pub fn model(&self) -> String {
        underscore(self.name)
    }

    /// `"blog_posts"`
    pub fn plural(&self) -> String {
        pluralize(&self.model())
    }

    pub fn field(&self, name: &str) -> Option<&Value> {
        self.fields.iter().find(|(known, _)| *known == name).map(|(_, value)| value)
    }

    /// What a visitor wrote into the form for an attribute that can't take it.
    pub fn refused(&self, name: &str) -> Option<Value> {
        let refused = self.refused.iter().find(|refused| refused.attribute == name)?;
        let kept = refused.kept.as_ref().filter(|kept| !kept.is_null()).map(|kept| Value::from_serialize(kept.to_json()));
        let current = self.field(name).filter(|value| !value.is_none());
        (current == kept.as_ref()).then(|| Value::from_serialize(&refused.param))
    }

    /// `tag_ids`: the keys of the chosen or else of the loaded `tags`. An error if they aren't
    /// known.
    pub fn ids(&self, name: &str) -> Option<Result<Value, Error>> {
        if !name.ends_with("_ids") {
            return None;
        }
        let (association, records) = self.fields.iter().find(|(field, _)| is_ids_param(name, field))?;
        if let Some(ids) = self.unsaved(association).and_then(|changes| changes.ids.clone()) {
            return Some(Ok(ids.into()));
        }
        if let Err(e) = Unloaded::check(records) {
            return Some(Err(e));
        }
        let keys = records.try_iter().map(|all| all.filter_map(|record| Struct::of(&record)?.id().cloned()).collect::<Vec<_>>());
        Some(keys.map(Value::from))
    }

    pub fn unsaved(&self, association: &str) -> Option<&Unsaved> {
        self.unsaved.iter().find(|(name, _)| *name == association).map(|(_, changes)| changes)
    }

    /// The key, unless the record is a new one.
    pub fn id(&self) -> Option<&Value> {
        self.field(self.key).filter(|id| !id.is_none())
    }

    /// Changes whenever the record does: `blog_posts/7-20261222101530000000`.
    pub fn cache_key(&self) -> String {
        let name = self.namespace.map_or_else(|| self.plural(), |namespace| format!("{namespace}/{}", self.plural()));
        let Some(id) = self.id() else { return format!("{name}/new") };
        let changed = self.field("updated_at").map(|time| time.to_string().replace(|c: char| !c.is_ascii_digit(), ""));
        match changed.filter(|time| !time.is_empty()) {
            Some(time) => format!("{name}/{id}-{time}"),
            None => format!("{name}/{id}"),
        }
    }

    /// What stands for the record in a URL.
    pub fn param(&self) -> Option<String> {
        self.id().map(|id| self.param.as_ref().map_or_else(|| id.to_string(), |param| param.to_string()))
    }
}

impl Object for Struct {
    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        let name = key.as_str()?;
        self.field(name).cloned().or_else(|| self.ids(name)?.ok())
    }

    /// Without what isn't loaded, so that a record can be shown as JSON.
    fn enumerate(self: &Arc<Self>) -> Enumerator {
        let known = self.fields.iter().filter(|(_, value)| value.downcast_object_ref::<Unloaded>().is_none());
        Enumerator::Values(known.map(|(name, _)| Value::from(*name)).collect())
    }
}

/// `errors.title` is a list of messages; `errors.full_messages` has all of them.
impl Object for Errors {
    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        match key.as_str()? {
            "full_messages" => Some(self.full_messages().into()),
            attribute if self.includes(attribute) => Some(self.on(attribute).into()),
            _ => None,
        }
    }

    fn enumerate(self: &Arc<Self>) -> Enumerator {
        Enumerator::Values(self.attributes().into_iter().map(Value::from).collect())
    }

    fn call_method(self: &Arc<Self>, _state: &State<'_, '_>, method: &str, args: &[Value]) -> Result<Value, Error> {
        match method {
            "full_messages" => from_args::<()>(args).map(|()| self.full_messages().into()),
            "full_messages_for" => from_args::<(&str,)>(args).map(|(attribute,)| self.full_messages_for(attribute).into()),
            "on" => from_args::<(&str,)>(args).map(|(attribute,)| self.on(attribute).into()),
            "count" => from_args::<()>(args).map(|()| self.len().into()),
            "any" => from_args::<()>(args).map(|()| (!self.is_empty()).into()),
            _ => Err(ErrorKind::UnknownMethod.into()),
        }
    }

    fn custom_cmp(self: &Arc<Self>, other: &DynObject) -> Option<std::cmp::Ordering> {
        let other = other.downcast_ref::<Errors>()?;
        Some(self.to_string().cmp(&other.to_string()))
    }
}

/// Something that can't be a value, such as a map with keys that aren't text or numbers.
#[derive(Debug)]
struct Invalid(String);

impl std::error::Error for Invalid {}

impl Display for Invalid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl ser::Error for Invalid {
    fn custom<T: Display>(message: T) -> Self {
        Invalid(message.to_string())
    }
}

struct ForTemplates;

macro_rules! plain {
    ($($method:ident: $type:ty),*) => {$(
        fn $method(self, value: $type) -> Result<Value, Invalid> {
            Ok(value.into())
        }
    )*};
}

/// The value of an enum variant with data: `{"Variant": data}`.
fn variant(name: &'static str, value: Value) -> Value {
    [(name, value)].into_iter().collect()
}

impl Serializer for ForTemplates {
    type Ok = Value;
    type Error = Invalid;
    type SerializeSeq = List;
    type SerializeTuple = List;
    type SerializeTupleStruct = List;
    type SerializeTupleVariant = List;
    type SerializeMap = Map;
    type SerializeStruct = Fields;
    type SerializeStructVariant = Fields;

    plain! {
        serialize_bool: bool, serialize_i8: i8, serialize_i16: i16, serialize_i32: i32, serialize_i64: i64, serialize_i128: i128,
        serialize_u8: u8, serialize_u16: u16, serialize_u32: u32, serialize_u64: u64, serialize_u128: u128,
        serialize_f32: f32, serialize_f64: f64, serialize_char: char, serialize_str: &str
    }

    fn serialize_bytes(self, bytes: &[u8]) -> Result<Value, Invalid> {
        Ok(Value::from_bytes(bytes.to_vec()))
    }

    fn serialize_none(self) -> Result<Value, Invalid> {
        Ok(Value::from(()))
    }

    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<Value, Invalid> {
        convert(value)
    }

    fn serialize_unit(self) -> Result<Value, Invalid> {
        Ok(Value::from(()))
    }

    fn serialize_unit_struct(self, _name: &'static str) -> Result<Value, Invalid> {
        Ok(Value::from(()))
    }

    fn serialize_unit_variant(self, _name: &'static str, _index: u32, variant: &'static str) -> Result<Value, Invalid> {
        Ok(variant.into())
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(self, _name: &'static str, value: &T) -> Result<Value, Invalid> {
        convert(value)
    }

    fn serialize_newtype_variant<T>(self, _name: &'static str, _index: u32, name: &'static str, value: &T) -> Result<Value, Invalid>
    where
        T: Serialize + ?Sized,
    {
        Ok(variant(name, convert(value)?))
    }

    fn serialize_seq(self, _length: Option<usize>) -> Result<List, Invalid> {
        Ok(List::default())
    }

    fn serialize_tuple(self, _length: usize) -> Result<List, Invalid> {
        Ok(List::default())
    }

    fn serialize_tuple_struct(self, _name: &'static str, _length: usize) -> Result<List, Invalid> {
        Ok(List::default())
    }

    fn serialize_tuple_variant(self, _name: &'static str, _index: u32, variant: &'static str, _length: usize) -> Result<List, Invalid> {
        Ok(List { variant: Some(variant), items: Vec::new() })
    }

    fn serialize_map(self, _length: Option<usize>) -> Result<Map, Invalid> {
        Ok(Map::default())
    }

    fn serialize_struct(self, name: &'static str, length: usize) -> Result<Fields, Invalid> {
        let fields = Struct { name, fields: Vec::with_capacity(length), key: "id", ..Struct::default() };
        Ok(Fields { variant: None, fields, unloaded: Vec::new() })
    }

    fn serialize_struct_variant(self, name: &'static str, _: u32, variant: &'static str, length: usize) -> Result<Fields, Invalid> {
        Ok(Fields { variant: Some(variant), ..self.serialize_struct(name, length)? })
    }
}

#[derive(Default)]
struct List {
    variant: Option<&'static str>,
    items: Vec<Value>,
}

macro_rules! list {
    ($($trait:ident::$method:ident),*) => {$(
        impl ser::$trait for List {
            type Ok = Value;
            type Error = Invalid;

            fn $method<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Invalid> {
                self.items.push(convert(value)?);
                KEY.take();
                Ok(())
            }

            fn end(self) -> Result<Value, Invalid> {
                let list = Value::from(self.items);
                Ok(match self.variant {
                    Some(name) => variant(name, list),
                    None => list,
                })
            }
        }
    )*};
}
list!(
    SerializeSeq::serialize_element,
    SerializeTuple::serialize_element,
    SerializeTupleStruct::serialize_field,
    SerializeTupleVariant::serialize_field
);

#[derive(Default)]
struct Map {
    pairs: Vec<(Value, Value)>,
}

impl ser::SerializeMap for Map {
    type Ok = Value;
    type Error = Invalid;

    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<(), Invalid> {
        self.pairs.push((convert(key)?, Value::UNDEFINED));
        Ok(())
    }

    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Invalid> {
        let value = convert(value)?;
        KEY.take();
        if let Some((_, last)) = self.pairs.last_mut() {
            *last = value;
        }
        Ok(())
    }

    fn end(self) -> Result<Value, Invalid> {
        Ok(self.pairs.into_iter().collect())
    }
}

struct Fields {
    variant: Option<&'static str>,
    fields: Struct,
    /// The fields with associations that aren't loaded.
    unloaded: Vec<usize>,
}

impl Fields {
    /// A record that isn't saved yet has no associated records that could be loaded.
    fn mark_unloaded(&mut self) {
        if self.fields.id().is_none() {
            return;
        }
        let model = self.fields.model();
        for index in &self.unloaded {
            let (field, value) = &mut self.fields.fields[*index];
            *value = Value::from_object(Unloaded { model: model.clone(), field });
        }
    }
}

macro_rules! fields {
    ($($trait:ident),*) => {$(
        impl ser::$trait for Fields {
            type Ok = Value;
            type Error = Invalid;

            fn serialize_field<T: Serialize + ?Sized>(&mut self, name: &'static str, value: &T) -> Result<(), Invalid> {
                self.fields.fields.push((name, convert(value)?));
                if let Some(key) = KEY.take() {
                    self.fields.key = name;
                    self.fields.param = key.param;
                    self.fields.namespace = key.namespace;
                    self.fields.refused = key.refused;
                }
                if let Some(changes) = UNSAVED.take() {
                    self.fields.unsaved.push((name, changes));
                }
                if UNLOADED.take() {
                    self.unloaded.push(self.fields.fields.len() - 1);
                }
                Ok(())
            }

            fn end(mut self) -> Result<Value, Invalid> {
                self.mark_unloaded();
                let fields = Value::from_object(self.fields);
                Ok(match self.variant {
                    Some(name) => variant(name, fields),
                    None => fields,
                })
            }
        }
    )*};
}
fields!(SerializeStruct, SerializeStructVariant);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::Id;
    use std::collections::{BTreeMap, HashMap};

    #[derive(serde::Serialize)]
    struct Author {
        id: Option<i64>,
        name: String,
    }

    #[derive(serde::Serialize)]
    enum Shape {
        Dot,
        Circle { radius: f64 },
        Line(i32, i32),
        Text(String),
    }

    #[derive(serde::Serialize)]
    struct BlogPost {
        id: Id,
        title: String,
        author: Option<Author>,
        shapes: Vec<Shape>,
        errors: Errors,
        body: Value,
    }

    #[test]
    fn structs_keep_their_names() {
        let mut errors = Errors::new();
        errors.add_kind("title", "blank");
        let post = BlogPost {
            id: 7.into(),
            title: "Çay".into(),
            author: Some(Author { id: None, name: "Ada".into() }),
            shapes: vec![Shape::Dot, Shape::Circle { radius: 1.5 }, Shape::Line(1, 2), Shape::Text("x".into())],
            errors,
            body: Value::from_safe_string("<b>".into()),
        };
        let value = context! { post, n => 3u8, ..context! { n => 4, more => [1, 2] } };
        let page = "{{ post.title }} {{ post.author.name }} {{ post.shapes }} {{ post.errors.full_messages[0] }} \
                    {{ post.errors.title }} {{ post.errors.count() }} {{ post.errors.body is defined }} {{ n + more[1] }} {{ post.body is safe }}";
        let out = minijinja::Environment::new().render_str(page, &value).unwrap();
        let shapes = r#"["Dot", {"Circle": {"radius": 1.5}}, {"Line": [1, 2]}, {"Text": "x"}]"#;
        assert_eq!(out, format!("Çay Ada {shapes} Title can't be blank [\"can't be blank\"] 1 False 5 True"));

        let post = Struct::of(&value.get_attr("post").unwrap()).unwrap();
        assert_eq!((post.model(), post.plural(), post.param()), ("blog_post".into(), "blog_posts".into(), Some("7".into())));
        let author = Struct::of(post.field("author").unwrap()).unwrap();
        assert_eq!((author.model(), author.param()), ("author".into(), None));
        // The rest of the program sees nothing of this.
        assert_eq!(serde_json::to_value(post.field("errors").unwrap()).unwrap(), serde_json::json!({"title": ["can't be blank"]}));
    }

    #[test]
    fn maps_and_things_that_do_not_work() {
        let value = to_value(&HashMap::from([(1, "one")]));
        assert_eq!(value.get_item(&Value::from(1)).unwrap().as_str(), Some("one"));
        assert_eq!(to_value(&BTreeMap::from([("a", ()), ("b", ())])).try_iter().unwrap().count(), 2);
        struct Broken;
        impl Serialize for Broken {
            fn serialize<S: Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
                Err(ser::Error::custom("broken"))
            }
        }
        let error = minijinja::Environment::new().render_str("{{ x }}", context! { x => Broken }).unwrap_err();
        assert!(format!("{error:#}").contains("broken"), "{error:#}");
    }
}
