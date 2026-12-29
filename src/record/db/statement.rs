//! Statements on their way to the database, and what becomes of the `?` in them.
//!
//! PostgreSQL wants to know the type of each parameter. Numbers and times have one, but a text can
//! be many things there: the value of an enumeration, an address, a period. A list can be JSON or
//! an array. Next to a column it's the column that knows, so parameters like those in `mood = ?`,
//! `mood IN (?, ?)`, `address << ?` and `VALUES (?)` stay without a type. PostgreSQL finds one, just
//! as it does for `mood = 'happy'`, and its driver brings the value into the form that this type
//! has. Anywhere else a text is a text, and a list is JSON.

use super::Dialect;
use super::driver::Command;
use super::lexer::{comment, skip_opaque, step};
use crate::error::{Error, Result};
use crate::record::value::Value;
use std::borrow::Cow;

/// A statement as a driver takes it.
#[derive(Clone)]
// Only the driver of PostgreSQL needs all of it.
#[cfg_attr(not(feature = "postgres"), allow(dead_code))]
pub(super) struct Statement<'a> {
    pub command: Command,
    pub sql: Cow<'a, str>,
    pub values: Cow<'a, [Value]>,
    /// The parameters without a type, in the order of the values.
    pub open: Vec<Open>,
}

/// A parameter whose type PostgreSQL finds out.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Open {
    /// Which of the values it stands for.
    pub index: usize,
    /// Where it ends in the statement. A type could be added there.
    pub end: usize,
    /// What to send instead of the value.
    pub form: Option<Vec<u8>>,
}

impl<'a> Statement<'a> {
    /// Any number of statements, just as they are.
    pub fn script(sql: impl Into<Cow<'a, str>>) -> Self {
        Statement { command: Command::Script, sql: sql.into(), values: Cow::Borrowed(&[]), open: Vec::new() }
    }

    /// Replace the `?` placeholders with the dialect's own form.
    ///
    /// Placeholders inside strings, quoted identifiers and comments are left alone, and `??` is
    /// an escaped question mark (for PostgreSQL's JSON operators). The number of placeholders
    /// must match the number of values.
    pub fn new(dialect: Dialect, command: Command, sql: &str, values: &'a [Value]) -> Result<Self> {
        let is_postgres = dialect == Dialect::Postgres;
        // What is around a parameter only matters if its value could be of several types.
        let mut context = (is_postgres && values.iter().any(|value| value.postgres_type().is_none())).then(Context::default);
        // PostgreSQL wants a type for each parameter, which a NULL doesn't have.
        let writes_nulls = is_postgres && values.iter().any(Value::is_null);
        let (mut out, mut kept, mut open) = (String::with_capacity(sql.len() + values.len() * 8), Vec::new(), Vec::new());
        let (mut seen, mut index) = (0, 0);
        let mut tokens = Tokens { sql, pos: 0, dialect };
        while let Some(token) = tokens.next() {
            match token {
                Token::Text(text) => {
                    out.push_str(text);
                    if let Some(context) = &mut context {
                        context.read(text);
                    }
                }
                Token::QuestionMark => {
                    if let Some(context) = &mut context {
                        // `@?` takes a path.
                        context.before = if out.ends_with('@') { Before::NoText } else { Before::QuestionMark };
                    }
                    out.push('?');
                }
                Token::Placeholder => {
                    let value = values.get(seen);
                    seen += 1;
                    match value {
                        Some(Value::Null) if is_postgres => out.push_str("NULL"),
                        Some(value) if is_postgres => {
                            out.push_str(&format!("${}", index + 1));
                            match (value.postgres_type(), &context) {
                                (Some(kind), _) => out.extend(["::", kind]),
                                (None, Some(context)) if context.knows_type_of(value, &sql[tokens.pos..]) => {
                                    open.push(Open { index, end: out.len(), form: None });
                                }
                                (None, _) => out.push_str(if matches!(value, Value::Json(_)) { "::jsonb" } else { "::text" }),
                            }
                            index += 1;
                            if writes_nulls {
                                kept.push(value.clone());
                            }
                        }
                        _ => out.push('?'),
                    }
                    if let Some(context) = &mut context {
                        context.before = Before::Operand;
                    }
                }
            }
        }
        if seen != values.len() {
            return Err(Error::msg(format!("wrong number of bind variables ({} for {seen}) in: {sql}", values.len())));
        }
        let values = if writes_nulls { Cow::Owned(kept) } else { Cow::Borrowed(values) };
        Ok(Statement { command, sql: Cow::Owned(out), values, open })
    }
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
            self.pos = step(self.sql, self.pos, self.dialect);
        }
        (self.pos > start).then(|| Token::Text(&self.sql[start..self.pos]))
    }
}

