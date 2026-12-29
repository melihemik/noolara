//! What the database knows about its tables.

use super::lexer::{expression_length, is, mentions, source, tokens, unquoted};
use super::{Db, Dialect, FromRow, Row};
use crate::error::Result;
use crate::record::value::{FromValue, Value};

/// A column as it is in the database.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnInfo {
    pub name: String,
    /// The database's own name for the type, such as `character varying(255)`.
    pub sql_type: String,
    pub null: bool,
    /// The default value, as the database shows it.
    pub default: Option<String>,
    pub primary_key: bool,
}

/// An index as it is in the database.
#[derive(Debug, Clone, PartialEq)]
pub struct IndexInfo {
    pub name: String,
    /// Columns and expressions, as migrations write them: `title`, `created_at DESC`,
    /// `lower(email)`.
    pub columns: Vec<String>,
    pub unique: bool,
    /// The condition of a partial index.
    pub filter: Option<String>,
    /// The kind of index, if it isn't the usual one: `gin`, `fulltext`.
    pub using: Option<String>,
    /// Columns that are only kept in the index.
    pub include: Vec<String>,
    /// Whether NULL counts as a value like others (PostgreSQL).
    pub nulls_not_distinct: bool,
    /// Whether it's a part of a constraint, and only goes with it.
    pub constraint: bool,
}

impl IndexInfo {
    pub(crate) fn new(name: String, unique: bool, columns: Vec<String>) -> Self {
        let (filter, using, include) = (None, None, Vec::new());
        IndexInfo { name, columns, unique, filter, using, include, nulls_not_distinct: false, constraint: false }
    }

    /// Read the statement that creates an index, which is all that SQLite and PostgreSQL say.
    pub(crate) fn parse(name: String, unique: bool, sql: &str, d: Dialect) -> Option<Self> {
        let all = tokens(sql, d);
        let find = |keyword: &str| all.iter().position(|token| is(Some(token), keyword));
        let items = |list: usize| {
            let inner = all.get(list)?.strip_prefix('(')?.strip_suffix(')')?;
            Some(tokens(inner, d).split(|token| *token == ",").map(|item| indexed(inner, item)).collect())
        };
        let list = find("ON").and_then(|on| (on..all.len()).find(|i| all[*i].starts_with('(')))?;
        let mut index = Self::new(name, unique, items(list)?);
        let condition = find("WHERE").map_or(&[][..], |start| &all[start + 1..]);
        index.filter = match condition {
            [] => None,
            // PostgreSQL adds parentheses.
            [only] => Some(only.strip_prefix('(').and_then(|sql| sql.strip_suffix(')')).unwrap_or(only).to_string()),
            _ => Some(source(sql, condition)),
        };
        index.using =
            find("USING").filter(|i| *i < list).and_then(|i| all.get(i + 1)).filter(|method| **method != "btree").map(|m| m.to_string());
        index.include = find("INCLUDE").and_then(|i| items(i + 1)).unwrap_or_default();
        index.nulls_not_distinct = find("DISTINCT").is_some_and(|i| i > list && is(all.get(i - 1), "NOT"));
        Some(index)
    }

    /// Whether a column is in the index, in an expression or in the condition.
    pub(crate) fn mentions(&self, column: &str, d: Dialect) -> bool {
        self.columns.iter().chain(&self.include).chain(&self.filter).any(|sql| mentions(sql, column, d))
    }
}

/// A column or an expression with its options, the way that migrations write it.
fn indexed(whole: &str, item: &[&str]) -> String {
    let (target, options) = item.split_at(expression_length(item));
    let target = match target {
        [group] if group.starts_with('(') => {
            let mut group = *group;
            while let Some(inner) = group.strip_prefix('(').and_then(|inner| inner.strip_suffix(')')) {
                match tokens(inner, Dialect::Postgres)[..] {
                    [only] if only.starts_with('(') => group = only,
                    _ => break,
                }
            }
            group.to_string()
        }
        [only] => unquoted(only),
        // PostgreSQL adds a cast to `LOWER(email)`: `lower((email)::text)`.
        [function, arguments] if arguments.starts_with('(') => {
            let inner = arguments.trim_start_matches('(').trim_end_matches(')');
            let column = inner.strip_suffix(")::text").unwrap_or(inner);
            let is_name = !column.is_empty() && unquoted(column).chars().all(|c| c.is_alphanumeric() || c == '_');
            if is_name { format!("{function}({})", unquoted(column)) } else { source(whole, target) }
        }
        _ => format!("({})", source(whole, target)),
    };
    let options = options.iter().filter(|option| !option.eq_ignore_ascii_case("ASC")).map(|option| option.to_string());
    [target].into_iter().chain(options).collect::<Vec<_>>().join(" ")
}

