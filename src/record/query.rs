//! A chainable, lazily executed query builder (`ActiveRecord::Relation`).

use super::db::{Db, Dialect, Row};
use super::model::ModelSchema;
use super::value::{FromValue, IntoValues, ToValue, Value};
use crate::error::{Error, Result};
use std::collections::HashMap;
use std::marker::PhantomData;

#[derive(Debug, Clone)]
enum Cond {
    Cmp(String, &'static str, Value),
    In(String, Vec<Value>, bool),
    Null(String, bool),
    Raw(String, Vec<Value>),
    Or(Vec<Cond>, Vec<Cond>),
    Not(Vec<Cond>),
}

fn render_conds(conds: &[Cond], d: Dialect, params: &mut Vec<Value>) -> String {
    conds.iter().map(|c| render_cond(c, d, params)).collect::<Vec<_>>().join(" AND ")
}

fn render_cond(c: &Cond, d: Dialect, params: &mut Vec<Value>) -> String {
    match c {
        Cond::Cmp(col, op, Value::Null) => {
            let negate = matches!(*op, "!=" | "<>");
            format!("{} IS {}NULL", d.quote(col), if negate { "NOT " } else { "" })
        }
        Cond::Cmp(col, op, v) => {
            params.push(v.clone());
            if *op == "ILIKE" {
                format!("{} {} ?", d.quote(col), d.ilike())
            } else {
                format!("{} {op} ?", d.quote(col))
            }
        }
        Cond::In(col, values, negate) => {
            if values.is_empty() {
                return if *negate { "1=1".into() } else { "1=0".into() };
            }
            let marks = values.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
            params.extend(values.iter().cloned());
            format!("{} {}IN ({marks})", d.quote(col), if *negate { "NOT " } else { "" })
        }
        Cond::Null(col, is_null) => format!("{} IS {}NULL", d.quote(col), if *is_null { "" } else { "NOT " }),
        Cond::Raw(sql, values) => {
            params.extend(values.iter().cloned());
            format!("({sql})")
        }
        Cond::Or(a, b) => {
            let left = if a.is_empty() { "1=1".to_string() } else { render_conds(a, d, params) };
            let right = if b.is_empty() { "1=1".to_string() } else { render_conds(b, d, params) };
            format!("(({left}) OR ({right}))")
        }
        Cond::Not(inner) => format!("NOT ({})", render_conds(inner, d, params)),
    }
}

/// A page of results with pagination metadata.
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

/// A query against the table of model `M`.
///
/// ```no_run
/// # use noolara::prelude::*;
/// # #[derive(Model, Clone, Default, serde::Serialize)] struct Post { id: Option<i64>, title: String, published: bool }
/// # impl Model for Post {}
/// # async fn demo(db: &Db) -> noolara::Result<()> {
/// let posts = Post::query()
///     .where_eq("published", true)
///     .where_like("title", "%rust%")
///     .order_desc("id")
///     .limit(10)
///     .all(db)
///     .await?;
/// # Ok(()) }
/// ```
pub struct Query<M> {
    table: String,
    select: Option<String>,
    joins: Vec<String>,
    conds: Vec<Cond>,
    order: Vec<String>,
    group: Option<String>,
    having: Option<(String, Vec<Value>)>,
    limit: Option<i64>,
    offset: Option<i64>,
    distinct: bool,
    lock: bool,
    _model: PhantomData<fn() -> M>,
}

impl<M> Clone for Query<M> {
    fn clone(&self) -> Self {
        Query {
            table: self.table.clone(),
            select: self.select.clone(),
            joins: self.joins.clone(),
            conds: self.conds.clone(),
            order: self.order.clone(),
            group: self.group.clone(),
            having: self.having.clone(),
            limit: self.limit,
            offset: self.offset,
            distinct: self.distinct,
            lock: self.lock,
            _model: PhantomData,
        }
    }
}

impl<M> std::fmt::Debug for Query<M> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (sql, params) = self.to_sql(Dialect::Sqlite);
        write!(f, "Query({sql} {params:?})")
    }
}

