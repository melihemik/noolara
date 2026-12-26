//! Assigning associated records from request parameters: nested attributes and lists of ids.

use super::fields::{BelongsTo, HasMany, HasOne, Pending};
use super::loading::{Reference, association};
use super::polymorphic::{AnyRecord, Build};
use crate::error::{Error, Result};
use crate::http::Param;
use crate::record::dirty::{assign_param, refuse};
use crate::record::key::LookupKey;
use crate::record::model::{Model, ModelSchema};
use crate::record::value::{FromValue, Value};
use crate::support::inflector::singularize;
use serde_json::Value as Json;

/// Options of `accepts_nested_attributes_for`.
#[derive(Debug, Clone, Copy, Default)]
pub struct Nested {
    /// `_destroy: "1"` removes a record.
    pub allow_destroy: bool,
    /// Ignore new entries without any value.
    pub reject_blank: bool,
}

/// Whether `param` is the name for the ids of an association: `tag_ids` for `tags`.
pub fn is_ids_param(param: &str, association: &str) -> bool {
    param.strip_suffix("_ids").is_some_and(|name| name == singularize(association))
}

fn truthy(value: Option<&Json>) -> bool {
    match value {
        Some(Json::Bool(b)) => *b,
        Some(Json::Number(n)) => n.as_i64() != Some(0),
        Some(Json::String(s)) => matches!(s.as_str(), "1" | "true" | "on" | "yes"),
        _ => false,
    }
}

fn is_blank(value: &Json) -> bool {
    match value {
        Json::Null => true,
        Json::String(s) => s.trim().is_empty(),
        Json::Array(items) => items.iter().all(is_blank),
        _ => false,
    }
}

fn all_blank(attributes: Param<'_>) -> bool {
    attributes.entries().all(|(name, value)| name == "_destroy" || is_blank(&value))
}

/// The key of the record that they are for, if it's one that is there already.
fn key_of(attributes: Param<'_>) -> Option<Value> {
    attributes.get("id").filter(|id| !is_blank(id)).map(Value::from_json)
}

/// Whether the record is another one than the attributes are for.
fn is_other(record: Option<&dyn AnyRecord>, key: Option<&Value>) -> bool {
    key.is_some_and(|key| record.is_none_or(|record| LookupKey::of(&record.key()) != LookupKey::of(key)))
}

fn not_loaded(model: &str, key: &Value) -> Error {
    Error::RecordNotFound(format!("{model} with the key {key} (nested attributes are only for records that are loaded)"))
}

/// The same as [`Record::assign`](crate::record::Record::assign) for nested attributes.
pub(super) fn assign<T: Model>(record: &mut T, attributes: Param<'_>) -> Result<()> {
    let all = attributes.entries().filter(|(name, _)| *name != "id" && *name != "_destroy");
    let (nested, own): (Vec<_>, Vec<_>) = all.partition(|(name, _)| name.ends_with("_attributes"));
    own.into_iter().chain(nested).try_for_each(|(name, value)| assign_param(record, name, value))
}

/// `post[comments_attributes][0][body]=...` (`accepts_nested_attributes_for :comments`). An
/// entry with an `id` changes that record, which has to be loaded.
pub fn assign_nested_many<T: Model + Default>(field: &mut HasMany<T>, value: Param<'_>, options: Nested) -> Result<()> {
    let entries: Vec<Param<'_>> = match value.value() {
        Json::Array(_) => value.items().collect(),
        Json::Object(_) => value.entries().map(|(_, entry)| entry).collect(),
        _ => return Err(Error::msg("nested attributes must be a list")),
    };
    for attributes in entries.into_iter().filter(|entry| entry.is_object()) {
        let destroy = truthy(attributes.get("_destroy"));
        match key_of(attributes) {
            Some(key) => {
                let position = field.records_mut().iter().position(|record| !is_other(Some(record), Some(&key)));
                let position = position.ok_or_else(|| not_loaded(T::model_name(), &key))?;
                if destroy && options.allow_destroy {
                    let key = field.records_mut()[position].id_value();
                    field.changes_mut().destroy.push(key);
                } else {
                    assign(&mut field.records_mut()[position], attributes)?;
                    let changes = field.changes_mut();
                    if !changes.save.contains(&position) {
                        changes.save.push(position);
                    }
                }
            }
            None if destroy || (options.reject_blank && all_blank(attributes)) => {}
            None => {
                let mut record = T::default();
                assign(&mut record, attributes)?;
                field.push(record);
            }
        }
    }
    Ok(())
}

