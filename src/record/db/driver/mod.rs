//! The native sqlx drivers behind one dynamically typed interface.
//!
//! Each database module knows how to bind a [`Value`](crate::record::Value) and how to read any
//! column of a row back into one, using the database's own types.

use super::dialect::Dialect;
use super::row::{ExecResult, Row};
use super::statement::Statement;
use crate::error::Result;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mysql"))]
use crate::record::value::Value;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

/// Implements `run` for one database from its `query`, `exec_result` and `value` functions.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mysql"))]
macro_rules! driver {
    ($database:ty, $row:ty) => {
        /// The result is boxed on purpose: sqlx's own futures only count as `Send` as long as the
        /// compiler can see their exact lifetimes, which it can't inside a caller's `async` block.
        pub fn run<'a, E>(executor: E, statement: &'a Statement<'a>) -> BoxFuture<'a, Result<Reply>>
        where
            E: sqlx::Executor<'a, Database = $database> + 'a,
        {
            Box::pin(async move {
                Ok(match statement.command {
                    Command::Execute => Reply::done(exec_result(executor.execute(query(statement)).await?)),
                    Command::Script => Reply::done(exec_result(executor.execute(sqlx::raw_sql(&statement.sql)).await?)),
                    Command::FetchAll => Reply::rows(convert(&executor.fetch_all(query(statement)).await?)?),
                    Command::FetchOptional => Reply::rows(convert(executor.fetch_optional(query(statement)).await?.as_slice())?),
                })
            })
        }

        fn convert(rows: &[$row]) -> Result<Vec<Row>> {
            let Some(first) = rows.first() else { return Ok(Vec::new()) };
            let names: Arc<[String]> = first.columns().iter().map(|c| c.name().to_string()).collect();
            rows.iter()
                .map(|row| {
                    let values = (0..names.len()).map(|i| value(row, i)).collect::<Result<Vec<Value>>>()?;
                    Ok(Row::new(names.clone(), values))
                })
                .collect()
        }
    };
}

#[cfg(feature = "mysql")]
mod mysql;
#[cfg(feature = "postgres")]
mod postgres;
#[cfg(feature = "sqlite")]
mod sqlite;

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Connection pool settings.
#[derive(Debug, Clone)]
pub struct PoolOptions {
    pub max_connections: u32,
    /// How long to wait for a free connection (`checkout_timeout`).
    pub acquire_timeout: Duration,
    /// Close connections that were idle for this long.
    pub idle_timeout: Option<Duration>,
    /// Whether SQLite checks foreign keys. The other databases always do.
    pub foreign_keys: bool,
}

impl Default for PoolOptions {
    fn default() -> Self {
        PoolOptions {
            max_connections: 5,
            acquire_timeout: Duration::from_secs(5),
            idle_timeout: Some(Duration::from_secs(300)),
            foreign_keys: true,
        }
    }
}

/// How to run a statement.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Command {
    Execute,
    /// As it is: any number of statements, not prepared, without parameters.
    Script,
    FetchAll,
    FetchOptional,
}

#[derive(Default)]
pub(super) struct Reply {
    pub result: ExecResult,
    pub rows: Vec<Row>,
}

#[allow(dead_code)]
impl Reply {
    fn done(result: ExecResult) -> Self {
        Reply { result, rows: Vec::new() }
    }

    fn rows(rows: Vec<Row>) -> Self {
        Reply { result: ExecResult::default(), rows }
    }
}

#[derive(Clone)]
pub(super) enum Pool {
    #[cfg(feature = "sqlite")]
    Sqlite(sqlx::SqlitePool),
    #[cfg(feature = "postgres")]
    Postgres(sqlx::PgPool),
    #[cfg(feature = "mysql")]
    MySql(sqlx::MySqlPool),
    /// Never constructed; keeps a build without any driver compiling.
    #[allow(dead_code)]
    None,
}