/// A foreign key as it is in the database.
#[derive(Debug, Clone, PartialEq)]
pub struct ForeignKeyInfo {
    /// Empty on SQLite, which doesn't tell.
    pub name: String,
    /// `user_id`, or a list such as `store_id, product_sku`.
    pub column: String,
    pub to_table: String,
    /// `id`, or a list of as many columns.
    pub to_column: String,
}

impl Db {
    /// Whether a table exists.
    pub async fn table_exists(&self, table: &str) -> Result<bool> {
        let sql = match self.dialect() {
            Dialect::Sqlite => "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?",
            Dialect::Postgres => "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = current_schema() AND table_name = ?",
            Dialect::MySql => "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = DATABASE() AND table_name = ?",
        };
        Ok(self.scalar::<i64>(sql, &[table.into()]).await? > 0)
    }

    /// Names of all user tables.
    pub async fn tables(&self) -> Result<Vec<String>> {
        let sql = match self.dialect() {
            // Those that virtual tables keep their data in aren't for others.
            Dialect::Sqlite => {
                "SELECT name FROM pragma_table_list WHERE schema = 'main' AND type IN ('table', 'virtual') \
                 AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' ORDER BY name"
            }
            Dialect::Postgres => {
                "SELECT table_name FROM information_schema.tables \
                 WHERE table_schema = current_schema() AND table_type = 'BASE TABLE' ORDER BY table_name"
            }
            Dialect::MySql => {
                "SELECT table_name FROM information_schema.tables \
                 WHERE table_schema = DATABASE() AND table_type = 'BASE TABLE' ORDER BY table_name"
            }
        };
        self.fetch_all(sql, &[]).await?.into_iter().map(String::from_row).collect()
    }

    /// The columns of a table, in their order.
    pub async fn columns(&self, table: &str) -> Result<Vec<ColumnInfo>> {
        let sql = match self.dialect() {
            // The hidden ones are arguments of virtual tables.
            Dialect::Sqlite => {
                "SELECT name, type, NOT \"notnull\" AND NOT pk, dflt_value, pk FROM pragma_table_xinfo(?) WHERE hidden <> 1 ORDER BY cid"
            }
            Dialect::Postgres => {
                "SELECT a.attname::text, format_type(a.atttypid, a.atttypmod), NOT a.attnotnull, pg_get_expr(d.adbin, d.adrelid), \
                 EXISTS (SELECT 1 FROM pg_index i WHERE i.indrelid = a.attrelid AND i.indisprimary AND a.attnum = ANY (i.indkey)) \
                 FROM pg_attribute a \
                 LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
                 WHERE a.attrelid = to_regclass(quote_ident(current_schema()) || '.' || quote_ident(?)) \
                 AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum"
            }
            Dialect::MySql => {
                "SELECT column_name, column_type, is_nullable = 'YES', column_default, column_key = 'PRI' \
                 FROM information_schema.columns WHERE table_schema = DATABASE() AND table_name = ? ORDER BY ordinal_position"
            }
        };
        let rows = self.fetch_all(sql, &[table.into()]).await?;
        let column = |row: Row| {
            let (name, sql_type, null, default, primary_key) = <(String, String, bool, Option<String>, bool)>::from_row(row)?;
            Ok(ColumnInfo { name, sql_type, null, default, primary_key })
        };
        rows.into_iter().map(column).collect()
    }

