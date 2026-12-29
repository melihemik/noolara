//! Request parameters with Rails' nested-key semantics and strong parameters
//! (`require` / `permit`).

use super::upload::UploadedFile;
use crate::error::{Error, Result};
use crate::monitoring;
use crate::record::FromValue;
use crate::support::Blank;
use crate::support::time::Pieces;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::ops::Deref;
use std::sync::Arc;

/// A bag of request parameters (path segments, query string, form body and JSON body
/// merged together), mirroring `ActionController::Parameters`.
///
/// The value of an uploaded file describes it, and [`Params::file`] returns the file itself:
///
/// ```
/// use noolara::http::{Params, UploadedFile};
/// let mut params = Params::parse_query("post[title]=Hi");
/// params.insert_file("post[cover]", UploadedFile::new("cover.png", "image/png", vec![1, 2, 3]));
/// let post = params.require("post")?.permit(&["title", "cover"]);
/// assert_eq!(post.get_str("cover[filename]").unwrap(), "cover.png");
/// assert_eq!(post.file("cover").unwrap().size(), 3);
/// # Ok::<(), noolara::Error>(())
/// ```
#[derive(Debug, Clone, Default)]
pub struct Params {
    values: Map<String, Value>,
    /// The files that some of the values stand for. All parts of a request's parameters share
    /// them.
    files: Arc<[UploadedFile]>,
}

/// The same values, whatever files they came with.
impl PartialEq for Params {
    fn eq(&self, other: &Self) -> bool {
        self.values == other.values
    }
}

/// One of the parameters: a JSON value that may be an uploaded file, or have some inside.
#[derive(Debug, Clone, Copy)]
pub struct Param<'a> {
    value: &'a Value,
    files: &'a [UploadedFile],
}

impl<'a> Param<'a> {
    /// A parameter without files.
    pub fn new(value: &'a Value) -> Self {
        Param { value, files: &[] }
    }

    pub fn value(&self) -> &'a Value {
        self.value
    }

    /// The uploaded file, if it's one.
    pub fn file(&self) -> Option<&'a UploadedFile> {
        UploadedFile::find(self.value, self.files)
    }

    /// The items of a list, and whatever isn't one itself.
    pub fn items(&self) -> impl Iterator<Item = Param<'a>> + use<'a> {
        let Param { value, files } = *self;
        let items = match value {
            Value::Array(items) => items.as_slice(),
            single => std::slice::from_ref(single),
        };
        items.iter().map(move |value| Param { value, files })
    }

    /// The parameters inside of it, if there are any.
    pub(crate) fn entries(&self) -> impl Iterator<Item = (&'a str, Param<'a>)> + use<'a> {
        let Param { value, files } = *self;
        value.as_object().into_iter().flatten().map(move |(key, value)| (key.as_str(), Param { value, files }))
    }
}

impl Deref for Param<'_> {
    type Target = Value;
    fn deref(&self) -> &Value {
        self.value
    }
}

/// Keys nested deeper than this are taken literally, as `a[b][c]`.
const MAX_DEPTH: usize = 32;

