//! What saving and destroying a record means for the records around it.

use super::fields::{BelongsTo, HasMany, HasOne, Pending};
use super::loading::{Scope, association, related, unknown_association};
use super::{Dependent, Link};
use crate::error::{Error, Result};
use crate::record::BoxFuture;
use crate::record::db::Db;
use crate::record::dirty;
use crate::record::errors::{ErrorEntry, Errors};
use crate::record::key::LookupKey;
use crate::record::model::{Model, ModelSchema};
use crate::record::persistence::{Record, Validation, validate};
use crate::record::query::{Owner, Query};
use crate::record::value::{ToValue, Value};
use crate::support::time::now;

/// What a `belongs_to` does to its parent.
#[derive(Debug, Clone, Copy)]
pub struct ParentLink {
    pub foreign_key: &'static str,
    /// The parent's counter column; empty for the conventional `comments_count`.
    pub counter: Option<&'static str>,
    /// The parent's column to set to the current time along with `updated_at`; empty for none.
    pub touch: Option<&'static str>,
    pub add_to_counter: for<'a> fn(&'a Db, Value, &'a str, i64) -> BoxFuture<'a, Result<()>>,
    pub touch_parent: for<'a> fn(&'a Db, Value, &'a str) -> BoxFuture<'a, Result<()>>,
}

impl ParentLink {
    pub const fn new<P: Model>(foreign_key: &'static str, counter: Option<&'static str>, touch: Option<&'static str>) -> Self {
        ParentLink { foreign_key, counter, touch, add_to_counter: add_to_counter::<P>, touch_parent: touch_parent::<P> }
    }
}

fn add_to_counter<'a, P: Model>(db: &'a Db, key: Value, column: &'a str, by: i64) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move { P::unscoped().where_eq(P::primary_key(), key).update_counters(db, &[(column, by)]).await.map(|_| ()) })
}

fn touch_parent<'a, P: Model>(db: &'a Db, key: Value, column: &'a str) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move {
        // Loaded, because touching it goes on to its own parents.
        if let Some(mut parent) = P::unscoped().where_eq(P::primary_key(), key).first(db).await? {
            let columns = [column];
            parent.touch_columns(db, if column.is_empty() { &[] } else { &columns }).await?;
        }
        Ok(())
    })
}

/// Update counters and timestamps of the parents after a record changed. `before` holds the
/// foreign keys as they were (NULL for a new record), `after` as they are now (NULL when it was
/// destroyed).
pub(crate) async fn update_parents<M: ModelSchema>(db: &Db, before: &[Value], after: &[Value], touch: bool) -> Result<()> {
    for ((link, before), after) in M::parent_links().iter().zip(before).zip(after) {
        let moved = LookupKey::of(before) != LookupKey::of(after);
        if let Some(counter) = link.counter.filter(|_| moved) {
            let column = counter_column(counter, M::table_name());
            for (key, by) in [(before, -1), (after, 1)] {
                if !key.is_null() {
                    (link.add_to_counter)(db, key.clone(), &column, by).await?;
                }
            }
        }
        if let Some(column) = link.touch.filter(|_| touch) {
            for key in [before, after].into_iter().skip(usize::from(!moved)) {
                if !key.is_null() {
                    (link.touch_parent)(db, key.clone(), column).await?;
                }
            }
        }
    }
    Ok(())
}

/// A required parent has to exist (`belongs_to` is not optional by default).
pub fn validate_parent<'a, O: ModelSchema, P: Model>(
    owner: &'a O,
    db: &'a Db,
    errors: &'a mut Errors,
    name: &'static str,
    field: &'a BelongsTo<P>,
) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move {
        let foreign_key = &association::<O>(name).foreign_key;
        let key = owner.attribute(foreign_key).unwrap_or_default();
        let is_refused = dirty::refused_params(owner).iter().any(|(attribute, _)| attribute == foreign_key);
        if is_refused {
            // Once is enough: either there is another parent by now, or that one doesn't exist.
            errors.remove(foreign_key);
        }
        let exists = match field.loaded() {
            Some(Some(parent)) if parent.is_new_record() => true,
            _ if is_refused => false,
            Some(Some(parent)) if LookupKey::of(&parent.id_value()) == LookupKey::of(&key) => true,
            _ if key.is_null() => false,
            // It existed when the record was saved with this key.
            _ if dirty::stored(owner).is_some() && dirty::unsaved_change(owner, foreign_key).is_none() => true,
            _ => P::unscoped().where_eq(P::primary_key(), key).exists(db).await?,
        };
        if !exists {
            errors.add_kind(name, "required");
        }
        Ok(())
    })
}

