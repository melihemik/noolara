//! Editing `CREATE TABLE` statements: SQLite can change most things about a table only by building
//! a new one, and MySQL wants the whole definition of a column to change a part of it.

use super::column::{ColumnDef, ColumnType};
use super::table::{CheckDef, ForeignKeyDef};
use crate::record::db::{Dialect, skip_opaque};
use std::ops::Range;

/// The words, names, strings and groups in parentheses of a piece of SQL.
fn tokens(sql: &str, dialect: Dialect) -> Vec<&str> {
    let is_word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$' | '.');
    let mut tokens = Vec::new();
    let mut pos = 0;
    while pos < sql.len() {
        let rest = &sql[pos..];
        let first = rest.chars().next().unwrap_or(' ');
        if first.is_whitespace() {
            pos += first.len_utf8();
            continue;
        }
        if let Some(end) = skip_opaque(sql, pos, dialect) {
            if !rest.starts_with("--") && !rest.starts_with("/*") {
                tokens.push(&sql[pos..end]);
            }
            pos = end;
            continue;
        }
        let length = match first {
            '(' => group(sql, pos, dialect) - pos,
            '[' => rest.find(']').map_or(rest.len(), |end| end + 1),
            c if is_word(c) => rest.find(|c| !is_word(c)).unwrap_or(rest.len()),
            c => c.len_utf8(),
        };
        tokens.push(&sql[pos..pos + length]);
        pos += length;
    }
    tokens
}

/// The end of the group that opens at `start`.
fn group(sql: &str, start: usize, dialect: Dialect) -> usize {
    let (mut pos, mut depth) = (start, 0);
    while pos < sql.len() {
        if let Some(end) = skip_opaque(sql, pos, dialect) {
            pos = end;
            continue;
        }
        match sql.as_bytes()[pos] {
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => {}
        }
        pos += 1;
        while !sql.is_char_boundary(pos) {
            pos += 1;
        }
        if depth == 0 {
            return pos;
        }
    }
    sql.len()
}

/// Where a token lies in the text it was cut from.
fn span(whole: &str, token: &str) -> Range<usize> {
    let start = token.as_ptr() as usize - whole.as_ptr() as usize;
    start..start + token.len()
}

/// The text from the first to the last of some tokens, exactly as it was written.
fn source(whole: &str, tokens: &[&str]) -> String {
    match tokens {
        [] => String::new(),
        [first, .., last] => whole[span(whole, first).start..span(whole, last).end].to_string(),
        [only] => only.to_string(),
    }
}

fn unquoted(name: &str) -> String {
    for (open, close) in [('"', '"'), ('`', '`'), ('[', ']')] {
        if let Some(inner) = name.strip_prefix(open).and_then(|name| name.strip_suffix(close)) {
            return inner.replace(&format!("{close}{close}"), &close.to_string());
        }
    }
    name.to_string()
}

fn is(token: Option<&&str>, keyword: &str) -> bool {
    token.is_some_and(|token| token.eq_ignore_ascii_case(keyword))
}

/// The parts of a `CREATE TABLE` statement.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Definition {
    pub columns: Vec<ColumnSql>,
    /// `PRIMARY KEY (...)`, `CONSTRAINT ... CHECK (...)` and the like.
    constraints: Vec<String>,
    /// What follows the closing parenthesis.
    options: String,
    dialect: Dialect,
}

