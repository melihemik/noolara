//! Database connections for SQLite, PostgreSQL and MySQL: queries with `?` placeholders on
//! every database, native column types, transactions with savepoints and after-commit hooks.
//!
//! # Types that only one database has
//!
//! PostgreSQL has types for addresses, ranges, enumerations, documents to search in, and extensions
//! bring more. In an application they are texts, or JSON if they consist of several things, and
//! become what the column needs: `where_eq("address", "10.0.0.7")`, or
//! `filter("address << ?", ["10.0.0.0/8"])`. If an operator goes with several types, the statement
//! has to say which one is meant: `filter("nights && ?::daterange", ["[2026-07-01,2026-07-08)"])`.
//! Some of them have [types in Rust](super::value#the-types-of-fields), too.
//!
//! # Replicas
//!
//! PostgreSQL and MySQL can keep copies of a database on other servers, which follow it with a
//! little delay. They can answer questions, so that the database itself has less to do:
//!
//! ```toml
//! [database]
//! url = "postgres://db1.example.com/blog"
//! replicas = ["postgres://db2.example.com/blog", "postgres://db3.example.com/blog"]
//! ```
//!
//! GET requests ask them. As soon as a request changes something, it asks the database itself, and
//! so do all requests of the same browser for the next `replica_delay` seconds, which are 2 unless
//! you change it: whoever has written something wants to see it. Other requests, jobs and
//! everything in a transaction only use the database itself, which also takes over if no replica
//! answers.
//!
//! [`Db::on_replica`] and [`Db::on_primary`] choose where to ask, for example for a report that
//! doesn't have to be up to date: `Order::query().sum::<Decimal>(&db.on_replica(), "total")`.
//!
//! # Several databases
//!
//! An application can have more databases than the one of `[database]`. They have names:
//!
//! ```toml
//! [databases.animals]
//! url = "postgres://db4.example.com/animals"
//! pool = 10
//! ```
//!
//! The settings are the same, and those that aren't given are as in `[database]`. Even `url` can be
//! missing: for `blog_production` it's `blog_production_animals` on the same server, and for
//! `db/development.sqlite3` the file `db/development_animals.sqlite3`. The environment variable
//! `ANIMALS_DATABASE_URL` comes before all.
//!
//! [`App::db_of`](crate::app::App::db_of) and [`Context::db_of`](crate::controller::Context::db_of)
//! know the databases by their names. Models work with all of them:
//!
//! ```no_run
//! # use noolara::prelude::*;
//! # #[derive(Model, Clone, Debug, Default, Serialize)] struct Dog { id: Id, name: String }
//! # impl Model for Dog {}
//! # struct CreateDogs;
//! # impl Migration for CreateDogs { fn version(&self) -> &'static str { "1" } }
//! async fn index(c: Context) -> Result<Response> {
//!     let dogs = Dog::query().order("name").all(c.db_of("animals")?).await?;
//!     c.render("index", context! { dogs })
//! }
//!
//! # fn f(app: Application) -> Application {
//! app.migrations_of("animals", vec![Box::new(CreateDogs)])
//! # }
//! ```
//!
//! `cargo run -- generate migration CreateDogs name:string --database=animals` writes such a
//! migration. The `db:*` commands are about all databases, or only about one with `--database
//! animals`, and in tests everyone has all of them for themselves. A query, and what it includes,
//! is about one database only, and so is a transaction. What is known about the files of records
//! is in the main one, also if the records themselves aren't.
//!
//! That's also the way to shards, which have the same tables with the rows of different customers:
//! `c.db_of(&customer.shard)?`.
//!
//! What the framework itself writes can have a database of its own, so that it isn't in the way of
//! everything else:
//!
//! ```toml
//! [databases.cache]
//! [databases.queue]
//!
//! [cache]
//! store = "database"
//! database = "cache"
//!
//! [jobs]
//! adapter = "database"
//! database = "queue"
//! ```

mod admin;
mod definitions;
mod dialect;
mod driver;
mod introspection;
pub(crate) mod lexer;
mod replicas;
mod row;
mod statement;
mod tags;
mod transaction;

