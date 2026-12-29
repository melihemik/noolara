//! Handing over parameters.

use super::decode::{FIRST_DAY, date};
use super::name::{name, plain};
use crate::record::db::lexer::in_quotes;
use crate::record::db::statement::{Open, Statement};
use crate::record::value::Value;
use chrono::{DateTime, NaiveDate, Utc};
use serde_json::Value as Json;
use sqlx::encode::IsNull;
use sqlx::error::BoxDynError;
use sqlx::postgres::types::Oid;
use sqlx::postgres::{PgArgumentBuffer, PgTypeInfo, PgTypeKind};
use sqlx::{Encode, Postgres, Type, TypeInfo};
use std::borrow::Cow;

/// Something for a parameter whose type PostgreSQL has found out, in the binary form of that type.
/// Texts are texts there too.
pub struct Untyped<'a>(pub &'a [u8]);

impl Type<Postgres> for Untyped<'_> {
    fn type_info() -> PgTypeInfo {
        // That's `unknown`.
        PgTypeInfo::with_oid(Oid(705))
    }
}

impl Encode<'_, Postgres> for Untyped<'_> {
    fn encode_by_ref(&self, buffer: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
        buffer.extend_from_slice(self.0);
        Ok(IsNull::No)
    }
}

/// Something that may be infinity. In Rust that's the last or the first one there is.
pub struct Endless<T>(pub T);

impl<T: Type<Postgres>> Type<Postgres> for Endless<T> {
    fn type_info() -> PgTypeInfo {
        T::type_info()
    }
}

impl Encode<'_, Postgres> for Endless<DateTime<Utc>> {
    fn encode_by_ref(&self, buffer: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
        let microseconds = match self.0 {
            time if time == DateTime::<Utc>::MAX_UTC => i64::MAX,
            time if time == DateTime::<Utc>::MIN_UTC => i64::MIN,
            time => time.timestamp_micros() - FIRST_DAY,
        };
        buffer.extend_from_slice(&microseconds.to_be_bytes());
        Ok(IsNull::No)
    }
}

impl Encode<'_, Postgres> for Endless<NaiveDate> {
    fn encode_by_ref(&self, buffer: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
        let days = match self.0 {
            NaiveDate::MAX => i32::MAX,
            NaiveDate::MIN => i32::MIN,
            day => i32::try_from((day - date(0)).num_days())?,
        };
        buffer.extend_from_slice(&days.to_be_bytes());
        Ok(IsNull::No)
    }
}

/// The statement with its open parameters in the form that their types want. The types are those
/// of all parameters.
pub fn fitted<'a>(statement: &'a Statement<'a>, types: &[PgTypeInfo]) -> Statement<'a> {
    let (mut sql, mut copied, mut open) = (String::new(), 0, Vec::with_capacity(statement.open.len()));
    for parameter in &statement.open {
        let (mut cast, mut form) = (None, None);
        if let Some(kind) = types.get(parameter.index) {
            match &statement.values[parameter.index] {
                Value::Json(_) if kind.name() == "JSONB" => {}
                Value::Json(json) if is_text(kind) => form = Some(json.to_string().into_bytes()),
                Value::Json(json) => {
                    form = list(kind, json);
                    if form.is_none() {
                        (cast, form) = (Some(name(kind)), Some(literal(kind, json).into_bytes()));
                    }
                }
                _ if is_text(kind) => {}
                _ => cast = Some(name(kind)),
            }
        }
        // All parameters arrive in the binary form of their type. A text is easy to write, and
        // PostgreSQL can make everything out of it.
        if let Some(name) = cast {
            sql.extend([&statement.sql[copied..parameter.end], "::text::", &name]);
            copied = parameter.end;
        }
        open.push(Open { form, ..parameter.clone() });
    }
    sql.push_str(&statement.sql[copied..]);
    let sql = if copied > 0 { Cow::Owned(sql) } else { Cow::Borrowed(&*statement.sql) };
    Statement { command: statement.command, sql, values: Cow::Borrowed(&statement.values), open }
}

/// Whether values of this type look the same as texts, in binary form too.
fn is_text(kind: &PgTypeInfo) -> bool {
    match kind.kind() {
        PgTypeKind::Enum(_) => true,
        PgTypeKind::Domain(kind) => is_text(kind),
        _ => matches!(plain(kind.name()), "TEXT" | "VARCHAR" | "CHAR" | "JSON" | "UNKNOWN" | "citext"),
    }
}

