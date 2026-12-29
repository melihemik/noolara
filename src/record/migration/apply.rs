//! Making the changes of a migration, including those that depend on what is in the database.

use super::column::{ColumnDefault, ColumnType};
use super::constraint::{ForeignKeyDef, UniqueDef};
use super::definition::{ColumnSql, Definition};
use super::index::{IndexDef, index_name};
use super::literal::fitted;
use super::schema::Op;
use super::table::AddedColumn;
use crate::error::{Error, Result};
use crate::record::BoxFuture;
use crate::record::columns::{qualified, split};
use crate::record::db::{Db, Dialect};
use crate::record::value::Value;

fn failed<T>(message: String) -> Result<T> {
    Err(Error::Migration(message))
}

/// Make one of the changes that [`Op::for_dialect`] returns.
pub(super) fn apply<'a>(db: &'a Db, op: &'a Op) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move {
        let d = db.dialect();
        match op {
            Op::Run(step) => step.0(db.clone()).await?,
            _ if d == Dialect::Sqlite && op.rebuilds() => rebuild(db, op).await?,
            Op::RenameTable(from, to) => {
                run(db, op).await?;
                rename_indexes(db, to, |columns| (index_name(from, columns), index_name(to, columns))).await?;
            }
            Op::RenameColumn(table, from, to) => {
                run(db, op).await?;
                let names = |columns: &[&str]| {
                    let before: Vec<String> = columns.iter().map(|column| rename_word(column, to, from)).collect();
                    (index_name(table, &before.iter().map(String::as_str).collect::<Vec<_>>()), index_name(table, columns))
                };
                rename_indexes(db, table, names).await?;
            }
            Op::RenameIndex(table, from, to) => rename_index(db, table, from, to).await?,
            Op::RemoveIndex(index) => match index.find(&db.indexes(&index.table).await?, d)? {
                Some(found) => run(db, &Op::RemoveIndex(IndexDef { name: found.name.clone(), ..index.clone() })).await?,
                None => return failed(format!("`{}` has no index `{}`", index.table, index.name)),
            },
            Op::RemoveColumn(table, column, _) if d == Dialect::MySql => {
                // Others drop its foreign key together with the column.
                for key in db.foreign_keys(table).await?.into_iter().filter(|key| split(&key.column).contains(&column.as_str())) {
                    run(db, &Op::RemoveForeignKey(ForeignKeyDef::existing(table, &key))).await?;
                }
                run(db, op).await?;
            }
            Op::RemoveForeignKey(key) => run(db, &Op::RemoveForeignKey(named(db, key).await?)).await?,
            Op::ValidateForeignKey(key) if d == Dialect::Postgres => run(db, &Op::ValidateForeignKey(named(db, key).await?)).await?,
            Op::RemoveUnique(unique) => {
                let indexes = db.indexes(&unique.table).await?;
                let columns: Vec<&str> = unique.columns.iter().map(String::as_str).collect();
                let has_usual_name = unique.name == UniqueDef::new(&unique.table, &columns).name;
                let mut known = indexes.iter().filter(|index| if d == Dialect::Postgres { index.constraint } else { index.unique });
                let named = known.clone().find(|index| index.name == unique.name);
                match named.or_else(|| known.find(|index| has_usual_name && index.columns == unique.columns)) {
                    Some(found) => run(db, &Op::RemoveUnique(UniqueDef { name: found.name.clone(), ..unique.clone() })).await?,
                    None => return failed(format!("`{}` has no unique constraint `{}`", unique.table, unique.name)),
                }
            }
            Op::ChangeDefault(table, name, from, to) if d == Dialect::Postgres && !to.is_none() => {
                // The same list is written in one way for an array, and in another one for JSON.
                let column = db.columns(table).await?.into_iter().find(|column| column.name == *name);
                let ty = column.map(|column| ColumnType::from_database(&column.sql_type, d));
                let to = match to {
                    ColumnDefault::Value(value) => ColumnDefault::Value(fitted(value, ty.as_ref(), d).into_owned()),
                    sql => sql.clone(),
                };
                run(db, &Op::ChangeDefault(table.clone(), name.clone(), from.clone(), to)).await?;
            }
            Op::ChangeColumn(table, _) | Op::ChangeNull(table, ..) | Op::ChangeDefault(table, ..) | Op::ChangeColumnComment(table, ..)
                if d == Dialect::MySql =>
            {
                let row = db.fetch_one(&format!("SHOW CREATE TABLE {}", d.quote_ident(table)), &[]).await?;
                let sql = row.into_values().into_iter().nth(1).unwrap_or_default().to_string();
                let mut definition = Definition::parse(&sql, d).ok_or_else(|| Error::Migration(format!("can't read `{sql}`")))?;
                let column = change(&mut definition, op, d)?.sql(d);
                db.execute_batch(&format!("ALTER TABLE {} MODIFY COLUMN {column}", d.quote_ident(table))).await?;
            }
            _ => run(db, op).await?,
        }
        Ok(())
    })
}

