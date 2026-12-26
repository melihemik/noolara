//! Finding associated records: as a query from one owner, or for many owners at once.

use super::fields::{BelongsTo, HasOne};
use super::{Association, AssociationKind, Link, Through};
use crate::error::{Error, Result};
use crate::record::BoxFuture;
use crate::record::db::Db;
use crate::record::key::LookupKey;
use crate::record::model::{Model, ModelSchema};
use crate::record::persistence::Record;
use crate::record::query::{Condition, Join, JoinValue, Owner, Query};
use crate::record::value::Value;
use std::collections::HashMap;

/// An association's own conditions and order (`has_many :comments, -> { order(:id) }`).
pub type Scope<T> = Option<fn(Query<T>) -> Query<T>>;

/// The association a generated method belongs to.
pub(super) fn association<O: ModelSchema>(name: &str) -> &'static Association {
    O::associations().iter().find(|a| a.name == name).expect("generated methods name existing associations")
}

/// How to get from an owner to its associated records.
struct Path {
    joins: Vec<Join>,
    /// The column of the first table that equals the owner's key.
    owner_column: String,
    /// The owner's attribute to compare it with; its primary key when `None`.
    owner_attribute: Option<String>,
    conditions: Vec<(String, Value)>,
    /// How to add records, where that is possible.
    owner: Option<Owner>,
}

fn qualified(table: &str, column: &str) -> String {
    format!("{table}.{column}")
}

fn inner_join(table: &str, on: Vec<(String, JoinValue)>) -> Vec<Join> {
    vec![Join::Table { left: false, table: table.to_string(), alias: None, on }]
}

impl Path {
    fn of<O: ModelSchema>(association: &Association) -> Result<Path, String> {
        let target = association.target;
        let target_table = (target.table)();
        let target_key = JoinValue::Column(qualified(target_table, (target.primary_key)()));
        match &association.through {
            None => Ok(Self::direct(association, target_table)),
            Some(Through::Table { table, target_key: key }) => Ok(Path {
                joins: inner_join(table, vec![(qualified(table, key), target_key)]),
                owner_column: qualified(table, &association.foreign_key),
                owner_attribute: None,
                conditions: Vec::new(),
                owner: Some(Owner::Link(Box::new(Link {
                    table: table.clone(),
                    owner_column: association.foreign_key.clone(),
                    owner_key: Value::Null,
                    target_column: key.clone(),
                    values: Vec::new(),
                    target: None,
                }))),
            }),
            Some(Through::Association { .. }) => {
                let (via, source) = association.through_parts(O::associations())?;
                let hop = (via.target.table)();
                let mut path = Path { owner: None, ..Self::direct(via, hop) };
                if source.kind == AssociationKind::BelongsTo {
                    path.joins = inner_join(hop, vec![(qualified(hop, &source.foreign_key), target_key)]);
                    if via.kind != AssociationKind::BelongsTo {
                        path.owner = Some(Owner::Link(Box::new(Link {
                            table: hop.to_string(),
                            owner_column: via.foreign_key.clone(),
                            owner_key: Value::Null,
                            target_column: source.foreign_key.clone(),
                            values: via.polymorphic.iter().map(|(c, model)| (c.clone(), Value::from(*model))).collect(),
                            target: Some(via.target),
                        })));
                    }
                } else {
                    let hop_key = qualified(hop, (via.target.primary_key)());
                    path.joins = inner_join(hop, vec![(hop_key, JoinValue::Column(qualified(target_table, &source.foreign_key)))]);
                    if let Some((column, model)) = &source.polymorphic {
                        path.conditions.push((qualified(target_table, column), Value::from(*model)));
                    }
                }
                Ok(path)
            }
        }
    }

