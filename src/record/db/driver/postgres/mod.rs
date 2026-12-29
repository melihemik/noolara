//! PostgreSQL, with its native types.

mod decode;
mod encode;
mod name;

use super::*;
use encode::{Endless, Untyped};
use sqlx::postgres::{PgArguments, PgConnectOptions, PgConnection, PgDatabaseError, PgQueryResult, PgRow};
use sqlx::{Column, Connection, Either, Executor, PgPool, Postgres, Row as _, Statement as _, ValueRef};
use std::str::FromStr;
use std::sync::Arc;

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

fn query<'q>(statement: &'q Statement<'q>) -> sqlx::query::Query<'q, Postgres, PgArguments> {
    let mut q = sqlx::query::<Postgres>(&statement.sql);
    let mut open = statement.open.iter().peekable();
    for (index, value) in statement.values.iter().enumerate() {
        if let Some(parameter) = open.next_if(|parameter| parameter.index == index) {
            let form = match value {
                Value::Text(text) => Some(text.as_bytes()),
                _ => parameter.form.as_deref(),
            };
            if let Some(form) = form {
                q = q.bind(Untyped(form));
                continue;
            }
        }
        q = match value {
            Value::Null => q.bind(None::<String>),
            Value::Bool(b) => q.bind(*b),
            Value::Int(i) => q.bind(*i),
            Value::Float(f) => q.bind(*f),
            Value::Decimal(d) => q.bind(*d),
            Value::Text(s) => q.bind(s.as_str()),
            Value::Bytes(b) => q.bind(b.as_slice()),
            Value::DateTime(t) => q.bind(Endless(*t)),
            Value::Date(d) => q.bind(Endless(*d)),
            Value::Time(t) => q.bind(*t),
            Value::Json(v) => q.bind(v),
            Value::Uuid(u) => q.bind(*u),
            // `Db` has encrypted it before.
            Value::Secret(secret) => q.bind(secret.to_string()),
            Value::Tuple(_) => q.bind(value.to_string()),
        };
    }
    q
}

fn exec_result(r: PgQueryResult) -> ExecResult {
    ExecResult { rows_affected: r.rows_affected(), last_insert_id: None }
}

driver!(Postgres, PgRow);

/// Like `run`, for a connection that may have prepared the statement before its table changed.
/// PostgreSQL refuses to run it then.
pub async fn run_prepared(connection: &mut PgConnection, statement: &Statement<'_>, again: bool) -> Result<Reply> {
    let result = run_typed(connection, statement).await;
    if !result.as_ref().is_err_and(|error| is_outdated(error, statement)) {
        return result;
    }
    connection.clear_cached_statements().await?;
    if again { run_typed(connection, statement).await } else { result }
}

/// Ask for the types of the open parameters first. As the statement stays prepared, PostgreSQL is
/// only asked once.
async fn run_typed(connection: &mut PgConnection, statement: &Statement<'_>) -> Result<Reply> {
    if statement.open.is_empty() {
        return run(connection, statement).await;
    }
    let prepared = (&mut *connection).prepare(&statement.sql).await?;
    let types = prepared.parameters().and_then(Either::left).unwrap_or_default();
    run(connection, &encode::fitted(statement, types)).await
}

fn is_outdated(error: &crate::Error, statement: &Statement) -> bool {
    let crate::Error::Database(sqlx::Error::Database(error)) = error else { return false };
    // "cached plan must not change result type"
    let has_other_columns = error.try_downcast_ref::<PgDatabaseError>().and_then(PgDatabaseError::routine) == Some("RevalidateCachedQuery");
    // An operator or an assignment that was fine for the types that the parameters once had, or a
    // type that is gone.
    let has_other_types = matches!(error.code().as_deref(), Some("42883" | "42804")) || error.message().starts_with("cache lookup failed");
    has_other_columns || has_other_types && !statement.open.is_empty()
}

fn value(row: &PgRow, i: usize) -> Result<Value> {
    let raw = row.try_get_raw(i)?;
    if raw.is_null() {
        return Ok(Value::Null);
    }
    let bytes = raw.as_bytes().map_err(|error| crate::Error::msg(error.to_string()))?;
    decode::value(row.columns()[i].type_info(), bytes)
}
