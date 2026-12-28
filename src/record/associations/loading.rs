//! Finding associated records: as a query from one owner, or for many owners at once.

use super::fields::{BelongsTo, HasOne};
use super::polymorphic::{AnyModel, AnyRecord, Variant, names, variant};
use super::{Association, AssociationKind, Link, Target, Through};
use crate::error::{Error, Result};
use crate::record::BoxFuture;
use crate::record::columns::{is_list, pairs, qualified, read, split};
use crate::record::db::Db;
use crate::record::key::LookupKey;
use crate::record::model::{Model, ModelSchema};
use crate::record::persistence::Record;
use crate::record::query::{Condition, Join, JoinValue, KeyColumn, Owner, Query, paired};
use crate::record::value::Value;
use std::collections::HashMap;
use std::hash::Hash;

/// An association's own conditions and order (`has_many :comments, -> { order(:id) }`).
pub type Scope<T> = Option<fn(Query<T>) -> Query<T>>;

/// The association a generated method belongs to.
pub(super) fn association<O: ModelSchema>(name: &str) -> &'static Association {
    O::associations().iter().find(|a| a.name == name).expect("generated methods name existing associations")
}

/// How to get from an owner to its associated records.
struct Path {
    joins: Vec<Join>,
    /// The column of the first table that equals the owner's key, or those of a key of several.
    owner_column: String,
    /// Give a key the type of this column.
    cast: fn(&str, Value) -> Result<Value>,
    /// The owner's attribute to compare it with; its primary key when `None`.
    owner_attribute: Option<String>,
    /// The model that another attribute of the owner has to name, or else there is nothing.
    owner_type: Option<(String, &'static str)>,
    conditions: Vec<(String, Value)>,
    /// How to add records, where that is possible.
    owner: Option<Owner>,
}

fn inner_join(table: &str, on: Vec<(String, JoinValue)>) -> Vec<Join> {
    vec![Join::Table { left: false, table: table.to_string(), alias: None, on }]
}

impl Path {
    fn of<O: ModelSchema>(association: &Association) -> Result<Path, String> {
        let (owner, target) = (Target::of::<O>(), association.target()?);
        let (target_table, primary_key) = ((target.table)(), (target.primary_key)());
        // The columns of a table in between that refer to another one.
        let same = |table: &str, model: Option<Target>, key: &str, others: &str| -> Result<Vec<_>, String> {
            let same = |(own, other)| match model {
                Some(model) => KeyColumn::new(table, own, model).equals(KeyColumn::new(target_table, other, target)),
                None => (qualified(table, own), JoinValue::Column(qualified(target_table, other))),
            };
            Ok(paired(key, others)?.into_iter().map(same).collect())
        };
        match &association.through {
            None => Self::direct(association, owner, target),
            Some(Through::Table { table, target_key: key }) if paired(&association.foreign_key, (owner.primary_key)()).is_ok() => {
                Ok(Path {
                    joins: inner_join(table, same(table, None, key, primary_key)?),
                    owner_column: qualified(table, &association.foreign_key),
                    cast: |_, key| Ok(key),
                    owner_attribute: None,
                    owner_type: None,
                    conditions: Vec::new(),
                    owner: Some(Owner::Link(Box::new(Link {
                        table: table.clone(),
                        owner_column: association.foreign_key.clone(),
                        owner_key: Value::Null,
                        target_column: key.clone(),
                        values: Vec::new(),
                        target: None,
                    }))),
                })
            }
            Some(Through::Table { table, .. }) => Err(association.key_mismatch(table, owner)),
            Some(Through::Association { .. }) => {
                let (via, source) = association.through_parts(O::associations())?;
                let middle = via.target()?;
                let hop = (middle.table)();
                let mut path = Path { owner: None, ..Self::direct(via, owner, middle)? };
                if source.kind == AssociationKind::BelongsTo {
                    let source_type = source.type_column.as_ref().map(|column| (column.clone(), Value::from((target.model)())));
                    let on_type = source_type.iter().map(|(column, model)| (qualified(hop, column), JoinValue::Value(model.clone())));
                    let on_key = same(hop, Some(middle), &source.foreign_key, primary_key)?;
                    path.joins = inner_join(hop, on_key.into_iter().chain(on_type).collect());
                    if via.kind != AssociationKind::BelongsTo {
                        let via_type = via.type_column.as_ref().map(|column| (column.clone(), Value::from(via.owner)));
                        path.owner = Some(Owner::Link(Box::new(Link {
                            table: hop.to_string(),
                            owner_column: via.foreign_key.clone(),
                            owner_key: Value::Null,
                            target_column: source.foreign_key.clone(),
                            values: via_type.into_iter().chain(source_type).collect(),
                            target: Some(middle),
                        })));
                    }
                } else {
                    path.joins = inner_join(hop, same(hop, Some(middle), (middle.primary_key)(), &source.foreign_key)?);
                    if let Some(column) = &source.type_column {
                        path.conditions.push((qualified(target_table, column), Value::from(source.owner)));
                    }
                }
                Ok(path)
            }
        }
    }