/// The foreign key with the name that it has in the database.
async fn named(db: &Db, key: &ForeignKeyDef) -> Result<ForeignKeyDef> {
    if key.name.is_some() {
        return Ok(key.clone());
    }
    let keys = db.foreign_keys(&key.table).await?;
    match keys.iter().find(|other| other.column == key.column && other.to_table == key.references.table) {
        Some(found) => Ok(ForeignKeyDef::existing(&key.table, found)),
        None => failed(no_foreign_key(key)),
    }
}

fn no_foreign_key(key: &ForeignKeyDef) -> String {
    format!("`{}` has no foreign key to `{}`", qualified(&key.table, &key.column), key.references.table)
}

/// `lower(title) DESC` with another name for the column.
fn rename_word(sql: &str, from: &str, to: &str) -> String {
    let is_part = |c: char| c.is_alphanumeric() || c == '_';
    let words = sql.split_inclusive(|c| !is_part(c)).map(|part| {
        let word = part.trim_end_matches(|c| !is_part(c));
        if word == from { part.replacen(from, to, 1) } else { part.to_string() }
    });
    words.collect()
}

async fn run(db: &Db, op: &Op) -> Result<()> {
    for statement in op.statements(db.dialect())? {
        db.execute_batch(&statement).await?;
    }
    Ok(())
}

/// Change a column's part of the table definition.
fn change<'d>(definition: &'d mut Definition, op: &Op, d: Dialect) -> Result<&'d mut ColumnSql> {
    let (table, name) = match op {
        Op::ChangeColumn(table, super::ColumnDef { name, .. }) => (table, name),
        Op::ChangeNull(table, name, _) | Op::ChangeDefault(table, name, ..) | Op::ChangeColumnComment(table, name, ..) => (table, name),
        _ => return failed("not a change of a column".into()),
    };
    let Some(column) = definition.column(name) else { return failed(format!("`{table}` has no column `{name}`")) };
    match op {
        Op::ChangeColumn(_, new) => {
            column.set_type(&new.ty, d);
            if let Some(default) = &new.default {
                column.set_default(Some(default.sql(d, Some(&new.ty))));
            }
            if let Some(allowed) = new.null {
                column.set_null(allowed);
            }
            if let Some(collation) = &new.collation {
                column.set_collation(collation, d);
            }
            if new.comment.is_some() && d == Dialect::MySql {
                column.set_comment(new.comment.as_deref());
            }
        }
        Op::ChangeColumnComment(_, _, _, to) => column.set_comment(to.as_deref()),
        Op::ChangeNull(_, _, allowed) => column.set_null(*allowed),
        Op::ChangeDefault(_, _, _, to) => {
            let ty = ColumnType::from_database(&column.ty, d);
            column.set_default((!to.is_none()).then(|| to.sql(d, Some(&ty))));
        }
        _ => {}
    }
    Ok(column)
}

/// Rename the indexes that have the usual name, given the old and the new one for some columns.
async fn rename_indexes(db: &Db, table: &str, names: impl Fn(&[&str]) -> (String, String)) -> Result<()> {
    for index in db.indexes(table).await? {
        let columns: Vec<&str> = index.columns.iter().map(String::as_str).collect();
        let (from, to) = names(&columns);
        if index.name == from && from != to {
            rename_index(db, table, &from, &to).await?;
        }
    }
    Ok(())
}

async fn rename_index(db: &Db, table: &str, from: &str, to: &str) -> Result<()> {
    if db.dialect() != Dialect::Sqlite {
        return run(db, &Op::RenameIndex(table.into(), from.into(), to.into())).await;
    }
    let sql: Option<String> = db.scalar("SELECT sql FROM sqlite_master WHERE type = 'index' AND name = ?", &[from.into()]).await?;
    let Some(sql) = sql else { return failed(format!("there is no index `{from}`")) };
    // The first mention of the name is the name.
    let d = db.dialect();
    let (old, new) = (d.quote_ident(from), d.quote_ident(to));
    let sql = if sql.contains(&old) { sql.replacen(&old, &new, 1) } else { sql.replacen(from, &new, 1) };
    db.execute_batch(&format!("DROP INDEX {old}")).await?;
    db.execute_batch(&sql).await
}

