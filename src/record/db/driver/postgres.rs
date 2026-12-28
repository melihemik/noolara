//! PostgreSQL, with its native types.

use super::*;
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use rust_decimal::Decimal;
use sqlx::postgres::types::{PgInterval, PgMoney};
use sqlx::postgres::{PgArguments, PgConnectOptions, PgConnection, PgDatabaseError, PgQueryResult, PgRow, PgTypeKind};
use sqlx::{Column, Connection, PgPool, Postgres, Row as _, TypeInfo, ValueRef};
use std::str::FromStr;
use std::sync::Arc;
use uuid::Uuid;

pub async fn connect(url: &str, options: &PoolOptions) -> Result<PgPool> {
    connect_server::<Postgres>(options, settings(url)?).await
}

/// A pool that connects when there is something to do.
pub fn prepare(url: &str, options: &PoolOptions) -> Result<PgPool> {
    Ok(pool_options::<Postgres>(options).connect_lazy_with(settings(url)?))
}

fn settings(url: &str) -> Result<PgConnectOptions> {
    let connect = PgConnectOptions::from_str(url)?;
    Ok(if connect.get_application_name().is_none() { connect.application_name("noolara") } else { connect })
}

fn query<'q>(sql: &'q str, params: &'q [Value]) -> sqlx::query::Query<'q, Postgres, PgArguments> {
    let mut q = sqlx::query::<Postgres>(sql);
    for p in params {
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
            Value::Uuid(u) => q.bind(*u),
            // `Db` has encrypted it before.
            Value::Secret(secret) => q.bind(secret.to_string()),
            Value::Tuple(_) => q.bind(p.to_string()),
        };
    }
    q
}

fn exec_result(r: PgQueryResult) -> ExecResult {
    ExecResult { rows_affected: r.rows_affected(), last_insert_id: None }
}

driver!(Postgres, PgRow);

/// Like `run`, for a connection that may have prepared the statement before its table changed.
/// PostgreSQL refuses to run it then ("cached plan must not change result type").
pub async fn run_prepared(connection: &mut PgConnection, command: Command, sql: &str, params: &[Value], again: bool) -> Result<Reply> {
    let result = run(&mut *connection, command, sql, params).await;
    if !result.as_ref().is_err_and(is_outdated) {
        return result;
    }
    connection.clear_cached_statements().await?;
    if again { run(connection, command, sql, params).await } else { result }
}

fn is_outdated(error: &crate::Error) -> bool {
    let crate::Error::Database(sqlx::Error::Database(error)) = error else { return false };
    error.try_downcast_ref::<PgDatabaseError>().and_then(PgDatabaseError::routine) == Some("RevalidateCachedQuery")
}

fn list<T: Into<Value>>(items: Vec<Option<T>>) -> Value {
    Value::Json(items.into_iter().map(|v| Value::from(v).to_json()).collect())
}

fn value(row: &PgRow, i: usize) -> Result<Value> {
    let raw = row.try_get_raw(i)?;
    if raw.is_null() {
        return Ok(Value::Null);
    }
    let kind = row.columns()[i].type_info();
    if matches!(kind.kind(), PgTypeKind::Enum(_)) {
        return Ok(Value::Text(row.try_get_unchecked(i)?));
    }
    Ok(match kind.name() {
        "BOOL" => Value::Bool(row.try_get(i)?),
        "INT2" => Value::Int(row.try_get::<i16, _>(i)? as i64),
        "INT4" => Value::Int(row.try_get::<i32, _>(i)? as i64),
        "INT8" => Value::Int(row.try_get(i)?),
        "OID" => Value::Int(row.try_get::<sqlx::postgres::types::Oid, _>(i)?.0 as i64),
        "FLOAT4" => Value::Float(row.try_get::<f32, _>(i)? as f64),
        "FLOAT8" => Value::Float(row.try_get(i)?),
        "NUMERIC" => Value::Decimal(row.try_get::<Decimal, _>(i)?),
        "MONEY" => Value::Decimal(Decimal::new(row.try_get::<PgMoney, _>(i)?.0, 2)),
        "TEXT" | "VARCHAR" | "CHAR" | "NAME" | "UNKNOWN" | "\"CHAR\"" | "citext" => Value::Text(row.try_get_unchecked(i)?),
        "BYTEA" => Value::Bytes(row.try_get(i)?),
        "TIMESTAMPTZ" => Value::DateTime(row.try_get::<DateTime<Utc>, _>(i)?),
        "TIMESTAMP" => Value::DateTime(row.try_get::<NaiveDateTime, _>(i)?.and_utc()),
        "DATE" => Value::Date(row.try_get::<NaiveDate, _>(i)?),
        "TIME" => Value::Time(row.try_get::<NaiveTime, _>(i)?),
        "JSON" | "JSONB" => Value::Json(row.try_get(i)?),
        "UUID" => Value::Uuid(row.try_get::<Uuid, _>(i)?),
        "INTERVAL" => Value::Text(interval(&row.try_get::<PgInterval, _>(i)?)),
        "VOID" => Value::Null,
        "TEXT[]" | "VARCHAR[]" | "CHAR[]" | "NAME[]" => list::<String>(row.try_get_unchecked(i)?),
        "INT2[]" => list(row.try_get::<Vec<Option<i16>>, _>(i)?.into_iter().map(|v| v.map(i32::from)).collect()),
        "INT4[]" => list::<i32>(row.try_get(i)?),
        "INT8[]" => list::<i64>(row.try_get(i)?),
        "FLOAT8[]" => list::<f64>(row.try_get(i)?),
        "BOOL[]" => list::<bool>(row.try_get(i)?),
        "NUMERIC[]" => list::<Decimal>(row.try_get(i)?),
        "UUID[]" => list::<Uuid>(row.try_get(i)?),
        "DATE[]" => list::<NaiveDate>(row.try_get(i)?),
        "TIMESTAMPTZ[]" => list::<DateTime<Utc>>(row.try_get(i)?),
        // Types without a Rust counterpart (tsvector, geometry, inet, ...) stay readable as
        // bytes, so they don't get in the way of `SELECT *`; cast them to text to use them.
        _ => Value::Bytes(raw.as_bytes().map_err(|e| crate::Error::msg(e.to_string()))?.to_vec()),
    })
}

/// `1 year 2 mons 3 days 04:05:06.789`, like psql.
fn interval(v: &PgInterval) -> String {
    let mut parts = Vec::new();
    let unit = |n: i32, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    if v.months / 12 != 0 {
        parts.push(unit(v.months / 12, "year", "years"));
    }
    if v.months % 12 != 0 {
        parts.push(unit(v.months % 12, "mon", "mons"));
    }
    if v.days != 0 {
        parts.push(unit(v.days, "day", "days"));
    }
    if v.microseconds != 0 || parts.is_empty() {
        let us = v.microseconds.unsigned_abs();
        let (secs, fraction) = (us / 1_000_000, us % 1_000_000);
        let mut time = format!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60);
        if fraction != 0 {
            time.push_str(format!(".{fraction:06}").trim_end_matches('0'));
        }
        parts.push(format!("{}{time}", if v.microseconds < 0 { "-" } else { "" }));
    }
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intervals() {
        let i = |months, days, microseconds| interval(&PgInterval { months, days, microseconds });
        assert_eq!(i(14, 3, 14_706_789_000), "1 year 2 mons 3 days 04:05:06.789");
        assert_eq!(i(0, 0, 0), "00:00:00");
        assert_eq!(i(0, 1, -60_000_000), "1 day -00:01:00");
    }
}