pub(crate) use admin::{name_of, numbered, sibling};
pub(crate) use definitions::TableDefinition;
pub use dialect::Dialect;
pub use driver::PoolOptions;
pub use introspection::{ColumnInfo, ForeignKeyInfo, IndexInfo};
pub use row::{ExecResult, FromRow, Row};
pub(crate) use transaction::RecordEvent;

use super::encryption::Encryption;
use super::value::{FromValue, Value};
use super::{BoxFuture, boxed};
use crate::app::{App, AppInner};
use crate::error::{Error, Result};
use crate::monitoring;
use crate::support::{current, lock};
use driver::{Command, Pool, Reply};
use replicas::{Replicas, Role, is_question};
use statement::Statement;
use std::borrow::Cow;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Instant;
use tags::Tags;
use transaction::Transaction;

/// A database handle: a connection pool, or a transaction when obtained through
/// [`Db::transaction`]. Cheap to clone.
#[derive(Clone)]
pub struct Db {
    pool: Pool,
    replicas: Option<Arc<Replicas>>,
    role: Role,
    /// The one that this handle belongs to, wherever it is used.
    transaction: Option<Arc<Transaction>>,
    dialect: Dialect,
    url: Arc<str>,
    log_queries: bool,
    tags: Option<Arc<Tags>>,
    /// Whether nobody hears about its statements.
    is_quiet: bool,
    owner: Arc<Mutex<Owner>>,
}

/// Who uses the database. All handles know it.
#[derive(Default)]
struct Owner {
    app: Weak<AppInner>,
    /// What the app calls it: `primary` for the main one.
    name: String,
    encryption: Option<Arc<Encryption>>,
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

/// Say which database it's about, and what helps if there is none.
fn not_connected(error: Error, url: &str) -> Error {
    let Error::Database(source) = error else { return error };
    let (message, code) = match source.as_database_error() {
        Some(error) => (error.message().to_string(), error.code().unwrap_or_default().into_owned()),
        None => (source.to_string(), String::new()),
    };
    let is_missing = code == "3D000" || message.starts_with("Unknown database");
    let hint = if is_missing { "; `cargo run -- db:create` creates it" } else { "" };
    Error::NotConnected(format!("{}: {message}{hint}", redact_url(url)))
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
        let pool = Pool::connect(dialect, url, &options).await.map_err(|error| not_connected(error, url))?;
        Ok(Db {
            pool,
            replicas: None,
            role: Role::Automatic,
            transaction: None,
            dialect,
            url: url.into(),
            log_queries: false,
            tags: None,
            is_quiet: false,
            owner: Arc::default(),
        })
    }

    /// Let copies of the database answer questions, see [replicas](self#replicas).
    pub fn with_replicas(mut self, urls: &[impl AsRef<str>], options: &PoolOptions) -> Result<Db> {
        self.replicas = if urls.is_empty() { None } else { Some(Arc::new(Replicas::new(self.dialect, urls, options)?)) };
        Ok(self)
    }

    pub(crate) fn has_replicas(&self) -> bool {
        self.replicas.is_some()
    }

    /// A handle that asks the replicas, if there are any, wherever it's used
    /// (`connected_to(role: :reading)`). It can't change anything, also if there are none.
    pub fn on_replica(&self) -> Db {
        Db { role: Role::Replica, ..self.clone() }
    }

    /// A handle that asks the database itself and never a replica, for what has to be up to date
    /// (`connected_to(role: :writing)`).
    pub fn on_primary(&self) -> Db {
        Db { role: Role::Primary, ..self.clone() }
    }

    /// The same, for the framework's own tables: after a change in them a request may still ask
    /// replicas about others.
    pub(crate) fn unnoticed(&self) -> Db {
        Db { role: Role::Unnoticed, ..self.clone() }
    }

    /// A fresh in-memory SQLite database (great for tests).
    pub async fn memory() -> Result<Db> {
        Self::connect("sqlite::memory:").await
    }