    fn direct(association: &Association, owner: Target, target: Target) -> Result<Path, String> {
        let (table, foreign_key, type_column) = ((target.table)(), &association.foreign_key, &association.type_column);
        if association.kind == AssociationKind::BelongsTo {
            association.check_key(owner, target)?;
            return Ok(Path {
                joins: Vec::new(),
                owner_column: qualified(table, (target.primary_key)()),
                cast: target.cast,
                owner_attribute: Some(foreign_key.clone()),
                owner_type: type_column.clone().map(|column| (column, (target.model)())),
                conditions: Vec::new(),
                owner: None,
            });
        }
        association.check_key(target, owner)?;
        Ok(Path {
            joins: Vec::new(),
            owner_column: qualified(table, foreign_key),
            cast: target.cast,
            owner_attribute: None,
            owner_type: None,
            conditions: type_column.iter().map(|column| (qualified(table, column), Value::from(association.owner))).collect(),
            owner: Some(Owner::Columns(split(foreign_key).into_iter().map(String::from).chain(type_column.clone()).collect())),
        })
    }

    fn owner_key<O: ModelSchema>(&self, owner: &O) -> Value {
        if let Some((column, model)) = &self.owner_type
            && owner.attribute(column).is_none_or(|name| name.to_string() != *model)
        {
            return Value::Null;
        }
        match &self.owner_attribute {
            Some(attribute) => owner.attribute(attribute).unwrap_or_default(),
            None => owner.id_value(),
        }
    }

    /// What the column has for a key: a text if it has those of several models. `None` if this can't
    /// be one of its keys.
    fn in_column(&self, key: Value) -> Option<Value> {
        let cast = |(column, value): (&str, Value)| (self.cast)(column.rsplit('.').next().unwrap_or_default(), value).ok();
        let mut parts: Vec<Value> = pairs(&self.owner_column, key).ok()?.into_iter().map(cast).collect::<Option<_>>()?;
        if is_list(&self.owner_column) { Some(Value::Tuple(parts)) } else { parts.pop() }
    }

