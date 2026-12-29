//! Editing `CREATE TABLE` statements: SQLite can change most things about a table only by building
//! a new one, and MySQL wants the whole definition of a column to change a part of it.

use super::column::{ColumnDef, ColumnType};
use super::constraint::{CheckDef, ForeignKeyDef};
use crate::error::Result;
use crate::record::db::Dialect;
use crate::record::db::lexer::{is, mentions, source, tokens, unquoted};

/// The parts of a `CREATE TABLE` statement.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Definition {
    pub columns: Vec<ColumnSql>,
    /// `PRIMARY KEY (...)`, `CONSTRAINT ... CHECK (...)` and the like.
    pub constraints: Vec<String>,
    /// What follows the closing parenthesis.
    pub options: String,
    dialect: Dialect,
}

/// A column as it is written in the statement.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct ColumnSql {
    pub name: String,
    pub ty: String,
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
    Comment,
    Other,
}

impl Definition {
    pub fn parse(sql: &str, dialect: Dialect) -> Option<Self> {
        let all = tokens(sql, dialect);
        let body = all.iter().position(|token| token.starts_with('('))?;
        let options = source(sql, &all[body + 1..]);
        let inner = all[body].strip_prefix('(')?.strip_suffix(')')?;
        let (mut columns, mut constraints) = (Vec::new(), Vec::new());
        let constraint = ["CONSTRAINT", "PRIMARY", "UNIQUE", "CHECK", "FOREIGN", "KEY", "INDEX", "FULLTEXT", "SPATIAL"];
        // Elsewhere the others are names of columns.
        let constraint = if dialect == Dialect::MySql { &constraint[..] } else { &constraint[..5] };
        for item in tokens(inner, dialect).split(|token| *token == ",") {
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

    /// Remove a column with its foreign key and all other constraints that speak of it, as other
    /// databases do; `false` if there is no such column.
    pub fn remove_column(&mut self, name: &str) -> bool {
        self.remove_foreign_key(name, None);
        let dialect = self.dialect;
        let is_about = |sql: &String| {
            tokens(sql, dialect).into_iter().find(|token| token.starts_with('(')).is_some_and(|c| mentions(c, name, dialect))
        };
        self.constraints.retain(|sql| !is_about(sql));
        let before = self.columns.len();
        self.columns.retain(|c| !c.name.eq_ignore_ascii_case(name));
        self.columns.len() < before
    }

    pub fn add_foreign_key(&mut self, key: &ForeignKeyDef) -> Result<()> {
        self.constraints.push(key.sql(self.dialect)?);
        Ok(())
    }

    /// Remove the foreign key of a column, whether it stands with the column or by itself. Several
    /// columns are a list.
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
            let list = |names| self::tokens(names, self.dialect).into_iter().filter(|word| *word != ",").map(unquoted).collect::<Vec<_>>();
            names.is_some_and(|names| list(names).join(", ").eq_ignore_ascii_case(column))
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
        self.sql_after(&format!("CREATE TABLE {}", self.dialect.quote_ident(table)))
    }

    /// The statement with something else before the columns: `CREATE UNLOGGED TABLE posts`.
    pub fn sql_after(&self, beginning: &str) -> String {
        let columns = self.columns.iter().map(|column| column.sql(self.dialect));
        let items: Vec<String> = columns.chain(self.constraints.iter().cloned()).collect();
        let sql = format!("{beginning} (\n  {}\n) {}", items.join(",\n  "), self.options);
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
            // `GENERATED ALWAYS AS (...)`, `GENERATED BY DEFAULT AS IDENTITY`
            "GENERATED" => {
                (Clause::Generated, tokens.iter().take(4).position(|word| word.eq_ignore_ascii_case("AS")).map_or(1, |at| at + 2))
            }
            "AS" => (Clause::Generated, 2),
            "COMMENT" => (Clause::Comment, 2),
            "CONSTRAINT" => {
                let (kind, length) = Self::clause(tokens.get(2..)?).unwrap_or((Clause::Other, 0));
                (kind, length + 2)
            }
            "PRIMARY" | "UNIQUE" | "CHECK" | "AUTO_INCREMENT" | "ON" => (Clause::Other, 1),
            // `/*!80023 INVISIBLE */`
            hint if hint.starts_with("/*!") => (Clause::Other, 1),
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

    pub fn set_collation(&mut self, name: &str, dialect: Dialect) {
        self.replace(Clause::Text, Some(format!("COLLATE {}", dialect.quote_ident(name))));
    }

    /// MySQL has them in the definition.
    pub fn set_comment(&mut self, comment: Option<&str>) {
        self.replace(Clause::Comment, comment.map(|comment| format!("COMMENT {}", Dialect::MySql.literal(&comment.into()))));
    }

    /// What is said about the column besides its type, each piece by itself.
    pub fn clauses(&self) -> impl Iterator<Item = &str> {
        self.clauses.iter().map(|(_, sql)| sql.as_str())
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
        let clauses: Vec<&str> = posts.columns[5].clauses().collect();
        assert_eq!(clauses, ["GENERATED ALWAYS AS (upper(title)) STORED"]);
        let numbered = "CREATE TABLE a (\"key\" integer GENERATED BY DEFAULT AS IDENTITY NOT NULL, key int)";
        let numbered = Definition::parse(numbered, Dialect::Postgres).unwrap();
        assert_eq!(numbered.columns[0].clauses().collect::<Vec<_>>(), ["GENERATED BY DEFAULT AS IDENTITY", "NOT NULL"]);
        assert_eq!((numbered.columns[1].name.as_str(), numbered.constraints.len()), ("key", 0));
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
        posts.add_foreign_key(ForeignKeyDef::new("posts", "prices").column("key, price").primary_key("a, b")).unwrap();
        assert!(posts.sql("posts").contains("CONSTRAINT `fk_posts_key_price` FOREIGN KEY (`key`, `price`) REFERENCES `prices`(`a`, `b`)"));
        assert!(!posts.remove_foreign_key("price", None) && posts.remove_foreign_key("key, price", Some("prices")));
        let mut without_title = posts.clone();
        assert!(without_title.remove_column("title") && !without_title.remove_check("chk"));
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
