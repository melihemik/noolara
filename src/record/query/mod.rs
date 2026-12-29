//! A chainable query that runs when you ask for its results (`ActiveRecord::Relation`).

mod calculations;
mod finders;
mod relation;
mod sql;
mod writes;

pub use finders::Page;
pub(crate) use relation::{Owner, Relation};
pub use sql::Order;
pub(crate) use sql::{Condition, Expr, Join, JoinValue, KeyColumn, Sql, is_column, paired};

use super::associations::{AnyModel, Target};
use super::columns::split;
use super::db::Dialect;
use super::model::ModelSchema;
use super::value::{IntoValues, ToValue, Value};
use relation::With;
use sql::OrderBy;
use std::marker::PhantomData;
use std::ops::{Bound, RangeBounds};

/// A query for records of the model `M`.
///
/// Columns are given by name and values are bound as parameters, so neither can be used to
/// inject SQL. Methods that take SQL say so; never build that from user input.
///
/// ```no_run
/// # use noolara::prelude::*;
/// # #[derive(Model, Clone, Default, Serialize)]
/// # struct Post { id: Id, title: String, published: bool, comments: HasMany<Comment> }
/// # #[derive(Model, Clone, Default, Serialize)]
/// # struct Comment { id: Id, post_id: i64 }
/// # impl Model for Post {} impl Model for Comment {}
/// # async fn demo(db: &Db) -> noolara::Result<()> {
/// let posts = Post::query()
///     .where_eq("published", true)
///     .where_contains("title", "rust")
///     .order("created_at DESC")
///     .limit(10)
///     .includes("comments")
///     .all(db)
///     .await?;
/// # Ok(()) }
/// ```
pub struct Query<M> {
    /// In a box, because every method of the query takes and returns it.
    pub(crate) relation: Box<Relation>,
    _model: PhantomData<fn() -> M>,
}

impl<M> Clone for Query<M> {
    fn clone(&self) -> Self {
        Query { relation: self.relation.clone(), _model: PhantomData }
    }
}

impl<M> std::fmt::Debug for Query<M> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Query({:?})", self.relation)
    }
}

/// A part of a query, for [`Query::unscope`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Clause {
    Select,
    Distinct,
    From,
    Joins,
    Where,
    Group,
    Having,
    Order,
    Limit,
    Offset,
    Lock,
    Includes,
    With,
}

impl<M: ModelSchema> Query<M> {
    /// Every row of the model's table.
    pub(crate) fn of_model() -> Self {
        let mut relation = Relation::of(Target::of::<M>());
        if let Some((column, name)) = M::inheritance() {
            let of_model = relation.compare(column, "=", Value::from(name));
            relation.conditions.extend(of_model);
        }
        Query::from(relation)
    }

    /// Leave these records out (`excluding(post)`).
    pub fn excluding<'a>(self, records: impl IntoIterator<Item = &'a M>) -> Self {
        let keys: Vec<Value> = records.into_iter().map(M::id_value).filter(|key| !key.is_null()).collect();
        self.where_not_in(M::primary_key(), keys)
    }
}

impl Query<()> {
    /// Every row of a model's table, for those who don't have the type of the model.
    pub(crate) fn of(model: Target) -> Self {
        Query::from(Relation::of(model))
    }
}

impl<M> Query<M> {
    /// A query on any table, without a model's scopes.
    pub fn table(table: impl Into<String>) -> Self {
        Query::from(Relation::new(table.into()))
    }

    pub fn table_name(&self) -> &str {
        &self.relation.table
    }

    /// The SELECT statement and its parameters (`to_sql`).
    pub fn to_sql(&self, dialect: Dialect) -> (String, Vec<Value>) {
        self.relation.to_sql(dialect)
    }

    fn from(relation: Relation) -> Self {
        Query { relation: relation.into(), _model: PhantomData }
    }

    fn edit(mut self, change: impl FnOnce(&mut Relation)) -> Self {
        change(&mut self.relation);
        self
    }

    fn condition(self, condition: impl FnOnce(&mut Relation) -> Condition) -> Self {
        self.edit(|r| {
            let condition = condition(r);
            r.conditions.push(condition);
        })
    }

    fn compare(self, column: &str, op: &'static str, value: impl ToValue) -> Self {
        self.edit(|r| {
            let conditions = r.compare(column, op, value.to_value());
            r.conditions.extend(conditions);
        })
    }

