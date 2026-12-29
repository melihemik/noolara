//! Pieces of SQL: expressions, conditions, ordering and joins.

use super::relation::Relation;
use crate::record::associations::Target;
use crate::record::columns::{is_list, split};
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

    /// A column, or several in parentheses.
    pub fn columns(&mut self, columns: &str) -> &mut Self {
        if !is_list(columns) {
            return self.name(columns);
        }
        self.push("(").names(columns).push(")")
    }

    /// The columns of a list.
    pub fn names(&mut self, columns: &str) -> &mut Self {
        self.list(split(columns), ", ", |sql, column| {
            sql.name(column);
        })
    }

    /// What is in a column, as a text. MySQL compares texts and numbers as floating point numbers, so
    /// the text is on this side; and unlike a `CAST`, this has no collation of its own.
    fn text_of(&mut self, name: &str) -> &mut Self {
        let (before, after) = if self.dialect == Dialect::MySql { ("CONCAT(", ")") } else { ("CAST(", " AS TEXT)") };
        self.push(before).name(name).push(after)
    }

    /// Compare a column with a value.
    fn comparison(&mut self, column: &str, op: &str, value: &Value) -> &mut Self {
        if self.is_unlike_text(value) {
            return self.push("CAST(").name(column).push(&format!(" AS JSON) {op} CAST(")).bind(value).push(" AS JSON)");
        }
        self.name(column).push(&format!(" {op} ")).bind(value)
    }

    /// MySQL takes a parameter for a text, which JSON is never equal to. It also has no `IN` for JSON.
    fn is_unlike_text(&self, value: &Value) -> bool {
        self.dialect == Dialect::MySql && matches!(value, Value::Json(_))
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

    /// The same for the columns that the value is for.
    fn values(&mut self, value: &Value) -> &mut Self {
        let Value::Tuple(parts) = value else { return self.bind(value) };
        self.push("(").list(parts, ", ", |sql, part| {
            sql.bind(part);
        });
        self.push(")")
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
            Value::Tuple(parts) => {
                let mut forms = vec![Vec::new()];
                for part in parts {
                    let ways = self.forms(part);
                    let longer = |form: Vec<Value>| ways.iter().map(move |way| [&form[..], std::slice::from_ref(way)].concat());
                    forms = forms.into_iter().flat_map(longer).collect();
                }
                forms.into_iter().map(Value::Tuple).collect()
            }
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

    /// One term for each column of a list.
    pub(crate) fn of_each_column(self) -> Vec<Order> {
        match &self.by {
            OrderBy::Column(columns) if is_list(columns) => {
                split(columns).into_iter().map(|column| Order { by: OrderBy::Column(column.into()), ..self.clone() }).collect()
            }
            _ => vec![self],
        }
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
                let is_list = is_list(column);
                term.push("CASE");
                if !is_list {
                    term.push(" ").name(column);
                }
                for (i, value) in values.iter().enumerate() {
                    for form in term.forms(value) {
                        term.push(" WHEN ");
                        if is_list {
                            term.columns(column).push(" = ");
                        }
                        term.values(&form).push(&format!(" THEN {i}"));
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
    /// The column has a list, and all of these values are in it, or at least one.
    Has {
        column: String,
        values: Vec<serde_json::Value>,
        all: bool,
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
            | Condition::Has { column, .. }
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

    /// Equal to a value, or each column of a list to its part of the value. Those are conditions of
    /// their own, so that new records can take over the values.
    pub fn equal(column: String, value: Value) -> Vec<Condition> {
        match value {
            Value::Tuple(_) if is_list(&column) => Self::each(&column, "=", &value),
            value => vec![Condition::Compare { column, op: "=", value }],
        }
    }

    /// The columns of a list, compared one by one.
    fn each(columns: &str, op: &'static str, value: &Value) -> Vec<Condition> {
        let columns = split(columns);
        let parts = if let Value::Tuple(parts) = value { parts.clone() } else { vec![value.clone(); columns.len()] };
        columns.into_iter().zip(parts).map(|(column, value)| Condition::Compare { column: column.into(), op, value }).collect()
    }

    /// A comparison of several columns with as many values.
    fn write_list(columns: &str, op: &'static str, value: &Value, sql: &mut Sql) {
        match (op, value) {
            // If there is nothing in one of them, the others are as good as nothing.
            ("=", Value::Null) => {
                sql.push("(").list(Self::each(columns, op, value), " OR ", |sql, c| c.write(sql));
                sql.push(")");
            }
            ("!=", Value::Null) => Self::write_all(&Self::each(columns, op, value), sql),
            ("=", _) => Self::write_group(&Self::each(columns, op, value), sql),
            ("!=", _) => Condition::Not(Self::each(columns, "=", value)).write(sql),
            (_, Value::Null) => {
                sql.push("1=0");
            }
            // It would take this apart as well, but not see that an index helps.
            (_, Value::Tuple(parts)) if sql.dialect == Dialect::MySql => {
                let strict = op.trim_end_matches('=');
                let names = split(columns);
                for (name, part) in names.iter().zip(parts).take(names.len() - 1) {
                    sql.push("(").name(name).push(&format!(" {strict} ")).bind(part);
                    sql.push(" OR (").name(name).push(" = ").bind(part).push(" AND ");
                }
                if let (Some(name), Some(part)) = (names.last(), parts.last()) {
                    sql.name(name).push(&format!(" {op} ")).bind(part);
                }
                sql.push(&"))".repeat(names.len() - 1));
            }
            _ => {
                sql.columns(columns).push(&format!(" {op} ")).values(value);
            }
        }
    }

    /// Look for values in a list, which is an array or JSON.
    fn write_has(column: &str, values: &[serde_json::Value], all: bool, sql: &mut Sql) {
        let list = |values: &[serde_json::Value]| Value::Json(values.iter().cloned().collect());
        let word = if all { " AND " } else { " OR " };
        match sql.dialect {
            _ if values.is_empty() => {
                sql.push(if all { "1=1" } else { "1=0" });
            }
            Dialect::MySql => {
                sql.push(if all { "JSON_CONTAINS(" } else { "JSON_OVERLAPS(" }).name(column).push(", ").bind(&list(values)).push(")");
            }
            // An index can only help with this operator, whether it's an array or JSON.
            Dialect::Postgres if all => {
                sql.name(column).push(" @> ").bind(&list(values));
            }
            Dialect::Postgres => {
                sql.push("(").list(values.chunks(1), word, |sql, value| {
                    sql.name(column).push(" @> ").bind(&list(value));
                });
                sql.push(")");
            }
            // There is no answer for NULL in the others.
            Dialect::Sqlite => {
                sql.push("CASE WHEN ").name(column).push(" IS NOT NULL THEN ").list(values, word, |sql, value| {
                    sql.push("EXISTS (SELECT 1 FROM json_each(").name(column).push(") AS item WHERE item.value = ");
                    sql.bind(&Value::from_json(value)).push(")");
                });
                sql.push(" END");
            }
        }
    }

    fn write(&self, sql: &mut Sql) {
        match self {
            Condition::Has { column, values, all } => Self::write_has(column, values, *all, sql),
            Condition::Compare { column, op, value } if is_list(column) => Self::write_list(column, op, value, sql),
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
                sql.comparison(column, op, value);
            }
            Condition::Like { column, pattern, ignore_case, negated } => {
                let like = if *ignore_case { sql.dialect.ilike() } else { "LIKE" };
                let escape = sql.dialect.like_escape();
                sql.name(column).push(if *negated { " NOT " } else { " " }).push(like).push(" ");
                sql.bind(&Value::Text(pattern.clone())).push(escape);
            }
            Condition::In { column, values, negated } => {
                // `x IN (1, NULL)` never matches NULL, and `x NOT IN (1, NULL)` matches nothing.
                let is_single = |value: &&Value| value.is_incomplete() || sql.is_unlike_text(value);
                let (mut singles, values): (Vec<&Value>, Vec<&Value>) = values.iter().partition(is_single);
                singles.dedup();
                let (op, and, not) = if *negated { ("!=", " AND ", "NOT ") } else { ("=", " OR ", "") };
                let is_group = singles.len() + usize::from(!values.is_empty()) > 1;
                if singles.is_empty() && values.is_empty() {
                    sql.push(if *negated { "1=1" } else { "1=0" });
                }
                sql.push(if is_group { "(" } else { "" }).list(&singles, and, |sql, value| {
                    Condition::Compare { column: column.clone(), op, value: (*value).clone() }.write(sql);
                });
                if !values.is_empty() {
                    let forms: Vec<Value> = values.into_iter().flat_map(|value| sql.forms(value)).collect();
                    // SQLite looks for rows only among other rows, not in a list of them.
                    let rows = if is_list(column) && sql.dialect == Dialect::Sqlite { "VALUES " } else { "" };
                    sql.push(if singles.is_empty() { "" } else { and });
                    sql.columns(column).push(&format!(" {not}IN ({rows}")).list(&forms, ", ", |sql, form| {
                        sql.values(form);
                    });
                    sql.push(")");
                }
                sql.push(if is_group { ")" } else { "" });
            }
            Condition::InQuery { column, query, negated } => {
                sql.columns(column).push(if *negated { " NOT IN (" } else { " IN (" });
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

/// Each column of a key with the one that has to be equal.
pub(crate) fn paired<'a>(one: &'a str, other: &'a str) -> Result<Vec<(&'a str, &'a str)>, String> {
    let (ones, others) = (split(one), split(other));
    if ones.len() != others.len() {
        return Err(format!("a query can't compare `{one}` with `{other}`, because these aren't as many columns"));
    }
    Ok(ones.into_iter().zip(others).collect())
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
    fn conditions_on_several_columns() {
        let write = |condition: &Condition, dialect| {
            let mut sql = Sql::new(dialect);
            condition.write(&mut sql);
            sql.finish()
        };
        let row = |a: i64, b: Option<&str>| Value::Tuple(crate::values![a, b]);
        let compare = |op, value| Condition::Compare { column: "p.a, p.b".into(), op, value };
        let sqlite = |condition: &Condition| write(condition, Dialect::Sqlite).0.replace('`', "");
        assert_eq!(sqlite(&compare("=", row(1, Some("x")))), "(p.a = ? AND p.b = ?)");
        assert_eq!(sqlite(&compare("!=", row(1, None))), "NOT (p.a = ? AND p.b IS NULL)");
        assert_eq!(sqlite(&compare("=", Value::Null)), "(p.a IS NULL OR p.b IS NULL)");
        assert_eq!(sqlite(&compare("!=", Value::Null)), "p.a IS NOT NULL AND p.b IS NOT NULL");
        assert_eq!(sqlite(&compare(">", Value::Null)), "1=0");
        assert_eq!(sqlite(&compare(">", row(1, Some("x")))), "(p.a, p.b) > (?, ?)");
        let three = Condition::Compare { column: "a, b, c".into(), op: "<=", value: Value::Tuple(crate::values![1, 2, 3]) };
        let (sql, params) = write(&three, Dialect::MySql);
        assert_eq!(sql.replace('`', ""), "(a < ? OR (a = ? AND (b < ? OR (b = ? AND c <= ?))))");
        assert_eq!(params, crate::values![1, 1, 2, 2, 3]);

        let among = |values, negated| Condition::In { column: "a, b".into(), values, negated };
        let two = || vec![row(1, Some("x")), row(2, Some("y"))];
        assert_eq!(sqlite(&among(two(), false)), "(a, b) IN (VALUES (?, ?), (?, ?))");
        assert_eq!(write(&among(two(), true), Dialect::Postgres).0, r#"("a", "b") NOT IN ((?, ?), (?, ?))"#);
        assert_eq!(sqlite(&among(vec![], true)), "1=1");
        let some = || [two(), vec![row(3, None), Value::Null]].concat();
        let sql = "((a = ? AND b IS NULL) OR (a IS NULL OR b IS NULL) OR (a, b) IN (VALUES (?, ?), (?, ?)))";
        assert_eq!(sqlite(&among(some(), false)), sql);
        let sql = "(NOT (a = ? AND b IS NULL) AND a IS NOT NULL AND b IS NOT NULL AND (a, b) NOT IN (VALUES (?, ?), (?, ?)))";
        assert_eq!(sqlite(&among(some(), true)), sql);
    }

    #[test]
    fn select_lists() {
        assert_eq!(Expr::parse("id, posts.title").len(), 2);
        assert_eq!(Expr::parse("COUNT(*)"), vec![Expr::Column("COUNT(*)".into())]);
        assert_eq!(Expr::parse("price * 2 AS double, id"), vec![Expr::Raw("price * 2 AS double, id".into())]);
    }
}
