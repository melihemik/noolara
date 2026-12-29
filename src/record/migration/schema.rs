//! The operations of a migration, and how to undo them.

use super::column::{ColumnDef, ColumnDefault, ColumnType, comment_on_column};
use super::constraint::{CheckDef, ExclusionDef, ForeignKeyDef, UniqueDef};
use super::index::IndexDef;
use super::native::Native;
use super::table::{AddedColumn, TableBuilder, comment_on_table};
use crate::error::{Error, Result};
use crate::record::BoxFuture;
use crate::record::columns::qualified;
use crate::record::db::lexer::mentions;
use crate::record::db::{Db, Dialect};
use crate::record::value::Value;
use crate::support::{StringExt, pluralize, singularize};
use std::future::Future;
use std::sync::Arc;

/// Work on the data, between changes to the tables.
#[derive(Clone)]
pub(super) struct Step(pub Arc<dyn Fn(Db) -> BoxFuture<'static, Result<()>> + Send + Sync>);

impl std::fmt::Debug for Step {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Step")
    }
}

#[derive(Debug, Clone)]
pub(super) enum Op {
    CreateTable(TableBuilder),
    DropTable(String, Option<TableBuilder>),
    RenameTable(String, String),
    AddColumn(String, ColumnDef),
    RemoveColumn(String, String, Option<ColumnDef>),
    RenameColumn(String, String, String),
    ChangeColumn(String, ColumnDef),
    ChangeNull(String, String, bool),
    /// Table, column, the default before and the new one.
    ChangeDefault(String, String, ColumnDefault, ColumnDefault),
    /// Table, the comment before and the new one.
    ChangeTableComment(String, Option<String>, Option<String>),
    /// Table, column, the comment before and the new one.
    ChangeColumnComment(String, String, Option<String>, Option<String>),
    AddIndex(IndexDef),
    RemoveIndex(IndexDef),
    RenameIndex(String, String, String),
    AddForeignKey(ForeignKeyDef),
    RemoveForeignKey(ForeignKeyDef),
    ValidateForeignKey(ForeignKeyDef),
    AddCheck(CheckDef),
    RemoveCheck(CheckDef),
    ValidateCheck(CheckDef),
    AddUnique(UniqueDef),
    RemoveUnique(UniqueDef),
    AddExclusion(ExclusionDef),
    RemoveExclusion(ExclusionDef),
    Native(Native),
    Execute(String, Option<String>),
    Run(Step),
    /// Not to be undone.
    UpOnly(Vec<Op>),
    /// For one kind of database.
    Only(Dialect, Vec<Op>),
    /// What can't be done, and why.
    Impossible(String),
}

fn invert(ops: &[Op]) -> Vec<Op> {
    ops.iter().rev().map(Op::invert).collect()
}

impl Op {
    fn invert(&self) -> Op {
        let irreversible = |what: String| Op::Impossible(format!("can't be reverted: {what}; write `up` and `down` instead of `change`"));
        match self {
            Op::CreateTable(t) => Op::DropTable(t.name.clone(), Some(t.clone())),
            Op::DropTable(_, Some(t)) => Op::CreateTable(t.clone()),
            Op::DropTable(name, None) => irreversible(format!("drop_table doesn't know how `{name}` looked")),
            Op::RenameTable(a, b) => Op::RenameTable(b.clone(), a.clone()),
            Op::AddColumn(t, c) => Op::RemoveColumn(t.clone(), c.name.clone(), Some(c.clone())),
            Op::RemoveColumn(t, _, Some(c)) => Op::AddColumn(t.clone(), c.clone()),
            Op::RemoveColumn(t, c, None) => irreversible(format!("remove_column doesn't know the type of `{t}.{c}`")),
            Op::RenameColumn(t, a, b) => Op::RenameColumn(t.clone(), b.clone(), a.clone()),
            Op::ChangeColumn(t, c) => irreversible(format!("change_column doesn't know what `{t}.{}` was before", c.name)),
            Op::ChangeNull(t, c, allowed) => Op::ChangeNull(t.clone(), c.clone(), !allowed),
            Op::ChangeDefault(t, c, from, to) => Op::ChangeDefault(t.clone(), c.clone(), to.clone(), from.clone()),
            Op::ChangeTableComment(t, from, to) => Op::ChangeTableComment(t.clone(), to.clone(), from.clone()),
            Op::ChangeColumnComment(t, c, from, to) => Op::ChangeColumnComment(t.clone(), c.clone(), to.clone(), from.clone()),
            Op::AddIndex(i) => Op::RemoveIndex(i.clone()),
            Op::RemoveIndex(i) => Op::AddIndex(i.clone()),
            Op::RenameIndex(t, a, b) => Op::RenameIndex(t.clone(), b.clone(), a.clone()),
            Op::AddForeignKey(k) => Op::RemoveForeignKey(k.clone()),
            Op::RemoveForeignKey(k) => Op::AddForeignKey(k.clone()),
            Op::AddCheck(c) => Op::RemoveCheck(c.clone()),
            Op::RemoveCheck(c) => Op::AddCheck(c.clone()),
            Op::AddUnique(u) => Op::RemoveUnique(u.clone()),
            Op::RemoveUnique(u) => Op::AddUnique(u.clone()),
            Op::AddExclusion(e) => Op::RemoveExclusion(e.clone()),
            Op::RemoveExclusion(e) => Op::AddExclusion(e.clone()),
            // The others have done nothing, which is easy to undo.
            Op::Native(change) => match change.invert() {
                Ok(change) => Op::Native(change),
                Err(why) => Op::Only(Dialect::Postgres, vec![irreversible(why)]),
            },
            Op::Execute(up, Some(down)) => Op::Execute(down.clone(), Some(up.clone())),
            Op::Execute(sql, None) => irreversible(format!("nobody knows how to undo {sql:?}")),
            Op::Run(_) => irreversible("nobody knows how to undo `run`".into()),
            Op::UpOnly(_) | Op::ValidateForeignKey(_) | Op::ValidateCheck(_) => Op::UpOnly(Vec::new()),
            Op::Only(d, ops) => Op::Only(*d, invert(ops)),
            Op::Impossible(why) => Op::Impossible(why.clone()),
        }
    }