pub(super) enum Tx {
    #[cfg(feature = "sqlite")]
    Sqlite(sqlx::Transaction<'static, sqlx::Sqlite>),
    #[cfg(feature = "postgres")]
    Postgres(sqlx::Transaction<'static, sqlx::Postgres>),
    #[cfg(feature = "mysql")]
    MySql(sqlx::Transaction<'static, sqlx::MySql>),
    #[allow(dead_code)]
    None,
}

/// Run the same code for whichever driver a pool or transaction belongs to; `driver` names the
/// matching module.
macro_rules! with_driver {
    ($enum:ident, $value:expr, $inner:ident => $body:expr) => {
        match $value {
            #[cfg(feature = "sqlite")]
            $enum::Sqlite($inner) => {
                #[allow(unused_imports)]
                use sqlite as driver;
                $body
            }
            #[cfg(feature = "postgres")]
            $enum::Postgres($inner) => {
                #[allow(unused_imports)]
                use postgres as driver;
                $body
            }
            #[cfg(feature = "mysql")]
            $enum::MySql($inner) => {
                #[allow(unused_imports)]
                use mysql as driver;
                $body
            }
            $enum::None => unreachable!("no database driver is compiled in"),
        }
    };
}

#[allow(dead_code)]
fn not_compiled(dialect: Dialect) -> crate::Error {
    crate::Error::Config(format!(
        "{0} support is not compiled in; add the `{0}` feature: noolara = {{ version = \"{1}\", features = [\"{0}\"] }}",
        dialect.as_str(),
        env!("CARGO_PKG_VERSION"),
    ))
}

#[allow(unused_variables)]
impl Pool {
    pub(super) async fn connect(dialect: Dialect, url: &str, options: &PoolOptions) -> Result<Pool> {
        match dialect {
            #[cfg(feature = "sqlite")]
            Dialect::Sqlite => Ok(Pool::Sqlite(sqlite::connect(url, options).await?)),
            #[cfg(feature = "postgres")]
            Dialect::Postgres => Ok(Pool::Postgres(postgres::connect(url, options).await?)),
            #[cfg(feature = "mysql")]
            Dialect::MySql => Ok(Pool::MySql(mysql::connect(url, options).await?)),
            #[allow(unreachable_patterns)]
            other => Err(not_compiled(other)),
        }
    }

    /// The same, but it connects when there is something to do.
    pub(super) fn prepare(dialect: Dialect, url: &str, options: &PoolOptions) -> Result<Pool> {
        match dialect {
            #[cfg(feature = "sqlite")]
            Dialect::Sqlite => Ok(Pool::Sqlite(sqlite::prepare(url, options)?)),
            #[cfg(feature = "postgres")]
            Dialect::Postgres => Ok(Pool::Postgres(postgres::prepare(url, options)?)),
            #[cfg(feature = "mysql")]
            Dialect::MySql => Ok(Pool::MySql(mysql::prepare(url, options)?)),
            #[allow(unreachable_patterns)]
            other => Err(not_compiled(other)),
        }
    }

    pub(super) fn run<'a>(&'a self, statement: &'a Statement<'a>) -> BoxFuture<'a, Result<Reply>> {
        #[cfg(feature = "postgres")]
        if let Pool::Postgres(pool) = self {
            return Box::pin(async move { postgres::run_prepared(&mut *pool.acquire().await?, statement, true).await });
        }
        with_driver!(Pool, self, pool => driver::run(pool, statement))
    }

    pub(super) async fn begin(&self) -> Result<Tx> {
        match self {
            // Take the write lock up front: a transaction that reads first and writes later
            // would otherwise fail with "database is locked" instead of waiting its turn.
            #[cfg(feature = "sqlite")]
            Pool::Sqlite(pool) => Ok(Tx::Sqlite(pool.begin_with("BEGIN IMMEDIATE").await?)),
            #[cfg(feature = "postgres")]
            Pool::Postgres(pool) => Ok(Tx::Postgres(pool.begin().await?)),
            #[cfg(feature = "mysql")]
            Pool::MySql(pool) => Ok(Tx::MySql(pool.begin().await?)),
            Pool::None => unreachable!("no database driver is compiled in"),
        }
    }

    pub(super) async fn close(&self) {
        with_driver!(Pool, self, pool => {
            pool.close().await;
            // sqlx overlooks the ones that are given back at this moment.
            while pool.size() > 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
                pool.close().await;
            }
        })
    }

    /// Open and idle connections.
    pub(super) fn stats(&self) -> (u32, usize) {
        with_driver!(Pool, self, pool => (pool.size(), pool.num_idle()))
    }
}

#[allow(unused_variables)]
impl Tx {
    pub(super) fn run<'a>(&'a mut self, statement: &'a Statement<'a>) -> BoxFuture<'a, Result<Reply>> {
        #[cfg(feature = "postgres")]
        if let Tx::Postgres(tx) = self {
            // The error has already ended the transaction, but the next one will work.
            return Box::pin(postgres::run_prepared(tx, statement, false));
        }
        with_driver!(Tx, self, tx => driver::run(&mut **tx, statement))
    }

    /// Look at the constraints that wait for the end of the transaction.
    pub(super) async fn check_deferred(&mut self) -> Result<()> {
        match self {
            #[cfg(feature = "sqlite")]
            Tx::Sqlite(_) => {
                // Reading all tables is only worth it if there is such a constraint.
                let sql = "SELECT 1 FROM sqlite_master CROSS JOIN pragma_foreign_keys CROSS JOIN pragma_foreign_key_check \
                           WHERE sql LIKE '%DEFERRABLE%' AND foreign_keys LIMIT 1";
                let wrong = self.run(&Statement::new(Dialect::Sqlite, Command::FetchOptional, sql, &[])?).await?;
                if !wrong.rows.is_empty() {
                    return Err(crate::Error::InvalidForeignKey("FOREIGN KEY constraint failed".into()));
                }
            }
            #[cfg(feature = "postgres")]
            Tx::Postgres(_) => {
                let sql = "SAVEPOINT noolara_check; SET CONSTRAINTS ALL IMMEDIATE; \
                           ROLLBACK TO SAVEPOINT noolara_check; RELEASE SAVEPOINT noolara_check";
                self.run(&Statement::script(sql)).await?;
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) async fn commit(self) -> Result<()> {
        with_driver!(Tx, self, tx => Ok(tx.commit().await?))
    }

    pub(super) async fn rollback(self) -> Result<()> {
        with_driver!(Tx, self, tx => Ok(tx.rollback().await?))
    }
}

/// Pool settings common to all databases.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "mysql"))]
fn pool_options<DB: sqlx::Database>(options: &PoolOptions) -> sqlx::pool::PoolOptions<DB> {
    sqlx::pool::PoolOptions::new()
        .max_connections(options.max_connections.max(1))
        .acquire_timeout(options.acquire_timeout)
        .idle_timeout(options.idle_timeout)
}

/// Open the pool of a database server. A pool keeps trying until its timeout, and then only says
/// that it timed out. A single connection finds out at once what is wrong.
#[cfg(any(feature = "postgres", feature = "mysql"))]
async fn connect_server<DB: sqlx::Database>(
    options: &PoolOptions,
    connect: <DB::Connection as sqlx::Connection>::Options,
) -> Result<sqlx::Pool<DB>> {
    use sqlx::{ConnectOptions, Connection};
    let first = tokio::time::timeout(options.acquire_timeout, connect.connect()).await;
    first.map_err(|_| sqlx::Error::PoolTimedOut)??.close().await?;
    Ok(pool_options::<DB>(options).connect_lazy_with(connect))
}
