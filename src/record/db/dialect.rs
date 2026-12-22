//! SQL dialects: identifier quoting, placeholders and feature differences.

use crate::error::{Error, Result};
use crate::record::value::Value;
use std::borrow::Cow;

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

    /// Replace the `?` placeholders of a statement with the dialect's own form.
    ///
    /// Placeholders inside strings, quoted identifiers and comments are left alone, and `??` is
    /// an escaped question mark (for PostgreSQL's JSON operators). The number of placeholders
    /// must match the number of values.
    pub fn prepare<'p>(&self, sql: &str, params: &'p [Value]) -> Result<(String, Cow<'p, [Value]>)> {
        let mut out = String::with_capacity(sql.len() + params.len() * 8);
        let mut seen = 0;
        let mut position = 0;
        let mut kept: Vec<Value> = Vec::new();
        // PostgreSQL infers a type for every parameter, which a bare NULL doesn't have.
        let inline_nulls = *self == Dialect::Postgres && params.iter().any(Value::is_null);
        for token in Tokens::new(sql, *self) {
            match token {
                Token::Text(s) => out.push_str(s),
                Token::QuestionMark => out.push('?'),
                Token::Placeholder => {
                    let value = params.get(seen);
                    seen += 1;
                    if *self != Dialect::Postgres {
                        out.push('?');
                        continue;
                    }
                    match value {
                        Some(Value::Null) => out.push_str("NULL"),
                        Some(v) => {
                            position += 1;
                            out.push_str(&format!("${position}{}", v.postgres_cast()));
                            if inline_nulls {
                                kept.push(v.clone());
                            }
                        }
                        None => out.push('?'),
                    }
                }
            }
        }
        if seen != params.len() {
            return Err(Error::msg(format!("wrong number of bind variables ({} for {seen}) in: {sql}", params.len())));
        }
        Ok((out, if inline_nulls { Cow::Owned(kept) } else { Cow::Borrowed(params) }))
    }
}

fn is_word(s: &str) -> bool {
    !s.is_empty() && !s.starts_with(|c: char| c.is_ascii_digit()) && s.chars().all(|c| c.is_alphanumeric() || c == '_')
}

/// `*`, `title`, `posts.title` or `posts.*`.
fn is_reference(s: &str) -> bool {
    s == "*" || s.split('.').all(|part| part == "*" || is_word(part))
}

enum Token<'a> {
    /// SQL without placeholders.
    Text(&'a str),
    Placeholder,
    /// An escaped `??`.
    QuestionMark,
}

/// Splits SQL into text and `?` placeholders, skipping strings, quoted identifiers and comments.
struct Tokens<'a> {
    sql: &'a str,
    pos: usize,
    dialect: Dialect,
}

impl<'a> Tokens<'a> {
    fn new(sql: &'a str, dialect: Dialect) -> Self {
        Tokens { sql, pos: 0, dialect }
    }
}

impl<'a> Iterator for Tokens<'a> {
    type Item = Token<'a>;

    fn next(&mut self) -> Option<Token<'a>> {
        let bytes = self.sql.as_bytes();
        let start = self.pos;
        while self.pos < bytes.len() {
            if bytes[self.pos] == b'?' {
                if self.pos > start {
                    return Some(Token::Text(&self.sql[start..self.pos]));
                }
                if bytes.get(self.pos + 1) == Some(&b'?') {
                    self.pos += 2;
                    return Some(Token::QuestionMark);
                }
                self.pos += 1;
                return Some(Token::Placeholder);
            }
            self.pos = skip_opaque(self.sql, self.pos, self.dialect).unwrap_or(self.pos + 1);
        }
        (self.pos > start).then(|| Token::Text(&self.sql[start..self.pos]))
    }
}

/// If a string, quoted identifier, comment or dollar-quoted body starts at `pos`, return the
/// position just after it.
pub(crate) fn skip_opaque(sql: &str, pos: usize, dialect: Dialect) -> Option<usize> {
    let bytes = sql.as_bytes();
    let rest = &sql[pos..];
    match bytes[pos] {
        quote @ (b'\'' | b'"' | b'`') => {
            let mut i = pos + 1;
            while i < bytes.len() {
                // Only MySQL treats a backslash inside a string as an escape.
                if bytes[i] == b'\\' && dialect == Dialect::MySql && quote != b'`' {
                    i += 2;
                    continue;
                }
                if bytes[i] == quote {
                    // A doubled quote continues the string; two adjacent strings look the same.
                    return Some(i + 1);
                }
                i += 1;
            }
            Some(bytes.len())
        }
        b'-' if rest.starts_with("--") => Some(rest.find('\n').map(|n| pos + n + 1).unwrap_or(bytes.len())),
        b'/' if rest.starts_with("/*") => Some(rest.find("*/").map(|n| pos + n + 2).unwrap_or(bytes.len())),
        b'$' if dialect == Dialect::Postgres => {
            let end = rest[1..].find('$')? + 1;
            let tag = &rest[..=end];
            if !tag[1..end].chars().all(|c| c.is_alphanumeric() || c == '_') || tag[1..end].starts_with(|c: char| c.is_ascii_digit()) {
                return None;
            }
            rest[tag.len()..].find(tag).map(|n| pos + tag.len() + n + tag.len())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::values;

    fn sql(d: Dialect, sql: &str, params: &[Value]) -> String {
        d.prepare(sql, params).unwrap().0
    }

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

    #[test]
    fn placeholders() {
        let p = values!["x", 1];
        assert_eq!(sql(Dialect::Postgres, "a = ? AND b = '?' AND c = ?", &p), "a = $1 AND b = '?' AND c = $2::int8");
        assert_eq!(sql(Dialect::Sqlite, "a = ? AND c = ?", &p), "a = ? AND c = ?");
        assert_eq!(sql(Dialect::Postgres, "a = ? -- why?\n AND /* ? */ b = ?", &p), "a = $1 -- why?\n AND /* ? */ b = $2::int8");
        assert_eq!(sql(Dialect::Postgres, "SELECT $$ ? $$, tags ?? ?", &values!["k"]), "SELECT $$ ? $$, tags ? $1");
        assert_eq!(sql(Dialect::MySql, r"a = 'it\'s ?' AND b = ?", &values![1]), r"a = 'it\'s ?' AND b = ?");
        assert_eq!(sql(Dialect::Sqlite, "a = 'it''s ?' AND b = ?", &values![1]), "a = 'it''s ?' AND b = ?");
    }

    #[test]
    fn nulls_are_inlined_for_postgres() {
        let params = vec![Value::Int(1), Value::Null, Value::from("x")];
        let (sql, kept) = Dialect::Postgres.prepare("UPDATE t SET a = ?, b = ? WHERE c = ?", &params).unwrap();
        assert_eq!(sql, "UPDATE t SET a = $1::int8, b = NULL WHERE c = $2");
        assert_eq!(kept.as_ref(), &[Value::Int(1), Value::from("x")]);
        assert_eq!(Dialect::Sqlite.prepare("? ? ?", &params).unwrap().1.len(), 3);
    }

    #[test]
    fn bind_count_is_checked() {
        let err = Dialect::Sqlite.prepare("a = ? AND b = ?", &values![1]).unwrap_err().to_string();
        assert!(err.contains("wrong number of bind variables (1 for 2)"), "{err}");
        assert!(Dialect::Postgres.prepare("a = 1", &values![1]).is_err());
    }
}