/// Build a changed table, move the rows over and put it in the place of the old one, as
/// <https://www.sqlite.org/lang_altertable.html#otheralter> describes it.
async fn rebuild(db: &Db, op: &Op) -> Result<()> {
    let d = Dialect::Sqlite;
    let table = match op {
        Op::AddForeignKey(key) | Op::RemoveForeignKey(key) => &key.table,
        Op::AddCheck(check) | Op::RemoveCheck(check) => &check.table,
        Op::AddColumn(table, _) | Op::RemoveColumn(table, ..) | Op::ChangeColumn(table, _) => table,
        Op::ChangeNull(table, ..) | Op::ChangeDefault(table, ..) => table,
        _ => return failed("this doesn't change a table".into()),
    };
    // Dropping the old table would delete the rows that refer to it.
    if db.scalar::<i64>("PRAGMA foreign_keys", &[]).await? != 0 {
        return failed(format!("SQLite can't change `{table}` inside another transaction"));
    }
    let named: [Value; 1] = [table.as_str().into()];
    let sql: Option<String> = db.scalar("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?", &named).await?;
    let Some(sql) = sql else { return failed(format!("there is no table `{table}`")) };
    let mut new = Definition::parse(&sql, d).ok_or_else(|| Error::Migration(format!("can't read `{sql}`")))?;
    let old = new.clone();
    let mut added_index = None;
    match op {
        Op::AddColumn(_, column) => {
            let parts = AddedColumn::new(table, column);
            parts.columns.iter().for_each(|column| new.add_column(column));
            added_index = parts.index;
        }
        Op::RemoveColumn(_, column, definition) => {
            if !new.remove_column(column) {
                return failed(format!("`{table}` has no column `{column}`"));
            }
            if let Some(column) = definition.as_ref().and_then(|definition| definition.type_column()) {
                new.remove_column(&column.name);
            }
        }
        Op::AddForeignKey(key) => new.add_foreign_key(key)?,
        Op::RemoveForeignKey(key) => {
            if !new.remove_foreign_key(&key.column, Some(&key.references.table)) {
                return failed(no_foreign_key(key));
            }
        }
        Op::AddCheck(check) => new.add_check(check),
        Op::RemoveCheck(check) => {
            if !new.remove_check(&check.name) {
                return failed(format!("`{table}` has no constraint `{}`", check.name));
            }
        }
        _ => {
            change(&mut new, op, d)?;
        }
    }

    // An index goes with its columns.
    let indexes = db.indexes(table).await?;
    let gone: Vec<&str> = old.columns.iter().map(|c| c.name.as_str()).filter(|name| new.column(name).is_none()).collect();
    let lost = indexes.iter().filter(|index| gone.iter().any(|column| index.mentions(column, d)));
    let lost: Vec<&str> = lost.map(|index| index.name.as_str()).collect();
    let sql = "SELECT name, sql FROM sqlite_master WHERE tbl_name = ? AND type IN ('index', 'trigger') AND sql IS NOT NULL ORDER BY rowid";
    let others = db.fetch_all(sql, &named).await?;
    let others = others.into_iter().map(crate::record::db::FromRow::from_row).collect::<Result<Vec<(String, String)>>>()?;
    // The next id, even if the last rows were deleted.
    let numbered = db.table_exists("sqlite_sequence").await?;
    let sequence: Option<i64> = if numbered { db.scalar("SELECT seq FROM sqlite_sequence WHERE name = ?", &named).await? } else { None };

    let kept = new.columns.iter().filter(|c| !c.is_generated() && old.columns.iter().any(|o| o.name.eq_ignore_ascii_case(&c.name)));
    let kept = kept.map(|c| d.quote_ident(&c.name)).collect::<Vec<_>>().join(", ");
    let (name, temporary) = (d.quote_ident(table), format!("noolara_new_{table}"));
    let new_name = d.quote_ident(&temporary);
    db.execute_batch(&new.sql(&temporary)).await?;
    db.execute_batch(&format!("INSERT INTO {new_name} ({kept}) SELECT {kept} FROM {name}")).await?;
    db.execute_batch(&format!("DROP TABLE {name}")).await?;
    // Without this, views and triggers that mention the table would be in the way.
    db.execute_batch("PRAGMA legacy_alter_table = ON").await?;
    let renamed = db.execute_batch(&format!("ALTER TABLE {new_name} RENAME TO {name}")).await;
    db.execute_batch("PRAGMA legacy_alter_table = OFF").await?;
    renamed?;
    if let Some(sequence) = sequence {
        db.execute("DELETE FROM sqlite_sequence WHERE name = ?", &named).await?;
        db.execute("INSERT INTO sqlite_sequence (name, seq) VALUES (?, ?)", &[table.as_str().into(), sequence.into()]).await?;
    }
    for (name, sql) in others.iter().filter(|(name, _)| !lost.contains(&name.as_str())) {
        db.execute_batch(sql).await.map_err(|e| Error::Migration(format!("can't create `{name}` again: {e}")))?;
    }
    if let Some(index) = added_index {
        db.execute_batch(&index.sql(d)?).await?;
    }
    Ok(())
}
