//! Database connections for SQLite, PostgreSQL and MySQL: queries with `?` placeholders on
//! every database, native column types, transactions with savepoints and after-commit hooks.

mod dialect;
mod driver;
mod row;

pub use dialect::Dialect;
pub use driver::PoolOptions;
pub use row::{ExecResult, FromRow, Row};

use super::value::{FromValue, Value};
use crate::error::{Error, Result};
use driver::{Command, Pool, Reply, Tx};
use std::borrow::Cow;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

type HookFuture = Pin<Box<dyn Future<Output = Result<()>> + Send>>;
type Hook = Box<dyn FnOnce(Db) -> HookFuture + Send>;

/// An open transaction, shared by the handles passed to its closure.
struct Transaction {
    connection: tokio::sync::Mutex<Option<Tx>>,
    /// Work to do once everything is committed.
    after_commit: Mutex<Vec<Hook>>,
    savepoints: AtomicU32,
}

#[derive(Clone)]
enum Handle {
    Pool,
    Transaction(Arc<Transaction>),
}

/// A database handle: a connection pool, or a transaction when obtained through
/// [`Db::transaction`]. Cheap to clone.
#[derive(Clone)]
pub struct Db {
    pool: Pool,
    handle: Handle,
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

fn is_sqlite_memory(url: &str) -> bool {
    url.contains(":memory:") || url.contains("mode=memory")
}

/// Path of the database file for a SQLite URL (None for other databases / in-memory).
pub fn sqlite_path(url: &str) -> Option<std::path::PathBuf> {
    if !url.starts_with("sqlite:") || is_sqlite_memory(url) {
        return None;
    }
    let path = url.trim_start_matches("sqlite://").trim_start_matches("sqlite:");
    Some(std::path::PathBuf::from(path.split('?').next().unwrap_or("")))
}

impl Db {
    /// Connect with default pool settings.
    pub async fn connect(url: &str) -> Result<Db> {
        Self::connect_with(url, PoolOptions::default()).await
    }

    /// Connect with explicit pool settings.
    pub async fn connect_with(url: &str, options: PoolOptions) -> Result<Db> {
        let dialect = Dialect::from_url(url)?;
        let pool = Pool::connect(dialect, url, &options).await?;
        Ok(Db { pool, handle: Handle::Pool, dialect, url: url.into(), log_queries: false })
    }

    /// A fresh in-memory SQLite database (great for tests). It has a single connection, so
    /// inside [`Db::transaction`] use the handle passed to the closure, not the outer one.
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
        matches!(self.handle, Handle::Transaction(_))
    }

    /// Open and idle connections in the pool.
    pub fn pool_stats(&self) -> (u32, usize) {
        self.pool.stats()
    }

    /// Close the pool.
    pub async fn close(&self) {
        self.pool.close().await;
    }

    fn log(&self, sql: &str, params: &[Value], started: Instant, error: Option<&Error>) {
        if !self.log_queries {
            return;
        }
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        let params = params.iter().map(loggable).collect::<Vec<_>>().join(", ");
        match error {
            None => log::debug!("  SQL ({ms:.1}ms)  {sql}  [{params}]"),
            Some(e) => log::debug!("  SQL ({ms:.1}ms)  {sql}  [{params}]\n  {e}"),
        }
    }

    /// The one way to the database: every statement passes through here.
    async fn run(&self, command: Command, sql: &str, params: &[Value]) -> Result<Reply> {
        let (prepared, values) = match command {
            Command::Script => (Cow::Borrowed(sql), Cow::Borrowed(params)),
            _ => {
                let (prepared, values) = self.dialect.prepare(sql, params)?;
                (Cow::Owned(prepared), values)
            }
        };
        let started = Instant::now();
        let result = match &self.handle {
            Handle::Pool => self.pool.run(command, &prepared, &values).await,
            Handle::Transaction(t) => match t.connection.lock().await.as_mut() {
                Some(tx) => tx.run(command, &prepared, &values).await,
                None => Err(finished()),
            },
        };
        let result = result.map_err(|e| e.in_statement(sql));
        self.log(sql, params, started, result.as_ref().err());
        result
    }

