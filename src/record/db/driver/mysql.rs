//! MySQL and MariaDB.

use super::*;
use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use rust_decimal::Decimal;
use sqlx::mysql::types::MySqlTime;
use sqlx::mysql::{MySqlArguments, MySqlConnectOptions, MySqlQueryResult, MySqlRow};
use sqlx::{Column, MySql, MySqlPool, Row as _, TypeInfo, ValueRef};
use std::str::FromStr;
use std::sync::Arc;

pub async fn connect(url: &str, options: &PoolOptions) -> Result<MySqlPool> {
    connect_server::<MySql>(options, MySqlConnectOptions::from_str(url)?).await
}

/// A pool that connects when there is something to do.
pub fn prepare(url: &str, options: &PoolOptions) -> Result<MySqlPool> {
    Ok(pool_options::<MySql>(options).connect_lazy_with(MySqlConnectOptions::from_str(url)?))
}

fn query<'q>(statement: &'q Statement<'q>) -> sqlx::query::Query<'q, MySql, MySqlArguments> {
    let mut q = sqlx::query::<MySql>(&statement.sql);
    for p in statement.values.iter() {
        q = match p {
            Value::Null => q.bind(None::<String>),
            Value::Bool(b) => q.bind(*b),
            Value::Int(i) => q.bind(*i),
            Value::Float(f) => q.bind(*f),
            Value::Decimal(d) => q.bind(*d),
            Value::Text(s) => q.bind(s.as_str()),
            Value::Bytes(b) => q.bind(b.as_slice()),
            Value::DateTime(t) => q.bind(*t),
            Value::Date(d) => q.bind(*d),
            Value::Time(t) => q.bind(*t),
            Value::Json(v) => q.bind(v),
            Value::Uuid(u) => q.bind(u.to_string()),
            // `Db` has encrypted it before.
            Value::Secret(secret) => q.bind(secret.to_string()),
            Value::Tuple(_) => q.bind(p.to_string()),
        };
    }
    q
}

fn exec_result(r: MySqlQueryResult) -> ExecResult {
    let id = r.last_insert_id();
    ExecResult { rows_affected: r.rows_affected(), last_insert_id: (id > 0).then_some(id as i64) }
}

driver!(MySql, MySqlRow);

fn value(row: &MySqlRow, i: usize) -> Result<Value> {
    let raw = row.try_get_raw(i)?;
    if raw.is_null() {
        return Ok(Value::Null);
    }
    let kind = row.columns()[i].type_info().name().to_string();
    Ok(match kind.as_str() {
        "BOOLEAN" => Value::Bool(row.try_get_unchecked(i)?),
        "FLOAT" => Value::Float(row.try_get_unchecked::<f32, _>(i)? as f64),
        "DOUBLE" => Value::Float(row.try_get_unchecked(i)?),
        "DECIMAL" => Value::Decimal(row.try_get_unchecked::<Decimal, _>(i)?),
        "DATETIME" | "TIMESTAMP" => Value::DateTime(row.try_get_unchecked::<DateTime<Utc>, _>(i)?),
        "DATE" => Value::Date(row.try_get_unchecked::<NaiveDate, _>(i)?),
        // MySQL's TIME is a duration: it can be negative or longer than a day.
        "TIME" => match row.try_get_unchecked::<NaiveTime, _>(i) {
            Ok(t) => Value::Time(t),
            Err(_) => Value::Text(row.try_get_unchecked::<MySqlTime, _>(i)?.to_string()),
        },
        "JSON" => Value::Json(row.try_get_unchecked(i)?),
        "YEAR" | "BIT" => Value::Int(row.try_get_unchecked::<u64, _>(i)? as i64),
        "BINARY" | "VARBINARY" | "TINYBLOB" | "BLOB" | "MEDIUMBLOB" | "LONGBLOB" | "GEOMETRY" => Value::Bytes(row.try_get_unchecked(i)?),
        k if k.ends_with("UNSIGNED") => match row.try_get_unchecked::<u64, _>(i)? {
            n if n <= i64::MAX as u64 => Value::Int(n as i64),
            n => Value::Decimal(Decimal::from(n)),
        },
        k if k.ends_with("INT") => Value::Int(row.try_get_unchecked(i)?),
        _ => Value::Text(row.try_get_unchecked(i)?),
    })
}