impl<M> Query<M> {
    /// An unscoped query on an arbitrary table.
    pub fn table(table: impl Into<String>) -> Self {
        Query {
            table: table.into(),
            select: None,
            joins: Vec::new(),
            conds: Vec::new(),
            order: Vec::new(),
            group: None,
            having: None,
            limit: None,
            offset: None,
            distinct: false,
            lock: false,
            _model: PhantomData,
        }
    }

    pub fn table_name(&self) -> &str {
        &self.table
    }

    /// Qualify bare column names with the table once joins are present.
    fn col(&self, column: &str) -> String {
        if column.contains('.') || column.contains('(') || self.joins.is_empty() {
            column.to_string()
        } else {
            format!("{}.{column}", self.table)
        }
    }

    /// `where(column: value)` – `NULL` values become `IS NULL`.
    pub fn where_eq(mut self, column: &str, value: impl ToValue) -> Self {
        let c = self.col(column);
        self.conds.push(Cond::Cmp(c, "=", value.to_value()));
        self
    }

    /// `where.not(column: value)`
    pub fn where_not(mut self, column: &str, value: impl ToValue) -> Self {
        let c = self.col(column);
        self.conds.push(Cond::Cmp(c, "!=", value.to_value()));
        self
    }

    pub fn where_gt(mut self, column: &str, value: impl ToValue) -> Self {
        let c = self.col(column);
        self.conds.push(Cond::Cmp(c, ">", value.to_value()));
        self
    }

    pub fn where_gte(mut self, column: &str, value: impl ToValue) -> Self {
        let c = self.col(column);
        self.conds.push(Cond::Cmp(c, ">=", value.to_value()));
        self
    }

    pub fn where_lt(mut self, column: &str, value: impl ToValue) -> Self {
        let c = self.col(column);
        self.conds.push(Cond::Cmp(c, "<", value.to_value()));
        self
    }

    pub fn where_lte(mut self, column: &str, value: impl ToValue) -> Self {
        let c = self.col(column);
        self.conds.push(Cond::Cmp(c, "<=", value.to_value()));
        self
    }

    /// `column LIKE pattern` (`%` and `_` wildcards).
    pub fn where_like(mut self, column: &str, pattern: impl Into<String>) -> Self {
        let c = self.col(column);
        self.conds.push(Cond::Cmp(c, "LIKE", Value::Text(pattern.into())));
        self
    }

    /// Case-insensitive LIKE (`ILIKE` on PostgreSQL).
    pub fn where_ilike(mut self, column: &str, pattern: impl Into<String>) -> Self {
        let c = self.col(column);
        self.conds.push(Cond::Cmp(c, "ILIKE", Value::Text(pattern.into())));
        self
    }

    /// `where(column: [a, b, c])`
    pub fn where_in<I, V>(mut self, column: &str, values: I) -> Self
    where
        I: IntoIterator<Item = V>,
        V: ToValue,
    {
        let c = self.col(column);
        self.conds.push(Cond::In(c, values.into_iter().map(|v| v.to_value()).collect(), false));
        self
    }

    pub fn where_not_in<I, V>(mut self, column: &str, values: I) -> Self
    where
        I: IntoIterator<Item = V>,
        V: ToValue,
    {
        let c = self.col(column);
        self.conds.push(Cond::In(c, values.into_iter().map(|v| v.to_value()).collect(), true));
        self
    }

    pub fn where_null(mut self, column: &str) -> Self {
        let c = self.col(column);
        self.conds.push(Cond::Null(c, true));
        self
    }

    pub fn where_not_null(mut self, column: &str) -> Self {
        let c = self.col(column);
        self.conds.push(Cond::Null(c, false));
        self
    }

    /// `where(column: low..high)` (inclusive).
    pub fn where_between(self, column: &str, low: impl ToValue, high: impl ToValue) -> Self {
        self.where_gte(column, low).where_lte(column, high)
    }

    /// Raw SQL condition with `?` placeholders: `.filter("price > ? AND stock > ?", values![10, 0])`.
    pub fn filter(mut self, sql: &str, params: impl IntoValues) -> Self {
        self.conds.push(Cond::Raw(sql.to_string(), params.into_values()));
        self
    }

    /// `relation.or(other)` – `(self conditions) OR (other conditions)`.
    pub fn or(mut self, other: Query<M>) -> Self {
        let mine = std::mem::take(&mut self.conds);
        self.conds.push(Cond::Or(mine, other.conds));
        self
    }