/// A list of texts, or of things that look like texts, in binary form. There is no need for a cast
/// then, and so none for the name of the type: a connection remembers names, but the one of an
/// enumeration may change while the application runs.
///
/// `None` for other types, and if the lists in a list aren't equally long, which PostgreSQL refuses
/// in its own words.
fn list(kind: &PgTypeInfo, value: &Json) -> Option<Vec<u8>> {
    let item = match kind.kind() {
        PgTypeKind::Domain(kind) => return list(kind, value),
        PgTypeKind::Array(item) if is_text(item) || item.name() == "JSONB" => item,
        _ => return None,
    };
    // A list in a list of JSON is an item.
    let is_flat = matches!(item.name(), "JSON" | "JSONB");
    let (mut items, mut lengths) = (vec![value], Vec::new());
    while lengths.is_empty() || !is_flat && items.iter().any(|item| item.is_array()) {
        let lists: Vec<&Vec<Json>> = items.iter().map(|item| item.as_array()).collect::<Option<_>>()?;
        let length = lists.first().map_or(0, |list| list.len());
        if lists.iter().any(|list| list.len() != length) {
            return None;
        }
        lengths.push(length);
        items = lists.into_iter().flatten().collect();
    }
    if items.is_empty() {
        lengths.clear();
    }
    let number = |number: usize| i32::try_from(number).map(i32::to_be_bytes).ok();
    let mut form = Vec::new();
    form.extend(number(lengths.len())?);
    form.extend(number(usize::from(items.contains(&&Json::Null)))?);
    form.extend(item.oid()?.0.to_be_bytes());
    for length in lengths {
        form.extend(number(length)?);
        // They are counted from here.
        form.extend(number(1)?);
    }
    for value in items {
        if value.is_null() {
            form.extend((-1_i32).to_be_bytes());
            continue;
        }
        // It's the version of JSONB.
        let start: &[u8] = if item.name() == "JSONB" { &[1] } else { &[] };
        let text = literal(item, value);
        form.extend(number(start.len() + text.len())?);
        form.extend(start);
        form.extend(text.as_bytes());
    }
    Some(form)
}

/// A value of this type in the words of PostgreSQL.
fn literal(kind: &PgTypeInfo, value: &Json) -> String {
    match (kind.kind(), value) {
        (PgTypeKind::Domain(kind), _) => literal(kind, value),
        (_, Json::Null) => "NULL".into(),
        _ if matches!(kind.name(), "JSON" | "JSONB") => value.to_string(),
        (PgTypeKind::Array(item), Json::Array(items)) => {
            let item = |value: &Json| match value {
                Json::Null => "NULL".into(),
                // A list of lists has the same type as a list.
                Json::Array(_) if !matches!(item.name(), "JSON" | "JSONB") => literal(kind, value),
                _ => in_quotes(&literal(item, value)),
            };
            format!("{{{}}}", items.iter().map(item).collect::<Vec<_>>().join(","))
        }
        (PgTypeKind::Composite(fields), Json::Object(record)) => {
            let field = |(name, kind): &(String, PgTypeInfo)| match record.get(name) {
                None | Some(Json::Null) => String::new(),
                Some(value) => in_quotes(&literal(kind, value)),
            };
            format!("({})", fields.iter().map(field).collect::<Vec<_>>().join(","))
        }
        (_, Json::Object(entries)) if plain(kind.name()) == "hstore" => {
            let entry = |(key, value): (&String, &Json)| match value {
                Json::Null => format!("{}=>NULL", in_quotes(key)),
                Json::String(text) => format!("{}=>{}", in_quotes(key), in_quotes(text)),
                other => format!("{}=>{}", in_quotes(key), in_quotes(&other.to_string())),
            };
            entries.iter().map(entry).collect::<Vec<_>>().join(",")
        }
        (_, Json::String(text)) => text.clone(),
        _ => value.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn lists_of_texts() {
        let texts = <Vec<String> as Type<Postgres>>::type_info();
        let form = list(&texts, &json!([["ab", null], ["", "c"]])).unwrap();
        let expected: &[&[u8]] = &[
            &[0, 0, 0, 2, 0, 0, 0, 1, 0, 0, 0, 25],
            &[0, 0, 0, 2, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 1],
            &[0, 0, 0, 2, b'a', b'b', 255, 255, 255, 255, 0, 0, 0, 0, 0, 0, 0, 1, b'c'],
        ];
        assert_eq!(form, expected.concat());
        let empty = [[0; 11].as_slice(), &[25]].concat();
        assert!([json!([]), json!([[], []])].iter().all(|value| list(&texts, value).unwrap() == empty));
        for uneven in [json!([["a"], []]), json!([["a"], "b"]), json!("a"), json!({ "a": 1 })] {
            assert_eq!(list(&texts, &uneven), None, "{uneven}");
        }
        assert_eq!(list(&<Vec<i64> as Type<Postgres>>::type_info(), &json!([1])), None);
        let json = <Vec<Json> as Type<Postgres>>::type_info();
        assert!(list(&json, &json!([[1], []])).unwrap().ends_with(&[0, 0, 0, 4, 1, b'[', b'1', b']', 0, 0, 0, 3, 1, b'[', b']']));
    }

    #[test]
    fn literals() {
        let written = |name, value: Json| {
            let kind = match name {
                "text[]" => <Vec<String> as Type<Postgres>>::type_info(),
                "int8[]" => <Vec<i64> as Type<Postgres>>::type_info(),
                "jsonb[]" => <Vec<Json> as Type<Postgres>>::type_info(),
                _ => <String as Type<Postgres>>::type_info(),
            };
            literal(&kind, &value)
        };
        assert_eq!(written("text[]", json!(["a", "b c", null, "", "NULL"])), r#"{"a","b c",NULL,"","NULL"}"#);
        assert_eq!(written("text[]", json!(["it's \"x\"", "a\\b", "{,}"])), r#"{"it's \"x\"","a\\b","{,}"}"#);
        assert_eq!(written("int8[]", json!([1, -2])), r#"{"1","-2"}"#);
        assert_eq!(written("int8[]", json!([[1, 2], [3, null]])), r#"{{"1","2"},{"3",NULL}}"#);
        assert_eq!(written("int8[]", json!([])), "{}");
        assert_eq!(written("jsonb[]", json!([{ "a": "x" }, [1], "s", null])), r#"{"{\"a\":\"x\"}","[1]","\"s\"",NULL}"#);
        assert_eq!(written("text", json!("a")), "a");
    }
}
