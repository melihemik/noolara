//! Counting and other aggregates, for all rows or by group.

use super::{Expr, Order, Query, Relation, Sql};
use crate::error::{Error, Result};
use crate::record::columns::{is_list, split};
use crate::record::db::{Db, FromRow, Row};
use crate::record::value::{FromValue, Value};

/// `SUM(column)`, given a column or an SQL expression.
fn call(function: &str, column: &Expr) -> Expr {
    match column {
        Expr::Column(name) | Expr::Text(name) => Expr::Column(format!("{function}({name})")),
        Expr::Raw(sql) => Expr::Raw(format!("{function}({sql})")),
    }
}

impl Relation {
    /// Whether the rows have to be determined first, before anything is computed from them.
    fn is_limited(&self) -> bool {
        self.limit.is_some() || self.offset.is_some() || self.distinct || !self.group.is_empty()
    }

    async fn calculate(&self, db: &Db, function: &str, column: Expr) -> Result<Value> {
        self.check()?;
        let mut rows = self.clone();
        rows.lock = None;
        if rows.limit.is_none() && rows.offset.is_none() {
            rows.order.clear();
        }
        if !self.is_limited() {
            rows.select = vec![call(function, &column)];
            return Ok(first_value(rows.rows(db).await?));
        }
        let mut sql = Sql::of(db);
        sql.push("SELECT ").push(function).push("(noolara_value) FROM (");
        let mut inner = Sql::new(db.dialect());
        column.write(&mut inner);
        let (text, params) = inner.finish();
        debug_assert!(params.is_empty());
        rows.select = vec![Expr::Raw(format!("{text} AS noolara_value"))];
        rows.write_select(&mut sql);
        sql.push(") AS noolara_rows");
        let (sql, params) = sql.finish();
        db.scalar(&sql, &params).await
    }

    /// A column, or an SQL expression, to compute something with.
    fn operand(&self, column: &str, needs_only_equality: bool) -> Result<Expr> {
        if let Some(problem) = self.encryption_problem(column, needs_only_equality) {
            return Err(Error::msg(problem));
        }
        let mut parts = self.expressions(column);
        Ok(if parts.len() == 1 { parts.remove(0) } else { Expr::Raw(column.to_string()) })
    }

    /// The number of different values in several columns. Those that have nothing in one of them
    /// don't count, like NULL in `COUNT(DISTINCT title)`.
    async fn count_combinations(mut self, db: &Db, columns: &str) -> Result<i64> {
        self.lock = None;
        self.select.clear();
        let mut names = Vec::new();
        for (i, column) in split(columns).into_iter().enumerate() {
            if let Some(problem) = self.encryption_problem(column, true) {
                return Err(Error::msg(problem));
            }
            names.push(format!("noolara_value_{i}"));
            self.select.push(Expr::Raw(format!("{} AS noolara_value_{i}", db.dialect().quote(&self.resolve(column)))));
        }
        let (rows, params) = self.sql_for(db)?;
        let (names, is_complete) = (names.join(", "), names.join(" IS NOT NULL AND "));
        let different = format!("SELECT DISTINCT {names} FROM ({rows}) AS noolara_rows WHERE {is_complete} IS NOT NULL");
        db.scalar(&format!("SELECT COUNT(*) FROM ({different}) AS noolara_values"), &params).await
    }

    async fn compute(&self, db: &Db, function: &str, column: &str) -> Result<Value> {
        self.calculate(db, function, self.operand(column, false)?).await
    }
}

fn first_value(rows: Vec<Row>) -> Value {
    rows.into_iter().next().and_then(|row| row.into_values().into_iter().next()).unwrap_or_default()
}

impl<M> Query<M> {
    /// The number of rows. With `distinct`, joined tables don't count a record twice.
    pub async fn count(&self, db: &Db) -> Result<i64> {
        let r = &self.relation;
        r.check()?;
        if r.distinct && r.select.is_empty() && r.model.is_some() && r.group.is_empty() && r.limit.is_none() && r.offset.is_none() {
            return self.count_distinct(db, r.primary_key).await;
        }
        let mut rows = r.clone();
        rows.lock = None;
        if rows.limit.is_none() && rows.offset.is_none() {
            rows.order.clear();
        }
        if !r.is_limited() {
            rows.select = vec![Expr::Raw("COUNT(*)".into())];
            return i64::from_value(first_value(rows.rows(db).await?));
        }
        if !rows.distinct {
            // The columns don't matter, and grouped rows may not have any but the grouped ones.
            rows.select = vec![Expr::Raw("1 AS one".into())];
        }
        let (sql, params) = rows.sql_for(db)?;
        db.scalar(&format!("SELECT COUNT(*) FROM ({sql}) AS noolara_rows"), &params).await
    }

