//! Database values and conversions between Rust types and columns.
//!
//! # The types of fields
//!
//! | In the model | In a migration |
//! |---|---|
//! | `String` | `string` or `text` |
//! | `i64`, `i32` and other whole numbers | `bigint`, `integer`, `smallint` |
//! | [`Decimal`], `f64` | `decimal`, `float` |
//! | `bool` | `boolean` |
//! | `DateTime<Utc>`, `NaiveDate`, `NaiveTime` | `datetime`, `date`, `time` |
//! | [`Uuid`] | `uuid` |
//! | `Vec<u8>` | `binary` |
//! | [`serde_json::Value`], or [`Json<Settings>`](Json) for a type of your own | `json` |
//! | an enum made with [`db_enum!`](crate::db_enum) | `string`, or an [`enumeration`](super::TableBuilder::enumeration) of PostgreSQL |
//! | `Vec<String>`, `Vec<i64>` and [other lists](ListItem) | `json`, or the type of the items with [`array`](super::ColumnDef::array) |
//! | `Range<NaiveDate>`, `(Bound<i64>, Bound<i64>)` | `string`, or `t.column("nights", "daterange")` on PostgreSQL |
//! | [`IpAddr`] | `string`, or `t.column("address", "inet")` on PostgreSQL |
//! | [`Tz`](crate::support::time::Tz) | `string` |
//!
//! With `Option` around it, there can be nothing in the column. A type of your own implements
//! [`ToValue`] and [`FromValue`].
//!
//! [`where_has_any`](super::Query::where_has_any) and [`where_has_all`](super::Query::where_has_all)
//! find records by what is in a list.

use super::encryption::Secret;
use super::errors::Errors;
use crate::error::{Error, Result};
use crate::http::Param;
use crate::support::time::{format_db_timestamp, parse_timestamp};
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use rust_decimal::Decimal;
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use std::ops::{Deref, DerefMut};
use uuid::Uuid;

/// A dynamically typed database value.
///
/// PostgreSQL and MySQL store each variant in the matching native column type. SQLite has no
/// date, UUID or JSON types, so those are stored as (sortable) text there.
#[derive(Debug, Clone, PartialEq, Serialize, Default)]
#[serde(untagged)]
pub enum Value {
    #[default]
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Decimal(Decimal),
    Text(String),
    Bytes(Vec<u8>),
    DateTime(DateTime<Utc>),
    Date(NaiveDate),
    Time(NaiveTime),
    Json(serde_json::Value),
    Uuid(Uuid),
    /// A value for an [encrypted](super::encryption) column.
    Secret(Secret),
    /// The values of [several columns](super::key#keys-of-several-columns). In one column, and
    /// in a URL, that's a text: `3_25`.
    Tuple(Vec<Value>),
}

impl Value {
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    /// Whether there is nothing, or nothing in one of several columns.
    pub(crate) fn is_incomplete(&self) -> bool {
        matches!(self, Value::Tuple(parts) if parts.iter().any(Value::is_incomplete)) || self.is_null()
    }

    /// The values for several columns: those of a tuple or a JSON list, or what is between the
    /// underscores of a text such as `3_25`.
    pub(crate) fn into_parts(self) -> Vec<Value> {
        match self {
            Value::Tuple(parts) => parts,
            Value::Json(serde_json::Value::Array(items)) => items.iter().map(Value::from_json).collect(),
            Value::Text(text) => {
                let (mut parts, mut part, mut letters) = (Vec::new(), String::new(), text.chars());
                while let Some(letter) = letters.next() {
                    match letter {
                        '_' => parts.push(std::mem::take(&mut part).into()),
                        // `~_` is an underscore that belongs to the value.
                        '~' => part.extend(letters.next()),
                        letter => part.push(letter),
                    }
                }
                parts.push(part.into());
                parts
            }
            other => vec![other],
        }
    }

