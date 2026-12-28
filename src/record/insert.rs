//! INSERT statements: one record with everything the database adds to it, or many at once.

use super::columns::{is_list, split};
use super::db::{Db, Dialect};
use super::dirty;
use super::encryption::conceal;
use super::key::PrimaryKey;
use super::model::{Model, ModelSchema};
use super::persistence::refresh;
use super::query::Sql;
use super::value::Value;
use crate::error::{Error, Result};
use crate::support::time::now;
use chrono::{DateTime, Utc};
use uuid::Uuid;

/// Fill in what isn't up to the caller: key, timestamps, tokens and the type of a shared table.
fn prepare<M: ModelSchema>(record: &mut M, now: DateTime<Utc>) -> Result<()> {
    if record.id().is_none()
        && let Some(key) = M::Key::generate()
    {
        record.set_id(Some(key));
    }
    if is_list(M::primary_key()) {
        dirty::adopt_key(record)?;
        for column in split(M::primary_key()) {
            let value = record.attribute(column).unwrap_or_default();
            // As if it were the only one.
            if (value.is_null() || value == Value::Uuid(Uuid::nil()))
                && let Ok(id @ Value::Uuid(_)) = M::cast(column, Uuid::now_v7().into(), false)
            {
                record.set_attribute(column, id)?;
            }
        }
    }
    for (_, field) in record.timestamps() {
        if field.is_unset() {
            field.set_timestamp(now);
        }
    }
    record.generate_tokens();
    if let Some((column, name)) = M::inheritance() {
        record.set_attribute(column, name.into())?;
    }
    if record.attribute(dirty::LOCK_VERSION).is_some_and(|v| v.is_null()) {
        record.set_attribute(dirty::LOCK_VERSION, Value::Int(0))?;
    }
    Ok(())
}

/// What to write. An encrypted column always gets a value, because the database's default isn't
/// encrypted.
fn columns<M: ModelSchema>(record: &M) -> Vec<(&'static str, Value)> {
    let conceal = |(column, value)| (column, conceal(M::encrypted_columns(), column, value));
    dirty::columns(record).into_iter().map(conceal).collect()
}

/// Insert the record. Columns without a value get the database's default, which the record
/// takes over, like its new key.
pub(crate) async fn insert<M: Model>(record: &mut M, db: &Db) -> Result<()> {
    prepare(record, now())?;
    let (missing, given): (Vec<_>, Vec<_>) = columns(record).into_iter().partition(|(_, value)| value.is_null());
    let mut missing: Vec<&'static str> = missing.into_iter().map(|(column, _)| column).collect();
    let mut sql = Sql::new(db.dialect());
    sql.push("INSERT INTO ").name(M::table_name());
    if given.is_empty() {
        sql.push(if db.dialect() == Dialect::MySql { " () VALUES ()" } else { " DEFAULT VALUES" });
    } else {
        sql.push(" (").list(&given, ", ", |sql, (column, _)| {
            sql.name(column);
        });
        sql.push(") VALUES (").list(&given, ", ", |sql, (_, value)| {
            sql.bind(value);
        });
        sql.push(")");
    }
    if db.dialect().supports_returning() && !missing.is_empty() {
        sql.push(" RETURNING ").list(&missing, ", ", |sql, column| {
            sql.name(column);
        });
        let (sql, params) = sql.finish();
        let row = db.fetch_one(&sql, &params).await?;
        for column in missing {
            if let Some(value) = row.get(column).filter(|value| !value.is_null()) {
                record.set_attribute(column, value.clone())?;
            }
        }
        dirty::follow_key(record)?;
    } else {
        let (sql, params) = sql.finish();
        let result = db.execute(&sql, &params).await?;
        // The database numbers one column at most.
        if let Some(i) = missing.iter().position(|column| split(M::primary_key()).contains(column))
            && let Some(id) = result.last_insert_id.filter(|id| *id != 0)
        {
            record.set_attribute(missing.remove(i), Value::Int(id))?;
        }
        dirty::follow_key(record)?;
        missing.retain(|column| !split(M::primary_key()).contains(column));
        if !missing.is_empty() && record.id().is_some() {
            refresh(record, db, &missing).await?;
        }
    }
    if record.id().is_none() {
        return Err(Error::msg(format!("a new {} needs a value for its key `{}`", M::model_name(), M::primary_key())));
    }
    Ok(())
}

/// What to do about rows that a unique index doesn't accept.
#[derive(Clone, Copy)]
pub(crate) enum Conflict<'a> {
    Fail,
    Ignore,
    /// Update the row that has the same values in these columns.
    Update(&'a [&'a str]),
}