/// A key accepted by [`Params::permit`]. Written as in a form's field names:
///
/// | | |
/// |---|---|
/// | `"title"` | a single value, or an uploaded file |
/// | `"tags[]"` | a list of values or files |
/// | `"address[street]"` | a value of a hash (`address: [:street]`) |
/// | `"comments_attributes[][body]"` | a value of every hash in a list |
/// | `"settings{}"` | a hash with any content |
#[derive(Debug, Clone, PartialEq)]
pub enum Permit {
    /// A single value: `"title"`.
    Field(&'static str),
    /// A list of values: `tags: []`.
    Array(&'static str),
    /// A hash, or a list of hashes, with its own permitted keys: `address: [:street, :city]`.
    Nested(&'static str, Vec<Permit>),
    /// A hash with any content: `settings: {}`.
    Hash(&'static str),
}

impl From<&'static str> for Permit {
    fn from(key: &'static str) -> Self {
        if let Some(name) = key.strip_suffix("{}") {
            return Permit::Hash(name);
        }
        let Some((name, inner)) = key.split_once('[').and_then(|(name, rest)| Some((name, rest.strip_suffix(']')?))) else {
            return Permit::Field(key);
        };
        if inner.is_empty() {
            return Permit::Array(name);
        }
        // From the inside out: `a[][b][c]` has the keys `c`, `b` and `a`.
        let is_list = inner.ends_with("][");
        let mut keys = inner.split("][").filter(|key| !key.is_empty()).collect::<Vec<_>>().into_iter().rev();
        let Some(last) = keys.next() else { return Permit::Array(name) };
        let innermost = if is_list { Permit::Array(last) } else { Permit::Field(last) };
        Permit::Nested(name, vec![keys.fold(innermost, |rule, key| Permit::Nested(key, vec![rule]))])
    }
}

impl Params {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_map(map: Map<String, Value>) -> Self {
        Params { values: map, files: Default::default() }
    }

    /// Build params from a JSON value (non-objects produce empty params).
    pub fn from_value(value: Value) -> Self {
        match value {
            Value::Object(map) => Params::from_map(map),
            _ => Params::new(),
        }
    }

    pub(super) fn with_files(self, files: Vec<UploadedFile>) -> Self {
        Params { files: files.into(), ..self }
    }

    /// Other values with the files of these.
    fn inside(&self, values: Map<String, Value>) -> Params {
        Params { values, files: self.files.clone() }
    }

    /// Parse a URL-encoded string (`a=1&post[title]=x&tags[]=a`). The pieces of a date, from the
    /// helper [`date_select`](crate::view#dates-and-times-piece-by-piece), are a single parameter:
    ///
    /// ```
    /// use noolara::http::Params;
    /// let params = Params::parse_query("user[born_on(1i)]=1994&user[born_on(2i)]=5&user[born_on(3i)]=31");
    /// assert_eq!(params.get("user[born_on]").unwrap(), "1994-05-31");
    /// ```
    pub fn parse_query(query: &str) -> Self {
        let mut root = Value::Object(Map::new());
        for (k, v) in form_urlencoded::parse(query.as_bytes()) {
            insert_nested(&mut root, &k, Value::String(v.into_owned()));
        }
        Params::from_value(root).with_joined_dates()
    }

    pub(super) fn with_joined_dates(mut self) -> Self {
        join_dates(&mut self.values);
        self
    }

    /// Insert a value under a (possibly nested) key like `post[title]`.
    pub fn insert_nested(&mut self, key: &str, value: Value) {
        let mut root = Value::Object(std::mem::take(&mut self.values));
        insert_nested(&mut root, key, value);
        if let Value::Object(m) = root {
            self.values = m;
        }
    }

    pub fn insert(&mut self, key: impl Into<String>, value: impl Into<Value>) {
        self.values.insert(key.into(), value.into());
    }

    /// Add an uploaded file under a (possibly nested) key like `post[cover]` or `post[photos][]`.
    pub fn insert_file(&mut self, key: &str, file: UploadedFile) {
        self.insert_nested(key, file.describe(self.files.len()));
        let file = UploadedFile { field: key.to_string(), ..file };
        self.files = self.files.iter().cloned().chain([file]).collect();
    }

    pub fn remove(&mut self, key: &str) -> Option<Value> {
        self.values.shift_remove(key)
    }

    /// Deep merge `other` into `self` (other wins on conflicts).
    pub fn merge(&mut self, mut other: Params) {
        if self.files.is_empty() {
            self.files = other.files;
        } else if !other.files.is_empty() && !Arc::ptr_eq(&self.files, &other.files) {
            other.values.values_mut().for_each(|value| UploadedFile::shift(value, self.files.len()));
            self.files = self.files.iter().chain(&*other.files).cloned().collect();
        }
        merge(&mut self.values, other.values, &self.files);
    }

    /// A value, also from inside: `params.get("post[tags][0]")` (`params.dig`).
    ///
    /// ```
    /// use noolara::http::Params;
    /// let params = Params::parse_query("post[title]=Hi&post[tags][]=a&post[tags][]=b");
    /// assert_eq!(params.get("post[title]").unwrap(), "Hi");
    /// assert_eq!(params.get("post[tags][1]").unwrap(), "b");
    /// ```
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.values.get(key).or_else(|| {
            let mut path = parse_key(key).into_iter();
            let first = self.values.get(&path.next()?.name()?)?;
            path.try_fold(first, |value, segment| match (value, segment.name()?) {
                (Value::Object(map), key) => map.get(&key),
                (Value::Array(items), index) => items.get(index.parse::<usize>().ok()?),
                _ => None,
            })
        })
    }

    fn param<'a>(&'a self, value: &'a Value) -> Param<'a> {
        Param { value, files: &self.files }
    }

    /// The uploaded file of a field: `params.file("post[cover]")`.
    pub fn file(&self, key: &str) -> Option<&UploadedFile> {
        self.param(self.get(key)?).file()
    }

    /// The uploaded files of a field that takes several: `params.files("post[photos]")`.
    pub fn files(&self, key: &str) -> Vec<&UploadedFile> {
        self.get(key).into_iter().flat_map(|value| self.param(value).items()).filter_map(|item| item.file()).collect()
    }

    /// All files that came with the request, also those of other parameters.
    pub fn uploads(&self) -> &[UploadedFile] {
        &self.files
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// The value as a string (numbers and booleans are stringified).
    pub fn get_str(&self, key: &str) -> Option<String> {
        self.get(key).and_then(value_to_string)
    }

    /// Parse a value into any `FromStr` type: `params.parse::<i64>("page")`.
    pub fn parse<T: std::str::FromStr>(&self, key: &str) -> Option<T> {
        self.get_str(key).and_then(|s| s.trim().parse().ok())
    }

    /// The `:id` parameter as an integer, or a 404 when missing / malformed. Something readable
    /// may follow the number: `12-my-title` is 12.
    pub fn id(&self) -> Result<i64> {
        self.id_of("id")
    }

    /// The same for another parameter: `params.id_of("post_id")` in `/posts/12-my-title/comments`.
    pub fn id_of(&self, key: &str) -> Result<i64> {
        let id = self.get_str(key).unwrap_or_default();
        let number = id.trim_start_matches('-').split('-').next().unwrap_or_default();
        let sign = &id[..id.len() - id.trim_start_matches('-').len()];
        format!("{sign}{number}").parse().map_err(|_| self.no_id(key))
    }

    /// The `:id` parameter as another type: `params.id_as::<Uuid>()`, or
    /// `params.id_as::<(i64, String)>()` for a [key of several columns](crate::record::key#keys-of-several-columns).
    pub fn id_as<T: FromValue>(&self) -> Result<T> {
        self.id_of_as("id")
    }

    /// The same for another parameter: `params.id_of_as::<Uuid>("post_id")`.
    pub fn id_of_as<T: FromValue>(&self, key: &str) -> Result<T> {
        let id = self.get_str(key).filter(|id| !id.is_empty()).ok_or_else(|| self.no_id(key))?;
        T::from_value(id.into()).map_err(|_| self.no_id(key))
    }

    fn no_id(&self, key: &str) -> Error {
        Error::RecordNotFound(format!("a record with '{key}'={}", self.get_str(key).unwrap_or_default()))
    }

    /// Only these, whatever is in them. For what people may change, [`Params::permit`] is the right
    /// one, because it also says what kinds of values there can be.
    ///
    /// ```
    /// use noolara::http::Params;
    /// let params = Params::parse_query("q=rust&page=2&order=title");
    /// assert_eq!(params.slice(&["q", "order"]), params.except(&["page"]));
    /// ```
    pub fn slice(&self, keys: &[&str]) -> Params {
        self.only(|key| keys.contains(&key))
    }

    /// All but these, for example for a link to another page of the same list.
    pub fn except(&self, keys: &[&str]) -> Params {
        self.only(|key| !keys.contains(&key))
    }

    fn only(&self, is_wanted: impl Fn(&str) -> bool) -> Params {
        self.inside(self.values.iter().filter(|(key, _)| is_wanted(key)).map(|(key, value)| (key.clone(), value.clone())).collect())
    }

    /// Nested params under `key`.
    pub fn nested(&self, key: &str) -> Option<Params> {
        match self.get(key) {
            Some(Value::Object(map)) => Some(self.inside(map.clone())),
            _ => None,
        }
    }

    /// `params.require(:post)` – fails with `ParameterMissing` when absent or empty.
    pub fn require(&self, key: &str) -> Result<Params> {
        match self.get(key) {
            Some(Value::Object(map)) if !map.is_empty() => Ok(self.inside(map.clone())),
            Some(value) if !value.is_blank() && !value.is_object() => {
                Ok(self.inside([(key.to_string(), value.clone())].into_iter().collect()))
            }
            _ => Err(Error::ParameterMissing(key.to_string())),
        }
    }

    /// `params.permit(:title, tags: [], address: [:street])` – keep only the listed keys, see
    /// [`Permit`].
    ///
    /// ```
    /// use noolara::http::Params;
    /// let params = Params::parse_query("title=Hi&admin=1&tags[]=a&address[street]=x&address[secret]=y");
    /// let permitted = params.permit(&["title", "tags[]", "address[street]"]);
    /// assert_eq!(permitted.to_value(), serde_json::json!({"title": "Hi", "tags": ["a"], "address": {"street": "x"}}));
    /// ```
    pub fn permit<P: Into<Permit> + Clone>(&self, keys: &[P]) -> Params {
        let rules = merge_rules(keys.iter().cloned().map(Into::into).collect());
        if log::log_enabled!(log::Level::Debug) || monitoring::is_used() {
            let is_permitted = |key: &&String| rules.iter().any(|rule| rule.key() == *key);
            let unpermitted: Vec<&str> = self.values.keys().filter(|key| !is_permitted(key)).map(String::as_str).collect();
            if !unpermitted.is_empty() {
                log::debug!("Unpermitted parameters: {}", unpermitted.join(", "));
                let started = std::time::Instant::now();
                monitoring::publish("unpermitted_parameters.controller", started, None, || serde_json::json!({ "keys": unpermitted }));
            }
        }
        self.inside(permit_map(&self.values, &rules, &self.files))
    }

    /// Let JSON leave out what it's about: `{"title": "Hi"}` becomes `{"title": "Hi", "post": {"title": "Hi"}}`.
    pub(crate) fn wrap(&mut self, name: String) {
        if self.contains_key(&name) || self.contains_key("_json") {
            return;
        }
        let Value::Object(mut all) = self.to_value() else { return };
        all.retain(|key, _| !matches!(key.as_str(), "authenticity_token" | "_method"));
        if !all.is_empty() {
            self.insert(name, Value::Object(all));
        }
    }

    /// `params.expect(post: [:title, :body])` (Rails 8): require + permit in one call.
    ///
    /// JSON for an action of the `PostsController` may leave out that it's about a post
    /// (`wrap_parameters`): `{"title": "Hi"}` means the same as `{"post": {"title": "Hi"}}`.
    pub fn expect<P: Into<Permit> + Clone>(&self, key: &str, keys: &[P]) -> Result<Params> {
        Ok(self.require(key)?.permit(keys))
    }

    /// Deserialize the parameters into a typed struct. Form strings are coerced
    /// (`"42"` -> `42`, `"1"` -> `true`, `""` -> `None`).
    pub fn deserialize<T: DeserializeOwned>(&self) -> Result<T> {
        super::lenient::from_value(self.to_value()).map_err(|e| Error::BadRequest(e.to_string()))
    }

    /// Fetch and deserialize a single key.
    pub fn fetch<T: DeserializeOwned>(&self, key: &str) -> Result<T> {
        let v = self.get(key).cloned().ok_or_else(|| Error::ParameterMissing(key.into()))?;
        super::lenient::from_value(v).map_err(|e| Error::BadRequest(format!("{key}: {e}")))
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.values.keys()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, Param<'_>)> {
        self.values.iter().map(|(key, value)| (key.as_str(), self.param(value)))
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn as_map(&self) -> &Map<String, Value> {
        &self.values
    }

    pub fn into_map(self) -> Map<String, Value> {
        self.values
    }

    pub fn to_value(&self) -> Value {
        Value::Object(self.values.clone())
    }

    /// A copy with sensitive values masked (`password` -> `[FILTERED]`), for logging.
    pub fn filtered(&self, filters: &[String]) -> Value {
        filter_value(&self.to_value(), filters)
    }
}

impl From<Value> for Params {
    fn from(v: Value) -> Self {
        Params::from_value(v)
    }
}

impl serde::Serialize for Params {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        self.values.serialize(s)
    }
}

pub(crate) fn value_to_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

impl Permit {
    fn key(&self) -> &'static str {
        match self {
            Permit::Field(key) | Permit::Array(key) | Permit::Nested(key, _) | Permit::Hash(key) => key,
        }
    }
}

/// `address[street]` and `address[city]` are about the same hash.
fn merge_rules(rules: Vec<Permit>) -> Vec<Permit> {
    let mut merged: Vec<Permit> = Vec::with_capacity(rules.len());
    for rule in rules {
        let Permit::Nested(key, inner) = rule else {
            merged.push(rule);
            continue;
        };
        let known = merged.iter_mut().find_map(|known| match known {
            Permit::Nested(other, known) if *other == key => Some(known),
            _ => None,
        });
        match known {
            Some(known) => known.extend(inner),
            None => merged.push(Permit::Nested(key, inner)),
        }
    }
    for rule in &mut merged {
        if let Permit::Nested(_, inner) = rule {
            *inner = merge_rules(std::mem::take(inner));
        }
    }
    merged
}

/// Hashes are merged, files and other values replaced.
fn merge(into: &mut Map<String, Value>, from: Map<String, Value>, files: &[UploadedFile]) {
    let is_file = |value: &Value| UploadedFile::find(value, files).is_some();
    for (key, value) in from {
        match into.get_mut(&key).filter(|existing| !is_file(existing) && !is_file(&value)) {
            Some(Value::Object(existing)) if value.is_object() => merge(existing, Params::from_value(value).values, files),
            _ => drop(into.insert(key, value)),
        }
    }
}

fn permit_map(map: &Map<String, Value>, rules: &[Permit], files: &[UploadedFile]) -> Map<String, Value> {
    let is_single = |value: &Value| !value.is_array() && (!value.is_object() || UploadedFile::find(value, files).is_some());
    let mut permitted = Map::new();
    for rule in rules {
        let value = match (rule, map.get(rule.key())) {
            (Permit::Field(_), Some(value)) if is_single(value) => value.clone(),
            (Permit::Array(_), Some(Value::Array(items))) => items.iter().filter(|item| is_single(item)).cloned().collect(),
            (Permit::Hash(_), Some(value @ Value::Object(_))) => value.clone(),
            (Permit::Nested(_, inner), Some(Value::Array(items))) => {
                items.iter().filter_map(Value::as_object).map(|item| permit_map(item, inner, files)).collect()
            }
            (Permit::Nested(_, inner), Some(Value::Object(nested))) if is_numbered(nested) => {
                let permit = |(key, item): (&String, &Value)| Some((key.clone(), permit_map(item.as_object()?, inner, files).into()));
                Value::Object(nested.iter().filter_map(permit).collect())
            }
            (Permit::Nested(_, inner), Some(Value::Object(nested))) => permit_map(nested, inner, files).into(),
            _ => continue,
        };
        permitted.insert(rule.key().to_string(), value);
    }
    permitted
}

/// Whether this is a list as nested forms send it: `comments[0][body]`.
fn is_numbered(map: &Map<String, Value>) -> bool {
    !map.is_empty() && map.iter().all(|(key, value)| value.is_object() && key.parse::<i64>().is_ok())
}

fn filter_value(v: &Value, filters: &[String]) -> Value {
    match v {
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, v)| {
                    let lk = k.to_lowercase();
                    if filters.iter().any(|f| lk.contains(&f.to_lowercase())) {
                        (k.clone(), Value::String("[FILTERED]".into()))
                    } else {
                        (k.clone(), filter_value(v, filters))
                    }
                })
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(|v| filter_value(v, filters)).collect()),
        other => other.clone(),
    }
}

