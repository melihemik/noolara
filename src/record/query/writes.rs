//! Changing many rows at once, and adding records that fit the query.

use super::{Clause, Condition, Owner, Query, Relation, Sql};
use crate::error::{Error, Result};
use crate::record::associations::{link, relink, unlink};
use crate::record::columns::{pairs, split};
use crate::record::db::Db;
use crate::record::dirty::overwrite;
use crate::record::insert::insert_rows;
use crate::record::model::{Model, ModelSchema};
use crate::record::persistence::Record;
use crate::record::value::{IntoValues, ToValue, Value};
use crate::support::time::now;

impl Relation {
    /// `UPDATE ... SET (write) WHERE ...`
    async fn update(&self, db: &Db, write: impl FnOnce(&mut Sql)) -> Result<u64> {
        self.check()?;
        let mut sql = Sql::of(db);
        sql.push("UPDATE ").name(&self.table).push(" SET ");
        write(&mut sql);
        self.write_target(&mut sql);
        let (sql, params) = sql.finish();
        Ok(db.execute(&sql, &params).await?.rows_affected)
    }

    async fn delete(&self, db: &Db) -> Result<u64> {
        self.check()?;
        let mut sql = Sql::of(db);
        sql.push("DELETE FROM ").name(&self.table);
        self.write_target(&mut sql);
        let (sql, params) = sql.finish();
        Ok(db.execute(&sql, &params).await?.rows_affected)
    }

    /// The name of a column to write to, without the table.
    fn target<'a>(&self, column: &'a str) -> &'a str {
        self.own_column(column).unwrap_or(column)
    }

    /// The values a row needs to be found by this query, as far as its conditions tell.
    fn implied_values(&self) -> Vec<(&str, &Value)> {
        let implied = |condition| match condition {
            &Condition::Compare { ref column, op: "=", ref value } => {
                let value = if let Value::Secret(secret) = value { secret.value() } else { value };
                self.own_column(column).map(|c| (c, value))
            }
            _ => None,
        };
        self.conditions.iter().filter_map(implied).collect()
    }

    /// Deleting the tags of a post would take them away from all other posts as well.
    fn check_deletable(&self) -> Result<()> {
        match &self.owner {
            Some(Owner::Link(link)) => Err(Error::msg(format!(
                "these `{}` are connected through `{}`: use `clear` to disconnect them, or delete them by a query on `{}`",
                self.table, link.table, self.table
            ))),
            _ => Ok(()),
        }
    }
}

/// What disconnects a record from its owner. It can't go without a column of its own key. And if it
/// refers to the owner by several columns, one of them may be what it has in any case, such as the
/// shop of both.
fn nulls<M: ModelSchema>(columns: &[String]) -> Result<Vec<(&str, Value)>> {
    let key = split(M::primary_key());
    let own: Vec<&str> = columns.iter().map(String::as_str).filter(|column| !key.contains(column)).collect();
    if own.is_empty() {
        let (name, columns) = (M::model_name(), columns.join(", "));
        return Err(Error::msg(format!("a {name} can't be without its owner, because `{columns}` belongs to its key; delete it instead")));
    }
    let optional: Vec<&str> = own.iter().copied().filter(|column| M::cast(column, Value::Null, false).is_ok()).collect();
    let empty = if optional.is_empty() { own } else { optional };
    Ok(empty.into_iter().map(|column| (column, Value::Null)).collect())
}

impl<M> Query<M> {
    /// Update the rows with one statement, without validations and callbacks:
    /// `.update_all(db, &[("published", true.into())])`. Returns how many there are.
    pub async fn update_all(&self, db: &Db, changes: &[(&str, Value)]) -> Result<u64> {
        if changes.is_empty() {
            return Ok(0);
        }
        let r = &self.relation;
        let each = changes.iter().map(|(column, value)| pairs(column, value.clone())).collect::<Result<Vec<_>>>()?;
        let convert = |(column, value): (&str, Value)| match r.convert(column, value.clone())? {
            Some(converted) => Ok((r.target(column).to_string(), converted)),
            None => Err(Error::msg(format!("`{column}` can't be {:?}", value.to_string()))),
        };
        let changes = each.into_iter().flatten().map(convert).collect::<Result<Vec<_>>>()?;
        let write = |sql: &mut Sql| {
            sql.list(&changes, ", ", |sql, (column, value)| {
                sql.name(column).push(" = ").bind(value);
            });
        };
        r.update(db, write).await
    }

