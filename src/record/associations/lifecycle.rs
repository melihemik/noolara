//! What saving and destroying a record means for the records around it.

use super::fields::{BelongsTo, HasMany, HasOne, Pending};
use super::loading::{Reference, Scope, association, load_parent, related, unknown_association};
use super::polymorphic::{AnyModel, Variant, names, touch_record};
use super::{Dependent, Link};
use crate::error::{Error, Result};
use crate::record::BoxFuture;
use crate::record::columns::{pairs, split};
use crate::record::db::{Db, Row};
use crate::record::dirty;
use crate::record::errors::{ErrorEntry, Errors};
use crate::record::exceptions::is_touched;
use crate::record::key::LookupKey;
use crate::record::model::{Model, ModelSchema};
use crate::record::persistence::{Record, Validation, validate};
use crate::record::query::{Owner, Query};
use crate::record::value::{ToValue, Value};
use crate::support::time::now;

/// What a `belongs_to` does to its parent.
#[derive(Debug, Clone, Copy)]
pub struct ParentLink {
    /// The column with the key of the parent, or a list of them.
    pub foreign_key: &'static str,
    /// The column with the name of the parent's model, if it can be of several.
    pub type_column: Option<&'static str>,
    /// The parent's counter column; empty for the conventional `comments_count`.
    pub counter: Option<&'static str>,
    /// The parent's column to set to the current time along with `updated_at`; empty for none.
    pub touch: Option<&'static str>,
    add_to_counter: for<'a> fn(&'a Db, &'a Reference, &'a str, i64) -> BoxFuture<'a, Result<()>>,
    touch_parent: for<'a> fn(&'a Db, &'a Reference, &'a str, &'a Trail<'a>) -> BoxFuture<'a, Result<()>>,
}

impl ParentLink {
    pub const fn new<P: AnyModel>(
        foreign_key: &'static str,
        type_column: Option<&'static str>,
        counter: Option<&'static str>,
        touch: Option<&'static str>,
    ) -> Self {
        ParentLink { foreign_key, type_column, counter, touch, add_to_counter: add_to_counter::<P>, touch_parent: touch_parent::<P> }
    }

    /// The columns that say who the parent is.
    pub(crate) fn columns(&self) -> impl Iterator<Item = &'static str> + use<> {
        self.type_column.into_iter().chain(split(self.foreign_key))
    }

    pub(crate) fn reference(&self, read: impl Fn(&str) -> Option<Value>) -> Reference {
        Reference::read(self.type_column, self.foreign_key, read)
    }
}

/// The record that has changed, and those before it that have led to this change. None of them has to
/// be touched because of it: two records that touch each other would never come to an end.
pub struct Trail<'a> {
    table: &'static str,
    key: Option<LookupKey>,
    before: Option<&'a Trail<'a>>,
}

impl<'a> Trail<'a> {
    pub(crate) fn new<M: ModelSchema>(record: &M, before: Option<&'a Trail<'a>>) -> Self {
        Trail { table: M::table_name(), key: LookupKey::of(&record.id_value()), before }
    }

    pub(super) fn has<M: ModelSchema>(&self, key: &Value) -> bool {
        let key = LookupKey::of(key);
        std::iter::successors(Some(self), |trail| trail.before).any(|trail| trail.table == M::table_name() && trail.key == key)
    }
}

/// Whether a parent has a column. Not all models that it can be of need one, but any of them has to
/// have a field for it.
fn has_column<P: AnyModel>(parent: &Variant<P>, column: &str) -> Result<bool> {
    let has = |variant: &Variant<P>| (variant.target.columns)().contains(&column);
    match P::MODELS {
        [_] => Ok(true),
        models if models.iter().any(has) => Ok(has(parent)),
        _ => Err(Error::msg(format!("none of these has a field for the column `{column}`: {}", names::<P>().join(", ")))),
    }
}

fn add_to_counter<'a, P: AnyModel>(db: &'a Db, parent: &'a Reference, column: &'a str, by: i64) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move {
        match parent.variant::<P>() {
            Some(variant) if has_column(variant, column)? => (variant.add_to_counter)(db, parent.key.clone(), column, by).await,
            _ => Ok(()),
        }
    })
}

fn touch_parent<'a, P: AnyModel>(db: &'a Db, parent: &'a Reference, column: &'a str, trail: &'a Trail<'a>) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move {
        let Some(variant) = parent.variant::<P>() else { return Ok(()) };
        let has_column = column.is_empty() || has_column(variant, column)?;
        (variant.touch)(db, parent.key.clone(), if has_column { column } else { "" }, trail).await
    })
}

