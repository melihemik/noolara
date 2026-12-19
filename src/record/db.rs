//! Database connections (SQLite, PostgreSQL, MySQL) on top of sqlx's `Any` driver,
//! with transactions and dialect-aware SQL generation.

use super::value::{FromValue, Value};
use crate::error::{Error, Result};
use sqlx::any::{AnyPoolOptions, AnyRow};
use sqlx::{Any, AnyPool, Column as _, Row as _, Transaction, ValueRef as _};
use std::future::Future;
use std::sync::{Arc, Once};
use std::time::Instant;
use tokio::sync::Mutex;

/// SQL dialect of the connected database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
            other => Err(Error::Config(format!("unsupported database scheme `{other}` in {url}"))),
        }
    }

    /// Quote an identifier (`"posts"` / `` `posts` ``). Dotted names and expressions are handled.
    pub fn quote(&self, ident: &str) -> String {
        if ident == "*" || ident.contains('(') || ident.contains(' ') || ident.contains('"') || ident.contains('`') {
            return ident.to_string();
        }
        ident
            .split('.')
            .map(|part| {
                if part == "*" {
                    part.to_string()
                } else {
                    match self {
                        Dialect::MySql => format!("`{part}`"),
                        _ => format!("\"{part}\""),
                    }
                }
            })
            .collect::<Vec<_>>()
            .join(".")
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

    /// Rewrite `?` placeholders into the dialect's form (`$1, $2` for PostgreSQL),
    /// leaving quoted strings and identifiers untouched.
    pub fn prepare(&self, sql: &str) -> String {
        if *self != Dialect::Postgres {
            return sql.to_string();
        }
        let mut out = String::with_capacity(sql.len() + 8);
        let mut n = 0;
        let mut quote: Option<char> = None;
        for c in sql.chars() {
            match quote {
                Some(q) => {
                    out.push(c);
                    if c == q {
                        quote = None;
                    }
                }
                None => match c {
                    '\'' | '"' => {
                        quote = Some(c);
                        out.push(c);
                    }
                    '?' => {
                        n += 1;
                        out.push_str(&format!("${n}"));
                    }
                    _ => out.push(c),
                },
            }
        }
        out
    }
}

/// A result row with dynamically typed columns.
#[derive(Debug, Clone, Default)]
pub struct Row {
    pub columns: Vec<String>,
    pub values: Vec<Value>,
}

impl Row {
    pub fn get(&self, column: &str) -> Option<&Value> {
        self.columns.iter().position(|c| c == column).map(|i| &self.values[i])
    }

    /// Read a column as `T`. A missing column reads as NULL (so `Option` fields default to `None`).
    pub fn get_as<T: FromValue>(&self, column: &str) -> Result<T> {
        let v = self.get(column).cloned().unwrap_or(Value::Null);
        T::from_value(v).map_err(|e| Error::msg(format!("column `{column}`: {e}")))
    }

    /// The first column of the row.
    pub fn first(&self) -> Option<&Value> {
        self.values.first()
    }

    /// The row as a JSON object.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::Value::Object(
            self.columns.iter().cloned().zip(self.values.iter().map(Value::to_json)).collect(),
        )
    }
}

/// Outcome of a write statement.
#[derive(Debug, Clone, Copy, Default)]
pub struct ExecResult {
    pub rows_affected: u64,
    pub last_insert_id: Option<i64>,
}

#[derive(Clone)]
enum Inner {
    Pool(AnyPool),
    Tx(Arc<Mutex<Option<Transaction<'static, Any>>>>),
}

/// A database handle: a connection pool, or a transaction when obtained through
/// [`Db::transaction`]. Cheap to clone.
#[derive(Clone)]
pub struct Db {
    inner: Inner,
    dialect: Dialect,
    url: Arc<str>,
    log_queries: bool,
}

impl std::fmt::Debug for Db {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Db").field("dialect", &self.dialect).field("url", &redact_url(&self.url)).finish()
    }
}

/// Hide the password part of a connection URL.
pub fn redact_url(url: &str) -> String {
    match (url.find("://"), url.rfind('@')) {
        (Some(s), Some(at)) if at > s => {
            let creds = &url[s + 3..at];
            match creds.split_once(':') {
                Some((user, _)) => format!("{}{}:[FILTERED]{}", &url[..s + 3], user, &url[at..]),
                None => url.to_string(),
            }
        }
        _ => url.to_string(),
    }
}

fn install_drivers() {
    static ONCE: Once = Once::new();
    ONCE.call_once(sqlx::any::install_default_drivers);
}