    /// Whether SQLite, which can't change much about a table, has to build a new one.
    pub fn rebuilds(&self) -> bool {
        match self {
            Op::AddColumn(_, c) => {
                let null = matches!(&c.default, None | Some(ColumnDefault::Value(Value::Null)));
                let computed = c.generated.is_some() || matches!(c.default, Some(ColumnDefault::Sql(_)));
                c.primary_key || computed || (c.null == Some(false) && null) || (c.references.is_some() && !null)
            }
            Op::RemoveColumn(..) | Op::ChangeColumn(..) | Op::ChangeNull(..) | Op::ChangeDefault(..) => true,
            Op::AddForeignKey(_) | Op::RemoveForeignKey(_) | Op::AddCheck(_) | Op::RemoveCheck(_) => true,
            _ => false,
        }
    }

    /// Whether MySQL needs to know everything about a column to change it.
    pub fn modifies(&self) -> bool {
        matches!(self, Op::ChangeColumn(..) | Op::ChangeNull(..) | Op::ChangeDefault(..) | Op::ChangeColumnComment(..))
    }

    /// Those that a database is about, one after the other.
    pub fn for_dialect(ops: Vec<Op>, d: Dialect) -> Vec<Op> {
        fn expanded(ops: Vec<Op>, d: Dialect) -> Vec<Op> {
            let expand = |op| match op {
                Op::UpOnly(ops) => expanded(ops, d),
                Op::Only(dialect, ops) if dialect == d => expanded(ops, d),
                Op::Only(..) => Vec::new(),
                Op::Native(_) | Op::ValidateForeignKey(_) | Op::ValidateCheck(_) if d != Dialect::Postgres => Vec::new(),
                op => vec![op],
            };
            ops.into_iter().flat_map(expand).collect()
        }
        let ops = expanded(ops, d);
        if d == Dialect::Sqlite { with_constraints(ops) } else { ops }
    }