    /// For the framework itself, which looks for news several times per second: those who read the
    /// log or watch the app would hear about little else.
    pub(crate) fn quiet(self) -> Self {
        Db { log_queries: false, is_quiet: true, ..self }
    }

    /// Log every statement at `debug` level (`log_queries = true` in config).
    pub fn with_query_logging(mut self, enabled: bool) -> Self {
        self.log_queries = enabled;
        self
    }

    /// Let every statement say in a comment where it comes from (`database.query_tags` in config).
    pub fn with_query_tags(mut self, application: &str, names: &[String]) -> Self {
        self.tags = (!names.is_empty()).then(|| Arc::new(Tags::new(application, names)));
        self
    }

    pub fn dialect(&self) -> Dialect {
        self.dialect
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    /// Whether both handles are for the same database.
    pub(crate) fn is_same(&self, other: &Db) -> bool {
        Arc::ptr_eq(&self.url, &other.url)
    }

    /// The app that was built with this database, if there is one. If there are several, it's the
    /// last of them.
    pub(crate) fn app(&self) -> Option<App> {
        App::upgrade(&self.owner().app)
    }

    pub(crate) fn set_app(&self, app: Weak<AppInner>, name: &str) {
        let mut owner = self.owner();
        (owner.app, owner.name) = (app, name.into());
    }

    fn owner(&self) -> MutexGuard<'_, Owner> {
        lock(&self.owner)
    }

    /// The keys for [encrypted attributes](super::encryption). An application sets them.
    pub fn encrypt_with(&self, encryption: Encryption) {
        self.owner().encryption = Some(Arc::new(encryption));
    }

    pub(crate) fn encryption(&self) -> Option<Arc<Encryption>> {
        self.owner().encryption.clone()
    }

    /// The keys, for something that can't be done without them.
    pub(crate) fn encryption_or_err(&self) -> Result<Arc<Encryption>> {
        let missing = || Error::Config("encrypted attributes need encryption.key: `cargo run -- db:encryption:init` makes one up".into());
        self.encryption().ok_or_else(missing)
    }

    /// Open and idle connections in the pool.
    pub fn pool_stats(&self) -> (u32, usize) {
        self.pool.stats()
    }

    /// Close all connections, as soon as those that are in use are given back.
    pub async fn close(&self) {
        self.pool.close().await;
        if let Some(replicas) = &self.replicas {
            replicas.close().await;
        }
    }

    fn log(&self, sql: &str, params: &[Value], started: Instant, was_replica: bool, error: Option<&Error>) {
        if !self.log_queries {
            return;
        }
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        let replica = if was_replica { ", replica" } else { "" };
        let params = params.iter().map(loggable).collect::<Vec<_>>().join(", ");
        match error {
            None => log::debug!("  SQL ({ms:.1}ms{replica})  {sql}  [{params}]"),
            Some(e) => log::debug!("  SQL ({ms:.1}ms{replica})  {sql}  [{params}]\n  {e}"),
        }
    }

    /// Tell those who watch the app.
    fn publish(&self, name: &'static str, started: Instant, error: Option<&Error>, payload: impl FnOnce(String) -> serde_json::Value) {
        if monitoring::is_used()
            && !self.is_quiet
            && let Ok(app) = App::of(self)
        {
            let database = self.owner().name.clone();
            monitoring::publish_in(&app, name, started, error, || payload(database));
        }
    }

    /// The replicas, if they are to answer this.
    fn replicas_for(&self, command: Command, sql: &str) -> Result<Option<&Replicas>> {
        if self.replicas.is_none() && self.role != Role::Replica {
            return Ok(None);
        }
        let is_question = is_question(command, sql);
        match self.role {
            Role::Replica if !is_question => return Err(Error::msg(format!("a handle from `on_replica` can't change anything: {sql}"))),
            Role::Automatic | Role::Primary if !is_question => current::note_change(),
            _ => {}
        }
        let asks_replica = self.role == Role::Replica || self.role == Role::Automatic && current::may_ask_replicas();
        Ok(self.replicas.as_deref().filter(|_| is_question && asks_replica))
    }