impl Db {
    /// Connect with default pool settings.
    pub async fn connect(url: &str) -> Result<Db> {
        Self::connect_with(url, 5).await
    }

    /// Connect with an explicit maximum pool size.
    pub async fn connect_with(url: &str, pool_size: u32) -> Result<Db> {
        install_drivers();
        let dialect = Dialect::from_url(url)?;
        let in_memory = url.contains(":memory:") || url.contains("mode=memory");
        let mut opts = AnyPoolOptions::new().max_connections(if in_memory { 1 } else { pool_size.max(1) });
        if in_memory {
            // Keep the single connection alive, otherwise the in-memory database vanishes.
            opts = opts.min_connections(1).idle_timeout(None).max_lifetime(None);
        }
        if dialect == Dialect::Sqlite {
            opts = opts.after_connect(|conn, _| {
                Box::pin(async move {
                    use sqlx::Executor;
                    conn.execute("PRAGMA foreign_keys = ON").await?;
                    conn.execute("PRAGMA busy_timeout = 5000").await?;
                    Ok(())
                })
            });
        }
        if dialect == Dialect::Sqlite && !in_memory {
            ensure_sqlite_parent_dir(url);
        }
        let url = if dialect == Dialect::Sqlite && !in_memory && !url.contains("mode=") {
            format!("{url}{}mode=rwc", if url.contains('?') { "&" } else { "?" })
        } else {
            url.to_string()
        };
        let pool = opts.connect(&url).await?;
        Ok(Db { inner: Inner::Pool(pool), dialect, url: url.into(), log_queries: false })
    }

    /// A fresh in-memory SQLite database (great for tests).
    pub async fn memory() -> Result<Db> {
        Self::connect("sqlite::memory:").await
    }

    /// Log every statement at `debug` level (`log_queries = true` in config).
    pub fn with_query_logging(mut self, enabled: bool) -> Self {
        self.log_queries = enabled;
        self
    }

    pub fn dialect(&self) -> Dialect {
        self.dialect
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn in_transaction(&self) -> bool {
        matches!(self.inner, Inner::Tx(_))
    }

    /// Close the pool.
    pub async fn close(&self) {
        if let Inner::Pool(p) = &self.inner {
            p.close().await;
        }
    }

    fn log(&self, sql: &str, params: &[Value], started: Instant) {
        if self.log_queries {
            log::debug!("  SQL ({:.1}ms)  {sql}  {params:?}", started.elapsed().as_secs_f64() * 1000.0);
        }
    }

    fn build<'q>(sql: &'q str, params: &[Value]) -> sqlx::query::Query<'q, Any, sqlx::any::AnyArguments<'q>> {
        let mut q = sqlx::query::<Any>(sql);
        for p in params {
            q = match p {
                Value::Null => q.bind(None::<String>),
                Value::Bool(b) => q.bind(*b),
                Value::Int(i) => q.bind(*i),
                Value::Float(f) => q.bind(*f),
                Value::Text(s) => q.bind(s.clone()),
                Value::Bytes(b) => q.bind(b.clone()),
            };
        }
        q
    }

    /// Execute a statement (`?` placeholders) and return the affected row count.
    pub async fn execute(&self, sql: &str, params: &[Value]) -> Result<ExecResult> {
        let sql = self.dialect.prepare(sql);
        let started = Instant::now();
        let q = Self::build(&sql, params);
        let res = match &self.inner {
            Inner::Pool(pool) => q.execute(pool).await?,
            Inner::Tx(tx) => {
                let mut guard = tx.lock().await;
                let conn = guard.as_mut().ok_or_else(|| Error::msg("transaction already finished"))?;
                q.execute(&mut **conn).await?
            }
        };
        self.log(&sql, params, started);
        Ok(ExecResult { rows_affected: res.rows_affected(), last_insert_id: res.last_insert_id() })
    }

    /// Run several `;`-separated statements without parameters.
    pub async fn execute_batch(&self, sql: &str) -> Result<()> {
        for stmt in split_statements(sql) {
            self.execute(&stmt, &[]).await?;
        }
        Ok(())
    }

    /// Fetch all rows.
    pub async fn fetch_all(&self, sql: &str, params: &[Value]) -> Result<Vec<Row>> {
        let sql = self.dialect.prepare(sql);
        let started = Instant::now();
        let q = Self::build(&sql, params);
        let rows = match &self.inner {
            Inner::Pool(pool) => q.fetch_all(pool).await?,
            Inner::Tx(tx) => {
                let mut guard = tx.lock().await;
                let conn = guard.as_mut().ok_or_else(|| Error::msg("transaction already finished"))?;
                q.fetch_all(&mut **conn).await?
            }
        };
        self.log(&sql, params, started);
        rows.iter().map(convert_row).collect()
    }