    /// The statements, where they don't depend on what is in the database.
    pub fn statements(&self, d: Dialect) -> Result<Vec<String>> {
        let alter = |table: &str, change: String| format!("ALTER TABLE {} {change}", d.quote_ident(table));
        let constraint = |table: &str, change: &str, name: &str| alter(table, format!("{change} CONSTRAINT {}", d.quote_ident(name)));
        let later = |validate: bool| if validate || d != Dialect::Postgres { "" } else { " NOT VALID" };
        if d == Dialect::Sqlite && self.rebuilds() {
            return Err(Error::Migration("SQLite can only do this by building a new table, see `Migrator`".into()));
        }
        if d == Dialect::MySql && self.modifies() {
            return Err(Error::Migration("MySQL wants to hear the whole definition of the column for this, see `Migrator`".into()));
        }
        Ok(match self {
            Op::CreateTable(t) => t.statements(d)?,
            Op::DropTable(name, _) => vec![format!("DROP TABLE {}", d.quote_ident(name))],
            Op::RenameTable(a, b) => vec![alter(a, format!("RENAME TO {}", d.quote_ident(b)))],
            Op::AddColumn(t, column) => {
                let parts = AddedColumn::new(t, column);
                let inline = parts.foreign_key.as_ref().filter(|_| d == Dialect::Sqlite).map(|key| format!(" {}", key.references.sql(d)));
                let inline = inline.unwrap_or_default();
                let columns = parts.columns.iter().map(|column| alter(t, format!("ADD COLUMN {}{inline}", column.sql(d))));
                let mut statements: Vec<String> = columns.collect();
                if let Some(key) = parts.foreign_key.filter(|_| d != Dialect::Sqlite) {
                    statements.push(alter(t, format!("ADD {}", key.sql(d)?)));
                }
                if let Some(index) = parts.index {
                    statements.push(index.sql(d)?);
                }
                statements.extend(column.comment_sql(t, d));
                statements
            }
            Op::RemoveColumn(t, name, definition) => {
                let polymorphic = definition.as_ref().and_then(ColumnDef::type_column).map(|c| c.name);
                let names = polymorphic.iter().chain([name]);
                names.map(|name| alter(t, format!("DROP COLUMN {}", d.quote_ident(name)))).collect()
            }
            Op::RenameColumn(t, a, b) => vec![alter(t, format!("RENAME COLUMN {} TO {}", d.quote_ident(a), d.quote_ident(b)))],
            Op::ChangeColumn(t, c) => {
                let (name, ty) = (d.quote_ident(&c.name), c.ty.sql(d));
                let collation = c.collation.as_ref().map(|collation| format!(" COLLATE {}", d.quote_ident(collation)));
                let using = c.using.clone().unwrap_or_else(|| format!("{name}::{ty}"));
                let mut changes = vec![format!("TYPE {ty}{} USING {using}", collation.unwrap_or_default())];
                if let Some(default) = &c.default {
                    // The old one might not fit the new type.
                    changes.insert(0, "DROP DEFAULT".into());
                    changes.push(format!("SET DEFAULT {}", default.sql(d, Some(&c.ty))));
                }
                changes.extend(c.null.map(|allowed| format!("{} NOT NULL", if allowed { "DROP" } else { "SET" })));
                let changes = changes.into_iter().map(|change| alter(t, format!("ALTER COLUMN {name} {change}")));
                changes.chain(c.comment_sql(t, d)).collect()
            }
            Op::ChangeNull(t, c, allowed) => {
                let change = if *allowed { "DROP" } else { "SET" };
                vec![alter(t, format!("ALTER COLUMN {} {change} NOT NULL", d.quote_ident(c)))]
            }
            Op::ChangeDefault(t, c, _, to) => {
                let change = if to.is_none() { "DROP DEFAULT".to_string() } else { format!("SET DEFAULT {}", to.sql(d, None)) };
                vec![alter(t, format!("ALTER COLUMN {} {change}", d.quote_ident(c)))]
            }
            Op::ChangeTableComment(t, _, to) => match d {
                Dialect::Sqlite => Vec::new(),
                Dialect::Postgres => vec![comment_on_table(t, to.as_deref())],
                Dialect::MySql => vec![alter(t, format!("COMMENT = {}", d.literal(&to.as_deref().unwrap_or_default().into())))],
            },
            Op::ChangeColumnComment(..) if d == Dialect::Sqlite => Vec::new(),
            Op::ChangeColumnComment(t, c, _, to) => vec![comment_on_column(t, c, to.as_deref())],
            Op::AddIndex(i) => vec![i.sql(d)?],
            Op::RemoveIndex(i) => vec![i.drop_sql(d)],
            Op::RenameIndex(t, a, b) => match d {
                Dialect::MySql => vec![alter(t, format!("RENAME INDEX {} TO {}", d.quote_ident(a), d.quote_ident(b)))],
                _ => vec![format!("ALTER INDEX {} RENAME TO {}", d.quote_ident(a), d.quote_ident(b))],
            },
            Op::ValidateForeignKey(_) | Op::ValidateCheck(_) | Op::Native(_) if d != Dialect::Postgres => Vec::new(),
            Op::AddForeignKey(k) => vec![alter(&k.table, format!("ADD {}{}", k.sql(d)?, later(k.validate)))],
            Op::RemoveForeignKey(k) | Op::ValidateForeignKey(k) => match (&k.name, self) {
                (None, _) => return Err(Error::Migration("the name of a foreign key is only known to the database".into())),
                (Some(name), Op::ValidateForeignKey(_)) => vec![constraint(&k.table, "VALIDATE", name)],
                (Some(name), _) if d == Dialect::MySql => vec![alter(&k.table, format!("DROP FOREIGN KEY {}", d.quote_ident(name)))],
                (Some(name), _) => vec![constraint(&k.table, "DROP", name)],
            },
            Op::AddCheck(c) => vec![alter(&c.table, format!("ADD {}{}", c.sql(d), later(c.validate)))],
            Op::RemoveCheck(c) => vec![constraint(&c.table, "DROP", &c.name)],
            Op::ValidateCheck(c) => vec![constraint(&c.table, "VALIDATE", &c.name)],
            Op::AddUnique(u) if d == Dialect::Postgres => vec![alter(&u.table, format!("ADD {}", u.sql()))],
            Op::RemoveUnique(u) if d == Dialect::Postgres => vec![constraint(&u.table, "DROP", &u.name)],
            Op::AddUnique(u) => vec![u.index()?.sql(d)?],
            Op::RemoveUnique(u) => vec![u.index()?.drop_sql(d)],
            Op::AddExclusion(e) => vec![alter(&e.table, format!("ADD {}", e.sql(d)?))],
            Op::RemoveExclusion(e) => vec![constraint(&e.table, "DROP", &e.name)],
            Op::Native(change) => vec![change.sql()],
            Op::Execute(sql, _) => vec![sql.clone()],
            Op::Run(_) => return Err(Error::Migration("`run` is more than SQL".into())),
            Op::UpOnly(ops) => statements(ops, d)?,
            Op::Only(dialect, ops) if *dialect == d => statements(ops, d)?,
            Op::Only(..) => Vec::new(),
            Op::Impossible(why) => return Err(Error::Migration(why.clone())),
        })
    }
}

