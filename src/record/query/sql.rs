//! Pieces of SQL: expressions, conditions, ordering and joins.

use super::relation::Relation;
use crate::record::associations::Target;
use crate::record::db::{Db, Dialect};
use crate::record::value::Value;

/// A statement under construction with its bind parameters.
pub(crate) struct Sql {
    pub dialect: Dialect,
    text: String,
    params: Vec<Value>,
    /// In how many ways an encrypted value may have been written.
    ways: usize,
}

impl Sql {
    pub fn new(dialect: Dialect) -> Self {
        Sql { dialect, text: String::new(), params: Vec::new(), ways: 1 }
    }

    /// For the database as it is, with all of its keys.
    pub fn of(db: &Db) -> Self {
        Sql { ways: db.encryption().map_or(1, |encryption| encryption.ways()), ..Sql::new(db.dialect()) }
    }

    pub fn push(&mut self, sql: &str) -> &mut Self {
        self.text.push_str(sql);
        self
    }

    /// A quoted column or table name.
    pub fn name(&mut self, name: &str) -> &mut Self {
        self.text.push_str(&self.dialect.quote(name));
        self
    }

    /// What is in a column, as a text. MySQL compares texts and numbers as floating point numbers, so
    /// the text is on this side; and unlike a `CAST`, this has no collation of its own.
    fn text_of(&mut self, name: &str) -> &mut Self {
        let (before, after) = if self.dialect == Dialect::MySql { ("CONCAT(", ")") } else { ("CAST(", " AS TEXT)") };
        self.push(before).name(name).push(after)
    }

    /// A placeholder and its value.
    pub fn bind(&mut self, value: &Value) -> &mut Self {
        if value.is_null() {
            self.text.push_str("NULL");
        } else {
            self.text.push('?');
            self.params.push(value.clone());
        }
        self
    }

    /// SQL written by the application, with its own placeholders.
    pub fn raw(&mut self, sql: &str, params: &[Value]) -> &mut Self {
        self.text.push_str(sql);
        self.params.extend(params.iter().cloned());
        self
    }

    /// What the database may have for a value: an encrypted one may have been written with other keys.
    fn forms(&self, value: &Value) -> Vec<Value> {
        match value {
            Value::Secret(secret) => secret.in_all_ways(self.ways).collect(),
            other => vec![other.clone()],
        }
    }

    /// `write` for every item, with `separator` in between.
    pub fn list<T>(&mut self, items: impl IntoIterator<Item = T>, separator: &str, mut write: impl FnMut(&mut Sql, T)) -> &mut Self {
        for (i, item) in items.into_iter().enumerate() {
            if i > 0 {
                self.text.push_str(separator);
            }
            write(self, item);
        }
        self
    }

    pub fn finish(self) -> (String, Vec<Value>) {
        (self.text, self.params)
    }
}

/// `title`, `posts.title`, `posts.*` or a function of one column such as `LOWER(title)`.
pub(crate) fn is_column(name: &str) -> bool {
    fn word(s: &str) -> bool {
        !s.is_empty() && !s.starts_with(|c: char| c.is_ascii_digit()) && s.chars().all(|c| c.is_alphanumeric() || c == '_')
    }
    let reference = |s: &str| s == "*" || s.split('.').all(|part| part == "*" || word(part));
    match name.split_once('(') {
        Some((function, rest)) => {
            let Some(argument) = rest.strip_suffix(')').map(str::trim) else { return false };
            let column = match argument.get(..9) {
                Some(d) if d.eq_ignore_ascii_case("DISTINCT ") => argument[9..].trim(),
                _ => argument,
            };
            word(function) && reference(column)
        }
        None => reference(name),
    }
}

/// An item of a SELECT or GROUP BY list.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Expr {
    Column(String),
    /// A column with keys, to look for a text among them.
    Text(String),
    Raw(String),
}

impl Expr {
    /// `"id, title"` becomes two columns; anything that isn't a list of columns stays raw SQL.
    pub fn parse(list: &str) -> Vec<Expr> {
        let parts: Vec<&str> = list.split(',').map(str::trim).filter(|p| !p.is_empty()).collect();
        if parts.iter().all(|p| is_column(p)) {
            parts.into_iter().map(|p| Expr::Column(p.to_string())).collect()
        } else {
            vec![Expr::Raw(list.trim().to_string())]
        }
    }

    pub fn write(&self, sql: &mut Sql) {
        match self {
            Expr::Column(name) => sql.name(name),
            Expr::Text(name) => sql.text_of(name),
            Expr::Raw(raw) => sql.push(raw),
        };
    }
}

