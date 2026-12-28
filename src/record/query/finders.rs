//! Loading records and values.

use super::{Condition, Expr, Query, Relation};
use crate::error::{Error, Result};
use crate::record::associations::preload_all;
use crate::record::columns;
use crate::record::db::{Db, Dialect, FromRow, Row};
use crate::record::dirty::remember_param;
use crate::record::key::{IntoKey, LookupKey};
use crate::record::model::{Model, ModelSchema};
use crate::record::value::{ToValue, Value};
use std::collections::{HashMap, HashSet};
use std::future::Future;

/// A page of records, and how many there are in total.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Page<M> {
    pub items: Vec<M>,
    pub page: i64,
    pub per_page: i64,
    pub total: i64,
    pub total_pages: i64,
}

impl<M> Page<M> {
    pub fn has_next(&self) -> bool {
        self.page < self.total_pages
    }
    pub fn has_prev(&self) -> bool {
        self.page > 1
    }
    pub fn next_page(&self) -> Option<i64> {
        self.has_next().then_some(self.page + 1)
    }
    pub fn prev_page(&self) -> Option<i64> {
        self.has_prev().then_some(self.page - 1)
    }
}

impl<M> Query<M> {
    /// The result as rows of values.
    pub async fn rows(&self, db: &Db) -> Result<Vec<Row>> {
        self.relation.rows(db).await
    }

    /// Whether there is any row (`exists?`, `any?`).
    pub async fn exists(&self, db: &Db) -> Result<bool> {
        self.more_than(db, 0).await
    }

    /// Whether there are two rows or more (`many?`).
    pub async fn many(&self, db: &Db) -> Result<bool> {
        self.more_than(db, 1).await
    }

    async fn more_than(&self, db: &Db, n: u64) -> Result<bool> {
        let mut query = self.relation.clone();
        query.limit = Some(query.limit.unwrap_or(u64::MAX).min(n + 1));
        query.order.clear();
        query.lock = None;
        if !query.distinct {
            query.select = vec![Expr::Raw("1 AS one".into())];
        }
        Ok(query.rows(db).await?.len() as u64 > n)
    }

    /// Values of a column, or tuples of several, without loading records:
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # #[derive(Model, Clone, Default)] struct Post { id: Id, title: String }
    /// # impl Model for Post {}
    /// # async fn demo(db: &Db) -> noolara::Result<()> {
    /// let titles: Vec<String> = Post::query().pluck(db, "title").await?;
    /// let options = Post::query().order("title").pluck::<(i64, String)>(db, "id, title").await?;
    /// # Ok(()) }
    /// ```
    pub async fn pluck<T: FromRow>(&self, db: &Db, columns: &str) -> Result<Vec<T>> {
        let mut query = self.relation.clone();
        query.select = query.expressions(columns);
        query.rows(db).await?.into_iter().map(T::from_row).collect()
    }

    /// The values of the first row (`pick(:title)`).
    pub async fn pick<T: FromRow>(&self, db: &Db, columns: &str) -> Result<Option<T>> {
        Ok(self.clone().limit(1).pluck(db, columns).await?.into_iter().next())
    }

    /// How the database is going to run the query.
    pub async fn explain(&self, db: &Db) -> Result<String> {
        let (sql, params) = self.relation.sql_for(db)?;
        let explain = if db.dialect() == Dialect::Sqlite { "EXPLAIN QUERY PLAN" } else { "EXPLAIN" };
        let rows = db.fetch_all(&format!("{explain} {sql}"), &params).await?;
        let line = |row: Row| match row.get("detail") {
            Some(detail) => detail.to_string(),
            None if row.values().len() == 1 => row.values()[0].to_string(),
            None => row.to_json().to_string(),
        };
        Ok(rows.into_iter().map(line).collect::<Vec<_>>().join("\n"))
    }
}

impl<M: ModelSchema> Query<M> {
    /// The primary keys (`ids`).
    pub async fn ids(&self, db: &Db) -> Result<Vec<M::Key>> {
        self.pluck(db, M::primary_key()).await
    }
}

fn load<M: Model>(row: Row) -> Result<M> {
    let mut record = M::from_row(row)?;
    record.after_find();
    remember_param(&mut record);
    Ok(record)
}

impl<M: Model> Query<M> {
    /// Load the records (`to_a`).
    pub async fn all(&self, db: &Db) -> Result<Vec<M>> {
        let mut records = self.rows(db).await?.into_iter().map(load).collect::<Result<Vec<M>>>()?;
        preload_all(db, &mut records, &self.relation.includes).await?;
        Ok(records)
    }