/// What migrations say while they run.
impl std::fmt::Display for Op {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Op::CreateTable(t) => write!(f, "create table {}", t.name),
            Op::DropTable(name, _) => write!(f, "drop table {name}"),
            Op::RenameTable(from, to) => write!(f, "rename table {from} to {to}"),
            Op::AddColumn(t, c) => write!(f, "add column {t}.{}", c.name),
            Op::RemoveColumn(t, c, _) => write!(f, "remove column {t}.{c}"),
            Op::RenameColumn(t, from, to) => write!(f, "rename column {t}.{from} to {to}"),
            Op::ChangeColumn(t, ColumnDef { name, .. }) => write!(f, "change column {t}.{name}"),
            Op::ChangeNull(t, name, allowed) => write!(f, "{} NULL in column {t}.{name}", if *allowed { "allow" } else { "forbid" }),
            Op::ChangeDefault(t, name, ..) => write!(f, "change default of column {t}.{name}"),
            Op::ChangeTableComment(t, ..) => write!(f, "change comment of table {t}"),
            Op::ChangeColumnComment(t, name, ..) => write!(f, "change comment of column {t}.{name}"),
            Op::AddIndex(i) => write!(f, "add index {}", i.name),
            Op::RemoveIndex(i) => write!(f, "remove index {}", i.name),
            Op::RenameIndex(_, from, to) => write!(f, "rename index {from} to {to}"),
            Op::AddForeignKey(k) => write!(f, "add foreign key {} to {}", qualified(&k.table, &k.column), k.references.table),
            Op::RemoveForeignKey(k) => write!(f, "remove foreign key {} to {}", qualified(&k.table, &k.column), k.references.table),
            Op::ValidateForeignKey(k) => write!(f, "validate foreign key {} to {}", qualified(&k.table, &k.column), k.references.table),
            Op::AddCheck(c) => write!(f, "add check {}", c.name),
            Op::RemoveCheck(c) => write!(f, "remove check {}", c.name),
            Op::ValidateCheck(c) => write!(f, "validate check {}", c.name),
            Op::AddUnique(UniqueDef { name, .. }) => write!(f, "add unique constraint {name}"),
            Op::RemoveUnique(UniqueDef { name, .. }) => write!(f, "remove unique constraint {name}"),
            Op::AddExclusion(ExclusionDef { name, .. }) => write!(f, "add exclusion constraint {name}"),
            Op::RemoveExclusion(ExclusionDef { name, .. }) => write!(f, "remove exclusion constraint {name}"),
            Op::Native(change) => write!(f, "{change}"),
            Op::Execute(sql, _) => f.write_str(&sql.squish().as_str().truncate(80)),
            Op::Run(_) => f.write_str("run code"),
            Op::UpOnly(ops) | Op::Only(_, ops) => write!(f, "{} changes", ops.len()),
            Op::Impossible(why) => f.write_str(why),
        }
    }
}

fn statements(ops: &[Op], d: Dialect) -> Result<Vec<String>> {
    let statements = ops.iter().map(|op| op.statements(d)).collect::<Result<Vec<_>>>()?;
    Ok(statements.into_iter().flatten().collect())
}