    /// The type of a PostgreSQL parameter holding this value. Spelling it out also keeps prepared
    /// statements for `x = 1` and `x = 1.5` apart. Texts and JSON values can be of
    /// [several types](super::db::statement).
    pub(super) fn postgres_type(&self) -> Option<&'static str> {
        match self {
            Value::Null | Value::Text(_) | Value::Secret(_) | Value::Tuple(_) | Value::Json(_) => None,
            Value::Bool(_) => Some("bool"),
            Value::Int(_) => Some("int8"),
            Value::Float(_) => Some("float8"),
            Value::Decimal(_) => Some("numeric"),
            Value::Bytes(_) => Some("bytea"),
            Value::DateTime(_) => Some("timestamptz"),
            Value::Date(_) => Some("date"),
            Value::Time(_) => Some("time"),
            Value::Uuid(_) => Some("uuid"),
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        bool::from_value(self.clone()).ok().filter(|_| !self.is_null())
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Int(i) => Some(*i),
            Value::Float(f) => Some(*f as i64),
            Value::Decimal(d) => d.trunc().to_i64(),
            Value::Bool(b) => Some(*b as i64),
            Value::Text(s) => s.trim().parse().ok(),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(i) => Some(*i as f64),
            Value::Float(f) => Some(*f),
            Value::Decimal(d) => d.to_f64(),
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

    /// Convert to JSON (bytes become a hex string, decimals keep their digits as a string).
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            Value::Null => serde_json::Value::Null,
            Value::Bool(b) => (*b).into(),
            Value::Int(i) => (*i).into(),
            Value::Float(f) => serde_json::Number::from_f64(*f).map(Into::into).unwrap_or(serde_json::Value::Null),
            Value::Text(s) => s.clone().into(),
            Value::Json(v) => v.clone(),
            Value::DateTime(t) => serde_json::to_value(t).unwrap_or_default(),
            Value::Tuple(parts) => parts.iter().map(Value::to_json).collect(),
            other => other.to_string().into(),
        }
    }

    /// Convert a JSON parameter into a database value (objects and arrays stay JSON).
    pub fn from_json(v: &serde_json::Value) -> Value {
        match v {
            serde_json::Value::Null => Value::Null,
            serde_json::Value::Bool(b) => Value::Bool(*b),
            serde_json::Value::Number(n) => match n.as_i64() {
                Some(i) => Value::Int(i),
                None => Value::Float(n.as_f64().unwrap_or(0.0)),
            },
            serde_json::Value::String(s) => Value::Text(s.clone()),
            other => Value::Json(other.clone()),
        }
    }
}

impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Value::Null => Ok(()),
            Value::Bool(b) => write!(f, "{b}"),
            Value::Int(i) => write!(f, "{i}"),
            Value::Float(x) => write!(f, "{x}"),
            Value::Decimal(d) => write!(f, "{d}"),
            Value::Text(s) => f.write_str(s),
            Value::Bytes(b) => f.write_str(&hex::encode(b)),
            Value::DateTime(t) => f.write_str(&format_db_timestamp(t)),
            Value::Date(d) => write!(f, "{}", d.format("%Y-%m-%d")),
            Value::Time(t) => write!(f, "{}", t.format("%H:%M:%S%.f")),
            Value::Json(v) => write!(f, "{v}"),
            Value::Uuid(u) => write!(f, "{u}"),
            Value::Secret(secret) => write!(f, "{secret}"),
            Value::Tuple(parts) => {
                for (i, part) in parts.iter().enumerate() {
                    f.write_str(if i > 0 { "_" } else { "" })?;
                    f.write_str(&part.to_string().replace('~', "~~").replace('_', "~_"))?;
                }
                Ok(())
            }
        }
    }
}