/// A step into nested parameters.
enum Segment {
    Key(String),
    /// `[]`: another item of a list.
    Push,
}

impl Segment {
    fn name(self) -> Option<String> {
        match self {
            Segment::Key(name) => Some(name),
            Segment::Push => None,
        }
    }

    /// What a value must be for this step.
    fn container(&self) -> Value {
        match self {
            Segment::Key(_) => Value::Object(Map::new()),
            Segment::Push => Value::Array(Vec::new()),
        }
    }
}

/// The steps of `post[comments][][body]`. A key that isn't well-formed is one step.
fn parse_key(key: &str) -> Vec<Segment> {
    let literally = || vec![Segment::Key(key.to_string())];
    let Some((base, rest)) = key.split_once('[').filter(|(base, _)| !base.is_empty()) else { return literally() };
    let mut segments = vec![Segment::Key(base.to_string())];
    for part in rest.split('[') {
        if segments.len() > MAX_DEPTH {
            return literally();
        }
        match part.split_once(']') {
            Some(("", _)) => segments.push(Segment::Push),
            Some((name, _)) => segments.push(Segment::Key(name.to_string())),
            None => break,
        }
    }
    segments
}

/// Whether there is a value already. There is always room for another item of a list.
fn has_path(value: &Value, path: &[Segment]) -> bool {
    match path.split_first() {
        None => true,
        Some((Segment::Key(key), rest)) => value.get(key).is_some_and(|value| has_path(value, rest)),
        Some((Segment::Push, _)) => false,
    }
}