/// What is before something in a statement, as far as it tells of which type that is.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Before {
    /// Nothing: a condition begins here, or one of its terms.
    Term,
    /// `CASE x WHEN`: that's a comparison if `THEN` comes next.
    When,
    /// A comparison, or a column that gets a value.
    Column,
    /// `IN`, or the `VALUES` for a table: a list of what `Column` stands for comes next.
    Columns,
    /// Other results of the same expression, such as in a `CASE`.
    Results,
    /// `COALESCE` and others: a list of what `Results` stands for comes next.
    ListOfResults,
    /// An operator that no text can be next to, such as `@>` for lists and `<<` for addresses.
    NoText,
    /// `||`, which adds a text to a text or to a list of them, or a list to a list.
    Addition,
    /// The first letter of an operator such as `?|`.
    QuestionMark,
    /// Any other operator.
    Operator,
    /// `IS DISTINCT`, which may go on with `FROM`.
    Distinct,
    /// Any other word or value.
    Operand,
}

/// Something in parentheses, or the whole statement.
struct Group {
    /// What is before each of its items.
    items: Before,
    /// Whether an `AND` belongs to a `BETWEEN` that came before.
    is_range: bool,
    /// Whether this is a statement that inserts into a table.
    is_insert: bool,
    /// What is before each row after `VALUES`.
    rows: Option<Before>,
}

impl Group {
    fn new(items: Before) -> Self {
        Group { items, is_range: false, is_insert: false, rows: None }
    }
}

/// Follows a statement up to the next parameter.
struct Context {
    /// The open groups, the innermost last. There is always one.
    groups: Vec<Group>,
    before: Before,
}

impl Default for Context {
    fn default() -> Self {
        Context { groups: vec![Group::new(Before::Operand)], before: Before::Operand }
    }
}

impl Context {
    /// Read on.
    fn read(&mut self, sql: &str) {
        let mut pos = 0;
        while let Some(first) = sql[pos..].chars().next() {
            let rest = &sql[pos..];
            if let Some(end) = skip_opaque(sql, pos, Dialect::Postgres) {
                if !is_comment(rest) {
                    self.before = Before::Operand;
                }
                pos = end;
                continue;
            }
            pos += match first {
                c if is_word(c) => {
                    let word = word(rest);
                    self.word(word);
                    word.len()
                }
                c if is_operator(c) => {
                    let operator = operator(rest);
                    self.operator(operator);
                    operator.len()
                }
                c => {
                    self.sign(c);
                    c.len_utf8()
                }
            };
        }
    }

    fn sign(&mut self, sign: char) {
        match sign {
            '(' | '[' => {
                let items = match self.before {
                    Before::Column | Before::Columns => Before::Column,
                    Before::Results | Before::ListOfResults => Before::Results,
                    // The parameters of a function.
                    Before::Operand => Before::Operand,
                    _ => Before::Term,
                };
                self.groups.push(Group::new(items));
                self.before = items;
            }
            ')' | ']' => {
                if self.groups.len() > 1 {
                    self.groups.pop();
                }
                self.before = Before::Operand;
            }
            ',' => {
                if let Some(group) = self.groups.last_mut() {
                    group.is_range = false;
                    self.before = group.rows.unwrap_or(group.items);
                }
            }
            ';' => *self = Context::default(),
            c if c.is_whitespace() => {}
            _ => self.before = Before::Operand,
        }
    }

