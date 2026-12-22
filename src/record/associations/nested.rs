//! Assigning associated records from request parameters: nested attributes and lists of ids.

use super::fields::{HasMany, HasOne, Pending};
use crate::error::{Error, Result};
use crate::record::dirty::assign_param;
use crate::record::model::Model;
use crate::record::value::{FromValue, Value};
use crate::support::inflector::singularize;
use serde_json::{Map, Value as Json};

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

fn all_blank(attributes: &Map<String, Json>) -> bool {
    attributes.iter().all(|(name, value)| name == "_destroy" || is_blank(value))
}

fn assign<T: Model>(record: &mut T, attributes: &Map<String, Json>) -> Result<()> {
    let own = attributes.iter().filter(|(name, _)| *name != "id" && *name != "_destroy");
    own.into_iter().try_for_each(|(name, value)| assign_param(record, name, value))
}

/// `post[comments_attributes][0][body]=...` (`accepts_nested_attributes_for :comments`). An
/// entry with an `id` changes that record, which has to be loaded.
pub fn assign_nested_many<T: Model + Default>(field: &mut HasMany<T>, value: &Json, options: Nested) -> Result<()> {
    let entries: Vec<&Json> = match value {
        Json::Array(items) => items.iter().collect(),
        Json::Object(map) => map.values().collect(),
        _ => return Err(Error::msg("nested attributes must be a list")),
    };
    for attributes in entries.into_iter().filter_map(Json::as_object) {
        let destroy = truthy(attributes.get("_destroy"));
        match attributes.get("id").filter(|id| !is_blank(id)).map(Value::from_json) {
            Some(id) => {
                let position = field
                    .records_mut()
                    .iter()
                    .position(|r| r.id_value().to_string() == id.to_string())
                    .ok_or_else(|| Error::RecordNotFound(format!("{} with '{}'={id}", T::model_name(), T::primary_key())))?;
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
pub fn assign_nested_one<T: Model + Default>(field: &mut HasOne<T>, value: &Json, options: Nested) -> Result<()> {
    let attributes = value.as_object().ok_or_else(|| Error::msg("nested attributes must be an object"))?;
    let destroy = truthy(attributes.get("_destroy"));
    match field.loaded_mut() {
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

/// `post.tag_ids = params[:tag_ids]`, as sent by checkboxes with a blank first entry.
pub fn assign_ids<T: Model>(field: &mut HasMany<T>, value: &Json) -> Result<()> {
    let ids = match value {
        Json::Array(items) => items.iter().collect(),
        one => vec![one],
    };
    let keys = ids.into_iter().filter(|id| !is_blank(id)).map(|id| T::Key::from_value(Value::from_json(id)));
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
        assert!(all_blank(serde_json::json!({"body": " ", "_destroy": "0"}).as_object().unwrap()));
        assert!(!all_blank(serde_json::json!({"body": 0}).as_object().unwrap()));
    }
}