    fn query<T: Model>(&self, scope: Scope<T>) -> Query<T> {
        let mut query = T::query();
        if let Some(scope) = scope {
            query = scope(query);
        }
        query.relation.joins.splice(0..0, self.joins.iter().cloned());
        for (column, value) in &self.conditions {
            query.relation.conditions.push(Condition::Compare { column: column.clone(), op: "=", value: value.clone() });
        }
        query
    }
}

/// The records associated with one owner, as a query (`post.comments`).
pub fn related<O: ModelSchema, T: Model>(owner: &O, name: &str, scope: Scope<T>) -> Query<T> {
    let path = match Path::of::<O>(association::<O>(name)) {
        Ok(path) => path,
        Err(message) => {
            let mut query = T::query();
            query.relation.fail(message);
            return query;
        }
    };
    let key = path.owner_key(owner);
    let mut query = path.query(scope);
    if key.is_null() {
        return query.none();
    }
    query.relation.owner = path.owner.clone().map(|owner| match owner {
        Owner::Link(link) => Owner::Link(Box::new(Link { owner_key: key.clone(), ..*link })),
        columns => columns,
    });
    query.relation.conditions.extend(match path.in_column(key) {
        Some(value) => Condition::equal(path.owner_column, value),
        None => vec![Condition::Never],
    });
    query
}

/// What the columns of a record say about its parent.
#[derive(Debug, Clone, Default)]
pub struct Reference {
    /// What the type column says, if there is one. It's empty until there is a parent.
    pub(super) model: Option<String>,
    /// NULL if there is no parent.
    pub(super) key: Value,
}

impl Reference {
    pub(super) fn read(type_column: Option<&str>, foreign_key: &str, value: impl Fn(&str) -> Option<Value>) -> Reference {
        let model = type_column.map(|column| value(column).filter(|name| !name.is_null()).map(|name| name.to_string()).unwrap_or_default());
        Reference { model, key: read(foreign_key, value).unwrap_or_default() }
    }

    pub(super) fn of<O: ModelSchema>(owner: &O, association: &Association) -> Reference {
        Reference::read(association.type_column.as_deref(), &association.foreign_key, |column| owner.attribute(column))
    }

    /// Whether nobody has been chosen yet: `user_id: i64` is zero until then.
    pub(super) fn is_unset(&self) -> bool {
        fn is_unset(key: &Value) -> bool {
            match key {
                Value::Null | Value::Int(0) => true,
                Value::Text(key) => key.is_empty(),
                Value::Uuid(key) => key.is_nil(),
                Value::Tuple(parts) => parts.iter().any(is_unset),
                _ => false,
            }
        }
        is_unset(&self.key)
    }

    /// Whether this record is the parent.
    pub(super) fn is(&self, record: &dyn AnyRecord) -> bool {
        self.model.as_ref().is_none_or(|model| model == record.model()) && LookupKey::of(&self.key) == LookupKey::of(&record.key())
    }

    /// Where the parent is. There is none, or it's of another model, if this is `None`.
    pub(super) fn variant<P: AnyModel>(&self) -> Option<&'static Variant<P>> {
        let variant = self.model.as_ref().map_or_else(|| P::MODELS.first(), |model| variant(model));
        variant.filter(|_| !self.key.is_null())
    }

    /// The model of the parent, if it should be one of these and isn't.
    pub(super) fn stranger<P: AnyModel>(&self) -> Option<&str> {
        let model = self.model.as_deref().filter(|model| !model.is_empty() && P::ARE_ALL)?;
        variant::<P>(model).is_none().then_some(model)
    }

    /// [`variant`](Self::variant), but not knowing the model is an error.
    fn place<P: AnyModel>(&self, association: &Association) -> Result<Option<&'static Variant<P>>> {
        match self.stranger::<P>().filter(|_| !self.key.is_null()) {
            Some(model) => Err(Error::msg(format!(
                "the `{}` of a {} is a {model:?}, but it can only be one of these: {}",
                association.name,
                association.owner,
                names::<P>().join(", ")
            ))),
            None => Ok(self.variant()),
        }
    }
}

impl PartialEq for Reference {
    fn eq(&self, other: &Self) -> bool {
        let key = LookupKey::of(&self.key);
        key == LookupKey::of(&other.key) && (key.is_none() || self.model == other.model)
    }
}

/// The record a `belongs_to` refers to: the loaded one, unless the foreign key changed since.
pub async fn load_parent<O: ModelSchema, P: AnyModel>(owner: &O, db: &Db, name: &str, field: &BelongsTo<P>) -> Result<Option<P>> {
    let association = association::<O>(name);
    let reference = Reference::of(owner, association);
    if let Some(Some(parent)) = field.loaded()
        && (parent.record().is_new() || reference.is(parent.record()))
    {
        return Ok(Some(parent.clone()));
    }
    match reference.place::<P>(association)? {
        Some(variant) => (variant.find)(db, reference.key).await,
        None => Ok(None),
    }
}