    /// `where.not(...)` for a whole sub-query of conditions: `.not(|q| q.where_eq("a", 1))`.
    pub fn not(mut self, f: impl FnOnce(Query<M>) -> Query<M>) -> Self {
        let inner = f(Query::table(self.table.clone())).conds;
        if !inner.is_empty() {
            self.conds.push(Cond::Not(inner));
        }
        self
    }

    /// A query that matches nothing (`Model.none`).
    pub fn none(mut self) -> Self {
        self.conds.push(Cond::Raw("1=0".into(), vec![]));
        self
    }

    /// Raw ORDER BY fragment: `.order("created_at DESC, id")`.
    pub fn order(mut self, clause: &str) -> Self {
        self.order.push(clause.to_string());
        self
    }

    pub fn order_asc(mut self, column: &str) -> Self {
        let c = self.col(column);
        self.order.push(format!("{c} ASC"));
        self
    }

    pub fn order_desc(mut self, column: &str) -> Self {
        let c = self.col(column);
        self.order.push(format!("{c} DESC"));
        self
    }

    /// Replace any existing ordering.
    pub fn reorder(mut self, clause: &str) -> Self {
        self.order = vec![clause.to_string()];
        self
    }

    /// Flip the ordering (`reverse_order`).
    pub fn reverse_order(mut self) -> Self {
        if self.order.is_empty() {
            self.order.push(format!("{}.id DESC", self.table));
        } else {
            self.order = self.order.iter().flat_map(|o| o.split(',')).map(|o| flip(o.trim())).collect();
        }
        self
    }

    pub fn limit(mut self, n: i64) -> Self {
        self.limit = Some(n);
        self
    }

    pub fn offset(mut self, n: i64) -> Self {
        self.offset = Some(n);
        self
    }

    /// Page-based limit/offset (1-based pages).
    pub fn page(self, page: i64, per_page: i64) -> Self {
        let page = page.max(1);
        self.limit(per_page).offset((page - 1) * per_page)
    }

    /// Raw SELECT list: `.select("id, title")`.
    pub fn select(mut self, columns: &str) -> Self {
        self.select = Some(columns.to_string());
        self
    }

    /// Raw JOIN clause: `.joins("INNER JOIN users ON users.id = posts.user_id")`.
    pub fn joins(mut self, clause: &str) -> Self {
        self.joins.push(clause.to_string());
        self
    }

    /// `INNER JOIN other ON other.id = table.foreign_key` (a `belongs_to` join).
    pub fn joins_belongs_to(self, other_table: &str, foreign_key: &str) -> Self {
        let clause = format!("INNER JOIN {other_table} ON {other_table}.id = {}.{foreign_key}", self.table);
        self.joins(&clause)
    }

    /// `INNER JOIN other ON other.foreign_key = table.id` (a `has_many` join).
    pub fn joins_has_many(self, other_table: &str, foreign_key: &str) -> Self {
        let clause = format!("INNER JOIN {other_table} ON {other_table}.{foreign_key} = {}.id", self.table);
        self.joins(&clause)
    }

    pub fn group(mut self, columns: &str) -> Self {
        self.group = Some(columns.to_string());
        self
    }

    pub fn having(mut self, sql: &str, params: impl IntoValues) -> Self {
        self.having = Some((sql.to_string(), params.into_values()));
        self
    }

    pub fn distinct(mut self) -> Self {
        self.distinct = true;
        self
    }

    /// `SELECT ... FOR UPDATE` (ignored on SQLite).
    pub fn lock(mut self) -> Self {
        self.lock = true;
        self
    }

    /// Apply a reusable scope function: `.scope(Post::published)`.
    pub fn scope(self, f: impl FnOnce(Self) -> Self) -> Self {
        f(self)
    }

    /// Conditionally apply a scope.
    pub fn scope_if(self, cond: bool, f: impl FnOnce(Self) -> Self) -> Self {
        if cond { f(self) } else { self }
    }

    fn where_sql(&self, d: Dialect, params: &mut Vec<Value>) -> String {
        if self.conds.is_empty() { String::new() } else { format!(" WHERE {}", render_conds(&self.conds, d, params)) }
    }