macro_rules! value_from {
    ($($t:ty => |$v:ident| $e:expr),+ $(,)?) => {$(
        impl From<$t> for Value {
            fn from($v: $t) -> Value { $e }
        }
    )+};
}
value_from! {
    &str => |v| Value::Text(v.to_string()),
    String => |v| Value::Text(v),
    i64 => |v| Value::Int(v),
    i32 => |v| Value::Int(v as i64),
    f64 => |v| Value::Float(v),
    bool => |v| Value::Bool(v),
    Decimal => |v| Value::Decimal(v),
    DateTime<Utc> => |v| Value::DateTime(v),
    NaiveDate => |v| Value::Date(v),
    NaiveTime => |v| Value::Time(v),
    Uuid => |v| Value::Uuid(v),
    Vec<u8> => |v| Value::Bytes(v),
    serde_json::Value => |v| Value::Json(v),
}
impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(o: Option<T>) -> Value {
        o.map(Into::into).unwrap_or(Value::Null)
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

    /// The same for a parameter, in case that people write it in another way than databases:
    /// times are those of the current [time zone](crate::support::time::zone).
    fn from_param(value: Value) -> Result<Self> {
        Self::from_value(value)
    }

    /// What is wrong with a parameter that this type can't be made of, as the kind of a
    /// validation error.
    fn refusal(_value: &Value) -> &'static str {
        "invalid"
    }

    /// The number of columns that a value is made of. It's more than one for tuples.
    #[doc(hidden)]
    const PARTS: usize = 1;

    /// The value from its columns, or from the first ones if there are more.
    #[doc(hidden)]
    fn from_values(values: Vec<Value>) -> Result<Self> {
        Self::from_value(values.into_iter().next().unwrap_or_default())
    }
}

/// Convert a request parameter into the type of the field with this name. An empty form field
/// stands for "nothing" where the type has such a value: `None`, `false` or an empty list. Of an
/// uploaded file, the field gets the content. It is a validation error if the value doesn't fit.
pub fn cast_param<T: FromValue>(name: &str, param: Param<'_>) -> Result<T> {
    let value = match param.file() {
        Some(file) => Value::Bytes(file.data.to_vec()),
        None => Value::from_json(&param),
    };
    let is_blank = value.is_null() || value.as_str().is_some_and(|text| text.trim().is_empty());
    if is_blank && let Ok(nothing) = T::from_value(Value::Null) {
        return Ok(nothing);
    }
    T::from_param(value).map_err(|error| {
        log::debug!("{name}: {error}");
        let mut errors = Errors::new();
        errors.add_kind(name, if is_blank { "blank" } else { T::refusal(&Value::from_json(&param)) });
        Error::RecordInvalid(errors)
    })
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
            Value::Json(serde_json::Value::String(s)) => Ok(s),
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
                    Value::Decimal(d) if d.is_integer() => d.to_i64().ok_or_else(|| type_error(stringify!($t), &value))?,
                    Value::Text(s) => s.trim().parse::<i64>().map_err(|_| type_error(stringify!($t), &value))?,
                    _ => return Err(type_error(stringify!($t), &value)),
                };
                <$t>::try_from(n).map_err(|_| type_error(stringify!($t), &value))
            }
            fn refusal(value: &Value) -> &'static str {
                match value.as_f64() {
                    None => "not_a_number",
                    Some(n) if n.fract() != 0.0 => "not_an_integer",
                    Some(_) => "invalid",
                }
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
            fn refusal(_value: &Value) -> &'static str {
                "not_a_number"
            }
        }
    )*};
}
float_value!(f32, f64);

impl ToValue for Decimal {
    fn to_value(&self) -> Value {
        Value::Decimal(*self)
    }
}
impl FromValue for Decimal {
    fn from_value(value: Value) -> Result<Self> {
        let parsed = match &value {
            Value::Decimal(d) => Some(*d),
            Value::Int(i) => Some(Decimal::from(*i)),
            // SQLite keeps decimals as floats; the shortest representation gives the digits back.
            Value::Float(f) => f.to_string().parse().ok().or_else(|| Decimal::from_f64(*f)),
            Value::Text(s) => s.trim().parse().ok().or_else(|| Decimal::from_scientific(s.trim()).ok()),
            _ => None,
        };
        parsed.ok_or_else(|| type_error("Decimal", &value))
    }
    fn refusal(_value: &Value) -> &'static str {
        "not_a_number"
    }
}