    /// The same as [`all`](Self::all): `posts.load(db)` reads better at the end of a scope.
    pub async fn load(&self, db: &Db) -> Result<Vec<M>> {
        self.all(db).await
    }

    /// The records together with the value of another column in each row.
    pub(crate) async fn load_with(mut self, db: &Db, column: &str) -> Result<(Vec<Value>, Vec<M>)> {
        let r = &mut self.relation;
        if r.select.is_empty() {
            r.select.push(Expr::Column(format!("{}.*", r.table)));
        }
        let mut names = Vec::new();
        for (i, column) in columns::split(column).into_iter().enumerate() {
            names.push(format!("noolara_with_{i}"));
            r.select.push(Expr::Raw(format!("{} AS noolara_with_{i}", db.dialect().quote(column))));
        }
        let names = names.join(", ");
        let mut values = Vec::new();
        let mut records = Vec::new();
        for row in self.rows(db).await? {
            values.push(columns::read(&names, |name| row.get(name).cloned()).unwrap_or_default());
            records.push(load(row)?);
        }
        preload_all(db, &mut records, &self.relation.includes).await?;
        Ok((values, records))
    }

    async fn one(&self, db: &Db, change: impl FnOnce(&mut Relation)) -> Result<Option<M>> {
        let mut query = self.clone();
        change(&mut query.relation);
        query.relation.limit = Some(query.relation.limit.unwrap_or(1).min(1));
        Ok(query.all(db).await?.into_iter().next())
    }

    /// The first record in the order given, or by primary key.
    pub async fn first(&self, db: &Db) -> Result<Option<M>> {
        self.one(db, Relation::ensure_order).await
    }

    /// Like [`Query::first`], but having none is an error, which renders a 404 (`first!`).
    pub async fn first_or_err(&self, db: &Db) -> Result<M> {
        self.first(db).await?.ok_or_else(|| Error::RecordNotFound(M::model_name().to_string()))
    }

    /// The last record in the order given, or by primary key.
    pub async fn last(&self, db: &Db) -> Result<Option<M>> {
        if self.relation.limit.is_some() || self.relation.offset.is_some() {
            // The last one of these, not of all.
            let mut query = self.clone();
            query.relation.ensure_order();
            return Ok(query.all(db).await?.pop());
        }
        self.one(db, Relation::reverse_order).await
    }

    /// At most `n` records, in no particular order unless one is given.
    pub async fn take(&self, db: &Db, n: i64) -> Result<Vec<M>> {
        self.clone().limit(n).all(db).await
    }

    /// The only record; having none or several is an error.
    pub async fn sole(&self, db: &Db) -> Result<M> {
        let mut found = self.take(db, 2).await?;
        match (found.pop(), found.is_empty()) {
            (Some(record), true) => Ok(record),
            (None, _) => Err(Error::RecordNotFound(M::model_name().to_string())),
            (Some(_), false) => Err(Error::msg(format!("Wanted only one {}, but there are more", M::model_name()))),
        }
    }

    /// Find by primary key; an error, which renders a 404, if there is no such record.
    pub async fn find(&self, db: &Db, id: impl IntoKey<M::Key>) -> Result<M> {
        let id = id.into_key();
        self.clone().where_eq(M::primary_key(), id.clone()).first(db).await?.ok_or_else(|| not_found::<M>(&id))
    }

    /// Find several records by primary key, in the order of the keys. An error if one is missing.
    pub async fn find_many<K: IntoKey<M::Key>>(&self, db: &Db, ids: impl IntoIterator<Item = K>) -> Result<Vec<M>> {
        let mut seen = HashSet::new();
        let ids: Vec<M::Key> = ids.into_iter().map(K::into_key).filter(|id| seen.insert(id.clone())).collect();
        let records = self.clone().where_in(M::primary_key(), &ids).all(db).await?;
        let mut by_key: HashMap<_, M> = records.into_iter().map(|r| (LookupKey::of(&r.id_value()), r)).collect();
        ids.iter().map(|id| by_key.remove(&LookupKey::of(&id.to_value())).ok_or_else(|| not_found::<M>(id))).collect()
    }

    /// `find_by(column: value)`
    pub async fn find_by(&self, db: &Db, column: &str, value: impl ToValue) -> Result<Option<M>> {
        self.clone().where_eq(column, value).first(db).await
    }