/// `user[profile_attributes][bio]=...` (`accepts_nested_attributes_for :profile`).
pub fn assign_nested_one<T: Model + Default>(field: &mut HasOne<T>, attributes: Param<'_>, options: Nested) -> Result<()> {
    if !attributes.is_object() {
        return Err(Error::msg("nested attributes must be an object"));
    }
    let (key, destroy) = (key_of(attributes), truthy(attributes.get("_destroy")));
    match field.loaded_mut() {
        record if is_other(record.as_deref().map(|record| record as &dyn AnyRecord), key.as_ref()) => {
            return Err(not_loaded(T::model_name(), &key.unwrap_or_default()));
        }
        Some(_) if destroy && options.allow_destroy => field.pending = Pending::Destroy,
        Some(record) => {
            assign(record, attributes)?;
            field.pending = Pending::Save;
        }
        None if destroy || (options.reject_blank && all_blank(attributes)) => {}
        None => {
            let mut record = T::default();
            assign(&mut record, attributes)?;
            *field = record.into();
        }
    }
    Ok(())
}

/// `entry[entryable_attributes][subject]=...` (`accepts_nested_attributes_for :entryable`). They are
/// for the parent there is, which has to be loaded, or else for a new one. If it can be of several
/// models, the type column says which one it is.
pub fn assign_nested_parent<O: ModelSchema, P: Build<()>>(
    owner: &mut O,
    name: &'static str,
    attributes: Param<'_>,
    options: Nested,
    field: fn(&mut O) -> &mut BelongsTo<P>,
) -> Result<()> {
    if !attributes.is_object() {
        return Err(Error::msg("nested attributes must be an object"));
    }
    let association = association::<O>(name);
    let (reference, key) = (Reference::of(owner, association), key_of(attributes));
    let slot = field(owner);
    let is_loaded = slot.is_loaded();
    if let Some(parent) = slot.loaded_mut().map(P::record_mut) {
        // The type column doesn't know about a new parent before the record is validated.
        let is_meant = reference.model.as_ref().is_none_or(|model| model.is_empty() || model == parent.model());
        if (reference.is(parent) || parent.is_new() && is_meant) && !is_other(Some(parent), key.as_ref()) {
            parent.assign(attributes)?;
            slot.pending = Pending::Update;
            return Ok(());
        }
    }
    let is_not_loaded = !is_loaded && !reference.is_unset();
    if let Some(key) = key.or_else(|| is_not_loaded.then_some(reference.key)) {
        return Err(not_loaded(name, &key));
    }
    if options.reject_blank && all_blank(attributes) {
        return Ok(());
    }
    match (P::build(reference.model.as_deref()), &association.type_column) {
        (Some(mut parent), _) => {
            parent.record_mut().assign(attributes)?;
            *field(owner) = parent.into();
        }
        (None, Some(column)) => {
            let is_blank = reference.model.is_none_or(|model| model.is_empty());
            refuse(owner, column, if is_blank { "blank" } else { "inclusion" });
        }
        (None, None) => {}
    }
    Ok(())
}

/// `post.tag_ids = params[:tag_ids]`, as sent by checkboxes with a blank first entry.
pub fn assign_ids<T: Model>(field: &mut HasMany<T>, value: Param<'_>) -> Result<()> {
    let keys = value.items().filter(|id| !is_blank(id)).map(|id| T::Key::from_value(Value::from_json(&id)));
    field.set_ids(keys.collect::<Result<Vec<T::Key>>>()?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_blanks() {
        assert!(is_ids_param("category_ids", "categories"));
        assert!(!is_ids_param("tags_ids", "tags"));
        assert!(is_blank(&serde_json::json!(["", null])));
        assert!(all_blank(Param::new(&serde_json::json!({"body": " ", "_destroy": "0"}))));
        assert!(!all_blank(Param::new(&serde_json::json!({"body": 0}))));
    }
}