/// The same for a parent that there has to be.
pub async fn load_required_parent<O: ModelSchema, P: AnyModel>(owner: &O, db: &Db, name: &str, field: &BelongsTo<P>) -> Result<P> {
    load_parent(owner, db, name, field).await?.ok_or_else(|| {
        let model = Reference::of(owner, association::<O>(name)).model.filter(|model| !model.is_empty());
        Error::RecordNotFound(model.unwrap_or_else(|| names::<P>().join(" or ")))
    })
}

/// The record of a `has_one`: the loaded one, or the first that refers to the owner.
pub async fn load_one<O: ModelSchema, T: Model>(owner: &O, db: &Db, name: &str, field: &HasOne<T>, scope: Scope<T>) -> Result<Option<T>> {
    match field.loaded() {
        Some(record) => Ok(record.cloned()),
        None => related(owner, name, scope).first(db).await,
    }
}

/// Something for several takers: the last one gets it, those before it copies.
struct Shared<K, T> {
    takers: HashMap<K, usize>,
    found: HashMap<K, T>,
}

impl<K: Eq + Hash, T: Clone> Shared<K, T> {
    fn new() -> Self {
        Shared { takers: HashMap::new(), found: HashMap::new() }
    }

    /// Tells whether nobody has asked for it yet.
    fn ask(&mut self, key: K) -> bool {
        let takers = self.takers.entry(key).or_default();
        *takers += 1;
        *takers == 1
    }

    fn take(&mut self, key: &K) -> Option<T> {
        let left = self.takers.get_mut(key)?;
        *left -= 1;
        if *left == 0 { self.found.remove(key) } else { self.found.get(key).cloned() }
    }
}

/// Databases limit the number of parameters of a statement.
const KEYS_AT_ONCE: usize = 5_000;

/// Load the parents of many records at once, with a query for each model.
pub fn preload_parents<'a, O: ModelSchema, P: AnyModel>(
    db: &'a Db,
    owners: &'a mut [O],
    name: &'static str,
    nested: &'a [String],
    field: fn(&mut O) -> &mut BelongsTo<P>,
) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move {
        let association = association::<O>(name);
        let (mut shared, mut wanted) = (Shared::new(), HashMap::<&str, Vec<Value>>::new());
        let mut places = Vec::with_capacity(owners.len());
        for owner in owners.iter() {
            let reference = Reference::of(owner, association);
            let place = reference.place::<P>(association)?.zip(LookupKey::of(&reference.key));
            let place = place.map(|(variant, key)| (variant.name(), key));
            if let Some((model, key)) = &place
                && shared.ask((*model, key.clone()))
            {
                wanted.entry(model).or_default().push(reference.key);
            }
            places.push(place);
        }
        let has_several = P::MODELS.len() > 1;
        let is_unknown = |path: &&String| !P::MODELS.iter().any(|variant| (variant.knows)(first_of(path)));
        if let Some(unknown) = nested.iter().find(is_unknown).filter(|_| has_several) {
            return Err(unknown_parts::<P>(first_of(unknown)));
        }
        for variant in P::MODELS {
            let Some(keys) = wanted.get(variant.name()) else { continue };
            // Not each of them has everything that is asked for.
            let nested: Vec<String> = nested.iter().filter(|path| !has_several || (variant.knows)(first_of(path))).cloned().collect();
            for keys in keys.chunks(KEYS_AT_ONCE) {
                for parent in (variant.find_all)(db, keys, &nested).await? {
                    if let Some(key) = LookupKey::of(&parent.record().key()) {
                        shared.found.insert((variant.name(), key), parent);
                    }
                }
            }
        }
        for (owner, place) in owners.iter_mut().zip(places) {
            *field(owner) = BelongsTo::from_loaded(place.and_then(|place| shared.take(&place)));
        }
        Ok(())
    })
}

/// The association that a (dotted) path begins with.
fn first_of(path: &str) -> &str {
    path.split('.').next().unwrap_or(path)
}