    /// The one way to the database: every statement passes through here.
    fn run<'a>(&'a self, command: Command, sql: &'a str, params: &'a [Value]) -> BoxFuture<'a, Result<Reply>> {
        boxed(self.run_unboxed(command, sql, params))
    }

    async fn run_unboxed(&self, command: Command, sql: &str, params: &[Value]) -> Result<Reply> {
        let encrypted = match params.iter().any(|value| matches!(value, Value::Secret(_))) {
            true => Cow::Owned(self.encryption_or_err()?.encrypt_all(params)?),
            false => Cow::Borrowed(params),
        };
        let mut statement = match command {
            Command::Script => Statement::script(sql),
            _ => Statement::new(self.dialect, command, sql, &encrypted)?,
        };
        // MySQL takes what comes after a semicolon for another statement.
        let has_room = command != Command::Script && !sql.trim_end().ends_with(';');
        if let Some(comment) = self.tags.as_ref().filter(|_| has_room).and_then(|tags| tags.comment()) {
            statement.sql.to_mut().push_str(&comment);
        }
        let started = Instant::now();
        let (transaction, replicas) = (self.open_transaction(), self.replicas_for(command, sql)?);
        let answer = match replicas.filter(|_| transaction.is_none()) {
            Some(replicas) => replicas.ask(&statement).await,
            None => None,
        };
        let was_replica = answer.is_some();
        let result = match (answer, transaction) {
            (Some(answer), _) => answer,
            (None, Some(transaction)) => transaction.run(&statement).await,
            (None, None) if can_be_repeated(command, sql) => self.try_again(|| self.pool.run(&statement)).await,
            (None, None) => self.pool.run(&statement).await,
        };
        let result = result.map_err(|e| e.in_statement(sql));
        current::count_query(started.elapsed());
        self.log(sql, params, started, was_replica, result.as_ref().err());
        self.publish("sql.record", started, result.as_ref().err(), |database| {
            let rows = result.as_ref().map_or(0, |reply| reply.result.rows_affected.max(reply.rows.len() as u64));
            let params: Vec<String> = params.iter().map(loggable).collect();
            serde_json::json!({ "sql": sql, "params": params, "database": database, "replica": was_replica, "rows": rows })
        });
        result
    }

    /// Do something that is a transaction of its own. If the database gives it up because others are
    /// in its way, nothing of it has happened, so it gets a few more chances.
    pub(crate) async fn try_again<T, F: Future<Output = Result<T>>>(&self, work: impl Fn() -> F) -> Result<T> {
        for pause in [10, 50, 250] {
            match work().await {
                // More belongs to a transaction that is open than what is known here.
                Err(Error::Deadlocked(message)) if !self.in_transaction() => {
                    log::debug!("trying again in {pause} ms: {message}");
                    tokio::time::sleep(std::time::Duration::from_millis(pause)).await;
                }
                result => return result,
            }
        }
        work().await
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
}