    /// Fetch the first row, if any.
    pub async fn fetch_optional(&self, sql: &str, params: &[Value]) -> Result<Option<Row>> {
        Ok(self.fetch_all(sql, params).await?.into_iter().next())
    }

    /// Fetch exactly one row (`RecordNotFound` otherwise).
    pub async fn fetch_one(&self, sql: &str, params: &[Value]) -> Result<Row> {
        self.fetch_optional(sql, params).await?.ok_or_else(|| Error::RecordNotFound("row".into()))
    }

    /// Fetch the first column of the first row.
    pub async fn scalar<T: FromValue>(&self, sql: &str, params: &[Value]) -> Result<T> {
        let row = self.fetch_optional(sql, params).await?;
        T::from_value(row.and_then(|r| r.values.into_iter().next()).unwrap_or(Value::Null))
    }

    /// Run `f` inside a transaction: committed when it returns `Ok`, rolled back on `Err`.
    /// Nested calls join the outer transaction.
    ///
    /// ```no_run
    /// # async fn demo(db: noolara::record::Db) -> noolara::Result<()> {
    /// db.transaction(|tx| async move {
    ///     tx.execute("UPDATE accounts SET balance = balance - 10 WHERE id = ?", &[1.into()]).await?;
    ///     tx.execute("UPDATE accounts SET balance = balance + 10 WHERE id = ?", &[2.into()]).await?;
    ///     Ok(())
    /// }).await
    /// # }
    /// ```
    pub async fn transaction<F, Fut, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(Db) -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        let pool = match &self.inner {
            Inner::Tx(_) => return f(self.clone()).await,
            Inner::Pool(p) => p,
        };
        let tx = pool.begin().await?;
        let shared = Arc::new(Mutex::new(Some(tx)));
        let tx_db = Db { inner: Inner::Tx(shared.clone()), ..self.clone() };
        let result = f(tx_db).await;
        let tx = shared.lock().await.take();
        if let Some(tx) = tx {
            match &result {
                Ok(_) => tx.commit().await?,
                Err(_) => tx.rollback().await?,
            }
        }
        result
    }

    /// Whether a table exists.
    pub async fn table_exists(&self, table: &str) -> Result<bool> {
        let (sql, params) = match self.dialect {
            Dialect::Sqlite => ("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?", vec![Value::from(table)]),
            Dialect::Postgres => (
                "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = current_schema() AND table_name = ?",
                vec![Value::from(table)],
            ),
            Dialect::MySql => (
                "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = DATABASE() AND table_name = ?",
                vec![Value::from(table)],
            ),
        };
        Ok(self.scalar::<i64>(sql, &params).await? > 0)
    }

    /// Names of all user tables.
    pub async fn tables(&self) -> Result<Vec<String>> {
        let sql = match self.dialect {
            Dialect::Sqlite => "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
            Dialect::Postgres => "SELECT table_name FROM information_schema.tables WHERE table_schema = current_schema() ORDER BY table_name",
            Dialect::MySql => "SELECT table_name FROM information_schema.tables WHERE table_schema = DATABASE() ORDER BY table_name",
        };
        let rows = self.fetch_all(sql, &[]).await?;
        Ok(rows.into_iter().filter_map(|r| r.values.into_iter().next().and_then(|v| v.as_str().map(String::from))).collect())
    }
}

impl From<&str> for Value {
    fn from(s: &str) -> Value {
        Value::Text(s.to_string())
    }
}
impl From<String> for Value {
    fn from(s: String) -> Value {
        Value::Text(s)
    }
}
impl From<i64> for Value {
    fn from(i: i64) -> Value {
        Value::Int(i)
    }
}
impl From<i32> for Value {
    fn from(i: i32) -> Value {
        Value::Int(i as i64)
    }
}
impl From<f64> for Value {
    fn from(f: f64) -> Value {
        Value::Float(f)
    }
}
impl From<bool> for Value {
    fn from(b: bool) -> Value {
        Value::Bool(b)
    }
}
impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(o: Option<T>) -> Value {
        o.map(Into::into).unwrap_or(Value::Null)
    }
}