    fn from_sql(&self, d: Dialect, params: &mut Vec<Value>) -> String {
        let mut sql = format!(" FROM {}", d.quote(&self.table));
        for j in &self.joins {
            sql.push(' ');
            sql.push_str(j);
        }
        sql.push_str(&self.where_sql(d, params));
        if let Some(g) = &self.group {
            sql.push_str(&format!(" GROUP BY {g}"));
        }
        if let Some((h, hp)) = &self.having {
            params.extend(hp.iter().cloned());
            sql.push_str(&format!(" HAVING {h}"));
        }
        sql
    }

    fn tail_sql(&self, d: Dialect) -> String {
        let mut sql = String::new();
        if !self.order.is_empty() {
            sql.push_str(&format!(" ORDER BY {}", self.order.join(", ")));
        }
        match (self.limit, self.offset) {
            (Some(l), Some(o)) => sql.push_str(&format!(" LIMIT {l} OFFSET {o}")),
            (Some(l), None) => sql.push_str(&format!(" LIMIT {l}")),
            (None, Some(o)) => match d {
                Dialect::MySql => sql.push_str(&format!(" LIMIT 18446744073709551615 OFFSET {o}")),
                Dialect::Sqlite => sql.push_str(&format!(" LIMIT -1 OFFSET {o}")),
                Dialect::Postgres => sql.push_str(&format!(" OFFSET {o}")),
            },
            (None, None) => {}
        }
        if self.lock && d != Dialect::Sqlite {
            sql.push_str(" FOR UPDATE");
        }
        sql
    }

    /// The SELECT statement and its bind parameters (`to_sql`).
    pub fn to_sql(&self, d: Dialect) -> (String, Vec<Value>) {
        let mut params = Vec::new();
        let select = match &self.select {
            Some(s) => s.clone(),
            None if self.joins.is_empty() => "*".to_string(),
            None => format!("{}.*", d.quote(&self.table)),
        };
        let distinct = if self.distinct { "DISTINCT " } else { "" };
        let from = self.from_sql(d, &mut params);
        (format!("SELECT {distinct}{select}{from}{}", self.tail_sql(d)), params)
    }

    /// Raw result rows.
    pub async fn rows(&self, db: &Db) -> Result<Vec<Row>> {
        let (sql, params) = self.to_sql(db.dialect());
        db.fetch_all(&sql, &params).await
    }

    /// `relation.count`
    pub async fn count(&self, db: &Db) -> Result<i64> {
        let d = db.dialect();
        let mut params = Vec::new();
        let sql = if self.group.is_some() || self.distinct || self.limit.is_some() || self.offset.is_some() {
            let mut inner = self.clone();
            inner.order.clear();
            let (inner_sql, inner_params) = inner.to_sql(d);
            params = inner_params;
            format!("SELECT COUNT(*) FROM ({inner_sql}) AS subquery")
        } else {
            format!("SELECT COUNT(*){}", self.from_sql(d, &mut params))
        };
        db.scalar::<i64>(&sql, &params).await
    }

    /// `relation.exists?`
    pub async fn exists(&self, db: &Db) -> Result<bool> {
        let mut q = self.clone().select("1").limit(1);
        q.order.clear();
        Ok(!q.rows(db).await?.is_empty())
    }

    /// `relation.pluck(:column)`
    pub async fn pluck<T: FromValue>(&self, db: &Db, column: &str) -> Result<Vec<T>> {
        let q = self.clone().select(&db.dialect().quote(column));
        q.rows(db)
            .await?
            .into_iter()
            .map(|r| T::from_value(r.values.into_iter().next().unwrap_or(Value::Null)))
            .collect()
    }

    /// `relation.ids`
    pub async fn ids(&self, db: &Db) -> Result<Vec<i64>> {
        let col = format!("{}.id", self.table);
        self.pluck(db, &col).await
    }

    async fn aggregate(&self, db: &Db, func: &str, column: &str) -> Result<Value> {
        let mut q = self.clone().select(&format!("{func}({})", db.dialect().quote(column)));
        q.order.clear();
        Ok(q.rows(db).await?.into_iter().next().and_then(|r| r.values.into_iter().next()).unwrap_or(Value::Null))
    }