/// On SQLite only `CREATE TABLE` can say constraints. Say those there that are added to a table
/// right after it was made, which saves making it a second time.
fn with_constraints(ops: Vec<Op>) -> Vec<Op> {
    let mut done: Vec<Op> = Vec::new();
    for op in ops {
        let made = match &op {
            Op::AddForeignKey(key) => made_just_now(&done, &key.table),
            Op::AddCheck(check) => made_just_now(&done, &check.table),
            _ => None,
        };
        let table = made.and_then(|at| if let Op::CreateTable(table) = &mut done[at] { Some(table) } else { None });
        match (op, table) {
            (Op::AddForeignKey(key), Some(table)) => table.foreign_keys.push(key),
            (Op::AddCheck(check), Some(table)) => table.checks.push(check),
            (op, _) => done.push(op),
        }
    }
    done
}

/// Where a table is made, if nothing that comes after that has to do with it.
fn made_just_now(ops: &[Op], name: &str) -> Option<usize> {
    for (at, op) in ops.iter().enumerate().rev() {
        match op {
            Op::CreateTable(table) if table.name == name => return Some(at),
            Op::CreateTable(_) | Op::AddIndex(_) | Op::AddUnique(_) | Op::AddForeignKey(_) | Op::AddCheck(_) => {}
            Op::Execute(sql, _) if !mentions(sql, name, Dialect::Sqlite) => {}
            _ => return None,
        }
    }
    None
}

/// Collects the changes of a migration; see [`Migration`](super::Migration).
///
/// Everything can be undone automatically, except where the documentation says otherwise.
#[derive(Debug, Clone, Default)]
pub struct Schema {
    pub(super) ops: Vec<Op>,
    /// Only in the file with the schema.
    pub(super) version: Option<(String, Dialect)>,
    /// The versions of engines: `shop.20260101120000`.
    pub(super) engines: Vec<String>,
}

/// Push an operation and return the options of its definition.
macro_rules! push {
    ($self:ident, $variant:ident($($before:expr,)* => $definition:expr)) => {{
        $self.ops.push(Op::$variant($($before,)* $definition));
        match $self.ops.last_mut() {
            Some(Op::$variant(.., definition)) => definition,
            _ => unreachable!("just pushed"),
        }
    }};
}

impl Schema {
    pub fn new() -> Self {
        Self::default()
    }

    /// What the file `src/db/schema.rs` begins with: the version of the last migration that is in
    /// it, and the kind of database that it describes
    /// (`ActiveRecord::Schema.define(version: ...)`).
    pub fn version(&mut self, version: &str, dialect: Dialect) {
        self.version = Some((version.to_string(), dialect));
    }

    /// The version of the last migration of an [engine](crate::app::engine) that is in the file
    /// `src/db/schema.rs`: `s.engine("shop", "20260101120000")`. Newer ones run after that.
    pub fn engine(&mut self, name: &str, version: &str) {
        self.engines.push(format!("{name}.{version}"));
    }

    /// The names of the tables that are made here.
    pub(super) fn tables(&self) -> impl Iterator<Item = &str> {
        self.ops.iter().filter_map(|op| if let Op::CreateTable(table) = op { Some(table.name.as_str()) } else { None })
    }

    // ----- tables ---------------------------------------------------------

    /// `create_table :posts do |t| ... end`, with a primary key `id` unless you change it with
    /// [`TableBuilder::id`], [`TableBuilder::primary_key`] or [`TableBuilder::without_id`].
    pub fn create_table(&mut self, name: &str, f: impl FnOnce(&mut TableBuilder)) {
        let mut table = TableBuilder::new(name);
        f(&mut table);
        self.ops.push(Op::CreateTable(table));
    }

    /// `create_join_table :posts, :tags` – the table `posts_tags` with `post_id` and `tag_id`.
    pub fn create_join_table(&mut self, a: &str, b: &str) {
        self.create_join_table_with(a, b, |_| {});
    }

    /// Like [`Schema::create_join_table`], with further columns or other types: the first two
    /// columns are the keys.
    pub fn create_join_table_with(&mut self, a: &str, b: &str, f: impl FnOnce(&mut TableBuilder)) {
        let mut table = join_table(a, b);
        f(&mut table);
        self.ops.push(Op::CreateTable(table));
    }

    pub fn drop_join_table(&mut self, a: &str, b: &str) {
        let table = join_table(a, b);
        self.ops.push(Op::DropTable(table.name.clone(), Some(table)));
    }

    /// Can't be undone inside `change`; use [`Schema::drop_table_with`] for that.
    pub fn drop_table(&mut self, name: &str) {
        self.ops.push(Op::DropTable(name.to_string(), None));
    }

    /// Drop a table and say how it looked, so that `down` can create it again.
    pub fn drop_table_with(&mut self, name: &str, f: impl FnOnce(&mut TableBuilder)) {
        let mut table = TableBuilder::new(name);
        f(&mut table);
        self.ops.push(Op::DropTable(name.to_string(), Some(table)));
    }