/// One term of an ORDER BY clause, for [`Query::order_by`](super::Query::order_by).
///
/// ```
/// use noolara::record::{Dialect, Order, Query};
/// let q: Query<()> = Query::table("posts").order_by(Order::desc("published_at").nulls_last());
/// assert_eq!(q.to_sql(Dialect::Postgres).0, r#"SELECT "posts".* FROM "posts" ORDER BY "published_at" DESC NULLS LAST"#);
/// ```
#[derive(Debug, Clone)]
pub struct Order {
    pub(crate) by: OrderBy,
    descending: bool,
    nulls_first: Option<bool>,
}

#[derive(Debug, Clone)]
pub(crate) enum OrderBy {
    Column(String),
    /// The position in a list of values (`in_order_of`).
    Values(String, Vec<Value>),
    Random,
    Raw(String, Vec<Value>),
}

impl Order {
    pub(crate) fn new(by: OrderBy) -> Self {
        Order { by, descending: false, nulls_first: None }
    }

    /// An index can be of use for both then.
    pub(crate) fn in_same_direction(&self, by: OrderBy) -> Self {
        Order { descending: self.descending, ..Order::new(by) }
    }

    /// Ascending by a column.
    pub fn asc(column: impl Into<String>) -> Self {
        Self::new(OrderBy::Column(column.into()))
    }

    /// Descending by a column.
    pub fn desc(column: impl Into<String>) -> Self {
        Order { descending: true, ..Self::asc(column) }
    }

    /// Rows without a value come first.
    pub fn nulls_first(mut self) -> Self {
        self.nulls_first = Some(true);
        self
    }

    /// Rows without a value come last.
    pub fn nulls_last(mut self) -> Self {
        self.nulls_first = Some(false);
        self
    }

    /// Parse `"created_at DESC, id"`. Only columns and directions are accepted, so sorting by a
    /// request parameter is safe.
    pub(crate) fn parse(clause: &str) -> Result<Vec<Order>, String> {
        let refuse =
            || format!("`order` takes columns and directions, not {clause:?}; use `order_sql` for other SQL (never with user input)");
        let mut terms = Vec::new();
        for term in clause.split(',').map(str::trim).filter(|t| !t.is_empty()) {
            // `DISTINCT` aside, a column has no spaces; what follows it is the direction.
            let (name, rest) = match term.find(char::is_whitespace) {
                Some(end) if !term.contains('(') => (&term[..end], &term[end..]),
                _ => match term.rfind(')') {
                    Some(end) => (&term[..=end], &term[end + 1..]),
                    None => (term, ""),
                },
            };
            if !is_column(name) {
                return Err(refuse());
            }
            let words: Vec<String> = rest.split_whitespace().map(str::to_ascii_uppercase).collect();
            let mut words = words.iter().map(String::as_str).peekable();
            let mut order = match words.next_if(|w| matches!(*w, "ASC" | "DESC")) {
                Some("DESC") => Order::desc(name),
                _ => Order::asc(name),
            };
            if words.next_if_eq(&"NULLS").is_some() {
                order.nulls_first = match words.next() {
                    Some("FIRST") => Some(true),
                    Some("LAST") => Some(false),
                    _ => return Err(refuse()),
                };
            }
            if words.next().is_some() {
                return Err(refuse());
            }
            terms.push(order);
        }
        Ok(terms)
    }

    /// The opposite direction; `None` for raw SQL, which can't be reversed.
    pub(crate) fn reversed(mut self) -> Option<Order> {
        if matches!(self.by, OrderBy::Raw(..)) {
            return None;
        }
        self.descending = !self.descending;
        self.nulls_first = self.nulls_first.map(|first| !first);
        Some(self)
    }