    /// `relation.sum(:column)` (0 when empty).
    pub async fn sum(&self, db: &Db, column: &str) -> Result<f64> {
        Ok(self.aggregate(db, "SUM", column).await?.as_f64().unwrap_or(0.0))
    }

    /// `relation.average(:column)`
    pub async fn average(&self, db: &Db, column: &str) -> Result<Option<f64>> {
        Ok(self.aggregate(db, "AVG", column).await?.as_f64())
    }

    /// `relation.minimum(:column)`
    pub async fn minimum<T: FromValue>(&self, db: &Db, column: &str) -> Result<Option<T>> {
        Option::<T>::from_value(self.aggregate(db, "MIN", column).await?)
    }

    /// `relation.maximum(:column)`
    pub async fn maximum<T: FromValue>(&self, db: &Db, column: &str) -> Result<Option<T>> {
        Option::<T>::from_value(self.aggregate(db, "MAX", column).await?)
    }

    /// `group(:column).count` -> `{value => count}`.
    pub async fn count_by(&self, db: &Db, column: &str) -> Result<Vec<(Value, i64)>> {
        let qc = db.dialect().quote(column);
        let mut q = self.clone().select(&format!("{qc}, COUNT(*)")).group(&qc);
        q.order.clear();
        Ok(q
            .rows(db)
            .await?
            .into_iter()
            .map(|r| {
                let mut it = r.values.into_iter();
                let k = it.next().unwrap_or(Value::Null);
                let c = it.next().and_then(|v| v.as_i64()).unwrap_or(0);
                (k, c)
            })
            .collect())
    }

    /// `relation.delete_all` – no callbacks. Returns affected rows.
    pub async fn delete_all(&self, db: &Db) -> Result<u64> {
        let d = db.dialect();
        let mut params = Vec::new();
        let sql = format!("DELETE FROM {}{}", d.quote(&self.table), self.where_sql(d, &mut params));
        Ok(db.execute(&sql, &params).await?.rows_affected)
    }