impl ToValue for Uuid {
    fn to_value(&self) -> Value {
        Value::Uuid(*self)
    }
}
impl FromValue for Uuid {
    fn from_value(value: Value) -> Result<Self> {
        match &value {
            Value::Uuid(u) => Ok(*u),
            Value::Text(s) => Uuid::parse_str(s.trim()).map_err(|_| type_error("Uuid", &value)),
            Value::Bytes(b) => Uuid::from_slice(b).map_err(|_| type_error("Uuid", &value)),
            _ => Err(type_error("Uuid", &value)),
        }
    }
}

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
            // Blank text is a value for a string, and no value for a number or a date.
            Value::Text(ref s) if s.trim().is_empty() => Ok(T::from_value(value).ok()),
            other => T::from_value(other).map(Some),
        }
    }
    fn from_param(value: Value) -> Result<Self> {
        match value {
            Value::Null => Ok(None),
            Value::Text(ref s) if s.trim().is_empty() => Ok(T::from_param(value).ok()),
            other => T::from_param(other).map(Some),
        }
    }
    fn refusal(value: &Value) -> &'static str {
        T::refusal(value)
    }

    const PARTS: usize = T::PARTS;

    fn from_values(values: Vec<Value>) -> Result<Self> {
        match T::PARTS {
            1 => Self::from_value(values.into_iter().next().unwrap_or_default()),
            // A key that isn't complete isn't one.
            parts if values.len() < parts || values[..parts].iter().any(Value::is_null) => Ok(None),
            _ => T::from_values(values).map(Some),
        }
    }
}

/// The values of several columns, such as a [key](super::key#keys-of-several-columns).
macro_rules! tuple_value {
    ($(($($t:ident $i:tt),+)),+ $(,)?) => {$(
        impl<$($t: ToValue),+> ToValue for ($($t,)+) {
            fn to_value(&self) -> Value { Value::Tuple(vec![$(self.$i.to_value()),+]) }
        }
        impl<$($t: FromValue),+> FromValue for ($($t,)+) {
            fn from_value(value: Value) -> Result<Self> {
                let shown = value.clone();
                let parts = value.into_parts();
                if parts.len() != Self::PARTS {
                    return Err(type_error(&format!("{} values", Self::PARTS), &shown));
                }
                Self::from_values(parts)
            }

            const PARTS: usize = 0 $(+ $t::PARTS)+;

            fn from_values(values: Vec<Value>) -> Result<Self> {
                let mut values = values.into_iter();
                Ok(($($t::from_values((0..$t::PARTS).map(|_| values.next().unwrap_or_default()).collect())?,)+))
            }
        }
    )+};
}
tuple_value!((A 0, B 1), (A 0, B 1, C 2), (A 0, B 1, C 2, D 3), (A 0, B 1, C 2, D 3, E 4), (A 0, B 1, C 2, D 3, E 4, F 5));

impl ToValue for DateTime<Utc> {
    fn to_value(&self) -> Value {
        Value::DateTime(*self)
    }
}
impl FromValue for DateTime<Utc> {
    fn from_value(value: Value) -> Result<Self> {
        let parsed = match &value {
            Value::DateTime(t) => Some(*t),
            Value::Date(d) => d.and_hms_opt(0, 0, 0).map(|t| t.and_utc()),
            Value::Text(s) => parse_timestamp(s),
            Value::Int(secs) => DateTime::from_timestamp(*secs, 0),
            _ => None,
        };
        parsed.ok_or_else(|| type_error("DateTime", &value))
    }
    fn from_param(value: Value) -> Result<Self> {
        match value.as_str().map(crate::support::time::parse) {
            Some(parsed) => parsed.ok_or_else(|| type_error("DateTime", &value)),
            None => Self::from_value(value),
        }
    }
}

impl ToValue for NaiveDateTime {
    fn to_value(&self) -> Value {
        Value::DateTime(self.and_utc())
    }
}
impl FromValue for NaiveDateTime {
    fn from_value(value: Value) -> Result<Self> {
        DateTime::<Utc>::from_value(value).map(|t| t.naive_utc())
    }
}