    pub(crate) fn write(&self, sql: &mut Sql) {
        let mut term = Sql { ways: sql.ways, ..Sql::new(sql.dialect) };
        match &self.by {
            OrderBy::Column(name) => {
                term.name(name);
            }
            OrderBy::Random => {
                let random = sql.dialect.random();
                sql.push(random);
                return;
            }
            OrderBy::Raw(raw, params) => {
                sql.raw(raw, params);
                return;
            }
            OrderBy::Values(_, values) if values.is_empty() => {
                term.push("CASE WHEN 1=0 THEN 0 END");
            }
            OrderBy::Values(column, values) => {
                term.push("CASE ").name(column);
                for (i, value) in values.iter().enumerate() {
                    for form in term.forms(value) {
                        term.push(" WHEN ").bind(&form).push(&format!(" THEN {i}"));
                    }
                }
                term.push(&format!(" ELSE {} END", values.len()));
            }
        }
        let (text, params) = term.finish();
        if let (Dialect::MySql, Some(first)) = (sql.dialect, self.nulls_first) {
            // MySQL has no NULLS FIRST / LAST; sort by "is it NULL" before the value.
            sql.raw(&text, &params).push(if first { " IS NULL DESC, " } else { " IS NULL, " });
        }
        sql.raw(&text, &params).push(if self.descending { " DESC" } else { " ASC" });
        if let (Dialect::Sqlite | Dialect::Postgres, Some(first)) = (sql.dialect, self.nulls_first) {
            sql.push(if first { " NULLS FIRST" } else { " NULLS LAST" });
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum Condition {
    Compare {
        column: String,
        op: &'static str,
        value: Value,
    },
    Like {
        column: String,
        pattern: String,
        ignore_case: bool,
        negated: bool,
    },
    In {
        column: String,
        values: Vec<Value>,
        negated: bool,
    },
    InQuery {
        column: String,
        query: Box<Relation>,
        negated: bool,
    },
    Exists {
        query: Box<Relation>,
        negated: bool,
    },
    Raw(String, Vec<Value>),
    Or(Vec<Condition>, Vec<Condition>),
    Not(Vec<Condition>),
    /// Matches no row.
    Never,
}

impl Condition {
    /// Whether a subquery reads from the table.
    pub fn reads(&self, table: &str) -> bool {
        match self {
            Condition::InQuery { query, .. } | Condition::Exists { query, .. } => query.reads(table),
            Condition::Or(a, b) => a.iter().chain(b).any(|c| c.reads(table)),
            Condition::Not(conditions) => conditions.iter().any(|c| c.reads(table)),
            _ => false,
        }
    }

    /// The column a simple condition is about.
    pub fn column(&self) -> Option<&str> {
        match self {
            Condition::Compare { column, .. }
            | Condition::Like { column, .. }
            | Condition::In { column, .. }
            | Condition::InQuery { column, .. } => Some(column),
            _ => None,
        }
    }

    pub fn write_all(conditions: &[Condition], sql: &mut Sql) {
        sql.list(conditions, " AND ", |sql, c| c.write(sql));
    }

    fn write_group(conditions: &[Condition], sql: &mut Sql) {
        sql.push("(");
        if conditions.is_empty() {
            sql.push("1=1");
        } else {
            Self::write_all(conditions, sql);
        }
        sql.push(")");
    }

    fn write(&self, sql: &mut Sql) {
        match self {
            Condition::Compare { column, op, value: Value::Null } => {
                match *op {
                    "=" => sql.name(column).push(" IS NULL"),
                    "!=" => sql.name(column).push(" IS NOT NULL"),
                    // Nothing is more or less than NULL.
                    _ => sql.push("1=0"),
                };
            }
            Condition::Compare { column, op, value: value @ Value::Secret(_) } if sql.ways > 1 => {
                let forms = sql.forms(value);
                sql.name(column).push(if *op == "=" { " IN (" } else { " NOT IN (" }).list(&forms, ", ", |sql, form| {
                    sql.bind(form);
                });
                sql.push(")");
            }
            Condition::Compare { column, op, value } => {
                sql.name(column).push(&format!(" {op} ")).bind(value);
            }
            Condition::Like { column, pattern, ignore_case, negated } => {
                let like = if *ignore_case { sql.dialect.ilike() } else { "LIKE" };
                let escape = sql.dialect.like_escape();
                sql.name(column).push(if *negated { " NOT " } else { " " }).push(like).push(" ");
                sql.bind(&Value::Text(pattern.clone())).push(escape);
            }
            Condition::In { column, values, negated } => {
                // `x IN (1, NULL)` never matches NULL, and `x NOT IN (1, NULL)` matches nothing.
                let (nulls, values): (Vec<&Value>, Vec<&Value>) = values.iter().partition(|v| v.is_null());
                let not = if *negated { "NOT " } else { "" };
                match (values.is_empty(), nulls.is_empty()) {
                    (true, true) => {
                        sql.push(if *negated { "1=1" } else { "1=0" });
                    }
                    (true, false) => {
                        sql.name(column).push(&format!(" IS {not}NULL"));
                    }
                    (false, no_nulls) => {
                        if !no_nulls {
                            sql.push("(").name(column).push(&format!(" IS {not}NULL")).push(if *negated { " AND " } else { " OR " });
                        }
                        let forms: Vec<Value> = values.into_iter().flat_map(|value| sql.forms(value)).collect();
                        sql.name(column).push(&format!(" {not}IN (")).list(&forms, ", ", |sql, form| {
                            sql.bind(form);
                        });
                        sql.push(if no_nulls { ")" } else { "))" });
                    }
                }
            }
            Condition::InQuery { column, query, negated } => {
                sql.name(column).push(if *negated { " NOT IN (" } else { " IN (" });
                // MySQL refuses LIMIT directly inside IN (...), but not one level deeper.
                let nested = query.limit.is_some() || query.offset.is_some();
                if nested {
                    sql.push("SELECT * FROM (");
                }
                query.write_select(sql);
                sql.push(if nested { ") AS noolara_in)" } else { ")" });
            }
            Condition::Exists { query, negated } => {
                sql.push(if *negated { "NOT EXISTS (" } else { "EXISTS (" });
                query.write_select(sql);
                sql.push(")");
            }
            Condition::Raw(raw, params) => {
                sql.push("(").raw(raw, params).push(")");
            }
            Condition::Or(a, b) => {
                sql.push("(");
                Self::write_group(a, sql);
                sql.push(" OR ");
                Self::write_group(b, sql);
                sql.push(")");
            }
            Condition::Not(conditions) => {
                sql.push("NOT ");
                Self::write_group(conditions, sql);
            }
            Condition::Never => {
                sql.push("1=0");
            }
        }
    }
}

/// A join: raw SQL, or a table related through equal columns.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Join {
    Raw(String, Vec<Value>),
    Table { left: bool, table: String, alias: Option<String>, on: Vec<(String, JoinValue)> },
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum JoinValue {
    Column(String),
    /// A column, as a text.
    Text(String),
    Value(Value),
}

/// A column with keys: `comments.post_id`.
#[derive(Debug, Clone)]
pub(crate) struct KeyColumn {
    name: String,
    is_text: bool,
}

impl KeyColumn {
    /// The table goes by this name.
    pub fn new(table: &str, column: &str, model: Target) -> Self {
        KeyColumn { name: format!("{table}.{column}"), is_text: model.is_text(column) }
    }

    /// `comments.post_id = posts.id`. If the keys are of several models, they may be texts, whatever
    /// they are in one of them.
    pub fn equals(self, other: KeyColumn) -> (String, JoinValue) {
        match (self.is_text, other.is_text) {
            (true, false) => (self.name, JoinValue::Text(other.name)),
            (false, true) => (other.name, JoinValue::Text(self.name)),
            _ => (self.name, JoinValue::Column(other.name)),
        }
    }
}

impl Join {
    pub fn write(&self, sql: &mut Sql) {
        match self {
            Join::Raw(raw, params) => {
                sql.raw(raw, params);
            }
            Join::Table { left, table, alias, on } => {
                sql.push(if *left { "LEFT OUTER JOIN " } else { "INNER JOIN " }).name(table);
                if let Some(alias) = alias {
                    sql.push(" AS ").name(alias);
                }
                sql.push(" ON ").list(on, " AND ", |sql, (column, value)| {
                    sql.name(column).push(" = ");
                    match value {
                        JoinValue::Column(other) => sql.name(other),
                        JoinValue::Text(other) => sql.text_of(other),
                        JoinValue::Value(v) => sql.bind(v),
                    };
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order_sql(clause: &str, dialect: Dialect) -> String {
        let mut sql = Sql::new(dialect);
        sql.list(Order::parse(clause).unwrap(), ", ", |sql, o| o.write(sql));
        sql.finish().0
    }

    #[test]
    fn order_clauses_are_parsed() {
        assert_eq!(order_sql("created_at desc, id", Dialect::Postgres), "\"created_at\" DESC, \"id\" ASC");
        assert_eq!(order_sql("LOWER(users.name)  DESC", Dialect::Postgres), "LOWER(\"users\".\"name\") DESC");
        assert_eq!(order_sql("at ASC NULLS LAST", Dialect::Postgres), "\"at\" ASC NULLS LAST");
        assert_eq!(order_sql("at DESC NULLS FIRST", Dialect::MySql), "`at` IS NULL DESC, `at` DESC");
        for injection in ["id; DROP TABLE posts", "(SELECT password FROM users)", "id DESC, (CASE WHEN 1=1 THEN 1 END)", "id --", "id FOO"]
        {
            assert!(Order::parse(injection).is_err(), "{injection}");
        }
    }

    #[test]
    fn select_lists() {
        assert_eq!(Expr::parse("id, posts.title").len(), 2);
        assert_eq!(Expr::parse("COUNT(*)"), vec![Expr::Column("COUNT(*)".into())]);
        assert_eq!(Expr::parse("price * 2 AS double, id"), vec![Expr::Raw("price * 2 AS double, id".into())]);
    }
}