    /// The columns of a table's primary key, in the order that they have there. There can be several
    /// or none.
    pub async fn primary_key(&self, table: &str) -> Result<Vec<String>> {
        let sql = match self.dialect() {
            Dialect::Sqlite => "SELECT name FROM pragma_table_info(?) WHERE pk > 0 ORDER BY pk",
            Dialect::Postgres => {
                "SELECT a.attname::text FROM pg_index i \
                 CROSS JOIN LATERAL unnest(i.indkey) WITH ORDINALITY AS part (number, position) \
                 JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = part.number \
                 WHERE i.indisprimary AND i.indrelid = to_regclass(quote_ident(current_schema()) || '.' || quote_ident(?)) \
                 ORDER BY part.position"
            }
            Dialect::MySql => {
                "SELECT column_name FROM information_schema.statistics \
                 WHERE table_schema = DATABASE() AND table_name = ? AND index_name = 'PRIMARY' ORDER BY seq_in_index"
            }
        };
        self.fetch_all(sql, &[table.into()]).await?.into_iter().map(String::from_row).collect()
    }

    /// The indexes of a table, without its primary key.
    pub async fn indexes(&self, table: &str) -> Result<Vec<IndexInfo>> {
        let d = self.dialect();
        let sql = match d {
            // Those of UNIQUE constraints have no statement.
            Dialect::Sqlite => {
                "SELECT l.name, l.\"unique\", l.origin = 'u', m.sql, (SELECT group_concat(i.name, ',') FROM pragma_index_info(l.name) i) \
                 FROM pragma_index_list(?) l LEFT JOIN sqlite_master m ON m.type = 'index' AND m.name = l.name \
                 WHERE l.origin <> 'pk' ORDER BY l.name"
            }
            Dialect::Postgres => {
                "SELECT ic.relname::text, i.indisunique, \
                 EXISTS (SELECT 1 FROM pg_constraint c WHERE c.conindid = i.indexrelid AND c.conrelid = i.indrelid AND c.contype <> 'f'), \
                 pg_get_indexdef(i.indexrelid), NULL::text \
                 FROM pg_index i JOIN pg_class ic ON ic.oid = i.indexrelid \
                 WHERE i.indrelid = to_regclass(quote_ident(current_schema()) || '.' || quote_ident(?)) AND NOT i.indisprimary \
                 ORDER BY ic.relname"
            }
            Dialect::MySql => return self.indexes_of_mysql(table).await,
        };
        let index = |row: Row| {
            let (name, unique, constraint, sql, columns) = <(String, bool, bool, Option<String>, Option<String>)>::from_row(row)?;
            let columns = || columns.unwrap_or_default().split(',').filter(|c| !c.is_empty()).map(String::from).collect();
            let parsed = sql.and_then(|sql| IndexInfo::parse(name.clone(), unique, &sql, d));
            Ok(IndexInfo { constraint, ..parsed.unwrap_or_else(|| IndexInfo::new(name, unique, columns())) })
        };
        self.fetch_all(sql, &[table.into()]).await?.into_iter().map(index).collect()
    }

    async fn indexes_of_mysql(&self, table: &str) -> Result<Vec<IndexInfo>> {
        // Not all versions have the column `expression`.
        let sql = "SELECT index_name, non_unique = 0, index_type, column_name, sub_part, collation, s.* \
                   FROM information_schema.statistics s \
                   WHERE table_schema = DATABASE() AND table_name = ? AND index_name <> 'PRIMARY' ORDER BY index_name, seq_in_index";
        let mut indexes: Vec<IndexInfo> = Vec::new();
        for row in self.fetch_all(sql, &[table.into()]).await? {
            let expression = row.columns().iter().position(|name| name.eq_ignore_ascii_case("expression"));
            let expression = expression.map_or(Ok(None), |i| Option::<String>::from_value(row.values()[i].clone()))?;
            type Part = (String, bool, String, Option<String>, Option<i64>, Option<String>);
            let (name, unique, kind, column, length, order) = <Part>::from_row(first_values(row, 6))?;
            let mut part = match (column, expression) {
                (Some(column), _) => length.map_or(column.clone(), |length| format!("{column}({length})")),
                (None, Some(expression)) => {
                    let expression = expression.replace("\\'", "'");
                    indexed(&expression, &tokens(&expression, Dialect::MySql))
                }
                (None, None) => continue,
            };
            if order.as_deref() == Some("D") {
                part.push_str(" DESC");
            }
            if indexes.last().is_none_or(|last| last.name != name) {
                let using = Some(kind.to_lowercase()).filter(|kind| ["fulltext", "spatial"].contains(&kind.as_str()));
                indexes.push(IndexInfo { using, ..IndexInfo::new(name, unique, Vec::new()) });
            }
            indexes.last_mut().expect("just pushed").columns.push(part);
        }
        Ok(indexes)
    }