    // ----- conditions -----------------------------------------------------

    /// `where(column: value)`. `None` finds the rows where the column is NULL.
    pub fn where_eq(self, column: &str, value: impl ToValue) -> Self {
        self.compare(column, "=", value)
    }

    /// `where.not(column: value)`. Like in SQL, rows where the column is NULL don't match.
    pub fn where_not(self, column: &str, value: impl ToValue) -> Self {
        self.compare(column, "!=", value)
    }

    pub fn where_gt(self, column: &str, value: impl ToValue) -> Self {
        self.compare(column, ">", value)
    }

    pub fn where_gte(self, column: &str, value: impl ToValue) -> Self {
        self.compare(column, ">=", value)
    }

    pub fn where_lt(self, column: &str, value: impl ToValue) -> Self {
        self.compare(column, "<", value)
    }

    pub fn where_lte(self, column: &str, value: impl ToValue) -> Self {
        self.compare(column, "<=", value)
    }

    /// Both ends are included.
    pub fn where_between(self, column: &str, low: impl ToValue, high: impl ToValue) -> Self {
        self.where_gte(column, low).where_lte(column, high)
    }

    /// `where(created_at: 1.week.ago..)`
    ///
    /// ```
    /// # use noolara::record::{Dialect, Query};
    /// let q: Query<()> = Query::table("posts").where_range("views", 10..100);
    /// assert!(q.to_sql(Dialect::Postgres).0.ends_with(r#"WHERE "views" >= ? AND "views" < ?"#));
    /// ```
    pub fn where_range<V: ToValue>(mut self, column: &str, range: impl RangeBounds<V>) -> Self {
        self = match range.start_bound() {
            Bound::Included(low) => self.where_gte(column, low),
            Bound::Excluded(low) => self.where_gt(column, low),
            Bound::Unbounded => self,
        };
        match range.end_bound() {
            Bound::Included(high) => self.where_lte(column, high),
            Bound::Excluded(high) => self.where_lt(column, high),
            Bound::Unbounded => self,
        }
    }

    /// `where(column: [a, b, c])`. A `None` among the values also finds NULL.
    pub fn where_in<V: ToValue>(self, column: &str, values: impl IntoIterator<Item = V>) -> Self {
        self.condition(|r| r.compare_list(column, values.into_iter().map(|v| v.to_value()), false))
    }

    pub fn where_not_in<V: ToValue>(self, column: &str, values: impl IntoIterator<Item = V>) -> Self {
        self.condition(|r| r.compare_list(column, values.into_iter().map(|v| v.to_value()), true))
    }

    /// Rows whose [list](super::ListItem) in a column has at least one of the values.
    ///
    /// ```
    /// # use noolara::record::{Dialect, Query};
    /// let q: Query<()> = Query::table("posts").where_has_any("tags", ["rust", "web"]);
    /// assert!(q.to_sql(Dialect::Postgres).0.ends_with(r#"WHERE ("tags" @> ? OR "tags" @> ?)"#));
    /// assert!(q.to_sql(Dialect::MySql).0.ends_with("WHERE JSON_OVERLAPS(`tags`, ?)"));
    /// ```
    ///
    /// On PostgreSQL, an [index](super::Schema::add_index) with `.using("gin")` makes this fast.
    pub fn where_has_any<V: ToValue>(self, column: &str, values: impl IntoIterator<Item = V>) -> Self {
        self.condition(|r| r.has(column, values.into_iter().map(|v| v.to_value()), false))
    }

    /// Rows whose list in a column has all of the values, among others.
    pub fn where_has_all<V: ToValue>(self, column: &str, values: impl IntoIterator<Item = V>) -> Self {
        self.condition(|r| r.has(column, values.into_iter().map(|v| v.to_value()), true))
    }

    pub fn where_null(self, column: &str) -> Self {
        self.where_eq(column, Value::Null)
    }

    pub fn where_not_null(self, column: &str) -> Self {
        self.where_not(column, Value::Null)
    }

    fn like(self, column: &str, pattern: String, ignore_case: bool, negated: bool) -> Self {
        self.condition(|r| r.like(column, pattern, ignore_case, negated))
    }

    /// `column LIKE pattern` with the wildcards `%` and `_`; `\` escapes them. Whether case
    /// matters depends on the database.
    pub fn where_like(self, column: &str, pattern: impl Into<String>) -> Self {
        self.like(column, pattern.into(), false, false)
    }

