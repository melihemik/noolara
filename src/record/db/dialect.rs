//! SQL dialects: identifier quoting and feature differences.

use crate::error::{Error, Result};
use crate::record::value::Value;

/// SQL dialect of the connected database.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Dialect {
    Sqlite,
    Postgres,
    MySql,
}

impl Dialect {
    pub fn from_url(url: &str) -> Result<Dialect> {
        let scheme = url.split(':').next().unwrap_or("").to_ascii_lowercase();
        match scheme.as_str() {
            "sqlite" => Ok(Dialect::Sqlite),
            "postgres" | "postgresql" => Ok(Dialect::Postgres),
            "mysql" | "mariadb" => Ok(Dialect::MySql),
            other => Err(Error::Config(format!("unsupported database scheme `{other}` (use sqlite, postgres or mysql)"))),
        }
    }

    /// `sqlite`, `postgres` or `mysql` (also the name of the cargo feature).
    pub fn as_str(&self) -> &'static str {
        match self {
            Dialect::Sqlite => "sqlite",
            Dialect::Postgres => "postgres",
            Dialect::MySql => "mysql",
        }
    }

    fn quote_char(&self) -> char {
        match self {
            Dialect::Postgres => '"',
            // SQLite takes a name in double quotes for a text if there is no such column, so a
            // typing error would go unnoticed.
            Dialect::MySql | Dialect::Sqlite => '`',
        }
    }

    /// Quote one identifier, escaping quote characters inside it.
    pub fn quote_ident(&self, ident: &str) -> String {
        let q = self.quote_char();
        let mut out = String::with_capacity(ident.len() + 2);
        out.push(q);
        for c in ident.chars() {
            if c == q {
                out.push(q);
            }
            // A NUL byte would cut the statement short in C-based drivers.
            if c != '\0' {
                out.push(c);
            }
        }
        out.push(q);
        out
    }

    /// Quote a column or table reference: `posts.title` becomes `"posts"."title"`.
    ///
    /// `*` and simple function calls (`COUNT(*)`, `LOWER(users.email)`, `COUNT(DISTINCT id)`)
    /// are understood; anything else is quoted as a single identifier, so a name taken from
    /// user input can never change the statement.
    pub fn quote(&self, name: &str) -> String {
        let name = name.trim();
        if let Some((function, rest)) = name.split_once('(')
            && is_word(function)
            && let Some(argument) = rest.strip_suffix(')')
        {
            let argument = argument.trim();
            let (distinct, column) = match argument.get(..9) {
                Some(d) if d.eq_ignore_ascii_case("DISTINCT ") => ("DISTINCT ", argument[9..].trim()),
                _ => ("", argument),
            };
            if column.is_empty() {
                return format!("{function}()");
            }
            if is_reference(column) || (column.contains('(') && column.ends_with(')')) {
                return format!("{function}({distinct}{})", self.quote(column));
            }
        }
        if self.is_quoted(name) {
            return name.to_string();
        }
        name.split('.').map(|part| if part == "*" { part.to_string() } else { self.quote_ident(part) }).collect::<Vec<_>>().join(".")
    }

    /// Whether the name is already a (dotted) quoted reference such as `"posts"."title"`.
    fn is_quoted(&self, name: &str) -> bool {
        let quoted = |part: &str, q: char| part.len() > 2 && part.starts_with(q) && part.ends_with(q) && part.matches(q).count() == 2;
        let is_quoted = |part| quoted(part, self.quote_char()) || (*self == Dialect::Sqlite && quoted(part, '"'));
        !name.is_empty() && name.split('.').all(|part| part == "*" || is_quoted(part))
    }

    /// A value written into the statement itself, for the places where databases don't take
    /// parameters, such as the default of a column.
    pub fn literal(&self, value: &Value) -> String {
        let text = |text: &str| match self {
            Dialect::MySql => format!("'{}'", text.replace('\\', "\\\\").replace('\'', "''")),
            _ => format!("'{}'", text.replace('\'', "''")),
        };
        match (value, self) {
            (Value::Null, _) => "NULL".into(),
            (Value::Bool(b), Dialect::Postgres) => b.to_string().to_uppercase(),
            (Value::Bool(b), _) => u8::from(*b).to_string(),
            (Value::Int(_) | Value::Float(_) | Value::Decimal(_), _) => value.to_string(),
            (Value::Bytes(bytes), Dialect::Postgres) => format!("'\\x{}'::bytea", hex::encode(bytes)),
            (Value::Bytes(bytes), _) => format!("X'{}'", hex::encode(bytes)),
            (Value::DateTime(time), Dialect::Sqlite) => text(&crate::support::time::format_db_timestamp(time)),
            (Value::DateTime(time), Dialect::MySql) => text(&time.format("%Y-%m-%d %H:%M:%S%.6f").to_string()),
            (other, _) => text(&other.to_string()),
        }
    }

    /// Whether `INSERT ... RETURNING` is supported.
    pub fn supports_returning(&self) -> bool {
        !matches!(self, Dialect::MySql)
    }

    /// Whether DDL statements can run inside a transaction.
    pub fn supports_ddl_transactions(&self) -> bool {
        !matches!(self, Dialect::MySql)
    }

    /// Case-insensitive LIKE operator.
    pub fn ilike(&self) -> &'static str {
        match self {
            Dialect::Postgres => "ILIKE",
            _ => "LIKE",
        }
    }

    /// Clause that makes `\` the LIKE escape character (it already is in PostgreSQL and MySQL).
    pub fn like_escape(&self) -> &'static str {
        match self {
            Dialect::Sqlite => " ESCAPE '\\'",
            _ => "",
        }
    }

    /// Expression for a random sort order.
    pub fn random(&self) -> &'static str {
        match self {
            Dialect::MySql => "RAND()",
            _ => "RANDOM()",
        }
    }
}