    /// One page of the records; the first one is 1. Those that are equal in the order given are sorted
    /// by their keys, so that none is on two pages, or on none.
    pub async fn paginate(&self, db: &Db, page: i64, per_page: i64) -> Result<Page<M>> {
        let (page, per_page) = (page.max(1), per_page.max(1));
        let mut all = self.clone();
        (all.relation.limit, all.relation.offset) = (None, None);
        let total = all.count(db).await?;
        let mut query = all.page(page, per_page);
        query.relation.complete_order();
        let items = query.all(db).await?;
        Ok(Page { items, page, per_page, total, total_pages: ((total + per_page - 1) / per_page).max(1) })
    }

    /// Handle records one by one, loading 1000 at a time in the order of their primary keys.
    pub async fn find_each<F, Fut>(&self, db: &Db, mut f: F) -> Result<()>
    where
        F: FnMut(M) -> Fut,
        Fut: Future<Output = Result<()>>,
    {
        let mut batches = Batches::new(self, 1000)?;
        while let Some(batch) = batches.next(db).await? {
            for record in batch {
                f(record).await?;
            }
        }
        Ok(())
    }

    /// Handle records in batches of `size`, in the order of their primary keys.
    pub async fn find_in_batches<F, Fut>(&self, db: &Db, size: i64, mut f: F) -> Result<()>
    where
        F: FnMut(Vec<M>) -> Fut,
        Fut: Future<Output = Result<()>>,
    {
        let mut batches = Batches::new(self, size)?;
        while let Some(batch) = batches.next(db).await? {
            f(batch).await?;
        }
        Ok(())
    }

    /// Handle the rows in batches of `size`, each given as a query to update or delete them.
    pub async fn in_batches<F, Fut>(&self, db: &Db, size: i64, mut f: F) -> Result<()>
    where
        F: FnMut(Query<M>) -> Fut,
        Fut: Future<Output = Result<()>>,
    {
        let mut batches = Batches::new(self, size)?;
        while let Some(keys) = batches.next_keys(db).await? {
            let mut query = Self::of_model();
            let column = query.relation.primary_key_column();
            query.relation.conditions.push(Condition::In { column, values: keys, negated: false });
            f(query).await?;
        }
        Ok(())
    }
}

fn not_found<M: Model>(id: &M::Key) -> Error {
    Error::RecordNotFound(format!("{} with '{}'={}", M::model_name(), M::primary_key(), id.to_value()))
}

/// Walks through a table by primary key.
struct Batches<M> {
    query: Query<M>,
    size: u64,
    /// How many records may still follow.
    left: u64,
    after: Option<Value>,
}

impl<M: Model> Batches<M> {
    fn new(query: &Query<M>, size: i64) -> Result<Self> {
        let mut query = query.clone();
        if query.relation.offset.is_some() {
            return Err(Error::msg("batches go by primary key and can't start at an offset"));
        }
        query.relation.order.clear();
        query.relation.ensure_order();
        let left = query.relation.limit.unwrap_or(u64::MAX);
        Ok(Batches { query, size: size.max(1) as u64, left, after: None })
    }

    fn batch(&self) -> Query<M> {
        let mut query = self.query.clone();
        query.relation.limit = Some(self.size.min(self.left));
        if let Some(key) = &self.after {
            let column = query.relation.primary_key_column();
            query.relation.conditions.push(Condition::Compare { column, op: ">", value: key.clone() });
        }
        query
    }

    fn advance(&mut self, found: usize, last: Option<Value>) -> Result<bool> {
        if found == 0 {
            return Ok(false);
        }
        // A short batch was the last one.
        self.left = if (found as u64) < self.size { 0 } else { self.left - found as u64 };
        self.after = last.filter(|key| !key.is_null());
        if self.after.is_none() && self.left > 0 {
            return Err(Error::msg("batches need the primary key among the selected columns"));
        }
        Ok(true)
    }

    async fn next(&mut self, db: &Db) -> Result<Option<Vec<M>>> {
        if self.left == 0 {
            return Ok(None);
        }
        let records = self.batch().all(db).await?;
        let more = self.advance(records.len(), records.last().map(M::id_value))?;
        Ok(more.then_some(records))
    }

    async fn next_keys(&mut self, db: &Db) -> Result<Option<Vec<Value>>> {
        if self.left == 0 {
            return Ok(None);
        }
        let keys: Vec<Value> = self.batch().ids(db).await?.iter().map(M::Key::to_value).collect();
        let more = self.advance(keys.len(), keys.last().cloned())?;
        Ok(more.then_some(keys))
    }
}