fn convert_row(row: &AnyRow) -> Result<Row> {
    use sqlx::any::AnyTypeInfoKind as K;
    let mut columns = Vec::with_capacity(row.columns().len());
    let mut values = Vec::with_capacity(row.columns().len());
    for (i, col) in row.columns().iter().enumerate() {
        columns.push(col.name().to_string());
        let raw = row.try_get_raw(i)?;
        if raw.is_null() {
            values.push(Value::Null);
            continue;
        }
        let kind = raw.type_info().kind();
        drop(raw);
        let v = match kind {
            K::Null => Value::Null,
            K::Bool => Value::Bool(row.try_get::<bool, _>(i)?),
            K::SmallInt | K::Integer | K::BigInt => Value::Int(row.try_get::<i64, _>(i)?),
            K::Real => Value::Float(row.try_get::<f32, _>(i)? as f64),
            K::Double => Value::Float(row.try_get::<f64, _>(i)?),
            K::Text => Value::Text(row.try_get::<String, _>(i)?),
            K::Blob => Value::Bytes(row.try_get::<Vec<u8>, _>(i)?),
        };
        values.push(v);
    }
    Ok(Row { columns, values })
}

fn ensure_sqlite_parent_dir(url: &str) {
    let path = url.trim_start_matches("sqlite://").trim_start_matches("sqlite:");
    let path = path.split('?').next().unwrap_or("");
    if let Some(parent) = std::path::Path::new(path).parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
}

/// Path of the database file for a SQLite URL (None for other databases / in-memory).
pub fn sqlite_path(url: &str) -> Option<std::path::PathBuf> {
    if !url.starts_with("sqlite:") || url.contains(":memory:") {
        return None;
    }
    let path = url.trim_start_matches("sqlite://").trim_start_matches("sqlite:");
    Some(std::path::PathBuf::from(path.split('?').next().unwrap_or("")))
}

/// Split a SQL script into statements on `;` outside of quotes.
pub fn split_statements(sql: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for c in sql.chars() {
        match quote {
            Some(q) => {
                cur.push(c);
                if c == q {
                    quote = None;
                }
            }
            None if c == '\'' || c == '"' => {
                quote = Some(c);
                cur.push(c);
            }
            None if c == ';' => {
                if !cur.trim().is_empty() {
                    out.push(cur.trim().to_string());
                }
                cur.clear();
            }
            None => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialect_helpers() {
        assert_eq!(Dialect::Postgres.prepare("a = ? AND b = '?' AND c = ?"), "a = $1 AND b = '?' AND c = $2");
        assert_eq!(Dialect::Sqlite.quote("posts.title"), "\"posts\".\"title\"");
        assert_eq!(Dialect::MySql.quote("title"), "`title`");
        assert_eq!(Dialect::Sqlite.quote("COUNT(*)"), "COUNT(*)");
        assert_eq!(split_statements("a; 'x;y'; b;"), vec!["a", "'x;y'", "b"]);
        assert_eq!(redact_url("postgres://u:secret@h/db"), "postgres://u:[FILTERED]@h/db");
    }

    #[tokio::test]
    async fn sqlite_roundtrip_and_transactions() {
        let db = Db::memory().await.unwrap();
        db.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT, n REAL, flag INTEGER, data BLOB)")
            .await
            .unwrap();
        let r = db
            .execute(
                "INSERT INTO t (name, n, flag, data) VALUES (?, ?, ?, ?)",
                &[Value::from("a"), Value::Float(1.5), Value::Bool(true), Value::Bytes(vec![1, 2])],
            )
            .await
            .unwrap();
        assert_eq!(r.rows_affected, 1);
        let row = db.fetch_one("SELECT * FROM t", &[]).await.unwrap();
        assert_eq!(row.get_as::<String>("name").unwrap(), "a");
        assert_eq!(row.get_as::<f64>("n").unwrap(), 1.5);
        assert!(row.get_as::<bool>("flag").unwrap());
        assert_eq!(row.get_as::<Vec<u8>>("data").unwrap(), vec![1, 2]);
        assert_eq!(row.get_as::<Option<String>>("missing").unwrap(), None);

        let failed: Result<()> = db
            .transaction(|tx| async move {
                tx.execute("INSERT INTO t (name) VALUES ('b')", &[]).await?;
                Err(Error::msg("boom"))
            })
            .await;
        assert!(failed.is_err());
        assert_eq!(db.scalar::<i64>("SELECT COUNT(*) FROM t", &[]).await.unwrap(), 1);
        db.transaction(|tx| async move {
            tx.execute("INSERT INTO t (name) VALUES ('c')", &[]).await?;
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(db.scalar::<i64>("SELECT COUNT(*) FROM t", &[]).await.unwrap(), 2);
        assert!(db.table_exists("t").await.unwrap());
        assert_eq!(db.tables().await.unwrap(), vec!["t".to_string()]);
    }
}