fn is_word(s: &str) -> bool {
    !s.is_empty() && !s.starts_with(|c: char| c.is_ascii_digit()) && s.chars().all(|c| c.is_alphanumeric() || c == '_')
}

/// `*`, `title`, `posts.title` or `posts.*`.
fn is_reference(s: &str) -> bool {
    s == "*" || s.split('.').all(|part| part == "*" || is_word(part))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(Dialect::Postgres.quote("posts.title"), "\"posts\".\"title\"");
        assert_eq!(Dialect::MySql.quote("title"), "`title`");
        assert_eq!(Dialect::Sqlite.quote("posts.title"), "`posts`.`title`");
        assert_eq!(Dialect::Postgres.quote("posts.*"), "\"posts\".*");
        assert_eq!(Dialect::Sqlite.quote("COUNT(*)"), "COUNT(*)");
        assert_eq!(Dialect::Postgres.quote("LOWER(users.email)"), "LOWER(\"users\".\"email\")");
        assert_eq!(Dialect::Postgres.quote("count(distinct id)"), "count(DISTINCT \"id\")");
        assert_eq!(Dialect::Postgres.quote("\"posts\".\"title\""), "\"posts\".\"title\"");
        assert_eq!(Dialect::Sqlite.quote("\"posts\".`title`"), "\"posts\".`title`");
    }

    #[test]
    fn names_cannot_escape_their_quotes() {
        let evil = "id; DROP TABLE users --";
        assert_eq!(Dialect::Postgres.quote(evil), format!("\"{evil}\""));
        assert_eq!(Dialect::Postgres.quote("a\" = 1 OR 1=1 --"), "\"a\"\" = 1 OR 1=1 --\"");
        assert_eq!(Dialect::MySql.quote("a` OR 1=1"), "`a`` OR 1=1`");
        assert_eq!(Dialect::Postgres.quote("(SELECT 1)"), "\"(SELECT 1)\"");
        assert_eq!(Dialect::Postgres.quote("ABS((SELECT password FROM users))"), "ABS(\"(SELECT password FROM users)\")");
    }

    #[test]
    fn literals() {
        let on = |dialect: Dialect, value: Value| dialect.literal(&value);
        assert_eq!(on(Dialect::Sqlite, "it's \\ new".into()), r"'it''s \ new'");
        assert_eq!(on(Dialect::MySql, "it's \\ new".into()), r"'it''s \\ new'");
        assert_eq!([Dialect::Postgres, Dialect::Sqlite].map(|d| on(d, true.into())), ["TRUE", "1"]);
        assert_eq!([Dialect::Postgres, Dialect::Sqlite].map(|d| on(d, vec![0u8, 255].into())), [r"'\x00ff'::bytea", "X'00ff'"]);
        assert_eq!(on(Dialect::Postgres, "19.90".parse::<rust_decimal::Decimal>().unwrap().into()), "19.90");
        let time = chrono::DateTime::from_timestamp(1_700_000_000, 5_000).unwrap();
        assert_eq!(on(Dialect::MySql, time.into()), "'2023-11-14 22:13:20.000005'");
        assert_eq!(on(Dialect::MySql, Value::Null), "NULL");
    }
}