    fn direct(association: &Association, table: &str) -> Path {
        let foreign_key = &association.foreign_key;
        let of_type = |(column, model): &(String, &'static str)| (qualified(table, column), Value::from(*model));
        let conditions = association.polymorphic.iter().map(of_type).collect();
        match association.kind {
            AssociationKind::BelongsTo => Path {
                joins: Vec::new(),
                owner_column: qualified(table, (association.target.primary_key)()),
                owner_attribute: Some(foreign_key.clone()),
                conditions,
                owner: None,
            },
            _ => {
                let type_column = association.polymorphic.iter().map(|(column, _)| column.clone());
                Path {
                    joins: Vec::new(),
                    owner_column: qualified(table, foreign_key),
                    owner_attribute: None,
                    conditions,
                    owner: Some(Owner::Columns(std::iter::once(foreign_key.clone()).chain(type_column).collect())),
                }
            }
        }
    }

    fn owner_key<O: ModelSchema>(&self, owner: &O) -> Value {
        match &self.owner_attribute {
            Some(attribute) => owner.attribute(attribute).unwrap_or_default(),
            None => owner.id_value(),
        }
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
    query.relation.owner = path.owner.map(|owner| match owner {
        Owner::Link(link) => Owner::Link(Box::new(Link { owner_key: key.clone(), ..*link })),
        columns => columns,
    });
    query.relation.conditions.push(Condition::Compare { column: path.owner_column, op: "=", value: key });
    query
}

/// The record a `belongs_to` refers to: the loaded one, unless the foreign key changed since.
pub async fn load_parent<O: ModelSchema, T: Model>(owner: &O, db: &Db, name: &str, field: &BelongsTo<T>) -> Result<Option<T>> {
    let key = LookupKey::of(&owner.attribute(&association::<O>(name).foreign_key).unwrap_or_default());
    match field.loaded() {
        Some(Some(record)) if record.is_new_record() || LookupKey::of(&record.id_value()) == key => return Ok(Some(record.clone())),
        _ if key.is_none() => return Ok(None),
        _ => {}
    }
    related::<O, T>(owner, name, None).first(db).await
}

/// The record of a `has_one`: the loaded one, or the first that refers to the owner.
pub async fn load_one<O: ModelSchema, T: Model>(owner: &O, db: &Db, name: &str, field: &HasOne<T>, scope: Scope<T>) -> Result<Option<T>> {
    match field.loaded() {
        Some(record) => Ok(record.cloned()),
        None => related(owner, name, scope).first(db).await,
    }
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
        // How many owners share a key: the last one gets the records, the others copies.
        let mut uses: HashMap<LookupKey, usize> = HashMap::new();
        let mut wanted: Vec<Value> = Vec::new();
        for (owner, key) in owners.iter().zip(&keys) {
            if let Some(key) = key {
                let count = uses.entry(key.clone()).or_default();
                if *count == 0 {
                    wanted.push(path.owner_key(owner));
                }
                *count += 1;
            }
        }
        let mut found: HashMap<LookupKey, Vec<T>> = HashMap::new();
        // Databases limit the number of parameters of a statement.
        for chunk in wanted.chunks(5_000) {
            let mut query = path.query(scope);
            if association.kind == AssociationKind::HasOne {
                query.relation.ensure_order();
            }
            query.relation.conditions.push(Condition::In { column: path.owner_column.clone(), values: chunk.to_vec(), negated: false });
            let (owner_keys, mut records) = query.load_with(db, &path.owner_column).await?;
            preload_all(db, &mut records, nested).await?;
            for (key, record) in owner_keys.iter().zip(records) {
                if let Some(key) = LookupKey::of(key) {
                    found.entry(key).or_default().push(record);
                }
            }
        }
        for (owner, key) in owners.iter_mut().zip(keys) {
            let records = key.and_then(|key| {
                let left = uses.get_mut(&key)?;
                *left -= 1;
                if *left == 0 { found.remove(&key) } else { found.get(&key).cloned() }
            });
            assign(owner, records.unwrap_or_default());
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

/// The error for a record whose required parent is gone.
pub fn missing_parent<P: ModelSchema>() -> Error {
    Error::RecordNotFound(P::model_name().to_string())
}

/// The conventional name of a join table without a model: `posts_tags`.
pub fn join_table_name<A: ModelSchema, B: ModelSchema>() -> String {
    let (a, b) = (A::table_name(), B::table_name());
    if a <= b { format!("{a}_{b}") } else { format!("{b}_{a}") }
}

pub fn unknown_association<M: ModelSchema>(name: &str) -> Error {
    let fields = M::attachments().iter().map(|field| field.name).chain(M::rich_text_options().iter().map(|field| field.name));
    let known: Vec<&str> = M::associations().iter().map(|association| association.name).chain(fields).collect();
    Error::msg(if known.is_empty() {
        format!("{} has no associations to load (`{name}`)", M::model_name())
    } else {
        format!("{} has no association `{name}`; it has: {}", M::model_name(), known.join(", "))
    })
}
