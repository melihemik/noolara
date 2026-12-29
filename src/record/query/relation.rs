//! The untyped half of a [`Query`](super::Query): its clauses and their rendering as SQL.

use super::sql::{Condition, Expr, Join, JoinValue, KeyColumn, Order, OrderBy, Sql, paired};
use crate::error::{Error, Result};
use crate::record::associations::{Association, AssociationKind, Link, Target, Through};
use crate::record::columns::{is_list, pairs, qualified, split};
use crate::record::db::{Db, Dialect, Row};
use crate::record::encryption::{conceal, is_deterministic};
use crate::record::value::Value;

/// A common table expression (`WITH name AS (...)`).
#[derive(Debug, Clone)]
pub(crate) enum With {
    Query(String, Box<Relation>),
    Raw(String, String, Vec<Value>, bool),
}

/// How the records of a collection (`post.comments`) are connected to the record it belongs to.
#[derive(Debug, Clone)]
pub(crate) enum Owner {
    /// Columns of theirs hold its key (and its type, if the association is polymorphic).
    Columns(Vec<String>),
    /// Rows of a join table.
    Link(Box<Link>),
}

/// Wherever there is a column in here, there can also be a [list](crate::record::columns) of them.
#[derive(Clone)]
pub(crate) struct Relation {
    pub table: String,
    pub primary_key: &'static str,
    /// What is known about the table, if it has a model.
    pub model: Option<Target>,
    pub with: Vec<With>,
    pub select: Vec<Expr>,
    pub distinct: bool,
    pub from: Option<Box<Relation>>,
    pub joins: Vec<Join>,
    pub conditions: Vec<Condition>,
    pub group: Vec<Expr>,
    pub having: Vec<Condition>,
    pub order: Vec<Order>,
    pub limit: Option<u64>,
    pub offset: Option<u64>,
    pub lock: Option<String>,
    pub hints: Vec<String>,
    pub comments: Vec<String>,
    /// Associations to load with the records.
    pub includes: Vec<String>,
    pub owner: Option<Owner>,
    /// A mistake made while building the query, reported when it runs.
    pub error: Option<String>,
}

impl std::fmt::Debug for Relation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (sql, params) = self.to_sql(Dialect::Sqlite);
        write!(f, "{sql} {params:?}")
    }
}

impl Relation {
    pub fn new(table: String) -> Self {
        Relation {
            table,
            primary_key: "id",
            model: None,
            with: Vec::new(),
            select: Vec::new(),
            distinct: false,
            from: None,
            joins: Vec::new(),
            conditions: Vec::new(),
            group: Vec::new(),
            having: Vec::new(),
            order: Vec::new(),
            limit: None,
            offset: None,
            lock: None,
            hints: Vec::new(),
            comments: Vec::new(),
            includes: Vec::new(),
            owner: None,
            error: None,
        }
    }

    pub fn of(model: Target) -> Self {
        Relation { primary_key: (model.primary_key)(), model: Some(model), ..Relation::new((model.table)().to_string()) }
    }

    pub fn fail(&mut self, message: impl Into<String>) {
        self.error.get_or_insert(message.into());
    }

    pub fn take_error(&mut self, other: &Relation) {
        if let Some(message) = &other.error {
            self.fail(message);
        }
    }

    pub fn check(&self) -> Result<()> {
        self.error.as_ref().map_or(Ok(()), |message| Err(Error::msg(message)))
    }

    /// Run the query.
    pub async fn rows(&self, db: &Db) -> Result<Vec<Row>> {
        let (sql, params) = self.sql_for(db)?;
        let mut rows = db.fetch_all(&sql, &params).await?;
        self.decrypt(db, &mut rows)?;
        Ok(rows)
    }

    /// The statement as the database gets it.
    pub fn sql_for(&self, db: &Db) -> Result<(String, Vec<Value>)> {
        self.check()?;
        let mut sql = Sql::of(db);
        self.write_select(&mut sql);
        Ok(sql.finish())
    }