    /// Indexes with the usual names are renamed as well.
    pub fn rename_table(&mut self, from: &str, to: &str) {
        self.ops.push(Op::RenameTable(from.to_string(), to.to_string()));
    }

    /// Add several columns, indexes and constraints: `change_table :posts do |t| ... end`.
    pub fn change_table(&mut self, name: &str, f: impl FnOnce(&mut TableBuilder)) {
        let mut table = TableBuilder::empty(name);
        f(&mut table);
        if table.options.is_some() || !table.primary_key.is_empty() {
            let why = format!("change_table can't change the options or the primary key of `{name}`: use `execute`");
            self.ops.push(Op::Impossible(why));
        }
        self.ops.extend(table.columns.into_iter().map(|column| Op::AddColumn(name.to_string(), column)));
        self.ops.extend(table.indexes.into_iter().map(Op::AddIndex));
        self.ops.extend(table.foreign_keys.into_iter().map(Op::AddForeignKey));
        self.ops.extend(table.checks.into_iter().map(Op::AddCheck));
        self.ops.extend(table.uniques.into_iter().map(Op::AddUnique));
        self.ops.extend(table.exclusions.into_iter().map(Op::AddExclusion));
        self.ops.extend(table.comment.map(|comment| Op::ChangeTableComment(name.to_string(), None, Some(comment))));
    }

    // ----- columns --------------------------------------------------------

    /// `add_column :posts, :views, :integer, default: 0`. The type can also be one that only this
    /// database has: `s.add_column("visits", "address", "inet")`.
    pub fn add_column(&mut self, table: &str, name: &str, ty: impl Into<ColumnType>) -> &mut ColumnDef {
        push!(self, AddColumn(table.to_string(), => ColumnDef::new(name, ty.into())))
    }

    /// `add_reference :posts, :user` – the column `user_id`, an index and a foreign key.
    pub fn add_reference(&mut self, table: &str, name: &str) -> &mut ColumnDef {
        self.add_column(table, &format!("{name}_id"), ColumnType::BigInt).index().foreign_key(&pluralize(name))
    }

    pub fn remove_reference(&mut self, table: &str, name: &str) -> &mut ColumnDef {
        let column = format!("{name}_id");
        let mut definition = ColumnDef::new(&column, ColumnType::BigInt);
        definition.index().foreign_key(&pluralize(name));
        self.ops.push(Op::RemoveColumn(table.to_string(), column, Some(definition)));
        match self.ops.last_mut() {
            Some(Op::RemoveColumn(_, _, Some(definition))) => definition,
            _ => unreachable!("just pushed"),
        }
    }

    /// `add_timestamps :posts` (they may be NULL, for the rows that exist already).
    pub fn add_timestamps(&mut self, table: &str) {
        self.add_column(table, "created_at", ColumnType::DateTime);
        self.add_column(table, "updated_at", ColumnType::DateTime);
    }

    pub fn remove_timestamps(&mut self, table: &str) {
        self.remove_column_with_type(table, "updated_at", ColumnType::DateTime);
        self.remove_column_with_type(table, "created_at", ColumnType::DateTime);
    }

    /// Remove a column with its indexes and its foreign key. Can't be undone inside `change`; use
    /// [`Schema::remove_column_with_type`] for that.
    pub fn remove_column(&mut self, table: &str, name: &str) {
        self.ops.push(Op::RemoveColumn(table.to_string(), name.to_string(), None));
    }

    /// `remove_column :posts, :views, :integer`
    pub fn remove_column_with_type(&mut self, table: &str, name: &str, ty: impl Into<ColumnType>) {
        self.ops.push(Op::RemoveColumn(table.to_string(), name.to_string(), Some(ColumnDef::new(name, ty.into()))));
    }

    /// Indexes with the usual names are renamed as well.
    pub fn rename_column(&mut self, table: &str, from: &str, to: &str) {
        self.ops.push(Op::RenameColumn(table.to_string(), from.to_string(), to.to_string()));
    }

    /// Give a column another type, and another default or NULL constraint if you say so:
    /// `change_column("posts", "views", ColumnType::BigInt)`. Can't be undone inside `change`.
    pub fn change_column(&mut self, table: &str, name: &str, ty: impl Into<ColumnType>) -> &mut ColumnDef {
        push!(self, ChangeColumn(table.to_string(), => ColumnDef::new(name, ty.into())))
    }

    /// `change_column_null :posts, :title, false`
    pub fn change_column_null(&mut self, table: &str, column: &str, allowed: bool) {
        self.ops.push(Op::ChangeNull(table.to_string(), column.to_string(), allowed));
    }