/// Update counters and timestamps of the parents after a record changed. `before` says who they were
/// (nobody for a new record), `after` who they are now (nobody when it was destroyed).
pub(crate) async fn update_parents<M: ModelSchema>(
    db: &Db,
    before: &[Reference],
    after: &[Reference],
    touch: bool,
    trail: &Trail<'_>,
) -> Result<()> {
    for ((link, before), after) in M::parent_links().iter().zip(before).zip(after) {
        let moved = before != after;
        if let Some(counter) = link.counter.filter(|_| moved) {
            let column = counter_column(counter, M::table_name());
            for (parent, by) in [(before, -1), (after, 1)] {
                (link.add_to_counter)(db, parent, &column, by).await?;
            }
        }
        if let Some(column) = link.touch.filter(|_| touch) {
            for parent in [before, after].into_iter().skip(usize::from(!moved)) {
                (link.touch_parent)(db, parent, column, trail).await?;
            }
        }
    }
    Ok(())
}

/// Touch the record of a `has_one` whose owner has changed (`has_one :entry, touch: true`).
pub fn touch_child<'a, O: ModelSchema, T: Model>(
    owner: &'a O,
    db: &'a Db,
    name: &'static str,
    scope: Scope<T>,
    column: &'static str,
    trail: &'a Trail<'a>,
) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move {
        if !is_touched::<T>() {
            return Ok(());
        }
        match related::<O, T>(owner, name, scope).first(db).await? {
            Some(mut child) if !trail.has::<T>(&child.id_value()) => touch_record(db, &mut child, column, trail).await,
            _ => Ok(()),
        }
    })
}

/// A required parent has to exist (`belongs_to` is not optional by default), and one that will be
/// saved with the record has to be valid.
pub fn validate_parent<'a, O: ModelSchema, P: AnyModel>(
    owner: &'a mut O,
    db: &'a Db,
    errors: &'a mut Errors,
    name: &'static str,
    is_required: bool,
    field: fn(&mut O) -> &mut BelongsTo<P>,
) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move {
        let association = association::<O>(name);
        let (reference, type_column) = (Reference::of(owner, association), &association.type_column);
        let columns: Vec<&str> = type_column.as_deref().into_iter().chain(split(&association.foreign_key)).collect();
        let is_refused = dirty::refused_params(owner).iter().any(|(attribute, _)| columns.contains(&attribute.as_str()));
        let is_stored = dirty::stored(owner).is_some() && !columns.iter().any(|column| dirty::unsaved_change(owner, column).is_some());
        let slot = field(owner);
        let is_changed = slot.pending == Pending::Update;
        let (mut is_new, mut is_here) = (false, false);
        if let Some(parent) = slot.loaded_mut().map(P::record_mut) {
            (is_new, is_here) = (parent.is_new(), reference.is(parent));
            if is_new || is_changed {
                for error in parent.validate(db).await? {
                    errors.push(ErrorEntry { attribute: format!("{name}.{}", error.attribute), ..error });
                }
            }
        }
        if is_required {
            if is_refused {
                // Once is enough: either there is another parent by now, or that one doesn't exist.
                columns.iter().for_each(|column| errors.remove(column));
            }
            let exists = match reference.variant::<P>() {
                _ if is_new => true,
                _ if is_refused => false,
                _ if is_here => true,
                None => false,
                // It existed when the record was saved with this key.
                Some(_) if is_stored => true,
                Some(variant) => (variant.exists)(db, reference.key.clone()).await?,
            };
            if !exists {
                errors.add_kind(name, "required");
            }
        } else if let Some(column) = type_column.as_ref().filter(|_| !is_refused && reference.stranger::<P>().is_some()) {
            errors.add_kind(column, "inclusion");
        }
        Ok(())
    })
}

/// Save a parent that was assigned but isn't saved yet, and refer to it.
pub fn save_parent<'a, O: ModelSchema, P: AnyModel>(
    owner: &'a mut O,
    db: &'a Db,
    name: &'static str,
    field: fn(&mut O) -> &mut BelongsTo<P>,
) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move {
        let slot = field(owner);
        let pending = std::mem::take(&mut slot.pending);
        let Some(parent) = slot.loaded_mut().filter(|_| pending != Pending::None).map(P::record_mut) else { return Ok(()) };
        if parent.is_new() || pending == Pending::Update {
            parent.save(db).await?;
        }
        let (model, key) = (parent.model(), parent.key());
        refer(owner, name, model, key)
    })
}