    fn word(&mut self, word: &str) {
        // No word that matters is longer.
        let mut letters = [0; 10];
        let word = match letters.get_mut(..word.len()) {
            Some(letters) => {
                letters.copy_from_slice(word.as_bytes());
                letters.make_ascii_uppercase();
                &*letters
            }
            None => &[],
        };
        let Some(group) = self.groups.last_mut() else { return };
        self.before = match word {
            // `= ANY (?)` is a comparison, and so is `BETWEEN SYMMETRIC ? AND ?`.
            b"ANY" | b"ALL" | b"SOME" | b"ROW" | b"SYMMETRIC" | b"ASYMMETRIC" if self.before == Before::Column => return,
            b"AND" if group.is_range => Before::Column,
            b"FROM" if self.before == Before::Distinct => Before::Column,
            b"SELECT" | b"WHERE" | b"HAVING" | b"ON" | b"AND" | b"OR" | b"NOT" => Before::Term,
            b"BETWEEN" => Before::Column,
            b"DISTINCT" => Before::Distinct,
            b"IN" => Before::Columns,
            b"VALUES" if group.is_insert => Before::Columns,
            b"VALUES" | b"COALESCE" | b"NULLIF" | b"GREATEST" | b"LEAST" => Before::ListOfResults,
            b"WHEN" => Before::When,
            b"THEN" | b"ELSE" => Before::Results,
            _ => Before::Operand,
        };
        group.is_range = word == b"BETWEEN" || group.is_range && word != b"AND";
        group.is_insert |= word == b"INSERT";
        group.rows = (word == b"VALUES").then_some(self.before);
    }

    fn operator(&mut self, operator: &str) {
        self.before = match operator {
            _ if is_comparison(operator) => Before::Column,
            "|" | "&" if self.before == Before::QuestionMark => Before::NoText,
            // Lists and JSON, networks and periods, searches, and how far something is.
            "@>" | "<@" | "&&" | "#>" | "#>>" | "#-" => Before::NoText,
            "<<" | "<<=" | ">>" | ">>=" | "&<" | "&>" | "-|-" => Before::NoText,
            "@@" | "<->" | "<=>" | "<#>" | "<+>" => Before::NoText,
            "||" => Before::Addition,
            _ => Before::Operator,
        };
    }

    /// Whether PostgreSQL can tell the type of a parameter for this value. `rest` is what comes
    /// after it.
    fn knows_type_of(&self, value: &Value, rest: &str) -> bool {
        let is_list = matches!(value, Value::Json(_));
        match (self.before, After::of(rest)) {
            (_, After::Cast) => is_list,
            (Before::Column, After::End | After::Then) => true,
            (Before::Results, After::End | After::Then) => !is_list,
            // `data #> ? = 'x'` compares what comes out of the operator.
            (Before::NoText, After::End | After::Then | After::Comparison) => true,
            (Before::Addition, After::End | After::Then | After::Comparison) => is_list,
            (Before::Term | Before::When, After::Comparison) | (Before::When, After::Then) => true,
            _ => false,
        }
    }
}

/// What comes after a parameter.
#[derive(Debug, PartialEq)]
enum After {
    /// Nothing that belongs to the same expression.
    End,
    /// The same for a parameter after `WHEN`.
    Then,
    Comparison,
    /// `::type`
    Cast,
    /// Something that binds more tightly than a comparison.
    Other,
}