    /// `change_column_default :posts, :status, from: nil, to: "draft"`; `Value::Null` stands for
    /// no default, and [`ColumnDefault::Sql`] is an expression.
    pub fn change_column_default(&mut self, table: &str, column: &str, from: impl Into<ColumnDefault>, to: impl Into<ColumnDefault>) {
        self.ops.push(Op::ChangeDefault(table.to_string(), column.to_string(), from.into(), to.into()));
    }

    /// `change_table_comment :posts, from: nil, to: "What people write"`. SQLite has no comments.
    pub fn change_table_comment(&mut self, table: &str, from: Option<&str>, to: Option<&str>) {
        self.ops.push(Op::ChangeTableComment(table.to_string(), from.map(String::from), to.map(String::from)));
    }

    /// `change_column_comment :posts, :state, from: nil, to: "draft or published"`
    pub fn change_column_comment(&mut self, table: &str, column: &str, from: Option<&str>, to: Option<&str>) {
        let (from, to) = (from.map(String::from), to.map(String::from));
        self.ops.push(Op::ChangeColumnComment(table.to_string(), column.to_string(), from, to));
    }

    // ----- indexes and constraints ----------------------------------------

    /// `add_index :posts, [:user_id, :created_at], unique: false`
    ///
    /// Besides columns it can be about expressions, in some order:
    ///
    /// ```
    /// # let mut s = noolara::record::Schema::new();
    /// s.add_index("posts", &["user_id", "created_at DESC"], false);
    /// s.add_index("users", &["LOWER(email)"], true).filter("deleted_at IS NULL").name("one_account");
    /// s.add_index("posts", &["(likes + views)"], false);
    /// // On MySQL only the beginning of a long text can be in an index.
    /// s.add_index("posts", &["body(50)"], false);
    /// // What only PostgreSQL knows: operator classes, collations and NULLS LAST.
    /// s.add_index("posts", &["title gin_trgm_ops"], false).using("gin");
    /// ```
    pub fn add_index(&mut self, table: &str, columns: &[&str], unique: bool) -> &mut IndexDef {
        push!(self, AddIndex(=> IndexDef::new(table, columns, unique)))
    }

    /// Remove the index about these columns, whatever its name is, or the one that
    /// [`name`](IndexDef::name) says. Give it the same options as when it was added, so that it
    /// can be added again.
    pub fn remove_index(&mut self, table: &str, columns: &[&str]) -> &mut IndexDef {
        push!(self, RemoveIndex(=> IndexDef::new(table, columns, false)))
    }

    pub fn rename_index(&mut self, table: &str, from: &str, to: &str) {
        self.ops.push(Op::RenameIndex(table.to_string(), from.to_string(), to.to_string()));
    }

    /// `add_foreign_key :posts, :users` – from `posts.user_id` to `users.id`.
    pub fn add_foreign_key(&mut self, table: &str, to_table: &str) -> &mut ForeignKeyDef {
        push!(self, AddForeignKey(=> ForeignKeyDef::new(table, to_table)))
    }

    /// Give it the same options as when it was added, so that it can be found and added again.
    pub fn remove_foreign_key(&mut self, table: &str, to_table: &str) -> &mut ForeignKeyDef {
        push!(self, RemoveForeignKey(=> ForeignKeyDef::new(table, to_table)))
    }

    /// Let PostgreSQL check the rows that were there before a foreign key that was added with
    /// [`validate(false)`](ForeignKeyDef::validate). Do that in a later migration, so that the first
    /// one is done quickly.
    pub fn validate_foreign_key(&mut self, table: &str, to_table: &str) -> &mut ForeignKeyDef {
        push!(self, ValidateForeignKey(=> ForeignKeyDef::new(table, to_table)))
    }

    /// `add_check_constraint :products, "price > 0"`
    pub fn add_check_constraint(&mut self, table: &str, expression: &str) -> &mut CheckDef {
        push!(self, AddCheck(=> CheckDef::new(table, expression)))
    }

    pub fn remove_check_constraint(&mut self, table: &str, expression: &str) -> &mut CheckDef {
        push!(self, RemoveCheck(=> CheckDef::new(table, expression)))
    }

    /// The same as [`validate_foreign_key`](Schema::validate_foreign_key) for a check.
    pub fn validate_check_constraint(&mut self, table: &str, expression: &str) -> &mut CheckDef {
        push!(self, ValidateCheck(=> CheckDef::new(table, expression)))
    }

