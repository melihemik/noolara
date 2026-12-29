//! SQLite: bundled, used through files or in memory.

use super::*;
use crate::support::time::{format_db_timestamp, parse_timestamp};
use chrono::{NaiveDate, NaiveTime};
use rust_decimal::prelude::ToPrimitive;
use sqlx::sqlite::{SqliteArguments, SqliteConnectOptions, SqliteJournalMode, SqliteQueryResult, SqliteRow, SqliteSynchronous};
use sqlx::{Column, Row as _, Sqlite, SqlitePool, TypeInfo, ValueRef};
use std::str::FromStr;
use std::sync::Arc;

pub async fn connect(url: &str, options: &PoolOptions) -> Result<SqlitePool> {
    let (pool, connect) = settings(url, options)?;
    Ok(pool.connect_with(connect).await?)
}

/// A pool that connects when there is something to do.
pub fn prepare(url: &str, options: &PoolOptions) -> Result<SqlitePool> {
    let (pool, connect) = settings(url, options)?;
    Ok(pool.connect_lazy_with(connect))
}

fn settings(url: &str, options: &PoolOptions) -> Result<(sqlx::sqlite::SqlitePoolOptions, SqliteConnectOptions)> {
    let in_memory = crate::record::db::is_sqlite_memory(url);
    let mut connect = SqliteConnectOptions::from_str(url)?.foreign_keys(options.foreign_keys).busy_timeout(options.acquire_timeout);
    if in_memory {
        // The database lives as long as its only connection.
        let pool = pool_options::<Sqlite>(options).max_connections(1).min_connections(1).idle_timeout(None).max_lifetime(None);
        return Ok((pool, connect));
    }
    if !url.contains("mode=ro") && !url.contains("immutable=") {
        // Readers don't block the writer with a write-ahead log.
        connect = connect.journal_mode(SqliteJournalMode::Wal).synchronous(SqliteSynchronous::Normal);
        if !url.contains("mode=") {
            connect = connect.create_if_missing(true);
            if let Some(dir) = crate::record::db::sqlite_path(url).as_deref().and_then(|p| p.parent())
                && !dir.as_os_str().is_empty()
            {
                std::fs::create_dir_all(dir)?;
            }
        }
    }
    Ok((pool_options::<Sqlite>(options), connect))
}

fn query<'q>(statement: &'q Statement<'q>) -> sqlx::query::Query<'q, Sqlite, SqliteArguments<'q>> {
    // Prepared again each time, which takes about 15 µs: a statement that sqlx keeps doesn't notice
    // when its table gets another column, and then loses rows without a word.
    let mut q = sqlx::query::<Sqlite>(&statement.sql).persistent(false);
    for p in statement.values.iter() {
        q = match p {
            Value::Null => q.bind(None::<String>),
            Value::Bool(b) => q.bind(*b),
            Value::Int(i) => q.bind(*i),
            Value::Float(f) => q.bind(*f),
            Value::Text(s) => q.bind(s.as_str()),
            Value::Bytes(b) => q.bind(b.as_slice()),
            // Numbers up to 15 digits survive the trip through SQLite's REAL unchanged;
            // longer ones are kept exactly, as text.
            Value::Decimal(d) if d.mantissa().unsigned_abs() < 1_000_000_000_000_000 => q.bind(d.to_f64()),
            Value::DateTime(t) => q.bind(format_db_timestamp(t)),
            // `Db` has encrypted secrets before.
            Value::Decimal(_) | Value::Date(_) | Value::Time(_) | Value::Json(_) | Value::Uuid(_) | Value::Secret(_) | Value::Tuple(_) => {
                q.bind(p.to_string())
            }
        };
    }
    q
}

fn exec_result(r: SqliteQueryResult) -> ExecResult {
    ExecResult { rows_affected: r.rows_affected(), last_insert_id: Some(r.last_insert_rowid()) }
}

driver!(Sqlite, SqliteRow);

/// SQLite types belong to values, not columns; the declared column type tells apart booleans
/// from integers and dates from text.
fn value(row: &SqliteRow, i: usize) -> Result<Value> {
    let raw = row.try_get_raw(i)?;
    if raw.is_null() {
        return Ok(Value::Null);
    }
    let storage = raw.type_info().name().to_string();
    let declared = row.columns()[i].type_info().name().to_string();
    Ok(match (storage.as_str(), declared.as_str()) {
        ("INTEGER", "BOOLEAN") => Value::Bool(row.try_get_unchecked::<i64, _>(i)? != 0),
        ("INTEGER", _) => Value::Int(row.try_get_unchecked(i)?),
        ("REAL", _) => Value::Float(row.try_get_unchecked(i)?),
        ("BLOB", _) => Value::Bytes(row.try_get_unchecked(i)?),
        (_, kind) => {
            let text: String = row.try_get_unchecked(i)?;
            let typed = match kind {
                "DATETIME" => parse_timestamp(&text).map(Value::DateTime),
                "DATE" => NaiveDate::parse_from_str(&text, "%Y-%m-%d").ok().map(Value::Date),
                "TIME" => NaiveTime::parse_from_str(&text, "%H:%M:%S%.f").ok().map(Value::Time),
                _ => None,
            };
            typed.unwrap_or(Value::Text(text))
        }
    })
}