impl After {
    fn of(rest: &str) -> Self {
        let mut rest = rest.trim_start();
        while let Some(length) = comment(rest, Dialect::Postgres) {
            rest = rest[length..].trim_start();
        }
        match rest.chars().next() {
            None | Some(')' | ',' | ';') => After::End,
            Some(':') if rest.starts_with("::") => After::Cast,
            Some(c) if is_operator(c) && is_comparison(operator(rest)) => After::Comparison,
            Some(c) if is_word(c) => {
                const TIGHTER: [&str; 10] = ["COLLATE", "AT", "BETWEEN", "IN", "LIKE", "ILIKE", "SIMILAR", "NOT", "OPERATOR", "OVERLAPS"];
                let word = word(rest);
                match word {
                    _ if word.eq_ignore_ascii_case("THEN") => After::Then,
                    _ if TIGHTER.iter().any(|tighter| word.eq_ignore_ascii_case(tighter)) => After::Other,
                    _ => After::End,
                }
            }
            _ => After::Other,
        }
    }
}

fn is_comment(sql: &str) -> bool {
    comment(sql, Dialect::Postgres).is_some()
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The word at the start.
fn word(sql: &str) -> &str {
    &sql[..sql.find(|c| !is_word(c)).unwrap_or(sql.len())]
}

fn is_operator(c: char) -> bool {
    "+-*/<>=~!@#%^&|`".contains(c)
}

/// The operator at the start.
fn operator(sql: &str) -> &str {
    let is_end = |(at, c): &(usize, char)| !is_operator(*c) || *at > 0 && is_comment(&sql[*at..]);
    &sql[..sql.char_indices().find(is_end).map_or(sql.len(), |(at, _)| at)]
}

fn is_comparison(operator: &str) -> bool {
    matches!(operator, "=" | "<>" | "!=" | "<" | "<=" | ">" | ">=")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::values;
    use serde_json::json;

    fn sql(dialect: Dialect, sql: &str, values: &[Value]) -> String {
        Statement::new(dialect, Command::Execute, sql, values).unwrap().sql.into_owned()
    }

    #[test]
    fn placeholders() {
        let p = values!["x", 1];
        assert_eq!(sql(Dialect::Postgres, "a = ? AND b = '?' AND c = ?", &p), "a = $1 AND b = '?' AND c = $2::int8");
        assert_eq!(sql(Dialect::Sqlite, "a = ? AND c = ?", &p), "a = ? AND c = ?");
        assert_eq!(sql(Dialect::Postgres, "a = ? -- why?\n AND /* ? */ b = ?", &p), "a = $1 -- why?\n AND /* ? */ b = $2::int8");
        assert_eq!(sql(Dialect::Postgres, "SELECT $$ ? $$, tags ?? ?", &values!["k"]), "SELECT $$ ? $$, tags ? $1::text");
        assert_eq!(sql(Dialect::MySql, r"a = 'it\'s ?' AND b = ?", &values![1]), r"a = 'it\'s ?' AND b = ?");
        assert_eq!(sql(Dialect::Sqlite, "a = 'it''s ?' AND b = ?", &values![1]), "a = 'it''s ?' AND b = ?");
        assert_eq!(
            sql(Dialect::Postgres, "SELECT yaş FROM kişiler WHERE yaş > ?", &values![18]),
            "SELECT yaş FROM kişiler WHERE yaş > $1::int8"
        );
    }

    #[test]
    fn comments() {
        // How many parameters are in there.
        let count =
            |dialect: Dialect, sql: &str| Tokens { sql, pos: 0, dialect }.filter(|token| matches!(token, Token::Placeholder)).count();
        let all = [Dialect::Sqlite, Dialect::Postgres, Dialect::MySql];
        for (sql, counts) in [
            ("a = ? /*/ why? */ AND b = ?", [2, 2, 2]),
            ("a = ? /* /* why? */ now? */ AND b = ?", [3, 2, 3]),
            ("a = ? /* what?", [1, 1, 1]),
            ("a = ? --? */\n AND b = ?", [2, 2, 3]),
            ("a = ? --\t? */\n AND b = ? --", [2, 2, 2]),
            ("a = ? # why?\n AND b = ?", [3, 3, 2]),
        ] {
            assert_eq!(all.map(|dialect| count(dialect, sql)), counts, "{sql}");
        }
    }

    #[test]
    fn nulls_are_part_of_statements_for_postgres() {
        let values = vec![Value::Int(1), Value::Null, Value::from("x")];
        let statement = Statement::new(Dialect::Postgres, Command::Execute, "UPDATE t SET a = ?, b = ? WHERE c = ?", &values).unwrap();
        assert_eq!(statement.sql, "UPDATE t SET a = $1::int8, b = NULL WHERE c = $2");
        assert_eq!(statement.values.as_ref(), &[Value::Int(1), Value::from("x")]);
        assert_eq!(statement.open, [Open { index: 1, end: statement.sql.len(), form: None }]);
        assert_eq!(Statement::new(Dialect::Sqlite, Command::Execute, "? ? ?", &values).unwrap().values.len(), 3);
    }

    #[test]
    fn values_are_counted() {
        let error = |dialect, sql| Statement::new(dialect, Command::Execute, sql, &values![1]).err().unwrap().to_string();
        assert!(error(Dialect::Sqlite, "a = ? AND b = ?").contains("wrong number of bind variables (1 for 2)"));
        assert!(error(Dialect::Postgres, "a = 1").contains("(1 for 0)"));
    }

    /// The statement with texts, or lists, as the values of all parameters.
    fn typed(statement: &str, value: Value) -> String {
        let count = statement.replace("??", "").matches('?').count();
        sql(Dialect::Postgres, statement, &vec![value; count]).replace("::text", "T").replace("::jsonb", "J")
    }

    #[test]
    fn columns_tell_the_type_of_texts() {
        for known in [
            "SELECT * FROM t WHERE a = $1",
            "WHERE a=$1 AND b <> $2 OR NOT c >= $3 ORDER BY d",
            "WHERE (a = $1) AND (b < $2)",
            "WHERE a IN ($1, $2) LIMIT 1",
            "WHERE a NOT IN ($1)",
            "WHERE (a, b) IN (($1, $2), ($3, $4))",
            "WHERE (a, b) = ($1, $2)",
            "WHERE a = ANY ($1)",
            "WHERE $1 = ANY (a)",
            "WHERE a BETWEEN $1 AND $2 AND b = $3",
            "WHERE a BETWEEN SYMMETRIC $1 AND $2",
            "WHERE a IS DISTINCT FROM $1",
            "WHERE a IS NOT DISTINCT FROM $1",
            "INSERT INTO t (a, b) VALUES ($1, $2), ($3, now()), ($4, $5) ON CONFLICT (a) DO UPDATE SET a = $6 RETURNING id",
            "WITH x AS (INSERT INTO t (a) VALUES ($1) RETURNING id) SELECT id FROM x",
            "UPDATE t SET a = $1, b = ($2) WHERE c = $3",
            "UPDATE t SET (a, b) = ROW ($1, $2)",
            "UPDATE t SET a = CASE WHEN b = $1 THEN $2 ELSE $3 END",
            "ORDER BY CASE a WHEN $1 THEN 0 WHEN $2 THEN 1 ELSE 2 END",
            "WHERE COALESCE(a, $1) = $2",
            "JOIN u ON u.a = $1 JOIN v ON $2 = v.a WHERE b = $3",
            "a = $1; b = $2",
            "a = /* it */ $1 -- that\n AND b = $2 /* is */ -- all",
            "SELECT count(*) FILTER (WHERE a = $1), b = $2 AS c",
            "WHERE address << $1 OR address >>= $2 AND b && $3",
            "WHERE data @> $1 AND data #>> $2 = $3",
            "WHERE search @@ $1 ORDER BY embedding <-> $2 LIMIT 5",
        ] {
            let count = known.matches('$').count();
            let question = (1..=count).fold(known.to_string(), |sql, n| sql.replace(&format!("${n}"), "?"));
            assert_eq!(typed(&question, "x".into()), known);
        }
        assert_eq!(typed("WHERE data @?? ? AND data ?? ?", "x".into()), "WHERE data @? $1 AND data ? $2T");
    }

    #[test]
    fn other_texts_are_texts() {
        for (statement, expected) in [
            ("SELECT ?", "SELECT $1T"),
            ("WHERE a LIKE ?", "WHERE a LIKE $1T"),
            ("WHERE a ILIKE ? AND b ~ ?", "WHERE a ILIKE $1T AND b ~ $2T"),
            ("WHERE lower(?) = ?", "WHERE lower($1T) = $2"),
            ("WHERE a = lower(?)", "WHERE a = lower($1T)"),
            ("WHERE a = coalesce_all(b, ?)", "WHERE a = coalesce_all(b, $1T)"),
            ("SELECT concat(a, ?, ?)", "SELECT concat(a, $1T, $2T)"),
            ("WHERE a = b || ?", "WHERE a = b || $1T"),
            ("UPDATE t SET tags = tags || ?", "UPDATE t SET tags = tags || $1T"),
            ("WHERE a = ? || b", "WHERE a = $1T || b"),
            ("WHERE a = ? COLLATE \"C\"", "WHERE a = $1T COLLATE \"C\""),
            ("WHERE a = ?::mood", "WHERE a = $1T::mood"),
            ("WHERE a = ? AT TIME ZONE 'UTC'", "WHERE a = $1T AT TIME ZONE 'UTC'"),
            ("WHERE ? IS NULL", "WHERE $1T IS NULL"),
            ("WHERE data ->> ? = ?", "WHERE data ->> $1T = $2"),
            ("WHERE data ?? ?", "WHERE data ? $1T"),
            ("WHERE position('a' IN ?) > 0", "WHERE position('a' IN $1T) > 0"),
            ("f(a => ?)", "f(a => $1T)"),
            ("SELECT DISTINCT a FROM t WHERE a =-?", "SELECT DISTINCT a FROM t WHERE a =-$1T"),
            ("VALUES (ARRAY[?, ?, ?])", "VALUES (ARRAY[$1T, $2T, $3T])"),
            ("LIMIT ? OFFSET ?", "LIMIT $1T OFFSET $2T"),
        ] {
            assert_eq!(typed(statement, "x".into()), expected);
        }
    }

    #[test]
    fn columns_tell_whether_a_list_is_an_array() {
        for (statement, expected) in [
            ("INSERT INTO t (a, b) VALUES (?, ?)", "INSERT INTO t (a, b) VALUES ($1, $2)"),
            ("UPDATE t SET a = ?", "UPDATE t SET a = $1"),
            ("UPDATE t SET a = a || ? WHERE b = 1", "UPDATE t SET a = a || $1 WHERE b = 1"),
            ("WHERE a @> ? AND b <@ ? OR c && ?", "WHERE a @> $1 AND b <@ $2 OR c && $3"),
            ("WHERE a = ANY(?)", "WHERE a = ANY($1)"),
            ("WHERE a ??| ? AND b ??& ? AND c ?? ?", "WHERE a ?| $1 AND b ?& $2 AND c ? $3J"),
            ("SELECT a #> ?, a #>> ?", "SELECT a #> $1, a #>> $2"),
            ("WHERE a LIKE ANY (?::text[])", "WHERE a LIKE ANY ($1T[])"),
            ("SELECT unnest(?::int[]), jsonb_array_length(?)", "SELECT unnest($1::int[]), jsonb_array_length($2J)"),
            // All of these could be unknown, and then PostgreSQL would take them for texts.
            ("SELECT COALESCE(a, ?)", "SELECT COALESCE(a, $1J)"),
            ("SELECT * FROM (VALUES (?), (?)) AS v (a)", "SELECT * FROM (VALUES ($1J), ($2J)) AS v (a)"),
            ("UPDATE t SET a = CASE WHEN b THEN ? ELSE ? END", "UPDATE t SET a = CASE WHEN b THEN $1J ELSE $2J END"),
        ] {
            assert_eq!(typed(statement, json!(["x"]).into()), expected);
        }
    }
}