/// Make the columns of a record say who its parent is.
fn refer<O: ModelSchema>(owner: &mut O, name: &str, model: &str, key: Value) -> Result<()> {
    let association = association::<O>(name);
    if let Some(column) = &association.type_column {
        owner.set_attribute(column, model.into())?;
    }
    owner.set_attribute(&association.foreign_key, key).map(|_| ())
}

/// Let the foreign key follow a saved parent that was assigned, so that validations see it. Of one
/// that isn't saved yet they see the type.
pub fn follow_parent<O: ModelSchema, P: AnyModel>(owner: &mut O, name: &'static str, field: fn(&mut O) -> &mut BelongsTo<P>) {
    let slot = field(owner);
    let is_pending = slot.has_changes();
    let Some(parent) = slot.loaded_mut().filter(|_| is_pending).map(P::record_mut) else { return };
    let (model, key) = (parent.model(), parent.key());
    let result = match &association::<O>(name).type_column {
        Some(column) if key.is_null() => owner.set_attribute(column, model.into()).map(|_| ()),
        None if key.is_null() => Ok(()),
        _ => refer(owner, name, model, key),
    };
    if let Err(e) = result {
        log::warn!("{} can't refer to its `{name}`: {e}", O::model_name());
    }
}

/// Let the parent go with the record (`belongs_to :entryable, dependent: :destroy`).
pub fn destroy_parent<'a, O: ModelSchema, P: AnyModel>(
    owner: &'a O,
    db: &'a Db,
    name: &'static str,
    dependent: Dependent,
    field: &'a BelongsTo<P>,
) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move {
        let Some(parent) = load_parent(owner, db, name, field).await? else { return Ok(()) };
        let parent = parent.record();
        // It may be the other way round: the record goes because its parent does.
        if parent.is_new() || parent.is_leaving() {
            return Ok(());
        }
        match dependent {
            Dependent::Destroy => parent.destroy(db).await,
            _ => parent.delete(db).await,
        }
    })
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
    let target = association.target().map_err(Error::msg)?;
    let links = (target.parent_links)();
    let link = links.iter().find(|link| link.foreign_key == association.foreign_key && association.through.is_none());
    let Some(counter) = link.and_then(|link| link.counter) else {
        return Err(Error::msg(format!("`{name}` has no counter cache")));
    };
    let mut rows = Query::of(target).where_eq(&association.foreign_key, id);
    if let Some(column) = &association.type_column {
        rows = rows.where_eq(column, association.owner);
    }
    Ok((counter_column(counter, (target.table)()), rows.count(db).await?))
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
    let of_owner = link.target.map_or_else(|| Query::table(&link.table), Query::of).where_eq(&link.owner_column, &link.owner_key);
    link.values.iter().fold(of_owner, |rows, (column, value)| rows.where_eq(column, value))
}

/// Connect a record to the owner of a `through` collection, unless it is already.
pub(crate) async fn link(db: &Db, link: &Link, key: &Value) -> Result<()> {
    if link_rows(link).where_eq(&link.target_column, key).exists(db).await? {
        return Ok(());
    }
    let mut row = pairs(&link.owner_column, link.owner_key.clone())?;
    for (column, value) in pairs(&link.target_column, key.clone())? {
        // Both keys may begin with the same column.
        match row.iter().find(|(known, _)| *known == column) {
            Some((_, known)) if LookupKey::of(known) == LookupKey::of(&value) => {}
            Some((_, known)) => return Err(Error::msg(format!("`{column}` of `{}` can't be both {known} and {value}", link.table))),
            None => row.push((column, value)),
        }
    }
    row.extend(link.values.iter().map(|(c, v)| (c.as_str(), v.clone())));
    if let Some(target) = &link.target {
        for (column, value) in &mut row {
            *value = (target.cast)(column, std::mem::take(value))?;
        }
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
    let connected = link_rows(owner).reselect(&owner.target_column).rows(db).await?;
    let key = |row: Row| match <[Value; 1]>::try_from(row.into_values()) {
        Ok([key]) => key,
        Err(parts) => Value::Tuple(parts),
    };
    let current: Vec<Value> = connected.into_iter().map(key).collect();
    let wanted: Vec<_> = keys.iter().map(LookupKey::of).collect();
    for key in current.iter().filter(|k| !wanted.contains(&LookupKey::of(k))) {
        unlink(db, owner, key).await?;
    }
    for key in keys.iter().filter(|k| !k.is_null()) {
        link(db, owner, key).await?;
    }
    Ok(())
}
