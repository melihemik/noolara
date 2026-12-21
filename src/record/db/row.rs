//! Query results.

use crate::error::{Error, Result};
use crate::record::value::{FromValue, Value};
use std::sync::Arc;

/// A result row with dynamically typed columns. Column names are shared between the rows of
/// one result, so rows are cheap.
#[derive(Debug, Clone, Default)]
pub struct Row {
    columns: Arc<[String]>,
    values: Vec<Value>,
}

impl Row {
    pub fn new(columns: Arc<[String]>, values: Vec<Value>) -> Row {
        Row { columns, values }
    }

    pub fn columns(&self) -> &[String] {
        &self.columns
    }

    pub fn values(&self) -> &[Value] {
        &self.values
    }

    pub fn into_values(self) -> Vec<Value> {
        self.values
    }

    pub fn get(&self, column: &str) -> Option<&Value> {
        self.columns.iter().position(|c| c == column).and_then(|i| self.values.get(i))
    }

    /// Read a column as `T`. A missing column reads as NULL (so `Option` fields default to `None`).
    pub fn get_as<T: FromValue>(&self, column: &str) -> Result<T> {
        let v = self.get(column).cloned().unwrap_or(Value::Null);
        T::from_value(v).map_err(|e| Error::msg(format!("column `{column}`: {e}")))
    }

    /// The first column of the row.
    pub fn first(&self) -> Option<&Value> {
        self.values.first()
    }

    /// The row as a JSON object.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::Value::Object(self.columns.iter().cloned().zip(self.values.iter().map(Value::to_json)).collect())
    }
}

/// Build a value from a whole row: implemented for every [`FromValue`] type (first column) and
/// for tuples of them (columns by position), e.g. `(i64, String)`.
pub trait FromRow: Sized {
    fn from_row(row: Row) -> Result<Self>;
}

impl<T: FromValue> FromRow for T {
    fn from_row(row: Row) -> Result<Self> {
        T::from_value(row.into_values().into_iter().next().unwrap_or(Value::Null))
    }
}

macro_rules! tuple_from_row {
    ($(($($t:ident),+)),+ $(,)?) => {$(
        impl<$($t: FromValue),+> FromRow for ($($t,)+) {
            fn from_row(row: Row) -> Result<Self> {
                let mut values = row.into_values().into_iter();
                Ok(($($t::from_value(values.next().unwrap_or(Value::Null))?,)+))
            }
        }
    )+};
}
tuple_from_row!((A, B), (A, B, C), (A, B, C, D), (A, B, C, D, E), (A, B, C, D, E, F));

/// Outcome of a write statement.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExecResult {
    pub rows_affected: u64,
    pub last_insert_id: Option<i64>,
}
