//! Database values and conversions between Rust types and columns.

use crate::error::{Error, Result};
use crate::support::time::{format_db_timestamp, parse_timestamp};
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use serde::Serialize;

/// A dynamically typed database value.
#[derive(Debug, Clone, PartialEq, Serialize, Default)]
#[serde(untagged)]
pub enum Value {
    #[default]
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    Bytes(Vec<u8>),
}

impl Value {
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    /// Render as a SQL literal (used for column defaults in migrations).
    pub fn to_sql_literal(&self) -> String {
        match self {
            Value::Null => "NULL".into(),
            Value::Bool(b) => {
                if *b {
                    "TRUE".into()
                } else {
                    "FALSE".into()
                }
            }
            Value::Int(i) => i.to_string(),
            Value::Float(f) => f.to_string(),
            Value::Text(s) => format!("'{}'", s.replace('\'', "''")),
            Value::Bytes(b) => format!("X'{}'", hex::encode(b)),
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Int(i) => Some(*i),
            Value::Float(f) => Some(*f as i64),
            Value::Bool(b) => Some(*b as i64),
            Value::Text(s) => s.trim().parse().ok(),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(i) => Some(*i as f64),
            Value::Float(f) => Some(*f),
            Value::Text(s) => s.trim().parse().ok(),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Text(s) => Some(s),
            _ => None,
        }
    }

    /// Convert to JSON (bytes become a hex string).
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            Value::Null => serde_json::Value::Null,
            Value::Bool(b) => (*b).into(),
            Value::Int(i) => (*i).into(),
            Value::Float(f) => serde_json::Number::from_f64(*f).map(Into::into).unwrap_or(serde_json::Value::Null),
            Value::Text(s) => s.clone().into(),
            Value::Bytes(b) => hex::encode(b).into(),
        }
    }

    /// Convert a JSON parameter into a database value (objects/arrays become JSON text).
    pub fn from_json(v: &serde_json::Value) -> Value {
        match v {
            serde_json::Value::Null => Value::Null,
            serde_json::Value::Bool(b) => Value::Bool(*b),
            serde_json::Value::Number(n) => match n.as_i64() {
                Some(i) => Value::Int(i),
                None => Value::Float(n.as_f64().unwrap_or(0.0)),
            },
            serde_json::Value::String(s) => Value::Text(s.clone()),
            other => Value::Text(other.to_string()),
        }
    }
}

impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Value::Null => write!(f, ""),
            Value::Bool(b) => write!(f, "{b}"),
            Value::Int(i) => write!(f, "{i}"),
            Value::Float(x) => write!(f, "{x}"),
            Value::Text(s) => write!(f, "{s}"),
            Value::Bytes(b) => write!(f, "{}", hex::encode(b)),
        }
    }
}

/// Convert a Rust value into a database [`Value`].
pub trait ToValue {
    fn to_value(&self) -> Value;
}

/// Build a Rust value from a database [`Value`]. Text is parsed leniently so the same
/// conversion also serves form parameters (`"42"` -> `42`, `"on"` -> `true`).
pub trait FromValue: Sized {
    fn from_value(value: Value) -> Result<Self>;
}

fn type_error(expected: &str, got: &Value) -> Error {
    Error::msg(format!("cannot convert {got:?} into {expected}"))
}

impl ToValue for Value {
    fn to_value(&self) -> Value {
        self.clone()
    }
}
impl FromValue for Value {
    fn from_value(value: Value) -> Result<Self> {
        Ok(value)
    }
}

impl<T: ToValue + ?Sized> ToValue for &T {
    fn to_value(&self) -> Value {
        (**self).to_value()
    }
}

impl ToValue for str {
    fn to_value(&self) -> Value {
        Value::Text(self.to_string())
    }
}
impl ToValue for String {
    fn to_value(&self) -> Value {
        Value::Text(self.clone())
    }
}
impl FromValue for String {
    fn from_value(value: Value) -> Result<Self> {
        match value {
            Value::Text(s) => Ok(s),
            Value::Null => Err(type_error("String", &Value::Null)),
            Value::Bytes(b) => String::from_utf8(b).map_err(|e| Error::msg(e.to_string())),
            other => Ok(other.to_string()),
        }
    }
}

impl ToValue for bool {
    fn to_value(&self) -> Value {
        Value::Bool(*self)
    }
}
impl FromValue for bool {
    fn from_value(value: Value) -> Result<Self> {
        match &value {
            Value::Bool(b) => Ok(*b),
            Value::Int(i) => Ok(*i != 0),
            Value::Float(f) => Ok(*f != 0.0),
            Value::Text(s) => match s.trim().to_ascii_lowercase().as_str() {
                "1" | "true" | "t" | "on" | "yes" => Ok(true),
                "0" | "false" | "f" | "off" | "no" | "" => Ok(false),
                _ => Err(type_error("bool", &value)),
            },
            Value::Null => Ok(false),
            _ => Err(type_error("bool", &value)),
        }
    }
}