    /// Execute a statement (`?` placeholders) and return the affected row count.
    pub async fn execute(&self, sql: &str, params: &[Value]) -> Result<ExecResult> {
        Ok(self.run(Command::Execute, sql, params).await?.result)
    }

    /// Run a SQL script: any number of `;`-separated statements, exactly as written (a `?` is
    /// not a placeholder here). Also needed for the statements MySQL cannot prepare, such as
    /// `CREATE TRIGGER`.
    pub async fn execute_batch(&self, sql: &str) -> Result<()> {
        self.run(Command::Script, sql, &[]).await.map(|_| ())
    }

    /// Fetch all rows.
    pub async fn fetch_all(&self, sql: &str, params: &[Value]) -> Result<Vec<Row>> {
        Ok(self.run(Command::FetchAll, sql, params).await?.rows)
    }

    /// Fetch the first row, if any.
    pub async fn fetch_optional(&self, sql: &str, params: &[Value]) -> Result<Option<Row>> {
        Ok(self.run(Command::FetchOptional, sql, params).await?.rows.into_iter().next())
    }

    /// Fetch exactly one row (`RecordNotFound` otherwise).
    pub async fn fetch_one(&self, sql: &str, params: &[Value]) -> Result<Row> {
        self.fetch_optional(sql, params).await?.ok_or_else(|| Error::RecordNotFound("row".into()))
    }

    /// Fetch the first column of the first row (NULL when there is none).
    pub async fn scalar<T: FromValue>(&self, sql: &str, params: &[Value]) -> Result<T> {
        let row = self.fetch_optional(sql, params).await?;
        T::from_value(row.and_then(|r| r.into_values().into_iter().next()).unwrap_or(Value::Null))
    }