/// Save a parent that was assigned but isn't saved yet, and refer to it.
pub fn save_parent<'a, O: ModelSchema, P: Model>(
    owner: &'a mut O,
    db: &'a Db,
    name: &'static str,
    field: fn(&mut O) -> &mut BelongsTo<P>,
) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move {
        let slot = field(owner);
        let Some(parent) = slot.loaded_mut_if(Pending::Save) else { return Ok(()) };
        if parent.is_new_record() {
            parent.save(db).await?;
        }
        let key = parent.id_value();
        slot.pending = Pending::None;
        owner.set_attribute(&association::<O>(name).foreign_key, key).map(|_| ())
    })
}

/// Let the foreign key follow a saved parent that was assigned, so that validations see it.
pub fn follow_parent<O: ModelSchema, P: Model>(owner: &mut O, name: &'static str, field: fn(&mut O) -> &mut BelongsTo<P>) {
    if let Some(parent) = field(owner).loaded_mut_if(Pending::Save)
        && let key = parent.id_value()
        && !key.is_null()
        && let Err(e) = owner.set_attribute(&association::<O>(name).foreign_key, key)
    {
        log::warn!("{} can't refer to its `{name}`: {e}", O::model_name());
    }
}

/// Validate records that will be saved together with their owner.
pub fn validate_children<'a, O: ModelSchema, T: Model>(
    db: &'a Db,
    errors: &'a mut Errors,
    name: &'static str,
    field: &'a mut HasMany<T>,
) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move {
        for position in field.changes().map(|c| c.save.clone()).unwrap_or_default() {
            if let Some(child) = field.records_mut().get_mut(position) {
                validate_child_record::<O, T>(db, errors, name, Some(position), child).await?;
            }
        }
        Ok(())
    })
}

pub fn validate_child<'a, O: ModelSchema, T: Model>(
    db: &'a Db,
    errors: &'a mut Errors,
    name: &'static str,
    field: &'a mut HasOne<T>,
) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move {
        match field.loaded_mut_if(Pending::Save) {
            Some(child) => validate_child_record::<O, T>(db, errors, name, None, child).await,
            None => Ok(()),
        }
    })
}

/// Reports what is wrong as `comments.body can't be blank`.
async fn validate_child_record<O: ModelSchema, T: Model>(
    db: &Db,
    errors: &mut Errors,
    name: &str,
    position: Option<usize>,
    child: &mut T,
) -> Result<()> {
    // The foreign key is only known once the owner is saved.
    let validation = Validation { skip_parent: Some(&association::<O>(name).foreign_key), ..Default::default() };
    for error in validate(child, db, validation).await? {
        errors.push(ErrorEntry { attribute: format!("{name}.{}", error.attribute), position, ..error });
    }
    Ok(())
}

/// Save the records added to a collection, destroy the removed ones, or replace them all.
pub fn save_children<'a, O: ModelSchema, T: Model>(
    owner: &'a mut O,
    db: &'a Db,
    name: &'static str,
    scope: Scope<T>,
    field: fn(&mut O) -> &mut HasMany<T>,
) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move {
        if field(owner).changes().is_none() {
            return Ok(());
        }
        let collection = related::<O, T>(owner, name, scope);
        let slot = field(owner);
        let changes = slot.take_changes();
        if let Some(ids) = &changes.ids {
            collection.replace_ids(db, ids).await?;
        }
        for position in changes.save {
            if let Some(child) = slot.records_mut().get_mut(position) {
                collection.add(db, child).await?;
            }
        }
        if !changes.destroy.is_empty() {
            for child in collection.where_in(T::primary_key(), &changes.destroy).all(db).await? {
                child.destroy(db).await?;
            }
            let gone: Vec<_> = changes.destroy.iter().map(LookupKey::of).collect();
            slot.records_mut().retain(|r| !gone.contains(&LookupKey::of(&r.id_value())));
        }
        Ok(())
    })
}

/// Save the record of a `has_one`; it takes the place of the one before.
pub fn save_child<'a, O: ModelSchema, T: Model>(
    owner: &'a mut O,
    db: &'a Db,
    name: &'static str,
    scope: Scope<T>,
    dependent: Option<Dependent>,
    field: fn(&mut O) -> &mut HasOne<T>,
) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move {
        let relation = related::<O, T>(owner, name, scope);
        let slot = field(owner);
        if let Some(child) = slot.loaded_mut_if(Pending::Destroy) {
            child.destroy(db).await?;
            *slot = HasOne::from_loaded(None);
        }
        if let Some(child) = slot.loaded_mut_if(Pending::Save) {
            let before = relation.clone().where_not(T::primary_key(), child.id_value());
            let before = if child.is_new_record() { relation.clone() } else { before };
            if before.exists(db).await? {
                release(db, before, dependent.unwrap_or(Dependent::Nullify)).await?;
            }
            relation.add(db, child).await?;
            slot.pending = Pending::None;
        }
        Ok(())
    })
}