    /// Update the rows with an SET clause in SQL: `.update_sql(db, "price = price * ?", [1.1])`.
    pub async fn update_sql(&self, db: &Db, set: &str, params: impl IntoValues) -> Result<u64> {
        let params = params.into_values();
        self.relation
            .update(db, |sql| {
                sql.raw(set, &params);
            })
            .await
    }

    /// Add to numbers with one statement, so that concurrent changes aren't lost:
    /// `.update_counters(db, &[("comments_count", 1), ("views", -5)])`.
    pub async fn update_counters(&self, db: &Db, counters: &[(&str, i64)]) -> Result<u64> {
        if counters.is_empty() {
            return Ok(0);
        }
        let r = &self.relation;
        let write = |sql: &mut Sql| {
            sql.list(counters, ", ", |sql, (column, by)| {
                let column = r.target(column);
                sql.name(column).push(" = COALESCE(").name(column).push(", 0) + ").bind(&Value::Int(*by));
            });
        };
        r.update(db, write).await
    }

    /// Delete the rows with one statement, without callbacks. Returns how many there were.
    pub async fn delete_all(&self, db: &Db) -> Result<u64> {
        self.relation.check_deletable()?;
        self.relation.delete(db).await
    }

    /// Insert a row, without a model's validations and callbacks.
    pub async fn insert(&self, db: &Db, row: &[(&str, Value)]) -> Result<()> {
        let (columns, values): (Vec<&str>, Vec<Value>) = row.iter().cloned().unzip();
        self.insert_rows(db, &columns, &[values]).await
    }

    /// Insert rows, each with a value for all of these columns.
    pub async fn insert_rows(&self, db: &Db, columns: &[&str], rows: &[Vec<Value>]) -> Result<()> {
        insert_rows(db, &self.relation.table, columns, rows, "NULL", |_| {}).await
    }
}

impl<M: ModelSchema> Query<M> {
    /// Set `updated_at` of the rows to the current time.
    pub async fn touch_all(&self, db: &Db) -> Result<u64> {
        if !M::column_names().contains(&"updated_at") {
            return Ok(0);
        }
        self.update_all(db, &[("updated_at", now().to_value())]).await
    }

    /// Give a new record the values this query asks for: `post.comments().build(comment)` sets
    /// `post_id`, and `Post::where_eq("draft", true).build(post)` makes it a draft.
    pub fn build(&self, mut record: M) -> Result<M> {
        self.fit(&mut record)?;
        Ok(record)
    }

    fn fit(&self, record: &mut M) -> Result<()> {
        self.relation.check()?;
        if let Some(Owner::Columns(columns)) = &self.relation.owner
            && let Some(missing) = columns.iter().find(|c| !M::column_names().contains(&c.as_str()))
        {
            return Err(Error::msg(format!("{} needs a field `{missing}` to belong to another record", M::model_name())));
        }
        for (column, value) in self.relation.implied_values() {
            record.set_attribute(column, value.clone())?;
        }
        Ok(())
    }
}

impl<M: Model> Query<M> {
    /// Load the records and destroy each of them, with callbacks and dependents, in one
    /// transaction. Returns them.
    pub async fn destroy_all(&self, db: &Db) -> Result<Vec<M>> {
        self.destroy_each(db, |_| {}).await
    }

    /// The same for records that have to be told something first.
    pub(crate) async fn destroy_each(&self, db: &Db, prepare: impl Fn(&mut M) + Send) -> Result<Vec<M>> {
        self.relation.check_deletable()?;
        let query = self.clone().unscope(Clause::Lock);
        db.join_transaction(|tx| async move {
            let mut records = query.all(&tx).await?;
            records.iter_mut().for_each(prepare);
            for record in &records {
                record.destroy(&tx).await?;
            }
            Ok(records)
        })
        .await
    }

    /// Save a new record with the values this query asks for (`post.comments.create!`):
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # #[derive(Model, Clone, Default)] struct Comment { id: Id, body: String, post_id: i64 }
    /// # #[derive(Model, Clone, Default)] struct Post { id: Id, comments: HasMany<Comment> }
    /// # impl Model for Comment {} impl Model for Post {}
    /// # async fn demo(db: &Db, post: Post) -> noolara::Result<()> {
    /// let comment = post.comments().create(db, Comment { body: "Nice!".into(), ..Default::default() }).await?;
    /// # Ok(()) }
    /// ```
    pub async fn create(&self, db: &Db, mut record: M) -> Result<M> {
        self.add(db, &mut record).await?;
        Ok(record)
    }