macro_rules! int_value {
    ($($t:ty),*) => {$(
        impl ToValue for $t {
            fn to_value(&self) -> Value { Value::Int(*self as i64) }
        }
        impl FromValue for $t {
            fn from_value(value: Value) -> Result<Self> {
                let n = match &value {
                    Value::Int(i) => *i,
                    Value::Bool(b) => *b as i64,
                    Value::Float(f) if f.fract() == 0.0 => *f as i64,
                    Value::Text(s) => s.trim().parse::<i64>().map_err(|_| type_error(stringify!($t), &value))?,
                    _ => return Err(type_error(stringify!($t), &value)),
                };
                <$t>::try_from(n).map_err(|_| type_error(stringify!($t), &value))
            }
        }
    )*};
}
int_value!(i8, i16, i32, i64, u8, u16, u32, u64, isize, usize);

macro_rules! float_value {
    ($($t:ty),*) => {$(
        impl ToValue for $t {
            fn to_value(&self) -> Value { Value::Float(*self as f64) }
        }
        impl FromValue for $t {
            fn from_value(value: Value) -> Result<Self> {
                value.as_f64().map(|f| f as $t).ok_or_else(|| type_error(stringify!($t), &value))
            }
        }
    )*};
}
float_value!(f32, f64);

impl ToValue for Vec<u8> {
    fn to_value(&self) -> Value {
        Value::Bytes(self.clone())
    }
}
impl FromValue for Vec<u8> {
    fn from_value(value: Value) -> Result<Self> {
        match value {
            Value::Bytes(b) => Ok(b),
            Value::Text(s) => Ok(s.into_bytes()),
            other => Err(type_error("Vec<u8>", &other)),
        }
    }
}

impl<T: ToValue> ToValue for Option<T> {
    fn to_value(&self) -> Value {
        match self {
            Some(v) => v.to_value(),
            None => Value::Null,
        }
    }
}
impl<T: FromValue> FromValue for Option<T> {
    fn from_value(value: Value) -> Result<Self> {
        match value {
            Value::Null => Ok(None),
            Value::Text(ref s) if s.trim().is_empty() => Ok(None),
            other => T::from_value(other).map(Some),
        }
    }
}

impl ToValue for DateTime<Utc> {
    fn to_value(&self) -> Value {
        Value::Text(format_db_timestamp(self))
    }
}
impl FromValue for DateTime<Utc> {
    fn from_value(value: Value) -> Result<Self> {
        match &value {
            Value::Text(s) => parse_timestamp(s).ok_or_else(|| type_error("DateTime", &value)),
            Value::Int(secs) => DateTime::from_timestamp(*secs, 0).ok_or_else(|| type_error("DateTime", &value)),
            _ => Err(type_error("DateTime", &value)),
        }
    }
}

impl ToValue for NaiveDateTime {
    fn to_value(&self) -> Value {
        Value::Text(self.format("%Y-%m-%d %H:%M:%S%.6f").to_string())
    }
}
impl FromValue for NaiveDateTime {
    fn from_value(value: Value) -> Result<Self> {
        DateTime::<Utc>::from_value(value).map(|t| t.naive_utc())
    }
}

impl ToValue for NaiveDate {
    fn to_value(&self) -> Value {
        Value::Text(self.format("%Y-%m-%d").to_string())
    }
}
impl FromValue for NaiveDate {
    fn from_value(value: Value) -> Result<Self> {
        match &value {
            Value::Text(s) => NaiveDate::parse_from_str(s.get(..10).unwrap_or(s), "%Y-%m-%d").map_err(|_| type_error("NaiveDate", &value)),
            _ => Err(type_error("NaiveDate", &value)),
        }
    }
}

impl ToValue for serde_json::Value {
    fn to_value(&self) -> Value {
        Value::Text(self.to_string())
    }
}
impl FromValue for serde_json::Value {
    fn from_value(value: Value) -> Result<Self> {
        match value {
            Value::Null => Ok(serde_json::Value::Null),
            Value::Text(s) => Ok(serde_json::from_str(&s).unwrap_or(serde_json::Value::String(s))),
            other => Ok(other.to_json()),
        }
    }
}

/// Values that are rendered into SQL as a list of bind parameters.
pub trait IntoValues {
    fn into_values(self) -> Vec<Value>;
}

impl IntoValues for Vec<Value> {
    fn into_values(self) -> Vec<Value> {
        self
    }
}