impl ToValue for NaiveDate {
    fn to_value(&self) -> Value {
        Value::Date(*self)
    }
}
impl FromValue for NaiveDate {
    fn from_value(value: Value) -> Result<Self> {
        match &value {
            Value::Date(d) => Ok(*d),
            Value::DateTime(t) => Ok(t.date_naive()),
            Value::Text(s) => {
                let s = s.trim();
                NaiveDate::parse_from_str(s.get(..10).unwrap_or(s), "%Y-%m-%d").map_err(|_| type_error("NaiveDate", &value))
            }
            _ => Err(type_error("NaiveDate", &value)),
        }
    }
}

impl ToValue for NaiveTime {
    fn to_value(&self) -> Value {
        Value::Time(*self)
    }
}
impl FromValue for NaiveTime {
    fn from_value(value: Value) -> Result<Self> {
        match &value {
            Value::Time(t) => Ok(*t),
            Value::DateTime(t) => Ok(t.time()),
            Value::Text(s) => {
                // Of a date with a time, only the time counts.
                let is_date = |text: &str| NaiveDate::parse_from_str(text, "%Y-%m-%d").is_ok();
                let clock = s.trim().split_once(['T', ' ']).filter(|(date, _)| is_date(date)).map_or(s.trim(), |(_, clock)| clock);
                let parsed = ["%H:%M:%S%.f", "%H:%M"].iter().find_map(|format| NaiveTime::parse_from_str(clock, format).ok());
                parsed.ok_or_else(|| type_error("NaiveTime", &value))
            }
            _ => Err(type_error("NaiveTime", &value)),
        }
    }
}

impl ToValue for serde_json::Value {
    fn to_value(&self) -> Value {
        if self.is_null() { Value::Null } else { Value::Json(self.clone()) }
    }
}
impl FromValue for serde_json::Value {
    fn from_value(value: Value) -> Result<Self> {
        match value {
            Value::Json(v) => Ok(v),
            Value::Text(s) => Ok(serde_json::from_str(&s).unwrap_or(serde_json::Value::String(s))),
            other => Ok(other.to_json()),
        }
    }
}

/// A typed JSON column (`serialize :settings, coder: JSON`): any serde type stored as JSON.
///
/// ```
/// use noolara::record::{FromValue, Json, ToValue};
/// #[derive(Default, Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
/// struct Settings { theme: String, columns: Vec<u8> }
///
/// let mut settings = Json(Settings { theme: "dark".into(), columns: vec![1, 2] });
/// settings.theme.push_str("er");
/// let back = Json::<Settings>::from_value(settings.to_value()).unwrap();
/// assert_eq!(back.theme, "darker");
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Json<T>(pub T);

impl<T> Deref for Json<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}
impl<T> DerefMut for Json<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}
impl<T: Serialize> ToValue for Json<T> {
    fn to_value(&self) -> Value {
        serde_json::to_value(&self.0).unwrap_or_default().to_value()
    }
}
impl<T: DeserializeOwned> FromValue for Json<T> {
    fn from_value(value: Value) -> Result<Self> {
        Ok(Json(serde_json::from_value(serde_json::Value::from_value(value)?)?))
    }
}

impl ToValue for IpAddr {
    fn to_value(&self) -> Value {
        Value::Text(self.to_string())
    }
}
impl FromValue for IpAddr {
    fn from_value(value: Value) -> Result<Self> {
        value.as_str().and_then(|text| text.trim().parse().ok()).ok_or_else(|| type_error("IpAddr", &value))
    }
}

/// What there can be several of in one column: `tags: Vec<String>` is a list in JSON, or an
/// [array](super::migration::ColumnDef::array) of PostgreSQL.
///
/// All types here can do that, except for bytes. One of your own has to say it:
///
/// ```
/// use noolara::record::{FromValue, ListItem, ToValue, Value};
///
/// #[derive(Debug, PartialEq)]
/// struct Size(i64);
///
/// impl ToValue for Size {
///     fn to_value(&self) -> Value {
///         self.0.to_value()
///     }
/// }
/// impl FromValue for Size {
///     fn from_value(value: Value) -> noolara::Result<Self> {
///         i64::from_value(value).map(Size)
///     }
/// }
/// impl ListItem for Size {}
///
/// assert_eq!(vec![Size(38), Size(40)].to_value().to_string(), "[38,40]");
/// ```
pub trait ListItem: ToValue {}