/// Make one parameter of the pieces of a date, here and further inside.
fn join_dates(values: &mut Map<String, Value>) {
    fn inside(value: &mut Value) {
        match value {
            Value::Object(values) => join_dates(values),
            Value::Array(items) => items.iter_mut().for_each(inside),
            _ => {}
        }
    }
    values.values_mut().for_each(inside);
    if !values.keys().any(|key| Pieces::of_param(key).is_some()) {
        return;
    }
    let mut dates: BTreeMap<String, Pieces> = BTreeMap::new();
    for (key, value) in std::mem::take(values) {
        if let Some((name, piece, is_implied)) = Pieces::of_param(&key) {
            let text = value_to_string(&value).unwrap_or_default();
            dates.entry(name.to_string()).or_default().set(piece, is_implied, &text);
        } else {
            values.insert(key, value);
        }
    }
    values.extend(dates.into_iter().map(|(name, pieces)| (name, pieces.join().into())));
}

fn insert_nested(root: &mut Value, key: &str, value: Value) {
    insert_at(root, &parse_key(key), value);
}

fn insert_at(target: &mut Value, segments: &[Segment], value: Value) {
    let Some((first, rest)) = segments.split_first() else {
        *target = value;
        return;
    };
    match first {
        Segment::Key(_) if !target.is_object() => *target = first.container(),
        Segment::Push if !target.is_array() => *target = first.container(),
        _ => {}
    }
    let child = match (target, first) {
        (Value::Object(map), Segment::Key(key)) => map.entry(key.clone()).or_insert(Value::Null),
        (Value::Array(items), _) => {
            // `items[][name]=a&items[][price]=1` is one item, until a key comes again.
            let continues = matches!(rest.first(), Some(Segment::Key(_))) && items.last().is_some_and(|last| !has_path(last, rest));
            if !continues {
                items.push(Value::Null);
            }
            items.last_mut().expect("there is an item")
        }
        _ => unreachable!("the target has the kind that the segment needs"),
    };
    insert_at(child, rest, value);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn nested_query() {
        let p = Params::parse_query("a=1&post[title]=Hi&post[tags][]=x&post[tags][]=y&items[][n]=a&items[][p]=1&items[][n]=b");
        assert_eq!(
            p.to_value(),
            json!({
                "a": "1",
                "post": {"title": "Hi", "tags": ["x", "y"]},
                "items": [{"n": "a", "p": "1"}, {"n": "b"}]
            })
        );
    }

    #[test]
    fn strong_params() {
        let p = Params::parse_query("post[title]=Hi&post[admin]=1&post[tags][]=a&post[meta][x]=1&post[meta][y]=2");
        let permitted = p.require("post").unwrap().permit(&["title", "tags[]"]);
        assert_eq!(permitted.to_value(), json!({"title": "Hi", "tags": ["a"]}));
        let nested = p.require("post").unwrap().permit(&[Permit::Field("title"), Permit::Nested("meta", vec![Permit::Field("x")])]);
        assert_eq!(nested.to_value(), json!({"title": "Hi", "meta": {"x": "1"}}));
        assert!(matches!(p.require("user"), Err(Error::ParameterMissing(_))));
        assert!(p.expect("post", &["title"]).is_ok());
    }

    #[test]
    fn permitted_forms() {
        use Permit::{Array, Field, Hash, Nested};
        let rule = |key: &'static str| Permit::from(key);
        assert_eq!(rule("a[]"), Array("a"));
        assert_eq!(rule("a{}"), Hash("a"));
        assert_eq!(rule("a[b]"), Nested("a", vec![Field("b")]));
        assert_eq!(rule("a[][b]"), Nested("a", vec![Field("b")]));
        assert_eq!(rule("a[b][]"), Nested("a", vec![Array("b")]));
        assert_eq!(rule("a[][b][][c]"), Nested("a", vec![Nested("b", vec![Field("c")])]));
        assert_eq!((rule("a[][]"), rule("a[b")), (Array("a"), Field("a[b")));

        let form =
            "title=x&comments[0][id]=1&comments[0][body]=Hi&comments[0][admin]=1&comments[1][body]=Yo&author[name]=Ada&author[role]=x";
        let permitted = Params::parse_query(form).permit(&["title", "comments[][id]", "comments[][body]", "author[name]"]);
        let expected = json!({"title": "x", "comments": {"0": {"id": "1", "body": "Hi"}, "1": {"body": "Yo"}}, "author": {"name": "Ada"}});
        assert_eq!(permitted.to_value(), expected);
        let list = Params::from_value(json!({"comments": [{"body": "Hi", "admin": true}, 5], "settings": {"a": {"b": 1}}, "x": [1, {}]}));
        let permitted = list.permit(&["comments[][body]", "settings{}", "x[]"]);
        assert_eq!(permitted.to_value(), json!({"comments": [{"body": "Hi"}], "settings": {"a": {"b": 1}}, "x": [1]}));
    }

    #[test]
    fn pieces_of_dates() {
        let p = Params::parse_query(
            "e[on(3i)]=9&e[on(1i)]=2026&e[title]=x&e[on(2i)]=2&e[at(4i)]=10&e[at(1d)]=2026&e[at(2d)]=12&e[at(3d)]=29&e[at(5i)]=5\
             &e[none(1i)]=&e[none(2i)]=&e[some(1i)]=2026&e[some(2i)]=&d[][on(1i)]=1&d[][on(2i)]=2&d[][on(3i)]=3&d[][on(1i)]=4&f(1i)[]=5&g(7i)=8",
        );
        let event = json!({"title": "x", "at": "2026-12-29T10:05", "none": "", "on": "2026-02-09", "some": "2026-"});
        assert_eq!(p.to_value(), json!({"e": event, "d": [{"on": "01-02-03"}, {"on": "04"}], "g(7i)": "8", "f": ""}));
        assert_eq!(p.expect("e", &["on"]).unwrap().to_value(), json!({"on": "2026-02-09"}));
        // JSON says what it means.
        let json = json!({"on(1i)": 2026});
        assert_eq!(Params::from_value(json.clone()).to_value(), json);
    }

    #[test]
    fn json_that_leaves_out_what_it_is_about() {
        let wrapped = |value: Value| {
            let mut params = Params::from_value(value);
            params.wrap("post".into());
            params.to_value()
        };
        assert_eq!(wrapped(json!({"title": "Hi", "a": [1]})), json!({"title": "Hi", "a": [1], "post": {"title": "Hi", "a": [1]}}));
        for value in
            [json!({}), json!({"title": "Hi", "post": {"title": "Yo"}}), json!({"post": null}), json!({"_json": [{"title": "Hi"}]})]
        {
            assert_eq!(wrapped(value.clone()), value);
        }
    }

    #[test]
    fn unusual_keys() {
        let parse = |query: &str| Params::parse_query(query).to_value();
        assert_eq!(parse("a[b=1&[c]=2&=3"), json!({"a": "1", "[c]": "2", "": "3"}));
        assert_eq!(parse("a=1&a[b]=2"), json!({"a": {"b": "2"}}));
        assert_eq!(parse("a[][b][c]=1&a[][b][d]=2&a[][b][c]=3"), json!({"a": [{"b": {"c": "1", "d": "2"}}, {"b": {"c": "3"}}]}));
        assert_eq!(parse("a[][t][]=1&a[][t][]=2&a[][n]=3&a[][n]=4"), json!({"a": [{"t": ["1", "2"], "n": "3"}, {"n": "4"}]}));
        assert_eq!(parse("a[][]=1&a[][]=2"), json!({"a": [["1"], ["2"]]}));
        let deep = format!("a{}=1", "[b]".repeat(100_000));
        assert_eq!(Params::parse_query(&deep).len(), 1);
        assert_eq!(Params::parse_query(&deep).keys().next().unwrap().len(), deep.len() - 2);
    }

    #[test]
    fn values_inside() {
        let p = Params::parse_query("post[tags][]=x&post[tags][]=y&post[a][b]=5&id=12-my-title");
        assert_eq!(p.get_str("post[tags][1]").as_deref(), Some("y"));
        assert_eq!(p.parse::<i64>("post[a][b]"), Some(5));
        assert_eq!((p.get("post[tags][9]"), p.get("post[none][b]"), p.get("post[tags][]")), (None, None, None));
        assert_eq!(p.id().unwrap(), 12);
        let id = |id: &str| Params::parse_query(&format!("id={id}")).id().ok();
        assert_eq!((id("7"), id("-7"), id("x"), id(""), id("--5"), id("5x")), (Some(7), Some(-7), None, None, None, None));
        assert_eq!(Params::parse_query("id=ab").id_as::<String>().unwrap(), "ab");
        assert_eq!(Params::parse_query("post_id=3_a~_b").id_of_as::<(i64, String)>("post_id").unwrap(), (3, "a_b".to_string()));
        for wrong in ["", "id=", "id=x"] {
            assert_eq!(Params::parse_query(wrong).id_as::<i64>().unwrap_err().status(), 404);
        }
        for wrong in ["id=3", "id=_a", "id=x_a", "id=3_a_b"] {
            assert_eq!(Params::parse_query(wrong).id_as::<(i64, String)>().unwrap_err().status(), 404, "{wrong}");
        }
    }

    #[test]
    fn uploaded_files() {
        let file = |name: &str| UploadedFile::new(name, "text/plain", name.to_string());
        let mut params = Params::parse_query("post[title]=Hi&post[cover][upload]=0&post[cover][x]=1");
        assert_eq!(params.file("post[cover]"), None, "a form can't pretend to have files");
        for (key, name) in [("post[cover]", "a"), ("post[photos][]", "b"), ("post[photos][]", "c"), ("other", "d")] {
            params.insert_file(key, file(name));
        }
        let post = params.expect("post", &["title", "cover", "photos[]"]).unwrap();
        let names = |files: Vec<&UploadedFile>| files.iter().map(|file| file.filename.clone()).collect::<String>();
        assert_eq!(
            (names(post.files("cover")), names(post.files("photos")), names(post.files("title"))),
            ("a".into(), "bc".into(), "".into())
        );
        assert_eq!(post.get("cover").unwrap(), &json!({"filename": "a", "content_type": "text/plain", "size": 1, "upload": 0}));
        assert_eq!((params.uploads().len(), params.file("other").unwrap().field.as_str()), (4, "other"));
        assert_eq!(params.permit(&["post", "other[]"]), Params::new());

        // Of two forms, each with a list of files.
        let mut more = Params::new();
        more.insert_file("photos[]", file("e"));
        more.insert_file("cover", file("f"));
        let mut both = post.clone();
        both.merge(more);
        assert_eq!((names(both.files("photos")), names(both.files("cover")), both.uploads().len()), ("e".into(), "f".into(), 6));
        both.merge(post);
        assert_eq!((names(both.files("photos")), both.uploads().len()), ("bc".into(), 10));
        both.merge(Params::parse_query("cover[x]=1"));
        assert_eq!((both.file("cover"), both.get("cover").unwrap()), (None, &json!({"x": "1"})));
        assert_eq!(Params::from_value(json!({"a": {"upload": 0}})).permit(&["a"]), Params::new());
    }

    #[test]
    fn typed_access() {
        #[derive(serde::Deserialize)]
        struct Search {
            q: String,
            page: i64,
            exact: bool,
        }
        let p = Params::parse_query("q=rust&page=2&exact=true&id=42");
        let s: Search = p.deserialize().unwrap();
        assert_eq!((s.q.as_str(), s.page, s.exact), ("rust", 2, true));
        assert_eq!(p.id().unwrap(), 42);
        assert_eq!(p.parse::<i64>("page"), Some(2));
        let f = Params::parse_query("user[password]=secret&user[name]=x").filtered(&["password".into()]);
        assert_eq!(f, json!({"user": {"password": "[FILTERED]", "name": "x"}}));
    }
}