    pub fn where_not_like(self, column: &str, pattern: impl Into<String>) -> Self {
        self.like(column, pattern.into(), false, true)
    }

    /// LIKE that ignores case (`ILIKE` on PostgreSQL).
    pub fn where_ilike(self, column: &str, pattern: impl Into<String>) -> Self {
        self.like(column, pattern.into(), true, false)
    }

    /// Rows whose column contains the text, ignoring case. `%` and `_` in it have no special
    /// meaning, so it can come from a search box.
    pub fn where_contains(self, column: &str, text: impl AsRef<str>) -> Self {
        self.like(column, format!("%{}%", escape_like(text.as_ref())), true, false)
    }

    /// Like [`Query::where_contains`], at the start of the column.
    pub fn where_starts_with(self, column: &str, text: impl AsRef<str>) -> Self {
        self.like(column, format!("{}%", escape_like(text.as_ref())), true, false)
    }

    /// Like [`Query::where_contains`], at the end of the column.
    pub fn where_ends_with(self, column: &str, text: impl AsRef<str>) -> Self {
        self.like(column, format!("%{}", escape_like(text.as_ref())), true, false)
    }

    /// `where(user_id: User.active)`: the values come from another query, by default its
    /// primary keys (use [`Query::select`] for another column).
    pub fn where_in_query<N>(self, column: &str, query: Query<N>) -> Self {
        self.condition(|r| Condition::InQuery { column: r.resolve(column), query: r.nest_keys(*query.relation), negated: false })
    }

    pub fn where_not_in_query<N>(self, column: &str, query: Query<N>) -> Self {
        self.condition(|r| Condition::InQuery { column: r.resolve(column), query: r.nest_keys(*query.relation), negated: true })
    }

    /// `WHERE EXISTS (subquery)`; connect the two with
    /// `.filter("comments.post_id = posts.id", ())` on the inner query.
    pub fn where_exists<N>(self, query: Query<N>) -> Self {
        self.condition(|r| Condition::Exists { query: r.nest(*query.relation), negated: false })
    }

    pub fn where_not_exists<N>(self, query: Query<N>) -> Self {
        self.condition(|r| Condition::Exists { query: r.nest(*query.relation), negated: true })
    }

    /// Records that belong to this one, by the name of their association (`where(author: ada)`):
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # #[derive(Model, Clone, Default)] struct User { id: Id, name: String }
    /// # #[derive(Model, Clone, Default)] struct Post { id: Id, author_id: i64, author: BelongsTo<User> }
    /// # impl Model for User {} impl Model for Post {}
    /// # async fn demo(db: &Db, ada: User) -> noolara::Result<()> {
    /// let by_ada = Post::query().where_record("author", &ada).all(db).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// If they can belong to [several models](super::associations#parents-of-several-models), the one of
    /// the record matters, too.
    pub fn where_record<P: AnyModel>(self, association: &str, record: &P) -> Self {
        let record = record.record();
        self.edit(|r| r.belong_to(association, record.model(), record.key()))
    }

    /// Records that have at least one associated record (`where.associated(:comments)`).
    pub fn where_associated(self, association: &str) -> Self {
        self.condition(|r| r.associated(association, false))
    }

    /// Records without any associated record (`where.missing(:comments)`).
    pub fn where_missing(self, association: &str) -> Self {
        self.condition(|r| r.associated(association, true))
    }

    /// A condition in SQL with `?` placeholders:
    /// `.filter("price > ? AND stock > ?", values![10, 0])`.
    pub fn filter(self, sql: &str, params: impl IntoValues) -> Self {
        self.condition(|_| Condition::Raw(sql.to_string(), params.into_values()))
    }

    /// `(these conditions) OR (the other ones)`. Apart from the conditions, both queries have to
    /// be alike.
    pub fn or(self, other: Query<M>) -> Self {
        self.edit(|r| {
            let other = other.relation;
            if r.joins != other.joins || r.group != other.group || r.limit != other.limit || r.offset != other.offset {
                r.fail("both queries of an `or` need the same joins, group, limit and offset");
            }
            r.take_error(&other);
            let mine = std::mem::take(&mut r.conditions);
            r.conditions.push(Condition::Or(mine, other.conditions));
        })
    }