/// Insert many records with as few statements as possible.
pub(crate) async fn insert_all<M: Model>(db: &Db, records: Vec<M>, conflict: Conflict<'_>) -> Result<()> {
    let now = now();
    let mut rows = Vec::with_capacity(records.len());
    for mut record in records {
        record.normalize();
        prepare(&mut record, now)?;
        rows.push(columns(&record));
    }
    let Some(first) = rows.first() else { return Ok(()) };
    // Columns that no record has a value for are left to the database.
    let mut used: Vec<usize> = (0..first.len()).filter(|i| rows.iter().any(|row| !row[*i].1.is_null())).collect();
    if used.is_empty() {
        used.push(0);
    }
    let names: Vec<&'static str> = used.iter().map(|i| first[*i].0).collect();
    let take = |mut row: Vec<(&'static str, Value)>| used.iter().map(|i| std::mem::replace(&mut row[*i].1, Value::Null)).collect();
    let rows: Vec<Vec<Value>> = rows.into_iter().map(take).collect();
    let null = if db.dialect() == Dialect::Sqlite { "NULL" } else { "DEFAULT" };
    insert_rows(db, M::table_name(), &names, &rows, null, |sql| write_conflict::<M>(sql, &names, conflict)).await
}

/// Insert rows that have a value for each of these columns. `null` is written for missing ones,
/// and `end` completes the statement.
pub(super) async fn insert_rows(
    db: &Db,
    table: &str,
    columns: &[&str],
    rows: &[Vec<Value>],
    null: &str,
    end: impl Fn(&mut Sql) + Send + Sync,
) -> Result<()> {
    let statement = |rows: &[Vec<Value>]| {
        let mut sql = Sql::new(db.dialect());
        sql.push("INSERT INTO ").name(table).push(" (").list(columns, ", ", |sql, column| {
            sql.name(column);
        });
        sql.push(") VALUES ").list(rows, ", ", |sql, row| {
            sql.push("(").list(row, ", ", |sql, value| {
                if value.is_null() {
                    sql.push(null)
                } else {
                    sql.bind(value)
                };
            });
            sql.push(")");
        });
        end(&mut sql);
        sql.finish()
    };
    // Databases limit the number of parameters of a statement; SQLite's limit is the lowest.
    let size = (30_000 / columns.len().max(1)).max(1);
    if rows.len() <= size {
        if !rows.is_empty() {
            let (sql, params) = statement(rows);
            db.execute(&sql, &params).await?;
        }
        return Ok(());
    }
    let statement = &statement;
    db.join_transaction(|tx| async move {
        for rows in rows.chunks(size) {
            let (sql, params) = statement(rows);
            tx.execute(&sql, &params).await?;
        }
        Ok(())
    })
    .await
}

/// Insert rows into a table without a model, or update those that have the same key.
pub(crate) async fn upsert_rows(db: &Db, table: &str, key: &str, columns: &[&str], rows: &[Vec<Value>]) -> Result<()> {
    let others: Vec<&str> = columns.iter().copied().filter(|column| *column != key).collect();
    insert_rows(db, table, columns, rows, "NULL", |sql| write_updates(sql, key, &[key], &others)).await
}

fn write_conflict<M: ModelSchema>(sql: &mut Sql, names: &[&'static str], conflict: Conflict<'_>) {
    let key = split(M::primary_key());
    let (unique, updated): (&[&str], Vec<&str>) = match conflict {
        Conflict::Fail => return,
        Conflict::Ignore => (&[], Vec::new()),
        Conflict::Update(unique) => {
            let unique = if unique.is_empty() { &key } else { unique };
            let fixed = |name: &&&'static str| {
                [M::readonly_columns(), unique, &key, &["created_at", "created_on"]].iter().any(|columns| columns.contains(*name))
            };
            (unique, names.iter().filter(|name| !fixed(name)).copied().collect())
        }
    };
    write_updates(sql, key[0], unique, &updated);
}

/// If there is a row with the same `unique` values already, it takes over the new values of the
/// `updated` columns.
fn write_updates(sql: &mut Sql, key: &str, unique: &[&str], updated: &[&str]) {
    if sql.dialect == Dialect::MySql {
        // MySQL finds the unique index itself. Setting the key to itself changes nothing.
        sql.push(" ON DUPLICATE KEY UPDATE ");
        if updated.is_empty() {
            sql.name(key).push(" = ").name(key);
        } else {
            sql.list(updated, ", ", |sql, column| {
                sql.name(column).push(" = VALUES(").name(column).push(")");
            });
        }
        return;
    }
    sql.push(" ON CONFLICT");
    if !unique.is_empty() {
        sql.push(" (").list(unique, ", ", |sql, column| {
            sql.name(column);
        });
        sql.push(")");
    }
    if updated.is_empty() {
        sql.push(" DO NOTHING");
    } else {
        sql.push(" DO UPDATE SET ").list(updated, ", ", |sql, column| {
            sql.name(column).push(" = excluded.").name(column);
        });
    }
}
