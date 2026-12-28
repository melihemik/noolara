//! Several columns in the place of one, written as a list: `"store_id, sku"`. Their value is a
//! tuple.

use super::model::ModelSchema;
use super::query::is_column;
use super::value::Value;
use crate::error::{Error, Result};

/// The columns of a list. What isn't a list of columns, such as `COALESCE(a, b)`, stays whole.
pub(crate) fn split(columns: &str) -> Vec<&str> {
    if columns.contains(',') {
        let parts: Vec<&str> = columns.split(',').map(str::trim).collect();
        if parts.iter().all(|part| is_column(part)) {
            return parts;
        }
    }
    vec![columns]
}

pub(crate) fn is_list(columns: &str) -> bool {
    columns.contains(',') && split(columns).len() > 1
}

/// The list with something else for every column.
pub(crate) fn map(columns: &str, change: impl Fn(&str) -> String) -> String {
    split(columns).into_iter().map(change).collect::<Vec<_>>().join(", ")
}

/// The list the way that everything here writes it.
pub(crate) fn tidy(columns: &str) -> String {
    map(columns, str::to_string)
}

/// `"store_id, sku"` becomes `"products.store_id, products.sku"`.
pub(crate) fn qualified(table: &str, columns: &str) -> String {
    map(columns, |column| format!("{table}.{column}"))
}

/// What is in the columns; `None` if one of them isn't there, and NULL if there is one with NULL.
pub(crate) fn read(columns: &str, read: impl Fn(&str) -> Option<Value>) -> Option<Value> {
    if !is_list(columns) {
        return read(columns);
    }
    let parts = Value::Tuple(split(columns).into_iter().map(read).collect::<Option<_>>()?);
    Some(if parts.is_incomplete() { Value::Null } else { parts })
}

/// The columns with what belongs into them. NULL is for all of them.
pub(crate) fn pairs(columns: &str, value: Value) -> Result<Vec<(&str, Value)>> {
    let names = split(columns);
    let values = match (names.len(), value) {
        (1, value) => vec![value],
        (count, Value::Null) => vec![Value::Null; count],
        (_, value) => value.into_parts(),
    };
    if names.len() != values.len() {
        return Err(Error::msg(format!("`{columns}` are {} columns, but there are {} values", names.len(), values.len())));
    }
    Ok(names.into_iter().zip(values).collect())
}

/// `attribute` of a model for a list of columns.
pub fn attribute<M: ModelSchema>(record: &M, columns: &str) -> Option<Value> {
    if is_list(columns) { read(columns, |column| record.attribute(column)) } else { None }
}

/// `set_attribute` of a model for a list of columns.
pub fn set_attribute<M: ModelSchema>(record: &mut M, columns: &str, value: Value) -> Result<bool> {
    let mut is_known = is_list(columns);
    if is_known {
        for (column, value) in pairs(columns, value)? {
            is_known &= record.set_attribute(column, value)?;
        }
    }
    Ok(is_known)
}

/// `cast` of a model for a list of columns.
pub fn cast<M: ModelSchema>(columns: &str, value: Value, is_param: bool) -> Result<Value> {
    if !is_list(columns) || value.is_null() {
        return Ok(value);
    }
    let parts = pairs(columns, value)?.into_iter().map(|(column, value)| M::cast(column, value, is_param));
    Ok(Value::Tuple(parts.collect::<Result<_>>()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_of_columns() {
        assert_eq!(split("store_id,sku"), ["store_id", "sku"]);
        assert_eq!(split("p.store_id , LOWER(p.sku)"), ["p.store_id", "LOWER(p.sku)"]);
        for one in ["id", "posts.id", "COALESCE(a, b)", "a, b || c", "a,", ""] {
            assert_eq!(split(one), [one]);
            assert!(!is_list(one));
        }
        assert!(is_list("a, b"));
        assert_eq!(tidy("store_id,sku"), "store_id, sku");
        assert_eq!(qualified("products", "store_id,sku"), "products.store_id, products.sku");
        assert_eq!(qualified("posts", "id"), "posts.id");
    }

    #[test]
    fn values_of_lists() {
        let value = |column: &str| match column {
            "a" => Some(Value::Int(1)),
            "b" => Some("x".into()),
            "nothing" => Some(Value::Null),
            _ => None,
        };
        assert_eq!(read("a", value), Some(Value::Int(1)));
        assert_eq!(read("a, b", value), Some(Value::Tuple(vec![Value::Int(1), "x".into()])));
        assert_eq!((read("a, nothing", value), read("a, c", value)), (Some(Value::Null), None));

        assert_eq!(pairs("a", "1_x".into()).unwrap(), [("a", "1_x".into())]);
        assert_eq!(pairs("a, b", "1_x".into()).unwrap(), [("a", "1".into()), ("b", "x".into())]);
        assert_eq!(pairs("a, b", Value::Null).unwrap(), [("a", Value::Null), ("b", Value::Null)]);
        assert_eq!(pairs("a, b", 1.into()).unwrap_err().to_string(), "`a, b` are 2 columns, but there are 1 values");
    }
}