    /// Which columns of a result are encrypted.
    fn encrypted(&self, columns: &[String]) -> Vec<usize> {
        // Unless there is something like `posts.*`, each column belongs to an expression.
        let is_listed = self.select.len() == columns.len();
        let is_encrypted = |(i, name): &(usize, &String)| match self.select.get(*i) {
            Some(Expr::Column(column)) if is_listed && !column.ends_with('*') => self.encryption(column).is_some(),
            _ => self.encryption(name).is_some(),
        };
        columns.iter().enumerate().filter(is_encrypted).map(|(i, _)| i).collect()
    }

    fn decrypt(&self, db: &Db, rows: &mut [Row]) -> Result<()> {
        let encrypted = rows.first().map_or_else(Vec::new, |row| self.encrypted(row.columns()));
        if encrypted.is_empty() {
            return Ok(());
        }
        let encryption = db.encryption_or_err()?;
        rows.iter_mut().try_for_each(|row| encrypted.iter().try_for_each(|i| row.change(*i, |value| encryption.decrypt(value))))
    }

    /// The names of the table's columns, when known.
    fn columns(&self) -> &'static [&'static str] {
        self.model.map_or(&[], |model| (model.columns)())
    }

    /// `title` becomes `posts.title` when it is a known column, so joins don't make it ambiguous.
    pub fn resolve(&self, column: &str) -> String {
        let resolve = |column: &str| match self.columns().contains(&column) {
            true => format!("{}.{column}", self.table),
            false => column.to_string(),
        };
        if is_list(column) { crate::record::columns::map(column, resolve) } else { resolve(column) }
    }

    pub fn primary_key_column(&self) -> String {
        qualified(&self.table, self.primary_key)
    }

    /// The primary key, for a list of what is selected.
    fn primary_key_expressions(&self) -> Vec<Expr> {
        split(&self.primary_key_column()).into_iter().map(|column| Expr::Column(column.to_string())).collect()
    }

    /// The name of one of this table's own columns, given either way (`title`, `posts.title`).
    pub fn own_column<'a>(&self, column: &'a str) -> Option<&'a str> {
        let name = match column.rsplit_once('.') {
            Some((table, name)) if table == self.table => name,
            Some(_) => return None,
            None => column,
        };
        self.columns().contains(&name).then_some(name)
    }

    /// The model that a column belongs to, and its name without the table: one of this table, or
    /// of one that associations lead to (`comments.body`).
    fn field<'a>(&self, column: &'a str) -> Option<(Target, &'a str)> {
        let model = self.model?;
        if let Some(name) = self.own_column(column) {
            return Some((model, name));
        }
        let (table, name) = column.rsplit_once('.')?;
        model.find(table).filter(|model| (model.columns)().contains(&name)).map(|model| (model, name))
    }

    /// Whether a column is encrypted deterministically, if it's encrypted.
    fn encryption(&self, column: &str) -> Option<bool> {
        self.field(column).and_then(|(model, name)| is_deterministic((model.encrypted)(), name))
    }

    /// Why the database can't do something with a column: it doesn't see more of encrypted values
    /// than whether they are the same, if at all.
    pub fn encryption_problem(&self, column: &str, needs_only_equality: bool) -> Option<String> {
        match self.encryption(column)? {
            _ if !needs_only_equality => {
                Some(format!("`{column}` is encrypted: the database can only tell whether it's equal to something"))
            }
            true => None,
            false => Some(format!("`{column}` is encrypted differently each time, only #[encrypts(deterministic)] lets it be compared")),
        }
    }

    fn check_encryption(&mut self, column: &str, needs_only_equality: bool) {
        for column in split(column) {
            if let Some(problem) = self.encryption_problem(column, needs_only_equality) {
                self.fail(problem);
            }
        }
    }

    /// A value in the type of the column; `None` for text that isn't one (`id = 'abc'`), and an
    /// error if the number of values isn't the one of the columns.
    pub fn convert(&self, column: &str, value: Value) -> Result<Option<Value>> {
        if matches!(value, Value::Null | Value::Secret(_)) {
            return Ok(Some(value));
        }
        let is_text = matches!(value, Value::Text(_));
        if is_list(column) {
            let parts = match pairs(column, value) {
                Ok(parts) => parts.into_iter().map(|(column, value)| self.convert(column, value)),
                Err(_) if is_text => return Ok(None),
                Err(error) => return Err(error),
            };
            return Ok(parts.collect::<Result<Option<Vec<_>>>>()?.map(Value::Tuple));
        }
        let Some((model, name)) = self.field(column) else { return Ok(Some(value)) };
        let value = match (model.cast)(name, value.clone()) {
            Ok(value) => value,
            Err(_) if is_text => return Ok(None),
            Err(_) if matches!(value, Value::Tuple(_)) => {
                return Err(Error::msg(format!("`{column}` is one column, but `{value}` are the values of several")));
            }
            Err(_) => value,
        };
        Ok(Some(conceal((model.encrypted)(), name, value)))
    }

    /// The same while building a query.
    fn converted(&mut self, column: &str, value: Value) -> Option<Value> {
        self.convert(column, value).unwrap_or_else(|error| {
            self.fail(error.to_string());
            None
        })
    }

    pub fn compare(&mut self, column: &str, op: &'static str, value: Value) -> Vec<Condition> {
        if !value.is_null() {
            self.check_encryption(column, matches!(op, "=" | "!="));
        }
        let value = match self.converted(column, value) {
            Some(value) => value,
            // Everything that has a value differs from something it can't be.
            None if op == "!=" => Value::Null,
            None => return vec![Condition::Never],
        };
        let column = self.resolve(column);
        if op == "=" { Condition::equal(column, value) } else { vec![Condition::Compare { column, op, value }] }
    }

    pub fn compare_list(&mut self, column: &str, values: impl Iterator<Item = Value>, negated: bool) -> Condition {
        self.check_encryption(column, true);
        let values = values.filter_map(|v| self.converted(column, v)).collect();
        Condition::In { column: self.resolve(column), values, negated }
    }

    /// Look for values in the list of a column. One that can't be in such a list isn't.
    pub fn has(&mut self, column: &str, values: impl Iterator<Item = Value>, all: bool) -> Condition {
        self.check_encryption(column, false);
        let mut found = Vec::new();
        for value in values {
            let list = Value::Json([value.to_json()].into_iter().collect());
            let list = self.field(column).map_or(Ok(list.clone()), |(model, name)| (model.cast)(name, list));
            match list {
                Ok(Value::Json(serde_json::Value::Array(items))) => found.extend(items),
                Ok(Value::Null) => {}
                _ if all => return Condition::Never,
                _ => {}
            }
        }
        Condition::Has { column: self.resolve(column), values: found, all }
    }

    pub fn like(&mut self, column: &str, pattern: String, ignore_case: bool, negated: bool) -> Condition {
        self.check_encryption(column, false);
        Condition::Like { column: self.resolve(column), pattern, ignore_case, negated }
    }

    /// Parse the columns of a SELECT or GROUP BY list.
    pub fn expressions(&self, list: &str) -> Vec<Expr> {
        let resolve = |e| match e {
            Expr::Column(name) => Expr::Column(self.resolve(&name)),
            raw => raw,
        };
        Expr::parse(list).into_iter().map(resolve).collect()
    }

    pub fn push_order(&mut self, order: Order) {
        for mut order in order.of_each_column() {
            if let OrderBy::Column(name) | OrderBy::Values(name, _) = &order.by {
                self.check_encryption(name, matches!(order.by, OrderBy::Values(..)));
            }
            match &mut order.by {
                OrderBy::Column(name) => *name = self.resolve(name),
                OrderBy::Values(name, values) => {
                    *values = std::mem::take(values).into_iter().filter_map(|value| self.converted(name, value)).collect();
                    *name = self.resolve(name);
                }
                _ => {}
            }
            self.order.push(order);
        }
    }

    /// Use another query inside of this one.
    pub fn nest(&mut self, mut query: Relation) -> Box<Relation> {
        self.take_error(&query);
        query.includes.clear();
        Box::new(query)
    }

    /// Use another query as a list of values: its primary keys unless it selects something.
    pub fn nest_keys(&mut self, mut query: Relation) -> Box<Relation> {
        if query.select.is_empty() {
            query.select = query.primary_key_expressions();
        }
        if query.limit.is_none() && query.offset.is_none() {
            query.order.clear();
        }
        self.nest(query)
    }

    /// Whether there is an associated record, as a condition on the primary key.
    pub fn associated(&mut self, path: &str, missing: bool) -> Condition {
        let mut keys = Relation { primary_key: self.primary_key, model: self.model, ..Relation::new(self.table.clone()) };
        match self.association(path).filter(|association| association.targets.len() > 1) {
            Some(association) => {
                let of_one = |target: &Target| Ok(vec![keys.is_of_model(association, *target), keys.is_there(association, *target)?]);
                match association.targets.iter().map(of_one).collect::<Result<Vec<_>, String>>() {
                    Ok(all) => {
                        let of_any = all.into_iter().reduce(|one, other| vec![Condition::Or(one, other)]);
                        keys.conditions.extend(of_any.into_iter().flatten());
                    }
                    Err(message) => keys.fail(message),
                }
            }
            None => {
                keys.join_association(path, false);
            }
        }
        Condition::InQuery { column: self.primary_key_column(), query: self.nest_keys(keys), negated: missing }
    }

    fn association(&self, name: &str) -> Option<&'static Association> {
        self.model.and_then(|model| (model.associations)().iter().find(|association| association.name == name))
    }

    /// Whether the type column of a polymorphic `belongs_to` names this model.
    fn is_of_model(&self, association: &Association, model: Target) -> Condition {
        let column = self.resolve(association.type_column.as_deref().unwrap_or_default());
        Condition::Compare { column, op: "=", value: Value::from((model.model)()) }
    }

    /// Whether the foreign key of a `belongs_to` is one of the keys of this model.
    fn is_there(&self, association: &Association, model: Target) -> Result<Condition, String> {
        let mut keys = Relation::of(model);
        for (foreign, key) in paired(&association.foreign_key, keys.primary_key)? {
            let as_it_is = self.model.is_none_or(|own| !own.is_text(foreign)) || model.is_text(key);
            keys.select.push(if as_it_is { Expr::Column } else { Expr::Text }(format!("{}.{key}", keys.table)));
        }
        Ok(Condition::InQuery { column: self.resolve(&association.foreign_key), query: Box::new(keys), negated: false })
    }

    /// Only what belongs to the record of this model with this key.
    pub fn belong_to(&mut self, name: &str, model: &str, key: Value) {
        let association = self.association(name).filter(|association| association.kind == AssociationKind::BelongsTo);
        let association = association.ok_or_else(|| format!("there is no `belongs_to` with the name `{name}` on `{}`", self.table));
        match association.and_then(|association| Ok((association, association.target_like(model)?))) {
            Ok((association, target)) => {
                let of_model = association.type_column.is_some().then(|| self.is_of_model(association, target));
                // Nothing belongs to a record that isn't saved yet.
                let of_record = if key.is_null() { vec![Condition::Never] } else { self.compare(&association.foreign_key, "=", key) };
                self.conditions.extend(of_model.into_iter().chain(of_record));
            }
            Err(message) => self.fail(message),
        }
    }

    pub fn merge(&mut self, other: Relation) {
        self.take_error(&other);
        self.conditions.retain(|c| c.column().is_none_or(|column| !other.conditions.iter().any(|o| o.column() == Some(column))));
        self.conditions.extend(other.conditions);
        self.joins.extend(other.joins.into_iter().filter(|j| !self.joins.contains(j)).collect::<Vec<_>>());
        self.with.extend(other.with);
        self.group.extend(other.group);
        self.having.extend(other.having);
        self.order.extend(other.order);
        self.distinct |= other.distinct;
        self.limit = other.limit.or(self.limit);
        self.offset = other.offset.or(self.offset);
        self.lock = other.lock.or(self.lock.take());
        self.hints.extend(other.hints);
        self.comments.extend(other.comments);
        if self.table == other.table {
            self.select.extend(other.select);
            self.includes.extend(other.includes);
        }
    }

    /// Whether the query reads from the table.
    pub fn reads(&self, table: &str) -> bool {
        self.table == table
            || self.from.as_ref().is_some_and(|q| q.reads(table))
            || self.joins.iter().any(|j| matches!(j, Join::Table { table: t, .. } if t == table))
            || self.conditions.iter().any(|c| c.reads(table))
    }

    pub fn to_sql(&self, dialect: Dialect) -> (String, Vec<Value>) {
        let mut sql = Sql::new(dialect);
        self.write_select(&mut sql);
        sql.finish()
    }

    pub fn write_select(&self, sql: &mut Sql) {
        self.write_with(sql);
        sql.push("SELECT ");
        if !self.hints.is_empty() {
            sql.push("/*+ ").push(&in_comment(&self.hints.join(" "))).push(" */ ");
        }
        if self.distinct {
            sql.push("DISTINCT ");
        }
        if self.select.is_empty() {
            sql.name(&self.table).push(".*");
        } else {
            sql.list(&self.select, ", ", |sql, e| e.write(sql));
        }
        self.write_from(sql);
        self.write_conditions(sql);
        if !self.group.is_empty() {
            sql.push(" GROUP BY ").list(&self.group, ", ", |sql, e| e.write(sql));
        }
        if !self.having.is_empty() {
            sql.push(" HAVING ");
            Condition::write_all(&self.having, sql);
        }
        self.write_order(sql);
        self.write_limit(sql);
        if let Some(lock) = self.lock.as_deref().filter(|_| sql.dialect != Dialect::Sqlite) {
            sql.push(" ").push(lock);
        }
        for comment in &self.comments {
            sql.push(" /* ").push(&in_comment(comment)).push(" */");
        }
    }

    fn write_with(&self, sql: &mut Sql) {
        if self.with.is_empty() {
            return;
        }
        let recursive = self.with.iter().any(|w| matches!(w, With::Raw(_, _, _, true)));
        sql.push(if recursive { "WITH RECURSIVE " } else { "WITH " });
        sql.list(&self.with, ", ", |sql, with| match with {
            With::Query(name, query) => {
                sql.name(name).push(" AS (");
                query.write_select(sql);
                sql.push(")");
            }
            With::Raw(name, raw, params, _) => {
                sql.name(name).push(" AS (").raw(raw, params).push(")");
            }
        });
        sql.push(" ");
    }

    fn write_from(&self, sql: &mut Sql) {
        sql.push(" FROM ");
        if let Some(from) = &self.from {
            sql.push("(");
            from.write_select(sql);
            sql.push(") AS ");
        }
        sql.name(&self.table);
        for join in &self.joins {
            sql.push(" ");
            join.write(sql);
        }
    }

    pub fn write_conditions(&self, sql: &mut Sql) {
        if !self.conditions.is_empty() {
            sql.push(" WHERE ");
            Condition::write_all(&self.conditions, sql);
        }
    }

    pub fn write_order(&self, sql: &mut Sql) {
        if !self.order.is_empty() {
            sql.push(" ORDER BY ").list(&self.order, ", ", |sql, o| o.write(sql));
        }
    }

    fn write_limit(&self, sql: &mut Sql) {
        match (self.limit, self.offset, sql.dialect) {
            (Some(limit), _, _) => {
                sql.push(&format!(" LIMIT {limit}"));
            }
            // SQLite and MySQL have no OFFSET without a LIMIT.
            (None, Some(_), Dialect::MySql) => {
                sql.push(" LIMIT 18446744073709551615");
            }
            (None, Some(_), Dialect::Sqlite) => {
                sql.push(" LIMIT -1");
            }
            _ => {}
        }
        if let Some(offset) = self.offset {
            sql.push(&format!(" OFFSET {offset}"));
        }
    }

    /// Whether the WHERE clause alone decides which rows are meant. (MySQL refuses to change a
    /// table that a subquery of the WHERE clause reads.)
    fn is_plain(&self, dialect: Dialect) -> bool {
        self.joins.is_empty()
            && (dialect != Dialect::MySql || !self.conditions.iter().any(|c| c.reads(&self.table)))
            && self.with.is_empty()
            && self.from.is_none()
            && self.group.is_empty()
            && self.having.is_empty()
            && self.limit.is_none()
            && self.offset.is_none()
    }

    /// The WHERE clause of an UPDATE or DELETE. Everything UPDATE and DELETE can't express (joins,
    /// LIMIT, GROUP BY, ...) moves into a subquery on the primary key.
    pub fn write_target(&self, sql: &mut Sql) {
        if self.is_plain(sql.dialect) {
            return self.write_conditions(sql);
        }
        let mut keys = self.clone();
        let limited = keys.limit.is_some() || keys.offset.is_some();
        keys.select = self.primary_key_expressions();
        keys.comments.clear();
        keys.hints.clear();
        keys.lock = None;
        if !limited {
            keys.order.clear();
            // Also makes MySQL materialize the subquery; it refuses to read the table it is
            // changing otherwise.
            keys.distinct = keys.group.is_empty();
        }
        sql.push(" WHERE ").columns(self.primary_key).push(" IN (SELECT ").names(self.primary_key).push(" FROM (");
        keys.write_select(sql);
        sql.push(") AS ").name("noolara_target").push(")");
    }

    /// Order by primary key unless there is an order already.
    pub fn ensure_order(&mut self) {
        if self.order.is_empty() {
            self.order = Order::asc(self.primary_key_column()).of_each_column();
        }
    }

    /// Order by primary key where the order says nothing, so that it's always the same.
    pub fn complete_order(&mut self) {
        let Some(last) = self.order.last().cloned() else { return self.ensure_order() };
        // Rows that stand for several don't have one.
        if !self.group.is_empty() || matches!(last.by, OrderBy::Random) {
            return;
        }
        for name in split(self.primary_key) {
            let key = format!("{}.{name}", self.table);
            let is_key = |order: &Order| matches!(&order.by, OrderBy::Column(column) if *column == key || column == name);
            if !self.order.iter().any(is_key) {
                self.order.push(last.in_same_direction(OrderBy::Column(key)));
            }
        }
    }

    pub fn reverse_order(&mut self) {
        self.ensure_order();
        let reversed: Option<Vec<Order>> = std::mem::take(&mut self.order).into_iter().map(Order::reversed).collect();
        match reversed {
            Some(order) => self.order = order,
            None => self.fail("an order made of raw SQL can't be reversed"),
        }
    }

    /// Join a (dotted) path of associations; returns the name the last table goes by.
    pub fn join_association(&mut self, path: &str, left: bool) -> Option<String> {
        let mut side = self.model.map(|model| Side { name: self.table.clone(), model });
        for name in path.split('.') {
            let association = side.as_ref().and_then(|owner| Some((owner, owner.association(name)?)));
            let joined = match association {
                Some((owner, association)) => association.target().and_then(|target| self.join_one(owner, association, target, left)),
                None => {
                    let table = side.as_ref().map_or(&self.table, |owner| &owner.name);
                    Err(format!("there is no association `{name}` to join on `{table}`"))
                }
            };
            match joined {
                Ok(next) => side = Some(next),
                Err(message) => {
                    self.fail(message);
                    return None;
                }
            }
        }
        side.map(|side| side.name)
    }

    /// Join the table of `target`, which is (one of) those that the association leads to.
    fn join_one(&mut self, owner: &Side, association: &Association, target: Target, left: bool) -> Result<Side, String> {
        // Pairs of columns, once it's known what the tables are called.
        let equal = |pairs: &[(&str, &str)], one: &str, other: &str| {
            let equal = |(a, b): &(&str, &str)| (format!("{one}.{a}"), JoinValue::Column(format!("{other}.{b}")));
            pairs.iter().map(equal).collect::<Vec<_>>()
        };
        let (table, primary_key) = ((target.table)(), (target.primary_key)());
        let owner_key = (owner.model.primary_key)();
        let name = match &association.through {
            Some(Through::Association { .. }) => {
                let (via, source) = association.through_parts((owner.model.associations)())?;
                let hop = self.join_one(owner, via, via.target()?, left)?;
                return self.join_one(&hop, source, target, left);
            }
            Some(Through::Table { table: join_table, target_key }) => {
                let (of_owner, of_target) = (paired(&association.foreign_key, owner_key)?, paired(primary_key, target_key)?);
                let alias = format!("{}_join", association.name);
                let link = self.join_table(left, join_table, &alias, |link| equal(&of_owner, link, &owner.name));
                self.join_table(left, table, association.name, |t| equal(&of_target, t, &link))
            }
            None => {
                let foreign_key = association.foreign_key.as_str();
                let is_child = association.kind == AssociationKind::BelongsTo;
                let keys = if is_child { paired(primary_key, foreign_key)? } else { paired(foreign_key, owner_key)? };
                self.join_table(left, table, association.name, |t| {
                    // The columns are in the table of the one that belongs to the other.
                    let (child, parent) = if is_child { (owner.name.as_str(), (target.model)()) } else { (t, association.owner) };
                    let same = |(own, others): &(&str, &str)| {
                        KeyColumn::new(t, own, target).equals(KeyColumn::new(&owner.name, others, owner.model))
                    };
                    let of_model = association.type_column.iter();
                    let of_model = of_model.map(|name| (format!("{child}.{name}"), JoinValue::Value(Value::from(parent))));
                    keys.iter().map(same).chain(of_model).collect()
                })
            }
        };
        Ok(Side { name, model: target })
    }

    /// Join a table unless the same join is there already, and return the name it goes by. A
    /// table that is used by another part of the query gets `alias` as its name.
    fn join_table(&mut self, left: bool, table: &str, alias: &str, on: impl Fn(&str) -> Vec<(String, JoinValue)>) -> String {
        let taken = self.table == table
            || self.joins.iter().any(|j| matches!(j, Join::Table { table: t, alias, .. } if alias.as_deref().unwrap_or(t) == table));
        for (name, new_alias) in [(table, None), (alias, Some(alias.to_string()))] {
            let conditions = on(name);
            for join in &mut self.joins {
                if let Join::Table { left: outer, table: t, alias: a, on } = join
                    && *t == table
                    && *a == new_alias
                    && *on == conditions
                {
                    *outer = *outer && left;
                    return name.to_string();
                }
            }
            if new_alias.is_some() || !taken {
                self.joins.push(Join::Table { left, table: table.to_string(), alias: new_alias, on: conditions });
                return name.to_string();
            }
        }
        unreachable!("the aliased join is always added")
    }
}

/// Text that can neither end the comment that it's in nor begin another one.
fn in_comment(text: &str) -> String {
    text.replace("*/", "* /").replace("/*", "/ *")
}

/// One side of a join: the name its table goes by, and its model.
struct Side {
    name: String,
    model: Target,
}

impl Side {
    fn association(&self, name: &str) -> Option<&'static Association> {
        (self.model.associations)().iter().find(|association| association.name == name)
    }
}
