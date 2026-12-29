//! The defaults of columns: as databases want them, and as migrations write them.

use super::column::{ColumnDefault, ColumnType};
use crate::record::db::Dialect;
use crate::record::db::lexer::{in_quotes, is, tokens, unquoted};
use crate::record::value::Value;
use rust_decimal::Decimal;
use serde_json::Value as Json;
use std::borrow::Cow;

/// The value as it's written for a column of this type.
pub(super) fn fitted<'v>(value: &'v Value, ty: Option<&ColumnType>, d: Dialect) -> Cow<'v, Value> {
    match (value, ty) {
        (Value::Json(Json::Array(items)), Some(ColumnType::Array(item))) if d == Dialect::Postgres => {
            Cow::Owned(Value::Text(array(items, item)))
        }
        _ => Cow::Borrowed(value),
    }
}

/// A list in PostgreSQL's words: `{"a","b c",NULL}`.
fn array(items: &[Json], ty: &ColumnType) -> String {
    let is_json = *ty == ColumnType::Json;
    let item = |item: &Json| match item {
        Json::Null => "NULL".to_string(),
        Json::Array(items) if !is_json => array(items, ty),
        Json::String(text) if !is_json => in_quotes(text),
        other => in_quotes(&other.to_string()),
    };
    format!("{{{}}}", items.iter().map(item).collect::<Vec<_>>().join(","))
}

/// An expression without the parentheses around all of it.
pub(super) fn bare(sql: &str, d: Dialect) -> &str {
    let sql = sql.trim();
    match tokens(sql, d)[..] {
        [group] => group.strip_prefix('(').and_then(|inner| inner.strip_suffix(')')).map_or(sql, |inner| bare(inner, d)),
        _ => sql,
    }
}

/// The text of a literal at the beginning, and what comes after it.
pub(super) fn quoted(sql: &str, d: Dialect) -> Option<(String, &str)> {
    let mut rest = sql.strip_prefix('\'')?;
    let mut text = String::new();
    loop {
        let at = rest.find(['\'', '\\'])?;
        text.push_str(&rest[..at]);
        let (is_quote, after) = (rest[at..].starts_with('\''), &rest[at + 1..]);
        rest = match (is_quote, after.strip_prefix('\'')) {
            (true, Some(more)) => {
                text.push('\'');
                more
            }
            (true, None) => return Some((text, after)),
            (false, _) if d == Dialect::MySql => {
                let escaped = after.chars().next()?;
                match escaped {
                    '0' => text.push('\0'),
                    'b' => text.push('\u{8}'),
                    'n' => text.push('\n'),
                    'r' => text.push('\r'),
                    't' => text.push('\t'),
                    'Z' => text.push('\u{1a}'),
                    // These are for LIKE.
                    '%' | '_' => text.extend(['\\', escaped]),
                    _ => text.push(escaped),
                }
                &after[escaped.len_utf8()..]
            }
            (false, _) => {
                text.push('\\');
                after
            }
        };
    }
}

/// The default in what follows `DEFAULT`, for a column whose type has this name in the database;
/// `None` stands for NULL.
pub(super) fn default(sql: &str, ty: &ColumnType, name: &str, d: Dialect) -> Option<ColumnDefault> {
    let sql = bare(sql, d);
    let words = tokens(sql, d);
    if is(words.first(), "NULL") && words.get(1).is_none_or(|next| *next == ":") {
        return None;
    }
    let value = literal(sql, name, d).map(|value| typed(value, ty, d));
    Some(value.map_or_else(|| ColumnDefault::Sql(sql.to_string()), ColumnDefault::Value))
}

fn literal(sql: &str, column: &str, d: Dialect) -> Option<Value> {
    match sql.to_ascii_uppercase().as_str() {
        "TRUE" => return Some(Value::Bool(true)),
        "FALSE" => return Some(Value::Bool(false)),
        _ => {}
    }
    if let Some(number) = number(sql) {
        return Some(number);
    }
    if d == Dialect::Sqlite && sql.starts_with('"') && tokens(sql, d).len() == 1 {
        return Some(Value::Text(unquoted(sql)));
    }
    // MySQL says how a text in an expression is encoded: _utf8mb4'x'
    let charset = sql.strip_prefix('_').filter(|_| d == Dialect::MySql).and_then(|sql| sql.split('\'').next()).unwrap_or_default();
    let start = if charset.is_empty() { 0 } else { charset.len() + 1 };
    let (text, rest) = quoted(&sql[start..], d)?;
    if !charset.is_empty() && !charset.starts_with("utf8") && !text.is_ascii() {
        return None;
    }
    let Some(cast) = rest.trim().strip_prefix("::") else { return rest.trim().is_empty().then_some(Value::Text(text)) };
    // PostgreSQL says the type, which goes without saying if it's the one of the column.
    let (cast, column) = (without_groups(cast), without_groups(column));
    let both = |names: &[&str]| [&cast, &column].iter().all(|name| names.contains(&name.as_str()));
    if both(&["smallint", "integer", "bigint", "numeric", "real", "double precision"]) {
        return number(&text);
    }
    (cast == column || both(&["text", "character varying", "character", "bpchar"])).then_some(Value::Text(text))
}

