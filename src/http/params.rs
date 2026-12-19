//! Request parameters with Rails' nested-key semantics and strong parameters
//! (`require` / `permit`).

use crate::error::{Error, Result};
use crate::support::Blank;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

/// A bag of request parameters (path segments, query string, form body and JSON body
/// merged together), mirroring `ActionController::Parameters`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Params(Map<String, Value>);

/// A key accepted by [`Params::permit`]: either a scalar field or a nested list/object.
#[derive(Debug, Clone)]
pub enum Permit {
    /// A scalar value: `"title"`.
    Field(&'static str),
    /// An array of scalars: `tags: []`.
    Array(&'static str),
    /// A nested hash with its own permitted keys: `address: [:street, :city]`.
    Nested(&'static str, Vec<Permit>),
}

impl From<&'static str> for Permit {
    fn from(s: &'static str) -> Self {
        if let Some(name) = s.strip_suffix("[]") {
            Permit::Array(name)
        } else {
            Permit::Field(s)
        }
    }
}

impl Params {
    pub fn new() -> Self {
        Params(Map::new())
    }

    pub fn from_map(map: Map<String, Value>) -> Self {
        Params(map)
    }

    /// Build params from a JSON value (non-objects produce empty params).
    pub fn from_value(value: Value) -> Self {
        match value {
            Value::Object(m) => Params(m),
            _ => Params::new(),
        }
    }

    /// Parse a URL-encoded string (`a=1&post[title]=x&tags[]=a`).
    pub fn parse_query(query: &str) -> Self {
        let mut root = Value::Object(Map::new());
        for (k, v) in form_urlencoded::parse(query.as_bytes()) {
            insert_nested(&mut root, &k, Value::String(v.into_owned()));
        }
        Params::from_value(root)
    }

    /// Insert a value under a (possibly nested) key like `post[title]`.
    pub fn insert_nested(&mut self, key: &str, value: Value) {
        let mut root = Value::Object(std::mem::take(&mut self.0));
        insert_nested(&mut root, key, value);
        if let Value::Object(m) = root {
            self.0 = m;
        }
    }

    pub fn insert(&mut self, key: impl Into<String>, value: impl Into<Value>) {
        self.0.insert(key.into(), value.into());
    }

    pub fn remove(&mut self, key: &str) -> Option<Value> {
        self.0.remove(key)
    }

    /// Deep merge `other` into `self` (other wins on conflicts).
    pub fn merge(&mut self, other: Params) {
        for (k, v) in other.0 {
            match (self.0.get_mut(&k), v) {
                (Some(Value::Object(existing)), Value::Object(incoming)) => {
                    let mut p = Params(std::mem::take(existing));
                    p.merge(Params(incoming));
                    *existing = p.0;
                }
                (_, v) => {
                    self.0.insert(k, v);
                }
            }
        }
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.0.get(key)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.0.contains_key(key)
    }

    /// The value as a string (numbers and booleans are stringified).
    pub fn get_str(&self, key: &str) -> Option<String> {
        self.0.get(key).and_then(value_to_string)
    }

    /// Parse a value into any `FromStr` type: `params.parse::<i64>("page")`.
    pub fn parse<T: std::str::FromStr>(&self, key: &str) -> Option<T> {
        self.get_str(key).and_then(|s| s.trim().parse().ok())
    }

    /// The `:id` parameter as an integer, or a 404 when missing / malformed.
    pub fn id(&self) -> Result<i64> {
        self.parse::<i64>("id")
            .ok_or_else(|| Error::RecordNotFound(format!("record with id={:?}", self.get_str("id"))))
    }

    /// Nested params under `key`.
    pub fn nested(&self, key: &str) -> Option<Params> {
        match self.0.get(key) {
            Some(Value::Object(m)) => Some(Params(m.clone())),
            _ => None,
        }
    }

    /// `params.require(:post)` – fails with `ParameterMissing` when absent or empty.
    pub fn require(&self, key: &str) -> Result<Params> {
        match self.0.get(key) {
            Some(Value::Object(m)) if !m.is_empty() => Ok(Params(m.clone())),
            Some(v) if !v.is_blank() && !v.is_object() => {
                let mut p = Params::new();
                p.insert(key, v.clone());
                Ok(p)
            }
            _ => Err(Error::ParameterMissing(key.to_string())),
        }
    }

    /// `params.permit(:title, :body, tags: [])` – keep only the listed keys.
    ///
    /// Strings ending in `[]` permit arrays of scalars. Use [`Permit::Nested`]
    /// for nested hashes.
    pub fn permit<P: Into<Permit> + Clone>(&self, keys: &[P]) -> Params {
        let rules: Vec<Permit> = keys.iter().cloned().map(Into::into).collect();
        Params(permit_map(&self.0, &rules))
    }

    /// `params.expect(post: [:title, :body])` (Rails 8): require + permit in one call.
    pub fn expect<P: Into<Permit> + Clone>(&self, key: &str, keys: &[P]) -> Result<Params> {
        Ok(self.require(key)?.permit(keys))
    }

    /// Deserialize the parameters into a typed struct. Form strings are coerced
    /// (`"42"` -> `42`, `"1"` -> `true`, `""` -> `None`).
    pub fn deserialize<T: DeserializeOwned>(&self) -> Result<T> {
        super::lenient::from_value(Value::Object(self.0.clone())).map_err(|e| Error::BadRequest(e.to_string()))
    }

    /// Fetch and deserialize a single key.
    pub fn fetch<T: DeserializeOwned>(&self, key: &str) -> Result<T> {
        let v = self.0.get(key).cloned().ok_or_else(|| Error::ParameterMissing(key.into()))?;
        super::lenient::from_value(v).map_err(|e| Error::BadRequest(format!("{key}: {e}")))
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.0.keys()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &Value)> {
        self.0.iter()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn as_map(&self) -> &Map<String, Value> {
        &self.0
    }

    pub fn into_map(self) -> Map<String, Value> {
        self.0
    }

    pub fn to_value(&self) -> Value {
        Value::Object(self.0.clone())
    }

    /// A copy with sensitive values masked (`password` -> `[FILTERED]`), for logging.
    pub fn filtered(&self, filters: &[String]) -> Value {
        filter_value(&Value::Object(self.0.clone()), filters)
    }
}

impl From<Value> for Params {
    fn from(v: Value) -> Self {
        Params::from_value(v)
    }
}

impl serde::Serialize for Params {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        self.0.serialize(s)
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

fn permit_map(map: &Map<String, Value>, rules: &[Permit]) -> Map<String, Value> {
    let mut out = Map::new();
    for rule in rules {
        match rule {
            Permit::Field(k) => {
                if let Some(v) = map.get(*k) {
                    if !v.is_object() && !v.is_array() {
                        out.insert(k.to_string(), v.clone());
                    }
                }
            }
            Permit::Array(k) => {
                if let Some(Value::Array(items)) = map.get(*k) {
                    let scalars: Vec<Value> =
                        items.iter().filter(|v| !v.is_object() && !v.is_array()).cloned().collect();
                    out.insert(k.to_string(), Value::Array(scalars));
                }
            }
            Permit::Nested(k, inner) => match map.get(*k) {
                Some(Value::Object(m)) => {
                    out.insert(k.to_string(), Value::Object(permit_map(m, inner)));
                }
                Some(Value::Array(items)) => {
                    let list = items
                        .iter()
                        .filter_map(|i| i.as_object().map(|m| Value::Object(permit_map(m, inner))))
                        .collect();
                    out.insert(k.to_string(), Value::Array(list));
                }
                _ => {}
            },
        }
    }
    out
}

fn filter_value(v: &Value, filters: &[String]) -> Value {
    match v {
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, v)| {
                    let lk = k.to_lowercase();
                    if filters.iter().any(|f| lk.contains(f.as_str())) {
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

enum Seg {
    Key(String),
    Push,
}

fn parse_key(key: &str) -> Vec<Seg> {
    let mut segs = Vec::new();
    let (base, mut rest) = match key.find('[') {
        Some(i) if i > 0 => (&key[..i], &key[i..]),
        _ => return vec![Seg::Key(key.to_string())],
    };
    segs.push(Seg::Key(base.to_string()));
    while let Some(stripped) = rest.strip_prefix('[') {
        match stripped.find(']') {
            Some(end) => {
                let inner = &stripped[..end];
                if inner.is_empty() {
                    segs.push(Seg::Push);
                } else {
                    segs.push(Seg::Key(inner.to_string()));
                }
                rest = &stripped[end + 1..];
            }
            None => break,
        }
    }
    segs
}

fn insert_nested(root: &mut Value, key: &str, value: Value) {
    let segs = parse_key(key);
    insert_segs(root, &segs, value);
}

fn insert_segs(target: &mut Value, segs: &[Seg], value: Value) {
    let Some((first, rest)) = segs.split_first() else { return };
    match first {
        Seg::Key(k) => {
            if !target.is_object() {
                *target = Value::Object(Map::new());
            }
            let obj = target.as_object_mut().expect("object");
            if rest.is_empty() {
                obj.insert(k.clone(), value);
                return;
            }
            let child = obj.entry(k.clone()).or_insert_with(|| match rest[0] {
                Seg::Push => Value::Array(vec![]),
                Seg::Key(_) => Value::Object(Map::new()),
            });
            insert_segs(child, rest, value);
        }
        Seg::Push => {
            if !target.is_array() {
                *target = Value::Array(vec![]);
            }
            let arr = target.as_array_mut().expect("array");
            if rest.is_empty() {
                arr.push(value);
                return;
            }
            // items[][name]=a&items[][price]=1 -> start a new hash when the key repeats.
            let next_key = match &rest[0] {
                Seg::Key(k) => Some(k.clone()),
                Seg::Push => None,
            };
            let reuse = match (arr.last(), &next_key) {
                (Some(Value::Object(m)), Some(k)) => !m.contains_key(k),
                _ => false,
            };
            if !reuse {
                arr.push(Value::Object(Map::new()));
            }
            let last = arr.last_mut().expect("just pushed");
            insert_segs(last, rest, value);
        }
    }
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
        let nested = p
            .require("post")
            .unwrap()
            .permit(&[Permit::Field("title"), Permit::Nested("meta", vec![Permit::Field("x")])]);
        assert_eq!(nested.to_value(), json!({"title": "Hi", "meta": {"x": "1"}}));
        assert!(matches!(p.require("user"), Err(Error::ParameterMissing(_))));
        assert!(p.expect("post", &["title"]).is_ok());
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