macro_rules! list_items {
    ($($t:ty),* $(,)?) => { $(impl ListItem for $t {})* };
}
list_items!(i8, i16, i32, i64, u16, u32, u64, isize, usize, f32, f64, bool, String, Decimal, Uuid);
list_items!(NaiveDate, NaiveTime, NaiveDateTime, DateTime<Utc>, IpAddr, serde_json::Value);

impl ListItem for str {}
impl<T: ListItem + ?Sized> ListItem for &T {}
impl<T: ListItem> ListItem for Option<T> {}
impl<T: ListItem> ListItem for Vec<T> {}
impl<T: Serialize + DeserializeOwned> ListItem for Json<T> {}

fn items(value: Value) -> Result<impl Iterator<Item = Value>> {
    let items = match serde_json::Value::from_value(value)? {
        serde_json::Value::Null => Vec::new(),
        serde_json::Value::Array(items) => items,
        other => return Err(Error::msg(format!("cannot convert {other} into a list"))),
    };
    Ok(items.into_iter().map(|item| Value::from_json(&item)))
}

/// Those that a form has sent. It adds a blank one so that an empty selection is sent at all.
fn chosen_items(value: Value) -> Result<impl Iterator<Item = Value>> {
    Ok(items(value)?.filter(|item| item.as_str() != Some("")))
}