/// A column as it is written in the statement.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct ColumnSql {
    pub name: String,
    ty: String,
    clauses: Vec<(Clause, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Clause {
    Null,
    Default,
    References,
    /// Character set and collation.
    Text,
    Generated,
    Other,
}

impl Definition {
    pub fn parse(sql: &str, dialect: Dialect) -> Option<Self> {
        let all = tokens(sql, dialect);
        let body = all.iter().position(|token| token.starts_with('('))?;
        let options = source(sql, &all[body + 1..]);
        let inner = all[body].strip_prefix('(')?.strip_suffix(')')?;
        let (mut columns, mut constraints) = (Vec::new(), Vec::new());
        for item in tokens(inner, dialect).split(|token| *token == ",") {
            let constraint = ["CONSTRAINT", "PRIMARY", "UNIQUE", "CHECK", "FOREIGN", "KEY", "INDEX", "FULLTEXT", "SPATIAL"];
            if constraint.iter().any(|keyword| is(item.first(), keyword)) {
                constraints.push(source(inner, item));
            } else {
                columns.push(ColumnSql::parse(inner, item)?);
            }
        }
        Some(Definition { columns, constraints, options, dialect })
    }

    pub fn column(&mut self, name: &str) -> Option<&mut ColumnSql> {
        self.columns.iter_mut().find(|c| c.name.eq_ignore_ascii_case(name))
    }

    pub fn add_column(&mut self, column: &ColumnDef) {
        let references = column.references.as_ref().map(|reference| reference.sql(self.dialect));
        let sql = format!("{} {}", column.sql(self.dialect), references.unwrap_or_default());
        self.columns.extend(ColumnSql::parse(&sql, &tokens(&sql, self.dialect)));
    }

    /// Remove a column with its foreign key; `false` if there is no such column.
    pub fn remove_column(&mut self, name: &str) -> bool {
        self.remove_foreign_key(name, None);
        let before = self.columns.len();
        self.columns.retain(|c| !c.name.eq_ignore_ascii_case(name));
        self.columns.len() < before
    }

    pub fn add_foreign_key(&mut self, key: &ForeignKeyDef) {
        self.constraints.push(key.sql(self.dialect));
    }

    /// Remove the foreign key of a column, whether it stands with the column or by itself.
    pub fn remove_foreign_key(&mut self, column: &str, to_table: Option<&str>) -> bool {
        let to_other = |sql: &str| {
            let tokens = tokens(sql, self.dialect);
            let table = tokens.iter().position(|token| token.eq_ignore_ascii_case("REFERENCES")).and_then(|i| tokens.get(i + 1));
            to_table.is_some_and(|wanted| table.is_none_or(|table| !unquoted(table).eq_ignore_ascii_case(wanted)))
        };
        let of_column = |sql: &str| {
            let tokens = tokens(sql, self.dialect);
            let key = tokens.iter().position(|token| token.eq_ignore_ascii_case("FOREIGN")).and_then(|i| tokens.get(i + 2));
            let names = key.and_then(|key| key.strip_prefix('(')).and_then(|key| key.strip_suffix(')'));
            names.is_some_and(|name| unquoted(name.trim()).eq_ignore_ascii_case(column))
        };
        let before = self.constraints.len();
        let mut constraints = std::mem::take(&mut self.constraints);
        constraints.retain(|sql| !of_column(sql) || to_other(sql));
        let mut removed = constraints.len() < before;
        if let Some(column) = self.columns.iter_mut().find(|c| c.name.eq_ignore_ascii_case(column)) {
            let before = column.clauses.len();
            column.clauses.retain(|(clause, sql)| *clause != Clause::References || to_other(sql));
            removed |= column.clauses.len() < before;
        }
        self.constraints = constraints;
        removed
    }

    pub fn add_check(&mut self, check: &CheckDef) {
        self.constraints.push(check.sql(self.dialect));
    }

    pub fn remove_check(&mut self, name: &str) -> bool {
        let before = self.constraints.len();
        let named = |sql: &str| {
            let tokens = tokens(sql, self.dialect);
            is(tokens.first(), "CONSTRAINT") && tokens.get(1).is_some_and(|n| unquoted(n) == name)
        };
        let mut constraints = std::mem::take(&mut self.constraints);
        constraints.retain(|sql| !named(sql));
        self.constraints = constraints;
        self.constraints.len() < before
    }

    pub fn sql(&self, table: &str) -> String {
        let columns = self.columns.iter().map(|column| column.sql(self.dialect));
        let items: Vec<String> = columns.chain(self.constraints.iter().cloned()).collect();
        let sql = format!("CREATE TABLE {} (\n  {}\n) {}", self.dialect.quote_ident(table), items.join(",\n  "), self.options);
        sql.trim_end().to_string()
    }
}

impl ColumnSql {
    fn parse(whole: &str, item: &[&str]) -> Option<Self> {
        let (name, rest) = item.split_first()?;
        let mut column = ColumnSql { name: unquoted(name), ty: String::new(), clauses: Vec::new() };
        let first = (0..rest.len()).find(|i| Self::clause(&rest[*i..]).is_some()).unwrap_or(rest.len());
        column.ty = source(whole, &rest[..first]);
        let mut pos = first;
        while let Some((kind, length)) = Self::clause(&rest[pos..]) {
            let mut end = (pos + length).min(rest.len());
            // Whatever isn't known belongs to the clause before it.
            while end < rest.len() && Self::clause(&rest[end..]).is_none() {
                end += 1;
            }
            column.clauses.push((kind, source(whole, &rest[pos..end])));
            pos = end;
        }
        Some(column)
    }

    /// The kind of the clause that begins here, and how many tokens belong to it at least.
    fn clause(tokens: &[&str]) -> Option<(Clause, usize)> {
        let word = tokens.first()?.to_ascii_uppercase();
        Some(match word.as_str() {
            "NOT" if is(tokens.get(1), "NULL") => (Clause::Null, 2),
            "NULL" => (Clause::Null, 1),
            "DEFAULT" => {
                let value = if tokens.get(1).is_some_and(|sign| ["-", "+"].contains(sign)) { 3 } else { 2 };
                // `CURRENT_TIMESTAMP(6)`
                let call = tokens.get(value).is_some_and(|token| token.starts_with('('));
                (Clause::Default, value + usize::from(call))
            }
            "REFERENCES" => {
                let mut length = 2 + usize::from(tokens.get(2).is_some_and(|columns| columns.starts_with('(')));
                loop {
                    let next = &tokens[length.min(tokens.len())..];
                    length += match next.first().map(|word| word.to_ascii_uppercase()).as_deref() {
                        Some("ON") if is(next.get(2), "SET") || is(next.get(2), "NO") => 4,
                        Some("ON") => 3,
                        Some("NOT") if is(next.get(1), "DEFERRABLE") => 2,
                        Some("MATCH" | "INITIALLY") => 2,
                        Some("DEFERRABLE") => 1,
                        _ => break,
                    };
                }
                (Clause::References, length)
            }
            "COLLATE" | "CHARSET" => (Clause::Text, 2),
            "CHARACTER" if is(tokens.get(1), "SET") => (Clause::Text, 3),
            "GENERATED" | "AS" => (Clause::Generated, 1),
            "CONSTRAINT" => {
                let (kind, length) = Self::clause(tokens.get(2..)?).unwrap_or((Clause::Other, 0));
                (kind, length + 2)
            }
            "PRIMARY" | "UNIQUE" | "CHECK" | "AUTO_INCREMENT" | "COMMENT" | "ON" => (Clause::Other, 1),
            _ => return None,
        })
    }

    fn replace(&mut self, clause: Clause, sql: Option<String>) {
        self.clauses.retain(|(kind, _)| *kind != clause);
        self.clauses.extend(sql.map(|sql| (clause, sql)));
    }

    pub fn set_null(&mut self, allowed: bool) {
        if !allowed {
            self.clauses.retain(|(kind, sql)| *kind != Clause::Default || !sql.to_ascii_uppercase().ends_with(" NULL"));
        }
        self.replace(Clause::Null, (!allowed).then(|| "NOT NULL".to_string()));
    }

    /// Set the default to a piece of SQL, or remove it.
    pub fn set_default(&mut self, sql: Option<String>) {
        self.replace(Clause::Default, sql.map(|sql| format!("DEFAULT {sql}")));
    }

    pub fn set_type(&mut self, ty: &ColumnType, dialect: Dialect) {
        self.ty = ty.sql(dialect);
        if dialect == Dialect::MySql {
            self.replace(Clause::Text, None);
        }
    }

    /// Computed by the database, so it can't be written.
    pub fn is_generated(&self) -> bool {
        self.clauses.iter().any(|(kind, _)| *kind == Clause::Generated)
    }

    pub fn sql(&self, dialect: Dialect) -> String {
        let name = dialect.quote_ident(&self.name);
        let clauses = self.clauses.iter().map(|(_, sql)| sql.as_str());
        [name.as_str(), &self.ty].into_iter().chain(clauses).filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const POSTS: &str = r#"CREATE TABLE "posts" (
  "id" INTEGER PRIMARY KEY AUTOINCREMENT, -- the key, of course
  "title" VARCHAR(255) DEFAULT 'a, (b' NOT NULL COLLATE NOCASE,
  price DECIMAL(10, 2) CONSTRAINT positive CHECK (price > 0),
  [key] TEXT DEFAULT NULL,
  "user_id" BIGINT NOT NULL REFERENCES "users"("id") ON DELETE SET NULL ON UPDATE NO ACTION,
  shout TEXT GENERATED ALWAYS AS (upper(title)) STORED,
  CONSTRAINT "chk" CHECK (title <> ')'),
  FOREIGN KEY ("price") REFERENCES prices("id")
) STRICT"#;

    #[test]
    fn statements_survive() {
        let posts = Definition::parse(POSTS, Dialect::Sqlite).unwrap();
        let names: Vec<&str> = posts.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["id", "title", "price", "key", "user_id", "shout"]);
        let sql = posts.sql("posts");
        assert!(sql.contains("`title` VARCHAR(255) DEFAULT 'a, (b' NOT NULL COLLATE NOCASE,"), "{sql}");
        assert!(sql.contains("`price` DECIMAL(10, 2) CONSTRAINT positive CHECK (price > 0),"), "{sql}");
        assert!(sql.contains(r#"`user_id` BIGINT NOT NULL REFERENCES "users"("id") ON DELETE SET NULL ON UPDATE NO ACTION,"#), "{sql}");
        assert!(sql.ends_with(") STRICT"), "{sql}");
        assert_eq!(Definition::parse(&sql, Dialect::Sqlite).unwrap(), posts);
        assert!(posts.columns[5].is_generated() && !posts.columns[4].is_generated());
    }

    #[test]
    fn columns_can_be_changed() {
        let mut posts = Definition::parse(POSTS, Dialect::Sqlite).unwrap();
        let mut change = |name: &str, change: fn(&mut ColumnSql)| {
            let column = posts.column(name).unwrap();
            change(column);
            column.sql(Dialect::Sqlite)
        };
        assert_eq!(change("title", |c| c.set_null(true)), "`title` VARCHAR(255) DEFAULT 'a, (b' COLLATE NOCASE");
        assert_eq!(change("title", |c| c.set_default(None)), "`title` VARCHAR(255) COLLATE NOCASE");
        assert_eq!(change("key", |c| c.set_null(false)), "`key` TEXT NOT NULL");
        assert_eq!(change("key", |c| c.set_default(Some("'x'".into()))), "`key` TEXT NOT NULL DEFAULT 'x'");
        let to_text = |c: &mut ColumnSql| c.set_type(&ColumnType::Text, Dialect::Sqlite);
        assert_eq!(change("price", to_text), "`price` TEXT CONSTRAINT positive CHECK (price > 0)");
        assert!(posts.remove_foreign_key("user_id", Some("users")) && !posts.remove_foreign_key("user_id", None));
        assert!(!posts.remove_foreign_key("price", Some("users")) && posts.remove_foreign_key("price", None));
        assert!(posts.remove_check("chk") && !posts.remove_check("chk"));
        assert!(posts.remove_column("key"));
        let sql = posts.sql("p");
        assert!(!sql.contains("REFERENCES") && !sql.contains("chk") && !sql.contains("`key`"), "{sql}");
    }

    #[test]
    fn mysql_definitions() {
        let sql = "CREATE TABLE `a` (\n  `n` int NOT NULL DEFAULT '-1',\n  `t` varchar(9) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin \
                   DEFAULT (_utf8mb4'it\\'s') COMMENT 'x, y',\n  `at` datetime(6) DEFAULT CURRENT_TIMESTAMP(6) ON UPDATE CURRENT_TIMESTAMP(6),\n  \
                   PRIMARY KEY (`n`),\n  KEY `i` (`t`)\n) ENGINE=InnoDB";
        let mut a = Definition::parse(sql, Dialect::MySql).unwrap();
        let column = a.column("at").unwrap();
        column.set_null(false);
        assert_eq!(column.sql(Dialect::MySql), "`at` datetime(6) DEFAULT CURRENT_TIMESTAMP(6) ON UPDATE CURRENT_TIMESTAMP(6) NOT NULL");
        let column = a.column("t").unwrap();
        column.set_type(&ColumnType::Text, Dialect::MySql);
        assert_eq!(column.sql(Dialect::MySql), "`t` LONGTEXT DEFAULT (_utf8mb4'it\\'s') COMMENT 'x, y'");
    }
}
