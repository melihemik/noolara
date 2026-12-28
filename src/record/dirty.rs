//! What changed in a record since it was loaded or saved (`ActiveModel::Dirty`).

use super::db::Row;
use super::key::{Change, History, Refused};
use super::model::{Model, ModelSchema};
use super::value::Value;
use crate::error::{Error, Result};
use crate::http::Param;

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
    M::cast(column, stored.clone(), false).unwrap_or(stored)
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
pub(crate) fn mark_saved<M: Model>(record: &mut M, created: bool) {
    let (mut names, mut values) = (Vec::new(), Vec::new());
    for (column, value) in columns(record) {
        let kept = stored(record).filter(|_| !created && M::readonly_columns().contains(&column)).and_then(|row| row.get(column));
        values.push(kept.cloned().unwrap_or(value));
        names.push(column.to_string());
    }
    if let Some(history) = record.history_mut() {
        history.save(Row::new(names.into(), values));
    }
    remember_param(record);
}

/// Set an attribute from a request parameter. If that isn't possible, the record remembers it for
/// the validations.
pub(crate) fn assign_param<M: ModelSchema>(record: &mut M, name: &str, param: Param<'_>) -> Result<()> {
    let error = match record.assign_attribute(name, param) {
        Ok(_) => None,
        Err(missing @ Error::RecordNotFound(_)) => return Err(missing),
        Err(error) => Some(error),
    };
    if record.history().is_none() {
        return error.map_or(Ok(()), Err);
    }
    let kept = record.attribute(name);
    let refused = error.map(|error| {
        log::debug!("{} can't take {name}: {error}", M::model_name());
        let kind = error.validation_errors().and_then(|errors| errors.iter().next()).map_or("invalid", |error| &error.kind);
        // Nobody can put a file into a form for the visitor.
        let param = if param.file().is_some() { serde_json::Value::Null } else { param.value().clone() };
        Refused { attribute: name.to_string(), kind: kind.to_string(), param, kept }
    });
    if let Some(history) = record.history_mut() {
        history.set_refused(name, refused);
    }
    Ok(())
}

/// Make the validations complain about an attribute, as long as it stays the way it is.
pub(crate) fn refuse<M: ModelSchema>(record: &mut M, attribute: &str, kind: &str) {
    let kept = record.attribute(attribute);
    let param = kept.as_ref().map(Value::to_json).unwrap_or_default();
    if let Some(history) = record.history_mut() {
        history.set_refused(attribute, Some(Refused { attribute: attribute.to_string(), kind: kind.to_string(), param, kept }));
    }
}

/// The attributes that couldn't take the last parameter for them, and what is wrong with it.
pub(crate) fn refused_params<M: ModelSchema>(record: &M) -> Vec<(String, String)> {
    let all = record.history().map(History::refused).unwrap_or_default();
    let current = all.iter().filter(|refused| record.attribute(&refused.attribute) == refused.kept);
    current.map(|refused| (refused.attribute.clone(), refused.kind.clone())).collect()
}

/// Keep how the stored record appears in URLs, for templates: a title that isn't saved yet must
/// not change the address that its form is sent to.
pub(crate) fn remember_param<M: Model>(record: &mut M) {
    let param = record.to_param();
    let is_key = param == record.id_value().to_string();
    if let Some(history) = record.history_mut() {
        history.set_param((!is_key).then_some(param), M::namespace());
    }
}

/// The database holds this value now, without the record having been saved.
pub(crate) fn overwrite<M: Model>(record: &mut M, column: &str, value: Value) -> Result<()> {
    record.set_attribute(column, value.clone())?;
    if let Some(history) = record.history_mut() {
        history.overwrite(column, value);
    }
    remember_param(record);
    Ok(())
}