impl<T: ListItem> ToValue for Vec<T> {
    fn to_value(&self) -> Value {
        Value::Json(self.iter().map(|item| item.to_value().to_json()).collect())
    }
}
impl<T: ListItem + FromValue> FromValue for Vec<T> {
    fn from_value(value: Value) -> Result<Self> {
        items(value)?.map(T::from_value).collect()
    }
    fn from_param(value: Value) -> Result<Self> {
        chosen_items(value)?.map(T::from_param).collect()
    }
    fn refusal(value: &Value) -> &'static str {
        let mut chosen = chosen_items(value.clone()).into_iter().flatten();
        chosen.find(|item| T::from_param(item.clone()).is_err()).map_or("invalid", |item| T::refusal(&item))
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
    // Not `vec![]`: clippy would complain about every `&values![...]` in an application.
    ($($v:expr),+ $(,)?) => { ::std::vec::Vec::from([$($crate::record::ToValue::to_value(&$v)),+]) };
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
    ($(#[$meta:meta])* $vis:vis enum $name:ident { $($(#[$about:meta])* $variant:ident = $value:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        $vis enum $name { $($(#[$about])* $variant),+ }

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
            fn refusal(_value: &$crate::record::Value) -> &'static str { "inclusion" }
        }

        impl $crate::support::Blank for $name {
            fn is_blank(&self) -> bool { false }
        }

        impl $crate::record::ListItem for $name {}

        impl $crate::record::validations::AsText for $name {
            fn as_text(&self) -> Option<String> { Some(self.as_str().to_string()) }
        }

        impl $crate::serde::Serialize for $name {
            fn serialize<S: $crate::serde::Serializer>(&self, s: S) -> ::std::result::Result<S::Ok, S::Error> {
                s.serialize_str(self.as_str())
            }
        }

        impl<'de> $crate::serde::Deserialize<'de> for $name {
            fn deserialize<D: $crate::serde::Deserializer<'de>>(d: D) -> ::std::result::Result<Self, D::Error> {
                let s = <String as $crate::serde::Deserialize>::deserialize(d)?;
                s.parse().map_err($crate::serde::de::Error::custom)
            }
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fmt::Debug;

    #[test]
    fn conversions() {
        assert_eq!(i64::from_value(Value::Text("42".into())).unwrap(), 42);
        assert!(bool::from_value(Value::Text("on".into())).unwrap());
        assert!(bool::from_value(Value::Int(1)).unwrap());
        assert_eq!(Option::<i32>::from_value(Value::Text("".into())).unwrap(), None);
        assert_eq!(Option::<i32>::from_value(Value::Int(3)).unwrap(), Some(3));
        assert_eq!(Option::<String>::from_value(Value::Text("".into())).unwrap(), Some(String::new()));
        let t = Utc::now();
        let back = DateTime::<Utc>::from_value(t.to_value()).unwrap();
        assert_eq!(back.timestamp_micros(), t.timestamp_micros());
        assert!(u8::from_value(Value::Int(300)).is_err());
        assert_eq!(values![1, "a", true], vec![Value::Int(1), Value::Text("a".into()), Value::Bool(true)]);
    }

    #[test]
    fn values_of_several_columns() {
        let key = (3, "XYZ_1~".to_string());
        assert_eq!(key.to_value(), Value::Tuple(vec![Value::Int(3), "XYZ_1~".into()]));
        assert_eq!(key.to_value().to_string(), "3_XYZ~_1~~");
        assert_eq!((3, 25).to_value().to_string(), "3_25");
        for value in [key.to_value(), "3_XYZ~_1~~".into(), Value::Json(json!([3, "XYZ_1~"])), Value::Json(json!(["3", "XYZ_1~"]))] {
            assert_eq!(<(i32, String)>::from_value(value).unwrap(), key);
        }
        assert_eq!(<(i64, String)>::from_value("3_".into()).unwrap(), (3, String::new()));
        for wrong in ["3", "3_a_b", "a_b", ""] {
            assert!(<(i64, String)>::from_value(wrong.into()).is_err(), "{wrong}");
        }
        assert_eq!(Option::<(i64, String)>::from_value(Value::Null).unwrap(), None);
        assert_eq!(key.to_value().to_json(), json!([3, "XYZ_1~"]));
        assert_eq!(serde_json::to_value(key.to_value()).unwrap(), json!([3, "XYZ_1~"]));

        let row = || values![1, None::<i64>, "a", "b", 9];
        assert_eq!(<(i64, Option<i64>)>::from_values(row()).unwrap(), (1, None));
        type Nested = ((i64, Option<i64>), String, (String, i64));
        assert_eq!(Nested::from_values(row()).unwrap(), ((1, None), "a".into(), ("b".into(), 9)));
        type Parts = (Option<(i64, i64)>, Option<(String, String)>, Option<(i64, i64)>);
        assert_eq!(<Parts as FromValue>::PARTS, 6);
        assert_eq!(Parts::from_values(row()).unwrap(), (None, Some(("a".into(), "b".into())), None));
        assert!((1, None::<i64>).to_value().is_incomplete() && !(1, 2).to_value().is_incomplete());
    }

    #[test]
    fn params_of_empty_form_fields() {
        let empty = json!("");
        assert_eq!(cast_param::<Option<String>>("a", Param::new(&empty)).unwrap(), None);
        assert_eq!(cast_param::<String>("a", Param::new(&empty)).unwrap(), "");
        assert_eq!(cast_param::<Option<i64>>("a", Param::new(&empty)).unwrap(), None);
        assert!(!cast_param::<bool>("a", Param::new(&empty)).unwrap());
        assert_eq!(cast_param::<Vec<String>>("a", Param::new(&empty)).unwrap(), Vec::<String>::new());
        assert_eq!(cast_param::<Option<String>>("a", Param::new(&json!("a"))).unwrap().as_deref(), Some("a"));

        fn refusal<T: FromValue + Debug>(param: serde_json::Value) -> String {
            let error = cast_param::<T>("size", Param::new(&param)).unwrap_err();
            error.validation_errors().unwrap().full_messages().join(", ")
        }
        assert_eq!(refusal::<i64>(empty), "Size can't be blank");
        assert_eq!(refusal::<String>(json!(null)), "Size can't be blank");
        assert_eq!(refusal::<Option<i64>>(json!("many")), "Size is not a number");
        assert_eq!(refusal::<i32>(json!("1.5")), "Size must be an integer");
        assert_eq!(refusal::<i32>(json!(5_000_000_000u64)), "Size is invalid");
        assert_eq!(refusal::<Option<Decimal>>(json!("12,5")), "Size is not a number");
        assert_eq!(refusal::<NaiveDate>(json!("31.12.2026")), "Size is invalid");
    }

    #[test]
    fn decimals_keep_their_digits() {
        let price: Decimal = "19.90".parse().unwrap();
        assert_eq!(Decimal::from_value(price.to_value()).unwrap().to_string(), "19.90");
        assert_eq!(Decimal::from_value(Value::Float(0.1)).unwrap().to_string(), "0.1");
        assert_eq!(Decimal::from_value(Value::Text(" 12.345 ".into())).unwrap().to_string(), "12.345");
        assert_eq!(i64::from_value(Value::Decimal(Decimal::from(7))).unwrap(), 7);
        assert!(i64::from_value(Value::Decimal(price)).is_err());
    }

    #[test]
    fn dates_times_and_json() {
        let d = NaiveDate::from_value(Value::Text("2024-05-06".into())).unwrap();
        assert_eq!(NaiveDate::from_value(d.to_value()).unwrap(), d);
        assert_eq!(NaiveTime::from_value(Value::Text("09:30".into())).unwrap(), NaiveTime::from_hms_opt(9, 30, 0).unwrap());
        assert_eq!(DateTime::<Utc>::from_value(d.to_value()).unwrap().to_rfc3339(), "2024-05-06T00:00:00+00:00");
        assert_eq!(serde_json::Value::from_value(Value::Text("{\"a\":1}".into())).unwrap()["a"], 1);
        let id = Uuid::new_v4();
        assert_eq!(Uuid::from_value(Value::Text(id.to_string())).unwrap(), id);
    }

    #[test]
    fn lists_in_one_column() {
        fn kept<T: ListItem + FromValue + PartialEq + Debug>(list: Vec<T>, written: serde_json::Value) {
            assert_eq!(list.to_value(), Value::Json(written.clone()));
            assert_eq!(Vec::<T>::from_value(list.to_value()).unwrap(), list);
            // SQLite has texts for them.
            assert_eq!(Vec::<T>::from_value(Value::Text(written.to_string())).unwrap(), list);
        }
        let day = NaiveDate::from_ymd_opt(2026, 12, 28).unwrap();
        kept(vec!["a".to_string(), String::new()], json!(["a", ""]));
        kept(vec![1u16, 2], json!([1, 2]));
        kept(vec!["19.90".parse::<Decimal>().unwrap()], json!(["19.90"]));
        kept(vec![day], json!(["2026-12-28"]));
        kept(vec![day.and_hms_opt(10, 30, 0).unwrap().and_utc()], json!(["2026-12-28T10:30:00Z"]));
        kept(vec![Some(1.5), None], json!([1.5, null]));
        kept(vec![vec![1, 2], vec![]], json!([[1, 2], []]));
        kept(vec!["::1".parse::<IpAddr>().unwrap()], json!(["::1"]));
        kept(vec![Json(vec![1u8])], json!([[1]]));
        assert_eq!(vec!["a", "b"].to_value(), Value::Json(json!(["a", "b"])));
        assert_eq!(Vec::<i64>::from_value(Value::Null).unwrap(), Vec::<i64>::new());
        assert!(Vec::<i64>::from_value("7".into()).is_err());

        // A form sends a blank entry, and texts.
        assert_eq!(cast_param::<Vec<i64>>("sizes", Param::new(&json!(["", "1", 2]))).unwrap(), [1, 2]);
        let error = cast_param::<Vec<i64>>("sizes", Param::new(&json!(["", "1", "x"]))).unwrap_err();
        assert_eq!(error.validation_errors().unwrap().full_messages(), ["Sizes is not a number"]);
    }
}