    /// `NOT (...)` around several conditions: `.not(|q| q.where_eq("a", 1).where_eq("b", 2))`.
    pub fn not(self, conditions: impl FnOnce(Query<M>) -> Query<M>) -> Self {
        let mut blank = self.clone();
        blank.relation.conditions.clear();
        let inner = conditions(blank).relation;
        self.edit(|r| {
            r.take_error(&inner);
            if !inner.conditions.is_empty() {
                r.conditions.push(Condition::Not(inner.conditions));
            }
        })
    }

    /// Negate all conditions so far (`invert_where`).
    pub fn invert_where(self) -> Self {
        self.edit(|r| {
            let conditions = std::mem::take(&mut r.conditions);
            if !conditions.is_empty() {
                r.conditions.push(Condition::Not(conditions));
            }
        })
    }

    /// Replace the conditions on a column (`rewhere`).
    pub fn rewhere(self, column: &str, value: impl ToValue) -> Self {
        self.unscope_where(column).where_eq(column, value)
    }

    /// Drop the conditions on a column (`unscope(where: :column)`).
    pub fn unscope_where(self, column: &str) -> Self {
        self.edit(|r| {
            let columns = r.resolve(column);
            let each = split(&columns);
            r.conditions.retain(|c| c.column().is_none_or(|column| column != columns && !each.contains(&column)));
        })
    }

    /// Take over the conditions, joins, order, ... of another query:
    /// `Post::query().joins("comments").merge(Comment::query().where_eq("approved", true))`.
    /// Its conditions replace those on the same column.
    pub fn merge<N>(self, other: Query<N>) -> Self {
        self.edit(|r| r.merge(*other.relation))
    }

    /// A query without results (`Post.none`).
    pub fn none(self) -> Self {
        self.condition(|_| Condition::Never)
    }

    // ----- order ----------------------------------------------------------

    /// `order("created_at DESC, id")`: columns and directions, checked, so that the order can
    /// come from a request. See [`Query::order_sql`] for anything else.
    pub fn order(self, clause: &str) -> Self {
        self.edit(|r| match Order::parse(clause) {
            Ok(terms) => terms.into_iter().for_each(|term| r.push_order(term)),
            Err(message) => r.fail(message),
        })
    }

    pub fn order_asc(self, column: &str) -> Self {
        self.order_by(Order::asc(column))
    }

    pub fn order_desc(self, column: &str) -> Self {
        self.order_by(Order::desc(column))
    }

    /// `.order_by(Order::desc("published_at").nulls_last())`
    pub fn order_by(self, order: Order) -> Self {
        self.edit(|r| r.push_order(order))
    }

    /// An ORDER BY term in SQL: `.order_sql("LENGTH(title) DESC", ())`.
    pub fn order_sql(self, sql: &str, params: impl IntoValues) -> Self {
        self.order_by(Order::new(OrderBy::Raw(sql.to_string(), params.into_values())))
    }

    pub fn order_random(self) -> Self {
        self.order_by(Order::new(OrderBy::Random))
    }

    /// The rows with these values, in the order of the values (`in_order_of(:status, [...])`).
    pub fn in_order_of<V: ToValue>(self, column: &str, values: impl IntoIterator<Item = V>) -> Self {
        let values: Vec<Value> = values.into_iter().map(|v| v.to_value()).collect();
        self.where_in(column, &values).order_by(Order::new(OrderBy::Values(column.to_string(), values)))
    }

    /// Replace the order.
    pub fn reorder(self, clause: &str) -> Self {
        self.unscope(Clause::Order).order(clause)
    }

    pub fn reverse_order(self) -> Self {
        self.edit(Relation::reverse_order)
    }

    // ----- which rows and columns -------------------------------------------

    pub fn limit(self, n: i64) -> Self {
        self.edit(|r| r.limit = Some(n.max(0) as u64))
    }

    pub fn offset(self, n: i64) -> Self {
        self.edit(|r| r.offset = Some(n.max(0) as u64))
    }

    /// Limit and offset for a page; the first one is 1.
    pub fn page(self, page: i64, per_page: i64) -> Self {
        self.limit(per_page).offset((page.max(1) - 1).saturating_mul(per_page.max(0)))
    }