    /// The foreign keys of a table.
    pub async fn foreign_keys(&self, table: &str) -> Result<Vec<ForeignKeyInfo>> {
        let sql = match self.dialect() {
            // Without columns, it refers to the primary key.
            Dialect::Sqlite => {
                "SELECT k.seq, '', k.\"from\", k.\"table\", \
                 COALESCE(k.\"to\", (SELECT name FROM pragma_table_info(k.\"table\") WHERE pk = k.seq + 1), 'id') \
                 FROM pragma_foreign_key_list(?) k ORDER BY k.id DESC, k.seq"
            }
            Dialect::Postgres => {
                "SELECT pair.position - 1, c.conname::text, a.attname::text, t.relname::text, ta.attname::text FROM pg_constraint c \
                 JOIN pg_class t ON t.oid = c.confrelid \
                 CROSS JOIN LATERAL unnest(c.conkey, c.confkey) WITH ORDINALITY AS pair (own, other, position) \
                 JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = pair.own \
                 JOIN pg_attribute ta ON ta.attrelid = c.confrelid AND ta.attnum = pair.other \
                 WHERE c.contype = 'f' AND c.conrelid = to_regclass(quote_ident(current_schema()) || '.' || quote_ident(?)) \
                 ORDER BY c.conname, pair.position"
            }
            Dialect::MySql => {
                "SELECT ordinal_position - 1, constraint_name, column_name, referenced_table_name, referenced_column_name \
                 FROM information_schema.key_column_usage \
                 WHERE table_schema = DATABASE() AND table_name = ? AND referenced_table_name IS NOT NULL \
                 ORDER BY constraint_name, ordinal_position"
            }
        };
        let mut keys: Vec<ForeignKeyInfo> = Vec::new();
        for row in self.fetch_all(sql, &[table.into()]).await? {
            let (position, name, column, to_table, to_column) = <(i64, String, String, String, String)>::from_row(row)?;
            match keys.last_mut() {
                Some(key) if position > 0 => {
                    key.column.push_str(&format!(", {column}"));
                    key.to_column.push_str(&format!(", {to_column}"));
                }
                _ => keys.push(ForeignKeyInfo { name, column, to_table, to_column }),
            }
        }
        Ok(keys)
    }
}

fn first_values(row: Row, count: usize) -> Row {
    let columns = row.columns()[..count].to_vec();
    let values: Vec<Value> = row.into_values().into_iter().take(count).collect();
    Row::new(columns.into(), values)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statements_of_indexes() {
        let parse = |sql: &str, d: Dialect| IndexInfo::parse("i".into(), false, sql, d).unwrap();
        let index = parse(
            "CREATE UNIQUE INDEX i ON public.posts USING btree (lower((email)::text), \"userId\" DESC NULLS LAST, ((likes + views))) \
             INCLUDE (title) NULLS NOT DISTINCT WITH (fillfactor='70') WHERE ((deleted_at IS NULL) AND (on_sale IS NULL))",
            Dialect::Postgres,
        );
        assert_eq!(index.columns, ["lower(email)", "userId DESC NULLS LAST", "(likes + views)"]);
        assert_eq!((index.include, index.nulls_not_distinct, index.using), (vec!["title".to_string()], true, None));
        assert_eq!(index.filter.as_deref(), Some("(deleted_at IS NULL) AND (on_sale IS NULL)"));

        let index = parse("CREATE INDEX i ON public.\"Posts\" USING gin (title gin_trgm_ops, COALESCE(a, b))", Dialect::Postgres);
        assert_eq!(index.columns, ["title gin_trgm_ops", "COALESCE(a, b)"]);
        assert_eq!((index.using.as_deref(), index.filter, index.nulls_not_distinct), (Some("gin"), None, false));

        let index =
            parse("create index if not exists `on` on [posts] (`title` ASC, a + b desc, LOWER(`name`)) where a <> ')'", Dialect::Sqlite);
        assert_eq!(index.columns, ["title", "(a + b) desc", "LOWER(name)"]);
        assert_eq!(index.filter.as_deref(), Some("a <> ')'"));
    }
}