/// `character varying(20)[]` without the length.
fn without_groups(name: &str) -> String {
    let words = tokens(name, Dialect::Postgres).into_iter().filter(|word| !word.starts_with('('));
    words.collect::<Vec<_>>().join(" ").replace(" [", "[").replace("[ ", "[")
}

fn number(sql: &str) -> Option<Value> {
    if !sql.contains(|c: char| c.is_ascii_digit()) || !sql.chars().all(|c| c.is_ascii_digit() || "+-.eE".contains(c)) {
        return None;
    }
    if let Ok(number) = sql.parse() {
        return Some(Value::Int(number));
    }
    let float = sql.parse::<f64>().ok().filter(|number| number.is_finite())?;
    let exact = |text: &str| Decimal::from_str_exact(text).or_else(|_| Decimal::from_scientific(text)).ok().map(|n| n.normalize());
    if exact(sql) != exact(&float.to_string()) {
        return Some(Value::Text(sql.to_string()));
    }
    let is_whole = float.fract() == 0.0 && float.abs() < 1e15;
    Some(if is_whole { Value::Int(float as i64) } else { Value::Float(float) })
}

/// The value as someone would write it for a column of this type.
fn typed(value: Value, ty: &ColumnType, d: Dialect) -> Value {
    use ColumnType::{Array, BigInt, Boolean, Decimal, Float, Integer, Json, SmallInt};
    match (ty, value) {
        (Boolean, Value::Int(number @ (0 | 1))) => Value::Bool(number == 1),
        // MySQL puts all of them in quotes.
        (Boolean, Value::Text(text)) if d == Dialect::MySql && ["0", "1"].contains(&text.as_str()) => Value::Bool(text == "1"),
        (SmallInt | Integer | BigInt | Float | Decimal(_), Value::Text(text)) if d == Dialect::MySql => {
            number(&text).unwrap_or(Value::Text(text))
        }
        (Json, Value::Text(text)) => match serde_json::from_str(&text) {
            Ok(json) if !serde_json::Value::is_null(&json) => Value::Json(json),
            _ => Value::Text(text),
        },
        (Array(_), Value::Text(text)) if text == "{}" => Value::Json(serde_json::Value::Array(Vec::new())),
        (_, value) => value,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read(sql: &str, ty: ColumnType, d: Dialect) -> Option<ColumnDefault> {
        default(sql, &ty, &ty.shown_by(d), d)
    }

    fn value(value: impl Into<Value>) -> Option<ColumnDefault> {
        Some(ColumnDefault::Value(value.into()))
    }

    fn sql(sql: &str) -> Option<ColumnDefault> {
        Some(ColumnDefault::Sql(sql.into()))
    }

    #[test]
    fn defaults_of_postgres() {
        let read = |sql: &str, ty: ColumnType| read(sql, ty, Dialect::Postgres);
        let custom = |name: &str| ColumnType::Custom(name.into());
        assert_eq!(read(r"('it''s \ new'::character varying)", ColumnType::String(Some(9))), value(r"it's \ new"));
        assert_eq!(read("'x'::text", ColumnType::String(None)), value("x"));
        assert_eq!(read("''::text", ColumnType::Text), value(""));
        assert_eq!(read("NULL::character varying", ColumnType::String(None)), None);
        assert_eq!(read("false", ColumnType::Boolean), value(false));
        assert_eq!(read("0", ColumnType::Integer), value(0));
        assert_eq!(read("'-1'::integer", ColumnType::Decimal(None)), value(-1));
        assert_eq!(read("'5000000000'::bigint", ColumnType::BigInt), value(5_000_000_000i64));
        assert_eq!(read("1.50", ColumnType::Decimal(Some((10, 2)))), value(1.5));
        assert_eq!(read("12345678901234567890.12", ColumnType::Decimal(None)), value("12345678901234567890.12"));
        assert_eq!(read("'10:00:00'::time without time zone", ColumnType::Time), value("10:00:00"));
        let time = "2026-01-01 00:00:00+00";
        assert_eq!(read(&format!("'{time}'::timestamp with time zone"), ColumnType::DateTime), value(time));
        assert_eq!(read("'{\"a\": [1]}'::jsonb", ColumnType::Json), value(json!({ "a": [1] })));
        assert_eq!(read("'null'::jsonb", ColumnType::Json), value("null"));
        let list = |item: ColumnType| ColumnType::Array(Box::new(item));
        assert_eq!(read("'{}'::text[]", list(ColumnType::Text)), value(json!([])));
        assert_eq!(read("'{}'::character varying[]", list(ColumnType::String(Some(20)))), value(json!([])));
        assert_eq!(read("'{a,\"b c\"}'::text[]", list(ColumnType::Text)), value("{a,\"b c\"}"));
        assert_eq!(read("'{}'::mood[]", list(custom("mood"))), value(json!([])));
        assert_eq!(read("'draft'::\"Status\"", custom("\"Status\"")), value("draft"));
        let time = "2026-01-01 00:00:00";
        assert_eq!(read(&format!("'{time}'::timestamp without time zone"), custom("timestamp(3) without time zone")), value(time));

        for expression in ["CURRENT_TIMESTAMP", "now()", "('now'::text)::date", "ARRAY['a'::text, 'b'::text]", "'a'::text || 'b'::text"] {
            assert_eq!(read(expression, ColumnType::Date), sql(expression));
        }
        assert_eq!(read("(now() + '1 day'::interval)", ColumnType::DateTime), sql("now() + '1 day'::interval"));
        assert_eq!(read("'10:00:00'::time without time zone", ColumnType::Text), sql("'10:00:00'::time without time zone"));
    }

    #[test]
    fn lists_for_arrays() {
        let written = |value: serde_json::Value, ty: ColumnType, d: Dialect| {
            d.literal(&fitted(&value.into(), Some(&ColumnType::Array(Box::new(ty))), d))
        };
        let list = || json!(["a", "it's \"b\", \\", null]);
        assert_eq!(written(list(), ColumnType::Text, Dialect::Postgres), r#"'{"a","it''s \"b\", \\",NULL}'"#);
        assert_eq!(written(list(), ColumnType::Text, Dialect::Sqlite), r#"'["a","it''s \"b\", \\",null]'"#);
        assert_eq!(written(json!([[1, 2], [3, 4]]), ColumnType::Integer, Dialect::Postgres), r#"'{{"1","2"},{"3","4"}}'"#);
        assert_eq!(written(json!([[1], "x"]), ColumnType::Json, Dialect::Postgres), r#"'{"[1]","\"x\""}'"#);
        assert_eq!(written(json!([]), ColumnType::Uuid, Dialect::Postgres), "'{}'");
    }

    #[test]
    fn defaults_of_mysql() {
        let read = |sql: &str, ty: ColumnType| read(sql, ty, Dialect::MySql);
        assert_eq!(read(r"'it''s \\ new'", ColumnType::String(None)), value(r"it's \ new"));
        assert_eq!(read(r"(_utf8mb4'it\'s \\ ü\n')", ColumnType::Text), value("it's \\ ü\n"));
        assert_eq!(read(r"(_latin1'100\%')", ColumnType::Text), value(r"100\%"));
        assert_eq!(read("(_latin1'ü')", ColumnType::Text), sql("_latin1'ü'"));
        assert_eq!(read("'0'", ColumnType::Boolean), value(false));
        assert_eq!(read("'-1'", ColumnType::Integer), value(-1));
        assert_eq!(read("'1.50'", ColumnType::Decimal(Some((10, 2)))), value(1.5));
        assert_eq!(read("'0.0000000000'", ColumnType::Decimal(None)), value(0));
        assert_eq!(read("'1e30'", ColumnType::Float), value(1e30));
        assert_eq!(read("'0'", ColumnType::String(None)), value("0"));
        assert_eq!(read("(_utf8mb4'{\"a\": 1}')", ColumnType::Json), value(json!({ "a": 1 })));
        assert_eq!(read("NULL", ColumnType::Text), None);
        assert_eq!(read("CURRENT_TIMESTAMP(6)", ColumnType::DateTime), sql("CURRENT_TIMESTAMP(6)"));
        assert_eq!(read("(json_object())", ColumnType::Json), sql("json_object()"));
    }

    #[test]
    fn defaults_of_sqlite() {
        let read = |sql: &str, ty: ColumnType| read(sql, ty, Dialect::Sqlite);
        assert_eq!(read(r"'it''s \'", ColumnType::Text), value(r"it's \"));
        assert_eq!(read("\"draft\"", ColumnType::Text), value("draft"));
        assert_eq!((read("1", ColumnType::Boolean), read("FALSE", ColumnType::Boolean)), (value(true), value(false)));
        assert_eq!((read("1", ColumnType::Integer), read("- 1", ColumnType::Integer)), (value(1), sql("- 1")));
        assert_eq!((read("+7", ColumnType::Integer), read("2.0", ColumnType::Float)), (value(7), value(2)));
        assert_eq!(read("(CURRENT_TIMESTAMP)", ColumnType::DateTime), sql("CURRENT_TIMESTAMP"));
        assert_eq!(read("X'00ff'", ColumnType::Binary), sql("X'00ff'"));
        assert_eq!(read("null", ColumnType::Text), None);
    }
}