    /// Columns or SQL expressions to select instead of the whole record; adds to what is
    /// selected already. A virtual attribute (`#[model(attribute)]`) is filled by a column of
    /// its name: `.select("posts.*, LENGTH(body) AS size")`.
    pub fn select(self, columns: &str) -> Self {
        self.edit(|r| {
            let columns = r.expressions(columns);
            r.select.extend(columns);
        })
    }

    /// Replace the selected columns.
    pub fn reselect(self, columns: &str) -> Self {
        self.unscope(Clause::Select).select(columns)
    }

    pub fn distinct(self) -> Self {
        self.edit(|r| r.distinct = true)
    }

    /// Columns or SQL expressions to group by.
    pub fn group(self, columns: &str) -> Self {
        self.edit(|r| {
            let columns = r.expressions(columns);
            r.group.extend(columns);
        })
    }

    /// Replace the columns to group by.
    pub fn regroup(self, columns: &str) -> Self {
        self.unscope(Clause::Group).group(columns)
    }

    /// `.group("user_id").having("COUNT(*) > ?", [5])`
    pub fn having(self, sql: &str, params: impl IntoValues) -> Self {
        self.edit(|r| r.having.push(Condition::Raw(sql.to_string(), params.into_values())))
    }

    /// Lock the rows until the transaction ends (`SELECT ... FOR UPDATE`). SQLite locks the
    /// whole database for a transaction anyway.
    pub fn lock(self) -> Self {
        self.lock_with("FOR UPDATE")
    }

    /// `.lock_with("FOR UPDATE SKIP LOCKED")`. With `FOR UPDATE NOWAIT` it's an
    /// [`Error::LockTimeout`](crate::Error::LockTimeout) if someone else has locked one of the rows.
    pub fn lock_with(self, sql: &str) -> Self {
        self.edit(|r| r.lock = Some(sql.to_string()))
    }

    // ----- other tables -----------------------------------------------------

    /// Join associations by name (`"user, comments.author"`), or a JOIN clause in SQL.
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # #[derive(Model, Clone, Default)] struct User { id: Id, name: String }
    /// # #[derive(Model, Clone, Default)] struct Post { id: Id, user_id: i64, user: BelongsTo<User> }
    /// # impl Model for User {} impl Model for Post {}
    /// let by_ada = Post::query().joins("user").where_eq("users.name", "Ada");
    /// ```
    ///
    /// A table that is part of the query already is joined under the association's name.
    pub fn joins(self, associations: &str) -> Self {
        if associations.split(',').all(|path| is_path(path.trim())) {
            self.join_all(associations, false)
        } else {
            self.join_sql(associations, ())
        }
    }

    /// Like [`Query::joins`], keeping records without an associated one (`left_outer_joins`).
    pub fn left_joins(self, associations: &str) -> Self {
        self.join_all(associations, true)
    }

    fn join_all(self, associations: &str, left: bool) -> Self {
        self.edit(|r| {
            for path in associations.split(',') {
                r.join_association(path.trim(), left);
            }
        })
    }

    /// A JOIN clause with parameters:
    /// `.join_sql("LEFT JOIN likes ON likes.post_id = posts.id AND likes.user_id = ?", [user.id])`.
    pub fn join_sql(self, sql: &str, params: impl IntoValues) -> Self {
        self.edit(|r| r.joins.push(Join::Raw(sql.to_string(), params.into_values())))
    }

    /// Load associations together with the records, one query for each instead of one per
    /// record (`includes(:user, comments: :author)`): `.includes("user, comments.author")`.
    pub fn includes(self, associations: &str) -> Self {
        self.edit(|r| r.includes.extend(associations.split(',').map(str::trim).filter(|p| !p.is_empty()).map(String::from)))
    }

    /// Read from a subquery that goes by the name of the table (`from(subquery, :posts)`).
    pub fn from_query<N>(self, query: Query<N>) -> Self {
        self.edit(|r| r.from = Some(r.nest(*query.relation)))
    }

    /// A common table expression: `WITH name AS (query)`.
    pub fn with<N>(self, name: &str, query: Query<N>) -> Self {
        self.edit(|r| {
            let query = r.nest(*query.relation);
            r.with.push(With::Query(name.to_string(), query));
        })
    }

    /// A common table expression in SQL.
    pub fn with_sql(self, name: &str, sql: &str, params: impl IntoValues) -> Self {
        self.edit(|r| r.with.push(With::Raw(name.to_string(), sql.to_string(), params.into_values(), false)))
    }