    /// Add a record to a collection (`post.comments << comment`): it is saved with the owner's
    /// key, or saved if necessary and connected through the join table.
    pub async fn add(&self, db: &Db, record: &mut M) -> Result<()> {
        self.fit(record)?;
        let Some(Owner::Link(owner)) = &self.relation.owner else {
            return record.save(db).await;
        };
        db.join_transaction(|tx| async move {
            if record.is_new_record() || record.has_changes() {
                record.save(&tx).await?;
            }
            // Somebody has suppressed it.
            if record.is_new_record() {
                return Ok(());
            }
            link(&tx, owner, &record.id_value()).await
        })
        .await
    }

    /// Take a record out of a collection without deleting it (`post.tags.delete(tag)`).
    pub async fn remove(&self, db: &Db, record: &mut M) -> Result<()> {
        match self.owner()? {
            Owner::Link(owner) => unlink(db, owner, &record.id_value()).await,
            Owner::Columns(columns) => {
                let nulls = nulls::<M>(columns)?;
                self.clone().where_eq(M::primary_key(), record.id_value()).update_all(db, &nulls).await?;
                nulls.into_iter().try_for_each(|(column, null)| overwrite(record, column, null))
            }
        }
    }

    /// Take all records out of a collection without deleting them.
    pub async fn clear(&self, db: &Db) -> Result<()> {
        self.replace_ids(db, &[]).await
    }

    /// Make the records with these keys the only ones in a collection (`post.tag_ids = [1, 2]`).
    pub async fn replace_ids(&self, db: &Db, ids: &[Value]) -> Result<()> {
        match self.owner()? {
            Owner::Link(owner) => db.join_transaction(|tx| async move { relink(&tx, owner, ids).await }).await,
            Owner::Columns(columns) => {
                let (key, nulls) = (M::primary_key(), nulls::<M>(columns)?);
                let others = self.clone().where_not_in(key, ids);
                let given = Query::<M>::of_model().where_in(key, ids);
                let connect: Vec<(&str, Value)> =
                    self.relation.implied_values().into_iter().map(|(column, value)| (column, value.clone())).collect();
                db.join_transaction(|tx| async move {
                    others.update_all(&tx, &nulls).await?;
                    given.update_all(&tx, &connect).await.map(|_| ())
                })
                .await
            }
        }
    }

    fn owner(&self) -> Result<&Owner> {
        self.relation.check()?;
        self.relation
            .owner
            .as_ref()
            .ok_or_else(|| Error::msg(format!("this query on `{}` isn't a collection that belongs to a record", self.relation.table)))
    }

    /// The first record, or else this one, which gets the values the query asks for and isn't
    /// saved yet (`first_or_initialize`).
    pub async fn first_or_build(&self, db: &Db, record: M) -> Result<M> {
        match self.first(db).await? {
            Some(found) => Ok(found),
            None => self.build(record),
        }
    }

    /// The first record, or else this one, saved with the values the query asks for
    /// (`find_or_create_by`):
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # #[derive(Model, Clone, Default)] struct Tag { id: Id, name: String }
    /// # impl Model for Tag {}
    /// # async fn demo(db: &Db) -> noolara::Result<()> {
    /// let tag = Tag::where_eq("name", "rust").first_or_create(db, Tag::default()).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// If someone else creates it at the same moment and there is a unique index, theirs is
    /// returned.
    pub async fn first_or_create(&self, db: &Db, record: M) -> Result<M> {
        if let Some(found) = self.first(db).await? {
            return Ok(found);
        }
        self.create_or_first(db, record).await
    }

    /// Like [`Query::first_or_create`], but tries to create the record first; the better choice
    /// if it usually doesn't exist. Needs a unique index.
    pub async fn create_or_first(&self, db: &Db, record: M) -> Result<M> {
        // A nested transaction, because PostgreSQL gives up the whole one after an error.
        let created = db.transaction(|tx| async move { self.create(&tx, record).await }).await;
        let taken = match &created {
            Err(Error::RecordNotUnique(_)) => true,
            Err(Error::RecordInvalid(errors)) => errors.iter().all(|e| e.kind == "taken"),
            _ => false,
        };
        if taken && let Some(found) = self.first(db).await? {
            return Ok(found);
        }
        created
    }
}