/// Part from records whose owner goes away.
async fn release<T: Model>(db: &Db, relation: Query<T>, dependent: Dependent) -> Result<()> {
    match dependent {
        Dependent::Destroy => relation.destroy_all(db).await.map(|_| ()),
        Dependent::DeleteAll => relation.delete_all(db).await.map(|_| ()),
        Dependent::Nullify | Dependent::Restrict => relation.clear(db).await,
    }
}

/// The counter cache column of a `has_many`, and how many records there are.
pub(crate) async fn count_associated<M: ModelSchema>(db: &Db, id: &Value, name: &str) -> Result<(String, i64)> {
    let association = M::associations().iter().find(|a| a.name == name).ok_or_else(|| unknown_association::<M>(name))?;
    let links = (association.target.parent_links)();
    let link = links.iter().find(|link| link.foreign_key == association.foreign_key && association.through.is_none());
    let Some(counter) = link.and_then(|link| link.counter) else {
        return Err(Error::msg(format!("`{name}` has no counter cache")));
    };
    let table = (association.target.table)();
    let mut rows: Query<()> = Query::table(table).where_eq(&association.foreign_key, id);
    if let Some((column, model)) = &association.polymorphic {
        rows = rows.where_eq(column, *model);
    }
    Ok((counter_column(counter, table), rows.count(db).await?))
}

fn counter_column(name: &str, table: &str) -> String {
    if name.is_empty() { format!("{table}_count") } else { name.to_string() }
}

/// Deal with the associated records of an owner that is being destroyed.
pub fn destroy_related<'a, O: ModelSchema, T: Model>(
    owner: &'a O,
    db: &'a Db,
    name: &'static str,
    dependent: Dependent,
) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move {
        let relation = related::<O, T>(owner, name, None);
        if dependent == Dependent::Restrict {
            if relation.exists(db).await? {
                let record = crate::support::humanize(name).to_lowercase();
                let message = crate::i18n::error_message("restrict_dependent_destroy", &[("record", &record)]);
                return Err(Error::RecordNotDestroyed(message));
            }
            return Ok(());
        }
        match &relation.relation.owner {
            // Only the connection goes; the records themselves may belong to others too.
            Some(Owner::Link(link)) => link_rows(link).delete_all(db).await.map(|_| ()),
            // Their callbacks can still ask for the owner, who isn't in the database after this.
            _ if dependent == Dependent::Destroy => {
                let mut parent = owner.clone();
                parent.reset_associations();
                let foreign_key = &association::<O>(name).foreign_key;
                relation.destroy_each(db, |record| record.remember_parent(foreign_key, &parent)).await.map(|_| ())
            }
            _ => release(db, relation, dependent).await,
        }
    })
}

/// The rows of a join table that belong to the owner.
fn link_rows(link: &Link) -> Query<()> {
    let of_owner = Query::table(&link.table).where_eq(&link.owner_column, &link.owner_key);
    link.values.iter().fold(of_owner, |rows, (column, value)| rows.where_eq(column, value))
}

/// Connect a record to the owner of a `through` collection, unless it is already.
pub(crate) async fn link(db: &Db, link: &Link, key: &Value) -> Result<()> {
    if link_rows(link).where_eq(&link.target_column, key).exists(db).await? {
        return Ok(());
    }
    let mut row: Vec<(&str, Value)> = vec![(&link.owner_column, link.owner_key.clone()), (&link.target_column, key.clone())];
    row.extend(link.values.iter().map(|(c, v)| (c.as_str(), v.clone())));
    if let Some(target) = &link.target {
        if let Some(key) = (target.new_key)() {
            row.push(((target.primary_key)(), key));
        }
        let now = now().to_value();
        row.extend(["created_at", "updated_at"].iter().filter(|c| (target.columns)().contains(c)).map(|c| (*c, now.clone())));
    }
    Query::<()>::table(&link.table).insert(db, &row).await
}

pub(crate) async fn unlink(db: &Db, link: &Link, key: &Value) -> Result<()> {
    link_rows(link).where_eq(&link.target_column, key).delete_all(db).await.map(|_| ())
}

/// Make exactly these keys connected to the owner.
pub(crate) async fn relink(db: &Db, owner: &Link, keys: &[Value]) -> Result<()> {
    let current: Vec<Value> = link_rows(owner).pluck(db, &owner.target_column).await?;
    let wanted: Vec<_> = keys.iter().map(LookupKey::of).collect();
    for key in current.iter().filter(|k| !wanted.contains(&LookupKey::of(k))) {
        unlink(db, owner, key).await?;
    }
    for key in keys.iter().filter(|k| !k.is_null()) {
        link(db, owner, key).await?;
    }
    Ok(())
}