    /// A common table expression that may refer to itself, to walk a tree:
    ///
    /// ```
    /// # use noolara::record::{Dialect, Query};
    /// let subtree: Query<()> = Query::table("categories")
    ///     .with_recursive(
    ///         "tree",
    ///         "SELECT id FROM categories WHERE id = ?
    ///          UNION ALL SELECT c.id FROM categories c JOIN tree ON c.parent_id = tree.id",
    ///         [1],
    ///     )
    ///     .filter("id IN (SELECT id FROM tree)", ());
    /// # assert!(subtree.to_sql(Dialect::Postgres).0.starts_with("WITH RECURSIVE \"tree\" AS (SELECT id"));
    /// ```
    pub fn with_recursive(self, name: &str, sql: &str, params: impl IntoValues) -> Self {
        self.edit(|r| r.with.push(With::Raw(name.to_string(), sql.to_string(), params.into_values(), true)))
    }

    // ----- composition ------------------------------------------------------

    /// Apply a reusable part of a query: `.scope(Post::published)`.
    pub fn scope(self, scope: impl FnOnce(Self) -> Self) -> Self {
        scope(self)
    }

    /// Apply a scope if a condition holds.
    pub fn scope_if(self, condition: bool, scope: impl FnOnce(Self) -> Self) -> Self {
        if condition { scope(self) } else { self }
    }

    /// Apply a scope if there is a value, for optional filters:
    /// `.scope_some(c.param("q"), |posts, q| posts.where_contains("title", q))`.
    pub fn scope_some<T>(self, value: Option<T>, scope: impl FnOnce(Self, T) -> Self) -> Self {
        match value {
            Some(value) => scope(self, value),
            None => self,
        }
    }

    /// Remove a part of the query (`unscope(:order)`).
    pub fn unscope(self, clause: Clause) -> Self {
        self.edit(|r| match clause {
            Clause::Select => r.select.clear(),
            Clause::Distinct => r.distinct = false,
            Clause::From => r.from = None,
            Clause::Joins => r.joins.clear(),
            Clause::Where => r.conditions.clear(),
            Clause::Group => r.group.clear(),
            Clause::Having => r.having.clear(),
            Clause::Order => r.order.clear(),
            Clause::Limit => r.limit = None,
            Clause::Offset => r.offset = None,
            Clause::Lock => r.lock = None,
            Clause::Includes => r.includes.clear(),
            Clause::With => r.with.clear(),
        })
    }

    /// Add a comment to the statement, to recognize it in the database's logs. The setting
    /// `database.query_tags` says something about every statement.
    pub fn annotate(self, comment: &str) -> Self {
        self.edit(|r| r.comments.push(comment.to_string()))
    }

    /// Tell the database how to find the rows, or how long that may take:
    /// `.optimizer_hints("MAX_EXECUTION_TIME(5000) NO_INDEX_MERGE(posts)")`. MySQL listens to them,
    /// and PostgreSQL does with the extension `pg_hint_plan`.
    pub fn optimizer_hints(self, hints: &str) -> Self {
        self.edit(|r| r.hints.push(hints.to_string()))
    }
}

/// `comments` or `comments.author`.
fn is_path(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '.')
}