    /// Run `f` inside a transaction: committed when it returns `Ok`, rolled back on `Err` (or
    /// when the future is dropped).
    ///
    /// Inside a transaction this opens a savepoint, so a nested block that fails is undone
    /// without losing the work around it (`transaction(requires_new: true)`).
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
        match &self.handle {
            Handle::Transaction(t) => self.savepoint(t, f).await,
            Handle::Pool => {
                let transaction = Arc::new(Transaction {
                    connection: tokio::sync::Mutex::new(Some(self.pool.begin().await?)),
                    after_commit: Mutex::new(Vec::new()),
                    savepoints: AtomicU32::new(0),
                });
                let inner = Db { handle: Handle::Transaction(transaction.clone()), ..self.clone() };
                let result = f(inner).await;
                let connection = transaction.connection.lock().await.take().ok_or_else(finished)?;
                let value = match result {
                    Ok(value) => value,
                    Err(e) => {
                        if let Err(rollback) = connection.rollback().await {
                            log::error!("rollback failed: {rollback}");
                        }
                        return Err(e);
                    }
                };
                connection.commit().await?;
                let hooks = std::mem::take(&mut *lock(&transaction.after_commit));
                self.run_hooks(hooks).await?;
                Ok(value)
            }
        }
    }

    async fn savepoint<F, Fut, T>(&self, transaction: &Transaction, f: F) -> Result<T>
    where
        F: FnOnce(Db) -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        let name = format!("noolara_{}", transaction.savepoints.fetch_add(1, Ordering::Relaxed) + 1);
        let hooks = lock(&transaction.after_commit).len();
        self.execute_batch(&format!("SAVEPOINT {name}")).await?;
        let result = f(self.clone()).await;
        if result.is_err() {
            lock(&transaction.after_commit).truncate(hooks);
            self.execute_batch(&format!("ROLLBACK TO SAVEPOINT {name}")).await?;
        }
        self.execute_batch(&format!("RELEASE SAVEPOINT {name}")).await?;
        result
    }

    /// Run `f` in the current transaction, opening one only when there is none (what a plain
    /// `transaction do` does in Rails). Cheaper than a nested [`Db::transaction`], but a failure
    /// must be passed on: the work done so far is not undone here.
    pub async fn join_transaction<F, Fut, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(Db) -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        match &self.handle {
            Handle::Transaction(_) => f(self.clone()).await,
            Handle::Pool => self.transaction(f).await,
        }
    }

    /// Do something once the surrounding transaction is committed, or right away outside of one
    /// (`ActiveRecord.after_all_transactions_commit`). Dropped if the transaction rolls back.
    pub async fn after_commit<F, Fut>(&self, f: F) -> Result<()>
    where
        F: FnOnce(Db) -> Fut + Send + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        match &self.handle {
            Handle::Pool => f(self.clone()).await,
            Handle::Transaction(t) => {
                lock(&t.after_commit).push(Box::new(move |db| Box::pin(f(db))));
                Ok(())
            }
        }
    }

    /// Run every hook, then report the first failure.
    async fn run_hooks(&self, hooks: Vec<Hook>) -> Result<()> {
        let mut outcome = Ok(());
        for hook in hooks {
            if let Err(e) = hook(self.clone()).await {
                log::error!("after_commit hook failed: {e}");
                outcome = outcome.and(Err(e));
            }
        }
        outcome
    }

    /// Whether a table exists.
    pub async fn table_exists(&self, table: &str) -> Result<bool> {
        let sql = match self.dialect {
            Dialect::Sqlite => "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?",
            Dialect::Postgres => "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = current_schema() AND table_name = ?",
            Dialect::MySql => "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = DATABASE() AND table_name = ?",
        };
        Ok(self.scalar::<i64>(sql, &[table.into()]).await? > 0)
    }

    /// Names of all user tables.
    pub async fn tables(&self) -> Result<Vec<String>> {
        let sql = match self.dialect {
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
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn finished() -> Error {
    Error::msg("the transaction is already finished")
}

/// A parameter as it appears in the log: long values are cut short.
fn loggable(value: &Value) -> String {
    match value {
        Value::Null => "NULL".into(),
        Value::Bytes(b) => format!("<{} bytes>", b.len()),
        Value::Text(s) if s.chars().count() > 100 => format!("{:?}...", s.chars().take(100).collect::<String>()),
        Value::Text(s) => format!("{s:?}"),
        other => other.to_string(),
    }
}

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn urls() {
        assert_eq!(redact_url("postgres://u:secret@h/db"), "postgres://u:[FILTERED]@h/db");
        assert_eq!(redact_url("sqlite::memory:"), "sqlite::memory:");
        assert_eq!(sqlite_path("sqlite://db/dev.sqlite3?mode=rwc").unwrap(), std::path::Path::new("db/dev.sqlite3"));
        assert_eq!(sqlite_path("sqlite::memory:"), None);
    }

    async fn table() -> Db {
        let db = Db::memory().await.unwrap();
        db.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT, n REAL, flag BOOLEAN, data BLOB, at DATETIME)").await.unwrap();
        db
    }

    async fn count(db: &Db) -> i64 {
        db.scalar("SELECT COUNT(*) FROM t", &[]).await.unwrap()
    }

    async fn insert(db: &Db, name: &str) {
        db.execute("INSERT INTO t (name) VALUES (?)", &[name.into()]).await.unwrap();
    }

    #[tokio::test]
    async fn roundtrip() {
        let db = table().await;
        let now = chrono::DateTime::from_timestamp_micros(1_700_000_000_123_456).unwrap();
        let r = db
            .execute(
                "INSERT INTO t (name, n, flag, data, at) VALUES (?, ?, ?, ?, ?)",
                &[Value::from("a"), Value::Float(1.5), Value::Bool(true), Value::Bytes(vec![1, 2]), now.into()],
            )
            .await
            .unwrap();
        assert_eq!((r.rows_affected, r.last_insert_id), (1, Some(1)));
        let row = db.fetch_one("SELECT * FROM t", &[]).await.unwrap();
        assert_eq!(row.get("flag"), Some(&Value::Bool(true)));
        assert_eq!(row.get("at"), Some(&Value::DateTime(now)));
        assert_eq!(row.get_as::<Vec<u8>>("data").unwrap(), vec![1, 2]);
        assert_eq!(row.get_as::<Option<String>>("missing").unwrap(), None);
        assert_eq!(<(i64, String, f64)>::from_row(row).unwrap(), (1, "a".to_string(), 1.5));
        assert!(db.table_exists("t").await.unwrap());
        assert_eq!(db.tables().await.unwrap(), vec!["t".to_string()]);
        assert!(matches!(db.fetch_one("SELECT * FROM t WHERE id = 9", &[]).await, Err(Error::RecordNotFound(_))));
    }

    #[tokio::test]
    async fn transactions_and_savepoints() {
        let db = table().await;
        let failed: Result<()> = db
            .transaction(|tx| async move {
                insert(&tx, "a").await;
                Err(Error::msg("boom"))
            })
            .await;
        assert!(failed.is_err());
        assert_eq!(count(&db).await, 0);

        db.transaction(|tx| async move {
            insert(&tx, "kept").await;
            let nested: Result<()> = tx
                .transaction(|tx| async move {
                    insert(&tx, "undone").await;
                    Err(Error::msg("only this block"))
                })
                .await;
            assert!(nested.is_err());
            tx.transaction(|tx| async move {
                insert(&tx, "nested").await;
                Ok(())
            })
            .await
        })
        .await
        .unwrap();
        let names = db.fetch_all("SELECT name FROM t ORDER BY id", &[]).await.unwrap();
        assert_eq!(names.into_iter().map(|r| String::from_row(r).unwrap()).collect::<Vec<_>>(), vec!["kept", "nested"]);
    }

    #[tokio::test]
    async fn after_commit_waits_for_the_commit() {
        let db = table().await;
        let ran = Arc::new(AtomicUsize::new(0));
        let hook = |ran: &Arc<AtomicUsize>, n: usize| {
            let ran = ran.clone();
            move |db: Db| async move {
                assert!(!db.in_transaction());
                ran.fetch_add(n, Ordering::SeqCst);
                Ok(())
            }
        };
        let (outer, inner, failed) = (hook(&ran, 1), hook(&ran, 10), hook(&ran, 100));
        let seen = ran.clone();
        db.transaction(|tx| async move {
            tx.after_commit(outer).await?;
            tx.transaction(|tx| async move { tx.after_commit(inner).await }).await?;
            let undone: Result<()> = tx
                .transaction(|tx| async move {
                    tx.after_commit(failed).await?;
                    Err(Error::msg("undo"))
                })
                .await;
            assert!(undone.is_err());
            assert_eq!(seen.load(Ordering::SeqCst), 0);
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!(ran.load(Ordering::SeqCst), 11);
        db.after_commit(hook(&ran, 1000)).await.unwrap();
        assert_eq!(ran.load(Ordering::SeqCst), 1011);
    }

    #[tokio::test]
    async fn a_dropped_transaction_rolls_back() {
        let db = table().await;
        let run = db.transaction(|tx| async move {
            insert(&tx, "lost").await;
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            Ok(())
        });
        assert!(tokio::time::timeout(std::time::Duration::from_millis(50), run).await.is_err());
        assert_eq!(count(&db).await, 0);
    }

    #[tokio::test]
    async fn file_databases_use_a_write_ahead_log() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::connect(&format!("sqlite://{}/nested/app.sqlite3", dir.path().display())).await.unwrap();
        assert_eq!(db.scalar::<String>("PRAGMA journal_mode", &[]).await.unwrap(), "wal");
        db.execute("CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT)", &[]).await.unwrap();
        // Concurrent read-then-write transactions wait for each other instead of failing.
        let tasks: Vec<_> = (0..8)
            .map(|_| {
                let db = db.clone();
                tokio::spawn(async move {
                    db.transaction(|tx| async move {
                        let n = count(&tx).await;
                        insert(&tx, &n.to_string()).await;
                        Ok(())
                    })
                    .await
                })
            })
            .collect();
        for t in tasks {
            t.await.unwrap().unwrap();
        }
        let names = db.fetch_all("SELECT name FROM t ORDER BY id", &[]).await.unwrap();
        let names: Vec<String> = names.into_iter().map(|r| String::from_row(r).unwrap()).collect();
        assert_eq!(names, (0..8).map(|n| n.to_string()).collect::<Vec<_>>());
    }
}