impl IntoValues for () {
    fn into_values(self) -> Vec<Value> {
        Vec::new()
    }
}

impl<T: ToValue, const N: usize> IntoValues for [T; N] {
    fn into_values(self) -> Vec<Value> {
        self.iter().map(ToValue::to_value).collect()
    }
}

impl<T: ToValue> IntoValues for &[T] {
    fn into_values(self) -> Vec<Value> {
        self.iter().map(ToValue::to_value).collect()
    }
}

/// Build a `Vec<Value>` from heterogeneous values: `values![1, "x", true]`.
#[macro_export]
macro_rules! values {
    () => { ::std::vec::Vec::<$crate::record::Value>::new() };
    ($($v:expr),+ $(,)?) => { vec![$($crate::record::ToValue::to_value(&$v)),+] };
}

/// Declare a string-backed enum stored in a text column (Rails' `enum`).
///
/// ```
/// noolara::db_enum! {
///     pub enum Status { Draft = "draft", Published = "published", Archived = "archived" }
/// }
/// use noolara::record::{FromValue, ToValue};
/// assert_eq!(Status::Published.as_str(), "published");
/// assert_eq!(Status::from_value(Status::Draft.to_value()).unwrap(), Status::Draft);
/// assert_eq!(Status::default(), Status::Draft);
/// assert_eq!("archived".parse::<Status>().unwrap(), Status::Archived);
/// ```
#[macro_export]
macro_rules! db_enum {
    ($(#[$meta:meta])* $vis:vis enum $name:ident { $($variant:ident = $value:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        $vis enum $name { $($variant),+ }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            pub fn as_str(&self) -> &'static str {
                match self { $($name::$variant => $value),+ }
            }

            /// All stored values, e.g. for `inclusion` validations or `<select>` options.
            pub fn values() -> ::std::vec::Vec<&'static str> {
                vec![$($value),+]
            }
        }

        impl ::std::default::Default for $name {
            fn default() -> Self { Self::ALL[0] }
        }

        impl ::std::fmt::Display for $name {
            fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result { f.write_str(self.as_str()) }
        }

        impl ::std::str::FromStr for $name {
            type Err = $crate::Error;
            fn from_str(s: &str) -> ::std::result::Result<Self, Self::Err> {
                match s {
                    $($value => Ok($name::$variant),)+
                    other => Err($crate::Error::msg(format!("invalid {} value: {:?}", stringify!($name), other))),
                }
            }
        }

        impl $crate::record::ToValue for $name {
            fn to_value(&self) -> $crate::record::Value { $crate::record::Value::Text(self.as_str().to_string()) }
        }

        impl $crate::record::FromValue for $name {
            fn from_value(value: $crate::record::Value) -> $crate::Result<Self> {
                match value {
                    $crate::record::Value::Text(s) => s.parse(),
                    other => Err($crate::Error::msg(format!("invalid {} value: {:?}", stringify!($name), other))),
                }
            }
        }

        impl $crate::support::Blank for $name {
            fn is_blank(&self) -> bool { false }
        }

        impl $crate::record::validations::AsText for $name {
            fn as_text(&self) -> Option<String> { Some(self.as_str().to_string()) }
        }

        impl ::serde::Serialize for $name {
            fn serialize<S: ::serde::Serializer>(&self, s: S) -> ::std::result::Result<S::Ok, S::Error> {
                s.serialize_str(self.as_str())
            }
        }

        impl<'de> ::serde::Deserialize<'de> for $name {
            fn deserialize<D: ::serde::Deserializer<'de>>(d: D) -> ::std::result::Result<Self, D::Error> {
                let s = <String as ::serde::Deserialize>::deserialize(d)?;
                s.parse().map_err(::serde::de::Error::custom)
            }
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversions() {
        assert_eq!(i64::from_value(Value::Text("42".into())).unwrap(), 42);
        assert!(bool::from_value(Value::Text("on".into())).unwrap());
        assert!(bool::from_value(Value::Int(1)).unwrap());
        assert_eq!(Option::<i32>::from_value(Value::Text("".into())).unwrap(), None);
        assert_eq!(Option::<i32>::from_value(Value::Int(3)).unwrap(), Some(3));
        let t = Utc::now();
        let back = DateTime::<Utc>::from_value(t.to_value()).unwrap();
        assert_eq!(back.timestamp_micros(), t.timestamp_micros());
        assert_eq!(Value::Text("O'Neil".into()).to_sql_literal(), "'O''Neil'");
        assert!(u8::from_value(Value::Int(300)).is_err());
        assert_eq!(values![1, "a", true], vec![Value::Int(1), Value::Text("a".into()), Value::Bool(true)]);
    }
}