/// Load an association for many owners at once and hand each its records.
pub fn preload<'a, O: ModelSchema, T: Model>(
    db: &'a Db,
    owners: &'a mut [O],
    name: &'static str,
    nested: &'a [String],
    scope: Scope<T>,
    assign: fn(&mut O, Vec<T>),
) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move {
        let association = association::<O>(name);
        let path = Path::of::<O>(association).map_err(Error::msg)?;
        let keys: Vec<Option<LookupKey>> = owners.iter().map(|o| LookupKey::of(&path.owner_key(o))).collect();
        let (mut shared, mut wanted) = (Shared::<LookupKey, Vec<T>>::new(), Vec::new());
        for (owner, key) in owners.iter().zip(&keys) {
            if key.as_ref().is_some_and(|key| shared.ask(key.clone())) {
                wanted.push(path.owner_key(owner));
            }
        }
        for keys in wanted.chunks(KEYS_AT_ONCE) {
            let mut query = path.query(scope);
            if association.kind == AssociationKind::HasOne {
                query.relation.ensure_order();
            }
            let values = keys.iter().filter_map(|key| path.in_column(key.clone())).collect();
            query.relation.conditions.push(Condition::In { column: path.owner_column.clone(), values, negated: false });
            let (owner_keys, mut records) = query.load_with(db, &path.owner_column).await?;
            preload_all(db, &mut records, nested).await?;
            for (key, record) in owner_keys.iter().zip(records) {
                if let Some(key) = LookupKey::of(key) {
                    shared.found.entry(key).or_default().push(record);
                }
            }
        }
        for (owner, key) in owners.iter_mut().zip(keys) {
            assign(owner, key.and_then(|key| shared.take(&key)).unwrap_or_default());
        }
        Ok(())
    })
}

/// Load (dotted) paths of associations: `["user", "comments.user"]`.
pub(crate) async fn preload_all<M: ModelSchema>(db: &Db, records: &mut [M], paths: &[String]) -> Result<()> {
    if records.is_empty() {
        return Ok(());
    }
    let mut tree: Vec<(&str, Vec<String>)> = Vec::new();
    for path in paths {
        let (name, rest) = path.split_once('.').map_or((path.as_str(), None), |(name, rest)| (name, Some(rest)));
        let position = tree.iter().position(|(n, _)| *n == name).unwrap_or_else(|| {
            tree.push((name, Vec::new()));
            tree.len() - 1
        });
        tree[position].1.extend(rest.map(String::from));
    }
    for (name, nested) in &tree {
        if let Some(field) = M::attachments().iter().position(|field| field.name == *name) {
            crate::storage::preload(db, records, field).await?;
        } else if let Some(field) = M::rich_text_options().iter().position(|field| field.name == *name) {
            crate::rich_text::preload(db, records, field).await?;
        } else {
            M::preload_association(db, records, name, nested).await?;
        }
    }
    Ok(())
}

/// The conventional name of a join table without a model: `posts_tags`.
pub fn join_table_name<A: ModelSchema, B: ModelSchema>() -> String {
    let (a, b) = (A::table_name(), B::table_name());
    if a <= b { format!("{a}_{b}") } else { format!("{b}_{a}") }
}

/// What can be loaded together with the records of a model: associations, files and texts.
pub(super) fn loadable<M: ModelSchema>() -> Vec<&'static str> {
    let fields = M::attachments().iter().map(|field| field.name).chain(M::rich_text_options().iter().map(|field| field.name));
    M::associations().iter().map(|association| association.name).chain(fields).collect()
}

fn unknown_parts<P: AnyModel>(name: &str) -> Error {
    Error::msg(format!("none of these has an association `{name}` to load: {}", names::<P>().join(", ")))
}

pub fn unknown_association<M: ModelSchema>(name: &str) -> Error {
    let known = loadable::<M>();
    Error::msg(if known.is_empty() {
        format!("{} has no associations to load (`{name}`)", M::model_name())
    } else {
        format!("{} has no association `{name}`; it has: {}", M::model_name(), known.join(", "))
    })
}
