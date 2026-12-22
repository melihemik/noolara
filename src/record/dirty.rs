//! What changed in a record since it was loaded or saved (`ActiveModel::Dirty`).

use super::db::Row;
use super::key::{Change, History};
use super::model::ModelSchema;
use super::value::Value;
use crate::error::Result;

pub(crate) const LOCK_VERSION: &str = "lock_version";

/// The row as it is in the database, if the record remembers it.
pub(crate) fn stored<M: ModelSchema>(record: &M) -> Option<&Row> {
    record.history().and_then(History::stored)
}

/// Whether saving the record is going to insert a row.
pub(crate) fn is_new<M: ModelSchema>(record: &M) -> bool {
    record.id().is_none() || record.history().is_some_and(|h| h.stored().is_none())
}

/// The key of the record's row, even if the record has been given another one.
pub(crate) fn stored_key<M: ModelSchema>(record: &M) -> Value {
    let key = stored(record).and_then(|row| row.get(M::primary_key())).cloned();
    key.unwrap_or_else(|| record.id_value())
}

/// All columns of the record, beginning with the primary key.
pub(crate) fn columns<M: ModelSchema>(record: &M) -> Vec<(&'static str, Value)> {
    std::iter::once((M::primary_key(), record.id_value())).chain(record.attributes()).collect()
}

/// A stored value as the model's field shows it: SQLite, for one, stores `true` as 1.
fn value_of<M: ModelSchema>(row: &Row, column: &str) -> Value {
    let stored = row.get(column).cloned().unwrap_or_default();
    M::cast(column, stored.clone()).unwrap_or(stored)
}

fn difference<M: ModelSchema>(attribute: &'static str, before: Option<&Row>, to: Value) -> Option<Change> {
    let from = before.map(|row| value_of::<M>(row, attribute)).unwrap_or_default();
    (from != to).then_some(Change { attribute, from, to })
}

fn unsaved<M: ModelSchema>(record: &M, attribute: &'static str, to: Value) -> Option<Change> {
    if record.history().is_none() && record.id().is_some() {
        // Nobody knows what is stored, so everything may have changed, except for the key that
        // the row is found by.
        return (attribute != M::primary_key()).then_some(Change { attribute, from: Value::Null, to });
    }
    difference::<M>(attribute, stored(record), to)
}

/// What the next save has to write.
pub(crate) fn unsaved_changes<M: ModelSchema>(record: &M) -> Vec<Change> {
    columns(record).into_iter().filter_map(|(column, value)| unsaved(record, column, value)).collect()
}

pub(crate) fn unsaved_change<M: ModelSchema>(record: &M, column: &str) -> Option<Change> {
    let column = M::column_names().iter().find(|c| **c == column)?;
    unsaved(record, column, record.attribute(column)?)
}

/// What the last save has written.
pub(crate) fn saved_changes<M: ModelSchema>(record: &M) -> Vec<Change> {
    let Some(history) = record.history() else { return Vec::new() };
    match (history.stored(), history.before()) {
        (Some(now), before) if before.is_some() || history.created() => {
            let changes = M::column_names().iter().filter_map(|c| difference::<M>(c, before, value_of::<M>(now, c)));
            changes.collect()
        }
        _ => Vec::new(),
    }
}

/// The record has been written the way it is now, apart from changes to read-only columns.
pub(crate) fn mark_saved<M: ModelSchema>(record: &mut M, created: bool) {
    let (mut names, mut values) = (Vec::new(), Vec::new());
    for (column, value) in columns(record) {
        let kept = stored(record).filter(|_| !created && M::readonly_columns().contains(&column)).and_then(|row| row.get(column));
        values.push(kept.cloned().unwrap_or(value));
        names.push(column.to_string());
    }
    if let Some(history) = record.history_mut() {
        history.save(Row::new(names.into(), values));
    }
}

/// The database holds this value now, without the record having been saved.
pub(crate) fn overwrite<M: ModelSchema>(record: &mut M, column: &str, value: Value) -> Result<()> {
    record.set_attribute(column, value.clone())?;
    if let Some(history) = record.history_mut() {
        history.overwrite(column, value);
    }
    Ok(())
}