    /// `relation.update_all(column: value, ...)` – no validations or callbacks.
    pub async fn update_all(&self, db: &Db, changes: &[(&str, Value)]) -> Result<u64> {
        if changes.is_empty() {
            return Ok(0);
        }
        let d = db.dialect();
        let mut params = Vec::new();
        let sets = changes
            .iter()
            .map(|(c, v)| {
                if v.is_null() {
                    format!("{} = NULL", d.quote(c))
                } else {
                    params.push(v.clone());
                    format!("{} = ?", d.quote(c))
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!("UPDATE {} SET {sets}{}", d.quote(&self.table), self.where_sql(d, &mut params));
        Ok(db.execute(&sql, &params).await?.rows_affected)
    }
}

fn flip(order: &str) -> String {
    let upper = order.to_ascii_uppercase();
    if let Some(base) = upper.strip_suffix(" DESC").map(|_| &order[..order.len() - 5]) {
        format!("{base} ASC")
    } else if let Some(base) = upper.strip_suffix(" ASC").map(|_| &order[..order.len() - 4]) {
        format!("{base} DESC")
    } else {
        format!("{order} DESC")
    }
}

impl<M: ModelSchema> Query<M> {
    /// Load all matching records.
    pub async fn all(&self, db: &Db) -> Result<Vec<M>> {
        self.rows(db).await?.iter().map(M::from_row).collect()
    }

    /// Alias for [`Query::all`] (`relation.to_a`).
    pub async fn load(&self, db: &Db) -> Result<Vec<M>> {
        self.all(db).await
    }

    /// First record by primary key (or by the current ordering).
    pub async fn first(&self, db: &Db) -> Result<Option<M>> {
        let mut q = self.clone().limit(1);
        if q.order.is_empty() {
            q = q.order(&format!("{}.{} ASC", self.table, M::primary_key()));
        }
        Ok(q.all(db).await?.into_iter().next())
    }

    /// `first!` – first record or `RecordNotFound`.
    pub async fn first_or_err(&self, db: &Db) -> Result<M> {
        self.first(db).await?.ok_or_else(|| Error::RecordNotFound(M::model_name().to_string()))
    }

    /// Last record by primary key (or by the reversed ordering).
    pub async fn last(&self, db: &Db) -> Result<Option<M>> {
        let mut q = self.clone();
        if q.order.is_empty() {
            q = q.order(&format!("{}.{} ASC", self.table, M::primary_key()));
        }
        Ok(q.reverse_order().limit(1).all(db).await?.into_iter().next())
    }

    /// `take(n)` – up to `n` records without implicit ordering.
    pub async fn take(&self, db: &Db, n: i64) -> Result<Vec<M>> {
        self.clone().limit(n).all(db).await
    }

    /// Find by primary key within this relation.
    pub async fn find(&self, db: &Db, id: i64) -> Result<M> {
        let pk = format!("{}.{}", self.table, M::primary_key());
        self.clone()
            .where_eq(&pk, id)
            .first(db)
            .await?
            .ok_or_else(|| Error::RecordNotFound(format!("{} with '{}'={id}", M::model_name(), M::primary_key())))
    }

    /// `find_by(column: value)` within this relation.
    pub async fn find_by(&self, db: &Db, column: &str, value: impl ToValue) -> Result<Option<M>> {
        self.clone().where_eq(column, value).first(db).await
    }

    /// Paginate (1-based `page`).
    pub async fn paginate(&self, db: &Db, page: i64, per_page: i64) -> Result<Page<M>> {
        let per_page = per_page.max(1);
        let page = page.max(1);
        let mut counter = self.clone();
        counter.limit = None;
        counter.offset = None;
        let total = counter.count(db).await?;
        let items = self.clone().page(page, per_page).all(db).await?;
        Ok(Page { items, page, per_page, total, total_pages: ((total + per_page - 1) / per_page).max(1) })
    }

    /// Load records grouped by an integer column (used to preload `has_many` associations).
    pub async fn all_grouped_by(&self, db: &Db, column: &str) -> Result<HashMap<i64, Vec<M>>> {
        let mut out: HashMap<i64, Vec<M>> = HashMap::new();
        for row in self.rows(db).await? {
            if let Some(k) = row.get(column).and_then(Value::as_i64) {
                out.entry(k).or_default().push(M::from_row(&row)?);
            }
        }
        Ok(out)
    }

    /// Process records in batches of `size` (`find_in_batches`), ordered by primary key.
    pub async fn find_in_batches<F, Fut>(&self, db: &Db, size: i64, mut f: F) -> Result<()>
    where
        F: FnMut(Vec<M>) -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        let pk = format!("{}.{}", self.table, M::primary_key());
        let mut last_id: Option<i64> = None;
        loop {
            let mut q = self.clone().reorder(&format!("{pk} ASC")).limit(size);
            if let Some(id) = last_id {
                q = q.where_gt(&pk, id);
            }
            let batch = q.all(db).await?;
            if batch.is_empty() {
                return Ok(());
            }
            last_id = batch.last().and_then(|m| m.id());
            let done = (batch.len() as i64) < size;
            f(batch).await?;
            if done {
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_sql() {
        let q: Query<()> = Query::table("posts")
            .where_eq("published", true)
            .where_eq("deleted_at", Value::Null)
            .where_in("id", [1, 2])
            .filter("views > ?", [10])
            .order_desc("created_at")
            .limit(5)
            .offset(10);
        let (sql, params) = q.to_sql(Dialect::Sqlite);
        assert_eq!(
            sql,
            "SELECT * FROM \"posts\" WHERE \"published\" = ? AND \"deleted_at\" IS NULL AND \"id\" IN (?, ?) AND (views > ?) ORDER BY created_at DESC LIMIT 5 OFFSET 10"
        );
        assert_eq!(params, vec![Value::Bool(true), Value::Int(1), Value::Int(2), Value::Int(10)]);

        let q: Query<()> = Query::table("t").where_eq("a", 1).or(Query::table("t").where_eq("b", 2));
        assert_eq!(q.to_sql(Dialect::Postgres).0, "SELECT * FROM \"t\" WHERE ((\"a\" = ?) OR (\"b\" = ?))");
        let q: Query<()> = Query::table("t").where_in("id", Vec::<i64>::new());
        assert_eq!(q.to_sql(Dialect::Sqlite).0, "SELECT * FROM \"t\" WHERE 1=0");
        assert_eq!(flip("created_at DESC"), "created_at ASC");
        assert_eq!(flip("name"), "name DESC");
    }
}