    /// The number of different values of a column, or of several (`"title, author"`).
    pub async fn count_distinct(&self, db: &Db, column: &str) -> Result<i64> {
        let mut query = self.relation.clone();
        query.distinct = false;
        if is_list(column) {
            return query.count_combinations(db, column).await;
        }
        let column = match query.operand(column, true)? {
            Expr::Column(name) => Expr::Raw(db.dialect().quote(&name)),
            raw => raw,
        };
        if query.is_limited() {
            let Expr::Raw(sql) = column else { unreachable!("turned into SQL above") };
            query.select = vec![Expr::Raw(format!("{sql} AS noolara_value"))];
            let (sql, params) = query.sql_for(db)?;
            return db.scalar(&format!("SELECT COUNT(DISTINCT noolara_value) FROM ({sql}) AS noolara_rows"), &params).await;
        }
        i64::from_value(query.calculate(db, "COUNT", Expr::Raw(format!("DISTINCT {}", as_sql(&column)))).await?)
    }

    /// The sum of a column (or of an SQL expression such as `price * quantity`); 0 without rows.
    pub async fn sum<T: FromValue>(&self, db: &Db, column: &str) -> Result<T> {
        let sum = self.relation.compute(db, "SUM", column).await?;
        T::from_value(if sum.is_null() { Value::Int(0) } else { sum })
    }

    pub async fn average<T: FromValue>(&self, db: &Db, column: &str) -> Result<Option<T>> {
        optional(self.relation.compute(db, "AVG", column).await?)
    }

    pub async fn minimum<T: FromValue>(&self, db: &Db, column: &str) -> Result<Option<T>> {
        optional(self.relation.compute(db, "MIN", column).await?)
    }

    pub async fn maximum<T: FromValue>(&self, db: &Db, column: &str) -> Result<Option<T>> {
        optional(self.relation.compute(db, "MAX", column).await?)
    }

    /// The number of rows for each value of a column (`group(:status).count`), or of several:
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # #[derive(Model, Clone, Default)] struct Post { id: Id, status: String, user_id: i64 }
    /// # impl Model for Post {}
    /// # async fn demo(db: &Db) -> noolara::Result<()> {
    /// for (status, posts) in Post::query().count_by::<String>(db, "status").await? {
    ///     println!("{status}: {posts}");
    /// }
    /// let top = Post::query().order_sql("COUNT(*) DESC", ()).limit(3).count_by::<(i64, String)>(db, "user_id, status").await?;
    /// # Ok(()) }
    /// ```
    ///
    /// The groups are sorted by value unless the query has an order.
    pub async fn count_by<K: FromRow>(&self, db: &Db, columns: &str) -> Result<Vec<(K, i64)>> {
        self.by(db, columns, "COUNT(*)".into()).await
    }

    /// The sum of a column for each value of another (`group(:user_id).sum(:amount)`).
    pub async fn sum_by<K: FromRow, V: FromValue>(&self, db: &Db, columns: &str, column: &str) -> Result<Vec<(K, V)>> {
        self.by(db, columns, self.call("SUM", column, db)?).await
    }

    pub async fn average_by<K: FromRow, V: FromValue>(&self, db: &Db, columns: &str, column: &str) -> Result<Vec<(K, V)>> {
        self.by(db, columns, self.call("AVG", column, db)?).await
    }

    pub async fn minimum_by<K: FromRow, V: FromValue>(&self, db: &Db, columns: &str, column: &str) -> Result<Vec<(K, V)>> {
        self.by(db, columns, self.call("MIN", column, db)?).await
    }

    pub async fn maximum_by<K: FromRow, V: FromValue>(&self, db: &Db, columns: &str, column: &str) -> Result<Vec<(K, V)>> {
        self.by(db, columns, self.call("MAX", column, db)?).await
    }

    fn call(&self, function: &str, column: &str, db: &Db) -> Result<String> {
        let mut sql = Sql::new(db.dialect());
        call(function, &self.relation.operand(column, false)?).write(&mut sql);
        Ok(sql.finish().0)
    }

    async fn by<K: FromRow, V: FromValue>(&self, db: &Db, columns: &str, value: String) -> Result<Vec<(K, V)>> {
        let mut query = Relation::clone(&self.relation);
        query.lock = None;
        if let Some(problem) = Expr::parse(columns).iter().find_map(|column| query.encryption_problem(as_sql(column), true)) {
            return Err(Error::msg(problem));
        }
        query.group = query.expressions(columns);
        query.select = query.group.clone();
        query.select.push(Expr::Raw(value));
        let grouped = Query::<M>::from(query);
        let query = if grouped.relation.order.is_empty() { grouped.order_by_groups() } else { grouped };
        let split = |row: Row| {
            let columns = row.columns().to_vec();
            let mut values = row.into_values();
            let value = V::from_value(values.pop().unwrap_or_default())?;
            Ok((K::from_row(Row::new(columns[..values.len()].into(), values))?, value))
        };
        query.rows(db).await?.into_iter().map(split).collect()
    }

    fn order_by_groups(mut self) -> Self {
        let groups = self.relation.group.clone();
        for group in groups {
            self = match group {
                Expr::Column(name) | Expr::Text(name) => self.edit(|r| r.order.push(Order::asc(name))),
                Expr::Raw(sql) => self.order_sql(&sql, ()),
            };
        }
        self
    }
}

fn as_sql(expression: &Expr) -> &str {
    match expression {
        Expr::Raw(sql) | Expr::Column(sql) | Expr::Text(sql) => sql,
    }
}

fn optional<T: FromValue>(value: Value) -> Result<Option<T>> {
    if value.is_null() { Ok(None) } else { T::from_value(value).map(Some) }
}