/// Whether nothing is left of a statement that has failed. Scripts and procedures can have several
/// parts, and the first ones may have been done for good.
fn can_be_repeated(command: Command, sql: &str) -> bool {
    let word = sql.trim_start().split(|c: char| !c.is_ascii_alphabetic()).next().unwrap_or_default();
    let is_one = ["SELECT", "WITH", "INSERT", "UPDATE", "DELETE", "REPLACE", "MERGE"].iter().any(|known| word.eq_ignore_ascii_case(known));
    is_one && command != Command::Script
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
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn statements_that_can_be_repeated() {
        for sql in ["INSERT INTO posts (id) VALUES (1)", "\n  with a as (select 1) update b set c = 1", "DELETE FROM posts"] {
            assert!(can_be_repeated(Command::Execute, sql), "{sql}");
            assert!(!can_be_repeated(Command::Script, sql), "{sql}");
        }
        for sql in ["CALL archive()", "DO $$ BEGIN END $$", "", "/* ? */ DELETE FROM posts", "SELECTED"] {
            assert!(!can_be_repeated(Command::Execute, sql), "{sql}");
        }
    }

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

    /// `c.db()` inside of a transaction must not wait for the only connection, nor write past it.
    #[tokio::test]
    async fn all_handles_belong_to_the_transaction() {
        let db = table().await;
        let other = table().await;
        let undone: Result<()> = db
            .transaction(|tx| {
                let (db, other) = (&db, &other);
                async move {
                    assert!(tx.in_transaction() && db.in_transaction() && !other.in_transaction());
                    insert(db, "a").await;
                    insert(other, "kept").await;
                    let insert_b = async {
                        insert(db, "b").await;
                        Ok(())
                    };
                    db.transaction(|_| insert_b).await?;
                    let nested = other.transaction(|_| async { Ok((count(db).await, count(other).await)) }).await?;
                    assert_eq!((nested, count(&tx).await), ((2, 1), 2));
                    Err(Error::msg("undo"))
                }
            })
            .await;
        assert_eq!(undone.unwrap_err().to_string(), "undo");
        assert_eq!((count(&db).await, count(&other).await, db.in_transaction()), (0, 1, false));
    }

    #[tokio::test]
    async fn rehearsals_leave_nothing_behind() {
        let db = table().await;
        let ran = Arc::new(AtomicUsize::new(0));
        let hook = || {
            let ran = ran.clone();
            |db: Db| async move {
                assert!(!db.in_transaction());
                insert(&db, "after").await;
                ran.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        };
        let seen = || ran.load(Ordering::SeqCst);
        db.rehearse(async {
            assert!(!db.in_transaction());
            db.after_commit(hook()).await?;
            assert_eq!(seen(), 1);
            let nested = async |fails: bool| -> Result<()> {
                db.join_transaction(|tx| async move {
                    assert!(tx.in_transaction());
                    tx.after_commit(hook()).await?;
                    insert(&tx, "x").await;
                    if fails { Err(Error::msg("undo")) } else { Ok(()) }
                })
                .await
            };
            assert!(nested(true).await.is_err());
            assert_eq!((seen(), count(&db).await), (1, 1));
            nested(false).await?;
            assert_eq!((seen(), count(&db).await), (2, 3));
            // One in the other.
            let more = db.rehearse(async {
                insert(&db, "y").await;
                nested(false).await?;
                Ok(count(&db).await)
            });
            assert_eq!((more.await?, count(&db).await), (6, 3));
            let refused = db.transaction(|tx| async move { tx.rehearse(async { Ok(()) }).await });
            assert_eq!(refused.await.unwrap_err().to_string(), "there is a transaction already");
            Ok(())
        })
        .await
        .unwrap();
        assert_eq!((count(&db).await, db.in_transaction()), (0, false));
    }

    /// As if the pool of the rehearsal had one connection.
    #[tokio::test]
    async fn transactions_in_a_rehearsal_wait_for_each_other() {
        use std::time::Duration;
        let db = table().await.for_rehearsals().await.unwrap();
        assert!(!db.in_transaction());
        let run = async |name: &'static str, fails: bool| -> Result<i64> {
            db.transaction(|tx| async move {
                assert!(tx.in_transaction());
                let before = count(&tx).await;
                insert(&tx, name).await;
                tokio::time::sleep(Duration::from_millis(20)).await;
                insert(&tx, name).await;
                assert_eq!(count(&tx).await, before + 2);
                if fails { Err(Error::msg("undo")) } else { Ok(before) }
            })
            .await
        };
        let later = async {
            tokio::time::sleep(Duration::from_millis(10)).await;
            insert(&db, "alone").await;
        };
        let (a, b, c, ()) = tokio::join!(run("a", false), run("b", true), run("c", false), later);
        assert!(b.is_err());
        let mut before = [a.unwrap(), c.unwrap()];
        before.sort();
        assert!(before[0] <= 1 && before[1] <= 3 && before[1] - before[0] >= 2, "{before:?}");
        assert_eq!(count(&db).await, 5);

        // Dropped in the middle.
        assert!(tokio::time::timeout(Duration::from_millis(5), run("d", false)).await.is_err());
        assert_eq!(count(&db).await, 5);
        run("e", false).await.unwrap();
        assert_eq!((count(&db).await, db.clone().in_transaction()), (7, false));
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