/// Give `%`, `_` and `\` their literal meaning in a LIKE pattern (`sanitize_sql_like`).
pub(crate) fn escape_like(text: &str) -> String {
    text.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::values;

    fn posts() -> Query<()> {
        Query::table("posts")
    }

    fn sql(query: Query<()>) -> String {
        query.to_sql(Dialect::Postgres).0
    }

    /// What comes after `SELECT "posts".* FROM "posts"`.
    fn tail(query: Query<()>) -> String {
        sql(query).strip_prefix(r#"SELECT "posts".* FROM "posts" "#).expect("a plain query on posts").to_string()
    }

    #[test]
    fn conditions() {
        let query = posts()
            .where_eq("published", true)
            .where_null("deleted_at")
            .where_in("id", [1, 2])
            .filter("views > ?", [10])
            .order_desc("created_at")
            .limit(5)
            .offset(10);
        let (sql, params) = query.to_sql(Dialect::Postgres);
        assert_eq!(
            sql,
            "SELECT \"posts\".* FROM \"posts\" WHERE \"published\" = ? AND \"deleted_at\" IS NULL AND \"id\" IN (?, ?) \
             AND (views > ?) ORDER BY \"created_at\" DESC LIMIT 5 OFFSET 10"
        );
        assert_eq!(params, values![true, 1, 2, 10]);

        assert_eq!(tail(posts().where_eq("a", 1).or(posts().where_eq("b", 2))), r#"WHERE (("a" = ?) OR ("b" = ?))"#);
        assert_eq!(tail(posts().where_in("id", Vec::<i64>::new())), "WHERE 1=0");
        assert_eq!(tail(posts().where_not_in("id", [Some(1), None])), r#"WHERE ("id" IS NOT NULL AND "id" NOT IN (?))"#);
        assert_eq!(tail(posts().where_gt("id", None::<i64>)), "WHERE 1=0");
        assert_eq!(tail(posts().not(|q| q.where_eq("a", 1).where_eq("b", 2))), r#"WHERE NOT ("a" = ? AND "b" = ?)"#);
        assert_eq!(tail(posts().where_eq("a", 1).rewhere("a", 2)), r#"WHERE "a" = ?"#);
        assert_eq!(tail(posts().where_range("a", ..=5)), r#"WHERE "a" <= ?"#);
        let (_, params) = posts().where_contains("title", "100%_").to_sql(Dialect::Postgres);
        assert_eq!(params, values!["%100\\%\\_%"]);
    }

    #[test]
    fn mistakes_are_kept_for_later() {
        assert!(posts().order("id; DROP TABLE posts").relation.error.is_some());
        assert!(posts().or(posts().limit(1)).relation.error.is_some());
        assert!(posts().order_sql("LENGTH(title)", ()).reverse_order().relation.error.is_some());
        assert!(posts().joins("comments").relation.error.unwrap().contains("no association `comments`"));
        let broken = posts().order("(SELECT 1)");
        assert!(posts().where_in_query("id", broken).relation.error.is_some());
    }

    #[test]
    fn subqueries_and_common_tables() {
        let users: Query<()> = Query::table("users").where_eq("active", true);
        assert_eq!(
            tail(posts().where_in_query("user_id", users.clone())),
            r#"WHERE "user_id" IN (SELECT "users"."id" FROM "users" WHERE "active" = ?)"#
        );
        assert_eq!(
            sql(posts().with("people", users.clone()).filter("user_id IN (SELECT id FROM people)", ())),
            r#"WITH "people" AS (SELECT "users".* FROM "users" WHERE "active" = ?) SELECT "posts".* FROM "posts" WHERE (user_id IN (SELECT id FROM people))"#
        );
        assert_eq!(
            sql(posts().from_query(posts().limit(3)).where_eq("a", 1)),
            r#"SELECT "posts".* FROM (SELECT "posts".* FROM "posts" LIMIT 3) AS "posts" WHERE "a" = ?"#
        );
        assert_eq!(
            tail(posts().join_sql("JOIN likes ON likes.user_id = ?", [1]).merge(users)),
            r#"JOIN likes ON likes.user_id = ? WHERE "active" = ?"#
        );
    }

    #[test]
    fn order_and_comments() {
        assert_eq!(tail(posts().order("a DESC, b").reverse_order()), r#"ORDER BY "a" ASC, "b" DESC"#);
        assert_eq!(tail(posts().order("a").reorder("b")), r#"ORDER BY "b" ASC"#);
        assert_eq!(
            tail(posts().in_order_of("s", ["x", "y"])),
            r#"WHERE "s" IN (?, ?) ORDER BY CASE "s" WHEN ? THEN 0 WHEN ? THEN 1 ELSE 2 END ASC"#
        );
        assert_eq!(tail(posts().annotate("why? */ DROP TABLE posts")), "/* why? * / DROP TABLE posts */");
        assert_eq!(tail(posts().annotate("**// DROP TABLE posts").annotate("/*/")), "/* ** // DROP TABLE posts */ /* / * / */");
        let hinted = posts().distinct().optimizer_hints("SeqScan(posts)").optimizer_hints("*/ Parallel(posts 4)");
        assert_eq!(sql(hinted), r#"SELECT /*+ SeqScan(posts) * / Parallel(posts 4) */ DISTINCT "posts".* FROM "posts""#);
        assert_eq!(sql(posts().select("id").select("title")), r#"SELECT "id", "title" FROM "posts""#);
        assert_eq!(tail(posts().group("a, b").regroup("c")), r#"GROUP BY "c""#);
    }
}