    /// `add_unique_constraint :sections, [:position], deferrable: :deferred`
    ///
    /// ```
    /// # use noolara::record::{Deferrable, Dialect, Schema};
    /// # let mut s = Schema::new();
    /// // Now a transaction can move all sections, one after the other.
    /// s.only(Dialect::Postgres, |s| {
    ///     s.add_unique_constraint("sections", &["page_id", "position"]).deferrable(Deferrable::Deferred);
    /// });
    /// ```
    ///
    /// If it doesn't have to wait, a [unique index](Schema::add_index) does the same.
    pub fn add_unique_constraint(&mut self, table: &str, columns: &[&str]) -> &mut UniqueDef {
        push!(self, AddUnique(=> UniqueDef::new(table, columns)))
    }

    /// Remove the unique constraint about these columns, or the one that [`name`](UniqueDef::name)
    /// says. Give it the same options as when it was added, so that it can be added again.
    pub fn remove_unique_constraint(&mut self, table: &str, columns: &[&str]) -> &mut UniqueDef {
        push!(self, RemoveUnique(=> UniqueDef::new(table, columns)))
    }

    /// `add_exclusion_constraint :bookings, "room_id WITH =, during WITH &&"`, for PostgreSQL: see
    /// [`ExclusionDef`].
    pub fn add_exclusion_constraint(&mut self, table: &str, expression: &str) -> &mut ExclusionDef {
        push!(self, AddExclusion(=> ExclusionDef::new(table, expression)))
    }

    pub fn remove_exclusion_constraint(&mut self, table: &str, expression: &str) -> &mut ExclusionDef {
        push!(self, RemoveExclusion(=> ExclusionDef::new(table, expression)))
    }

    // ----- anything else --------------------------------------------------

    /// SQL as it is, one or more statements. Can't be undone inside `change`; use
    /// [`Schema::reversible`] for that.
    pub fn execute(&mut self, sql: &str) {
        self.ops.push(Op::Execute(sql.to_string(), None));
    }

    /// SQL with its opposite (`reversible do |dir| ... end`).
    pub fn reversible(&mut self, up: &str, down: &str) {
        self.ops.push(Op::Execute(up.to_string(), Some(down.to_string())));
    }

    /// Work on the data, with models if you like. Can't be undone inside `change`, but you can put
    /// it into [`Schema::up_only`].
    ///
    /// ```
    /// # use noolara::prelude::*;
    /// # #[derive(Model, Clone, Default)] struct User { id: Id, name: String, slug: String }
    /// # impl Model for User {}
    /// # let mut s = Schema::new();
    /// s.add_column("users", "slug", ColumnType::String(None));
    /// s.up_only(|s| {
    ///     s.run(|db| async move {
    ///         for mut user in User::all(&db).await? {
    ///             let slug = user.name.parameterize();
    ///             user.update_column(&db, "slug", slug).await?;
    ///         }
    ///         Ok(())
    ///     });
    /// });
    /// s.add_index("users", &["slug"], true);
    /// ```
    pub fn run<F, Fut>(&mut self, f: F)
    where
        F: Fn(Db) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        self.ops.push(Op::Run(Step(Arc::new(move |db| Box::pin(f(db))))));
    }

    /// Changes that are simply left out when the migration is undone (`up_only { ... }`).
    pub fn up_only(&mut self, f: impl FnOnce(&mut Schema)) {
        let mut inner = Schema::new();
        f(&mut inner);
        self.ops.push(Op::UpOnly(inner.ops));
    }

    /// Changes for one kind of database only:
    ///
    /// ```
    /// # use noolara::record::{Dialect, Schema};
    /// # let mut s = Schema::new();
    /// s.only(Dialect::Postgres, |s| s.execute("ALTER TABLE posts ENABLE ROW LEVEL SECURITY"));
    /// ```
    pub fn only(&mut self, dialect: Dialect, f: impl FnOnce(&mut Schema)) {
        let mut inner = Schema::new();
        f(&mut inner);
        self.ops.push(Op::Only(dialect, inner.ops));
    }

    /// Undo what `f` does, last things first (`revert { ... }`).
    pub fn revert(&mut self, f: impl FnOnce(&mut Schema)) {
        let mut inner = Schema::new();
        f(&mut inner);
        self.ops.extend(invert(&inner.ops));
    }

    /// The SQL statements for a kind of database. Some changes depend on what is in the database;
    /// for those this is an error.
    pub fn to_sql(&self, d: Dialect) -> Result<Vec<String>> {
        statements(&self.ops, d)
    }

    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }
}

fn join_table(a: &str, b: &str) -> TableBuilder {
    let (a, b) = if a <= b { (a, b) } else { (b, a) };
    let (first, second) = (format!("{}_id", singularize(a)), format!("{}_id", singularize(b)));
    let mut table = TableBuilder::empty(&format!("{a}_{b}"));
    table.bigint(&first).not_null();
    table.bigint(&second).not_null();
    table.index(&[&first, &second], true);
    // The other direction: all posts with a tag.
    table.index(&[&second], false);
    table
}
