//! What the database knows about its tables.

use super::{Db, Dialect, FromRow, Row};
use crate::error::Result;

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
    /// The columns; expressions are left out.
    pub columns: Vec<String>,
    pub unique: bool,
}

/// A foreign key as it is in the database.
#[derive(Debug, Clone, PartialEq)]
pub struct ForeignKeyInfo {
    /// Empty on SQLite, which doesn't tell.
    pub name: String,
    pub column: String,
    pub to_table: String,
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
            Dialect::Sqlite => "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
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
            Dialect::Sqlite => "SELECT name, type, NOT \"notnull\" AND NOT pk, dflt_value, pk FROM pragma_table_info(?) ORDER BY cid",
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

    /// The indexes of a table, without its primary key.
    pub async fn indexes(&self, table: &str) -> Result<Vec<IndexInfo>> {
        let sql = match self.dialect() {
            Dialect::Sqlite => {
                "SELECT l.name, l.\"unique\", (SELECT group_concat(i.name, ',') FROM pragma_index_info(l.name) i) \
                 FROM pragma_index_list(?) l WHERE l.origin <> 'pk' ORDER BY l.name"
            }
            Dialect::Postgres => {
                "SELECT ic.relname::text, i.indisunique, string_agg(a.attname::text, ',' ORDER BY k.position) \
                 FROM pg_index i JOIN pg_class ic ON ic.oid = i.indexrelid \
                 CROSS JOIN LATERAL unnest(i.indkey) WITH ORDINALITY AS k(attnum, position) \
                 LEFT JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.attnum \
                 WHERE i.indrelid = to_regclass(quote_ident(current_schema()) || '.' || quote_ident(?)) AND NOT i.indisprimary \
                 GROUP BY ic.relname, i.indisunique ORDER BY ic.relname"
            }
            Dialect::MySql => {
                "SELECT index_name, MAX(non_unique) = 0, GROUP_CONCAT(column_name ORDER BY seq_in_index) \
                 FROM information_schema.statistics \
                 WHERE table_schema = DATABASE() AND table_name = ? AND index_name <> 'PRIMARY' GROUP BY index_name ORDER BY index_name"
            }
        };
        let rows = self.fetch_all(sql, &[table.into()]).await?;
        let index = |row: Row| {
            let (name, unique, columns) = <(String, bool, Option<String>)>::from_row(row)?;
            let columns = columns.unwrap_or_default().split(',').filter(|c| !c.is_empty()).map(String::from).collect();
            Ok(IndexInfo { name, columns, unique })
        };
        rows.into_iter().map(index).collect()
    }

    /// The foreign keys of a table.
    pub async fn foreign_keys(&self, table: &str) -> Result<Vec<ForeignKeyInfo>> {
        let sql = match self.dialect() {
            Dialect::Sqlite => "SELECT '', \"from\", \"table\", COALESCE(\"to\", 'id') FROM pragma_foreign_key_list(?) ORDER BY id DESC",
            Dialect::Postgres => {
                "SELECT c.conname::text, a.attname::text, t.relname::text, ta.attname::text FROM pg_constraint c \
                 JOIN pg_class t ON t.oid = c.confrelid \
                 JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = c.conkey[1] \
                 JOIN pg_attribute ta ON ta.attrelid = c.confrelid AND ta.attnum = c.confkey[1] \
                 WHERE c.contype = 'f' AND c.conrelid = to_regclass(quote_ident(current_schema()) || '.' || quote_ident(?)) ORDER BY c.conname"
            }
            Dialect::MySql => {
                "SELECT constraint_name, column_name, referenced_table_name, referenced_column_name \
                 FROM information_schema.key_column_usage \
                 WHERE table_schema = DATABASE() AND table_name = ? AND referenced_table_name IS NOT NULL ORDER BY constraint_name"
            }
        };
        let rows = self.fetch_all(sql, &[table.into()]).await?;
        let key = |row: Row| {
            let (name, column, to_table, to_column) = <(String, String, String, String)>::from_row(row)?;
            Ok(ForeignKeyInfo { name, column, to_table, to_column })
        };
        rows.into_iter().map(key).collect()
    }
}
