//! Schema migrations: a DSL for DDL (`create_table`, `add_column`, `add_index`, ...),
//! reversible `change` migrations and a migrator that tracks `schema_migrations`.

use super::db::{Db, Dialect};
use super::value::{ToValue, Value};
use crate::error::{Error, Result};
use std::collections::BTreeSet;

/// Column types (`t.string`, `t.integer`, ...).
#[derive(Debug, Clone, PartialEq)]
pub enum ColumnType {
    PrimaryKey,
    String(Option<u32>),
    Text,
    Integer,
    BigInt,
    Float,
    Decimal,
    Boolean,
    /// Stored as an ISO-8601 string for portability across databases.
    DateTime,
    /// Stored as `YYYY-MM-DD`.
    Date,
    Time,
    Binary,
    /// Stored as text.
    Json,
    /// Raw SQL type.
    Custom(String),
}

impl ColumnType {
    /// Parse generator-style type names (`string`, `text`, `references`, ...).
    pub fn parse(name: &str) -> Option<ColumnType> {
        Some(match name {
            "string" => ColumnType::String(None),
            "text" | "rich_text" => ColumnType::Text,
            "integer" | "int" => ColumnType::Integer,
            "bigint" | "references" | "belongs_to" => ColumnType::BigInt,
            "float" | "double" => ColumnType::Float,
            "decimal" => ColumnType::Decimal,
            "boolean" | "bool" => ColumnType::Boolean,
            "datetime" | "timestamp" => ColumnType::DateTime,
            "date" => ColumnType::Date,
            "time" => ColumnType::Time,
            "binary" | "blob" => ColumnType::Binary,
            "json" | "jsonb" => ColumnType::Json,
            _ => return None,
        })
    }

    pub fn sql(&self, d: Dialect) -> String {
        match (self, d) {
            (ColumnType::PrimaryKey, Dialect::Sqlite) => "INTEGER PRIMARY KEY AUTOINCREMENT".into(),
            (ColumnType::PrimaryKey, Dialect::Postgres) => "BIGSERIAL PRIMARY KEY".into(),
            (ColumnType::PrimaryKey, Dialect::MySql) => "BIGINT AUTO_INCREMENT PRIMARY KEY".into(),
            (ColumnType::String(limit), _) => format!("VARCHAR({})", limit.unwrap_or(255)),
            (ColumnType::Text, Dialect::MySql) => "LONGTEXT".into(),
            (ColumnType::Text, _) => "TEXT".into(),
            (ColumnType::Integer, _) => "INTEGER".into(),
            (ColumnType::BigInt, _) => "BIGINT".into(),
            (ColumnType::Float, Dialect::Sqlite) => "REAL".into(),
            (ColumnType::Float, Dialect::Postgres) => "DOUBLE PRECISION".into(),
            (ColumnType::Float, Dialect::MySql) => "DOUBLE".into(),
            (ColumnType::Decimal, Dialect::Postgres) => "DOUBLE PRECISION".into(),
            (ColumnType::Decimal, Dialect::MySql) => "DOUBLE".into(),
            (ColumnType::Decimal, Dialect::Sqlite) => "REAL".into(),
            // sqlx's Any driver cannot decode SQLite's BOOLEAN declared type; 0/1 integers are read back as bool.
            (ColumnType::Boolean, Dialect::Sqlite) => "INTEGER".into(),
            (ColumnType::Boolean, _) => "BOOLEAN".into(),
            (ColumnType::DateTime, _) => "VARCHAR(32)".into(),
            (ColumnType::Date, _) => "VARCHAR(10)".into(),
            (ColumnType::Time, _) => "VARCHAR(16)".into(),
            (ColumnType::Binary, Dialect::Postgres) => "BYTEA".into(),
            (ColumnType::Binary, Dialect::MySql) => "LONGBLOB".into(),
            (ColumnType::Binary, Dialect::Sqlite) => "BLOB".into(),
            (ColumnType::Json, Dialect::MySql) => "LONGTEXT".into(),
            (ColumnType::Json, _) => "TEXT".into(),
            (ColumnType::Custom(s), _) => s.clone(),
        }
    }
}

/// Referential action for foreign keys.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OnDelete {
    Cascade,
    Nullify,
    Restrict,
}

/// A column definition with chainable options.
#[derive(Debug, Clone)]
pub struct ColumnDef {
    pub name: String,
    pub ty: ColumnType,
    pub null: bool,
    pub default: Option<Value>,
    pub unique: bool,
    pub index: bool,
    pub references: Option<(String, Option<OnDelete>)>,
}

impl ColumnDef {
    pub fn new(name: &str, ty: ColumnType) -> Self {
        ColumnDef { name: name.to_string(), ty, null: true, default: None, unique: false, index: false, references: None }
    }

    /// `null: false` / `null: true`
    pub fn null(&mut self, allowed: bool) -> &mut Self {
        self.null = allowed;
        self
    }

    /// Shortcut for `null(false)`.
    pub fn not_null(&mut self) -> &mut Self {
        self.null(false)
    }

    /// `default: value`
    pub fn default(&mut self, value: impl ToValue) -> &mut Self {
        self.default = Some(value.to_value());
        self
    }

    /// Add a unique index on this column.
    pub fn unique(&mut self) -> &mut Self {
        self.unique = true;
        self.index = true;
        self
    }

    /// Add a (non-unique) index on this column.
    pub fn index(&mut self) -> &mut Self {
        self.index = true;
        self
    }

    /// `limit: n` for string columns.
    pub fn limit(&mut self, n: u32) -> &mut Self {
        if let ColumnType::String(_) = self.ty {
            self.ty = ColumnType::String(Some(n));
        }
        self
    }

    /// `foreign_key: { to_table: table }`
    pub fn foreign_key(&mut self, table: &str) -> &mut Self {
        self.references = Some((table.to_string(), None));
        self
    }

    /// `on_delete: :cascade / :nullify / :restrict`
    pub fn on_delete(&mut self, action: OnDelete) -> &mut Self {
        if let Some((_, a)) = &mut self.references {
            *a = Some(action);
        }
        self
    }

    fn sql(&self, d: Dialect, inline_fk: bool) -> String {
        let mut s = format!("{} {}", d.quote(&self.name), self.ty.sql(d));
        if self.ty == ColumnType::PrimaryKey {
            return s;
        }
        if !self.null {
            s.push_str(" NOT NULL");
        }
        if let Some(v) = &self.default {
            let lit = match (v, d) {
                (Value::Bool(b), Dialect::Sqlite | Dialect::MySql) => {
                    if *b {
                        "1".into()
                    } else {
                        "0".into()
                    }
                }
                _ => v.to_sql_literal(),
            };
            s.push_str(&format!(" DEFAULT {lit}"));
        }
        if inline_fk && let Some((table, action)) = &self.references {
            s.push_str(&format!(" REFERENCES {}({})", d.quote(table), d.quote("id")));
            s.push_str(on_delete_sql(*action));
        }
        s
    }
}

fn on_delete_sql(action: Option<OnDelete>) -> &'static str {
    match action {
        Some(OnDelete::Cascade) => " ON DELETE CASCADE",
        Some(OnDelete::Nullify) => " ON DELETE SET NULL",
        Some(OnDelete::Restrict) => " ON DELETE RESTRICT",
        None => "",
    }
}

/// An index definition.
#[derive(Debug, Clone)]
pub struct IndexDef {
    pub table: String,
    pub columns: Vec<String>,
    pub unique: bool,
    pub name: String,
}

impl IndexDef {
    pub fn new(table: &str, columns: &[&str], unique: bool) -> Self {
        IndexDef {
            table: table.to_string(),
            columns: columns.iter().map(|c| c.to_string()).collect(),
            unique,
            name: format!("index_{table}_on_{}", columns.join("_and_")),
        }
    }

    fn sql(&self, d: Dialect) -> String {
        let cols = self.columns.iter().map(|c| d.quote(c)).collect::<Vec<_>>().join(", ");
        format!("CREATE {}INDEX {} ON {} ({cols})", if self.unique { "UNIQUE " } else { "" }, d.quote(&self.name), d.quote(&self.table))
    }
}

/// Body of `create_table`.
#[derive(Debug, Clone)]
pub struct TableBuilder {
    pub name: String,
    pub columns: Vec<ColumnDef>,
    pub indexes: Vec<IndexDef>,
    id: bool,
}

macro_rules! column_methods {
    ($($method:ident => $ty:expr),* $(,)?) => {$(
        pub fn $method(&mut self, name: &str) -> &mut ColumnDef {
            self.column(name, $ty)
        }
    )*};
}

impl TableBuilder {
    fn new(name: &str) -> Self {
        TableBuilder { name: name.to_string(), columns: Vec::new(), indexes: Vec::new(), id: true }
    }

    /// Don't add the `id` primary key (`id: false`, e.g. for join tables).
    pub fn without_id(&mut self) -> &mut Self {
        self.id = false;
        self
    }

    pub fn column(&mut self, name: &str, ty: ColumnType) -> &mut ColumnDef {
        self.columns.push(ColumnDef::new(name, ty));
        self.columns.last_mut().expect("just pushed")
    }

    column_methods! {
        string => ColumnType::String(None),
        text => ColumnType::Text,
        integer => ColumnType::Integer,
        bigint => ColumnType::BigInt,
        float => ColumnType::Float,
        decimal => ColumnType::Decimal,
        boolean => ColumnType::Boolean,
        datetime => ColumnType::DateTime,
        timestamp => ColumnType::DateTime,
        date => ColumnType::Date,
        time => ColumnType::Time,
        binary => ColumnType::Binary,
        json => ColumnType::Json,
    }

    /// `t.references :user` – adds `user_id`, an index and a foreign key to `users`.
    pub fn references(&mut self, name: &str) -> &mut ColumnDef {
        let table = crate::support::pluralize(name);
        let col = self.column(&format!("{name}_id"), ColumnType::BigInt);
        col.index = true;
        col.references = Some((table, None));
        col
    }

    /// Alias of [`TableBuilder::references`].
    pub fn belongs_to(&mut self, name: &str) -> &mut ColumnDef {
        self.references(name)
    }

    /// `t.timestamps` – `created_at` and `updated_at`, both NOT NULL.
    pub fn timestamps(&mut self) {
        self.datetime("created_at").not_null();
        self.datetime("updated_at").not_null();
    }

    /// `t.index [:a, :b], unique: true`
    pub fn index(&mut self, columns: &[&str], unique: bool) -> &mut Self {
        self.indexes.push(IndexDef::new(&self.name, columns, unique));
        self
    }

    fn statements(&self, d: Dialect) -> Vec<String> {
        let mut defs = Vec::new();
        if self.id {
            defs.push(ColumnDef::new("id", ColumnType::PrimaryKey).sql(d, false));
        }
        for c in &self.columns {
            defs.push(c.sql(d, d == Dialect::Sqlite));
        }
        if d != Dialect::Sqlite {
            for c in &self.columns {
                if let Some((table, action)) = &c.references {
                    defs.push(format!(
                        "FOREIGN KEY ({}) REFERENCES {}({}){}",
                        d.quote(&c.name),
                        d.quote(table),
                        d.quote("id"),
                        on_delete_sql(*action)
                    ));
                }
            }
        }
        let mut out = vec![format!("CREATE TABLE {} (\n  {}\n)", d.quote(&self.name), defs.join(",\n  "))];
        for c in &self.columns {
            if c.index {
                out.push(IndexDef::new(&self.name, &[&c.name], c.unique).sql(d));
            }
        }
        for i in &self.indexes {
            out.push(i.sql(d));
        }
        out
    }
}

#[derive(Debug, Clone)]
enum Op {
    CreateTable(TableBuilder),
    DropTable(String, Option<TableBuilder>),
    RenameTable(String, String),
    AddColumn(String, ColumnDef),
    RemoveColumn(String, String, Option<ColumnDef>),
    RenameColumn(String, String, String),
    ChangeColumn(String, ColumnDef),
    AddIndex(IndexDef),
    RemoveIndex(IndexDef),
    Execute(String, Option<String>),
    Irreversible(String),
}

impl Op {
    fn invert(&self) -> Op {
        match self {
            Op::CreateTable(t) => Op::DropTable(t.name.clone(), Some(t.clone())),
            Op::DropTable(name, Some(t)) if t.name == *name => Op::CreateTable(t.clone()),
            Op::DropTable(name, _) => Op::Irreversible(format!("drop_table {name} without a table definition")),
            Op::RenameTable(a, b) => Op::RenameTable(b.clone(), a.clone()),
            Op::AddColumn(t, c) => Op::RemoveColumn(t.clone(), c.name.clone(), Some(c.clone())),
            Op::RemoveColumn(t, _, Some(c)) => Op::AddColumn(t.clone(), c.clone()),
            Op::RemoveColumn(t, c, None) => Op::Irreversible(format!("remove_column {t}.{c} without a type")),
            Op::RenameColumn(t, a, b) => Op::RenameColumn(t.clone(), b.clone(), a.clone()),
            Op::ChangeColumn(t, c) => Op::Irreversible(format!("change_column {t}.{}", c.name)),
            Op::AddIndex(i) => Op::RemoveIndex(i.clone()),
            Op::RemoveIndex(i) => Op::AddIndex(i.clone()),
            Op::Execute(up, Some(down)) => Op::Execute(down.clone(), Some(up.clone())),
            Op::Execute(sql, None) => Op::Irreversible(format!("execute {sql:?} without a down statement")),
            Op::Irreversible(m) => Op::Irreversible(m.clone()),
        }
    }

    fn statements(&self, d: Dialect) -> Result<Vec<String>> {
        Ok(match self {
            Op::CreateTable(t) => t.statements(d),
            Op::DropTable(name, _) => vec![format!("DROP TABLE {}", d.quote(name))],
            Op::RenameTable(a, b) => vec![format!("ALTER TABLE {} RENAME TO {}", d.quote(a), d.quote(b))],
            Op::AddColumn(t, c) => {
                let mut v = vec![format!("ALTER TABLE {} ADD COLUMN {}", d.quote(t), c.sql(d, d == Dialect::Sqlite))];
                if d != Dialect::Sqlite
                    && let Some((table, action)) = &c.references
                {
                    v.push(format!(
                        "ALTER TABLE {} ADD CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {}({}){}",
                        d.quote(t),
                        d.quote(&format!("fk_{t}_{}", c.name)),
                        d.quote(&c.name),
                        d.quote(table),
                        d.quote("id"),
                        on_delete_sql(*action)
                    ));
                }
                if c.index {
                    v.push(IndexDef::new(t, &[&c.name], c.unique).sql(d));
                }
                v
            }
            Op::RemoveColumn(t, c, _) => vec![format!("ALTER TABLE {} DROP COLUMN {}", d.quote(t), d.quote(c))],
            Op::RenameColumn(t, a, b) => {
                vec![format!("ALTER TABLE {} RENAME COLUMN {} TO {}", d.quote(t), d.quote(a), d.quote(b))]
            }
            Op::ChangeColumn(t, c) => match d {
                Dialect::Sqlite => return Err(Error::Migration("change_column is not supported by SQLite".into())),
                Dialect::Postgres => {
                    let mut v = vec![format!("ALTER TABLE {} ALTER COLUMN {} TYPE {}", d.quote(t), d.quote(&c.name), c.ty.sql(d))];
                    v.push(format!(
                        "ALTER TABLE {} ALTER COLUMN {} {} NOT NULL",
                        d.quote(t),
                        d.quote(&c.name),
                        if c.null { "DROP" } else { "SET" }
                    ));
                    if let Some(def) = &c.default {
                        v.push(format!(
                            "ALTER TABLE {} ALTER COLUMN {} SET DEFAULT {}",
                            d.quote(t),
                            d.quote(&c.name),
                            def.to_sql_literal()
                        ));
                    }
                    v
                }
                Dialect::MySql => vec![format!("ALTER TABLE {} MODIFY COLUMN {}", d.quote(t), c.sql(d, false))],
            },
            Op::AddIndex(i) => vec![i.sql(d)],
            Op::RemoveIndex(i) => match d {
                Dialect::MySql => vec![format!("DROP INDEX {} ON {}", d.quote(&i.name), d.quote(&i.table))],
                _ => vec![format!("DROP INDEX {}", d.quote(&i.name))],
            },
            Op::Execute(sql, _) => vec![sql.clone()],
            Op::Irreversible(m) => return Err(Error::Migration(format!("irreversible migration: {m}"))),
        })
    }
}

/// Collects schema operations for a migration.
#[derive(Debug, Clone, Default)]
pub struct Schema {
    ops: Vec<Op>,
}

impl Schema {
    pub fn new() -> Self {
        Self::default()
    }

    /// `create_table :posts do |t| ... end` (adds an `id` primary key unless `t.without_id()`).
    pub fn create_table(&mut self, name: &str, f: impl FnOnce(&mut TableBuilder)) {
        let mut t = TableBuilder::new(name);
        f(&mut t);
        self.ops.push(Op::CreateTable(t));
    }

    /// `create_join_table :posts, :tags` -> `posts_tags (post_id, tag_id)`.
    pub fn create_join_table(&mut self, a: &str, b: &str) {
        let (x, y) = if a <= b { (a, b) } else { (b, a) };
        let name = format!("{x}_{y}");
        let (sx, sy) = (crate::support::singularize(x), crate::support::singularize(y));
        self.create_table(&name, |t| {
            t.without_id();
            t.bigint(&format!("{sx}_id")).not_null();
            t.bigint(&format!("{sy}_id")).not_null();
            let (cx, cy) = (format!("{sx}_id"), format!("{sy}_id"));
            t.index(&[&cx, &cy], true);
        });
    }

    pub fn drop_table(&mut self, name: &str) {
        self.ops.push(Op::DropTable(name.to_string(), None));
    }

    /// Reversible drop: provide the definition so `down` can recreate it.
    pub fn drop_table_with(&mut self, name: &str, f: impl FnOnce(&mut TableBuilder)) {
        let mut t = TableBuilder::new(name);
        f(&mut t);
        self.ops.push(Op::DropTable(name.to_string(), Some(t)));
    }

    pub fn rename_table(&mut self, from: &str, to: &str) {
        self.ops.push(Op::RenameTable(from.to_string(), to.to_string()));
    }

    /// `add_column :posts, :views, :integer, default: 0`
    pub fn add_column(&mut self, table: &str, name: &str, ty: ColumnType) -> &mut ColumnDef {
        self.ops.push(Op::AddColumn(table.to_string(), ColumnDef::new(name, ty)));
        match self.ops.last_mut() {
            Some(Op::AddColumn(_, c)) => c,
            _ => unreachable!(),
        }
    }

    /// `add_reference :posts, :user` – `user_id` column, index and foreign key.
    pub fn add_reference(&mut self, table: &str, name: &str) -> &mut ColumnDef {
        let target = crate::support::pluralize(name);
        let c = self.add_column(table, &format!("{name}_id"), ColumnType::BigInt);
        c.index = true;
        c.references = Some((target, None));
        c
    }

    /// `add_timestamps :posts` (nullable so existing rows stay valid).
    pub fn add_timestamps(&mut self, table: &str) {
        self.add_column(table, "created_at", ColumnType::DateTime);
        self.add_column(table, "updated_at", ColumnType::DateTime);
    }

    /// `remove_column :posts, :views` (irreversible inside `change`; use
    /// [`Schema::remove_column_with_type`] to make it reversible).
    pub fn remove_column(&mut self, table: &str, name: &str) {
        self.ops.push(Op::RemoveColumn(table.to_string(), name.to_string(), None));
    }

    pub fn remove_column_with_type(&mut self, table: &str, name: &str, ty: ColumnType) {
        self.ops.push(Op::RemoveColumn(table.to_string(), name.to_string(), Some(ColumnDef::new(name, ty))));
    }

    pub fn rename_column(&mut self, table: &str, from: &str, to: &str) {
        self.ops.push(Op::RenameColumn(table.to_string(), from.to_string(), to.to_string()));
    }

    /// `change_column` (PostgreSQL / MySQL only; irreversible).
    pub fn change_column(&mut self, table: &str, name: &str, ty: ColumnType) -> &mut ColumnDef {
        self.ops.push(Op::ChangeColumn(table.to_string(), ColumnDef::new(name, ty)));
        match self.ops.last_mut() {
            Some(Op::ChangeColumn(_, c)) => c,
            _ => unreachable!(),
        }
    }

    /// `add_index :posts, [:user_id, :created_at], unique: false`
    pub fn add_index(&mut self, table: &str, columns: &[&str], unique: bool) {
        self.ops.push(Op::AddIndex(IndexDef::new(table, columns, unique)));
    }

    pub fn remove_index(&mut self, table: &str, columns: &[&str]) {
        self.ops.push(Op::RemoveIndex(IndexDef::new(table, columns, false)));
    }

    /// Raw SQL (irreversible inside `change`).
    pub fn execute(&mut self, sql: &str) {
        self.ops.push(Op::Execute(sql.to_string(), None));
    }

    /// Raw SQL with its inverse (`reversible do |dir| ... end`).
    pub fn reversible(&mut self, up: &str, down: &str) {
        self.ops.push(Op::Execute(up.to_string(), Some(down.to_string())));
    }

    /// Run `f` and record the inverse of its operations, in reverse order (`revert`).
    pub fn revert(&mut self, f: impl FnOnce(&mut Schema)) {
        let mut inner = Schema::new();
        f(&mut inner);
        for op in inner.ops.iter().rev() {
            self.ops.push(op.invert());
        }
    }

    /// Render all operations as SQL statements for the dialect.
    pub fn to_sql(&self, d: Dialect) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for op in &self.ops {
            out.extend(op.statements(d)?);
        }
        Ok(out)
    }

    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }
}

/// A schema migration. Implement either `change` (reversible) or `up` + `down`.
///
/// ```
/// use noolara::record::{Migration, Schema};
/// pub struct CreatePosts;
/// impl Migration for CreatePosts {
///     fn version(&self) -> &'static str { "20260101000000" }
///     fn name(&self) -> &'static str { "CreatePosts" }
///     fn change(&self, s: &mut Schema) {
///         s.create_table("posts", |t| {
///             t.string("title").not_null();
///             t.text("body");
///             t.boolean("published").default(false);
///             t.timestamps();
///         });
///     }
/// }
/// ```
pub trait Migration: Send + Sync {
    /// Timestamp version, e.g. `"20261219120000"`.
    fn version(&self) -> &'static str;
    fn name(&self) -> &'static str;

    fn change(&self, _schema: &mut Schema) {}

    fn up(&self, schema: &mut Schema) {
        self.change(schema);
    }

    fn down(&self, schema: &mut Schema) {
        schema.revert(|s| self.change(s));
    }
}

/// Status of one migration.
#[derive(Debug, Clone, PartialEq)]
pub struct MigrationStatus {
    pub version: String,
    pub name: String,
    pub applied: bool,
}

/// Applies and reverts migrations, tracking versions in `schema_migrations`.
pub struct Migrator<'a> {
    db: &'a Db,
    migrations: Vec<&'a dyn Migration>,
}

impl<'a> Migrator<'a> {
    pub fn new(db: &'a Db, migrations: &'a [Box<dyn Migration>]) -> Self {
        let mut list: Vec<&dyn Migration> = migrations.iter().map(|m| m.as_ref()).collect();
        list.sort_by(|a, b| a.version().cmp(b.version()));
        Migrator { db, migrations: list }
    }

    /// Build a migrator from borrowed migrations (app + framework migrations).
    pub fn from_refs(db: &'a Db, mut migrations: Vec<&'a dyn Migration>) -> Self {
        migrations.sort_by(|a, b| a.version().cmp(b.version()));
        Migrator { db, migrations }
    }

    async fn ensure_table(&self) -> Result<()> {
        let d = self.db.dialect();
        self.db
            .execute(
                &format!(
                    "CREATE TABLE IF NOT EXISTS {} ({} VARCHAR(255) NOT NULL PRIMARY KEY)",
                    d.quote("schema_migrations"),
                    d.quote("version")
                ),
                &[],
            )
            .await?;
        Ok(())
    }

    /// Versions already applied.
    pub async fn applied_versions(&self) -> Result<BTreeSet<String>> {
        self.ensure_table().await?;
        let rows = self.db.fetch_all("SELECT version FROM schema_migrations", &[]).await?;
        Ok(rows.into_iter().filter_map(|r| r.get("version").and_then(|v| v.as_str().map(String::from))).collect())
    }

    /// Migrations not yet applied.
    pub async fn pending(&self) -> Result<Vec<&'a dyn Migration>> {
        let applied = self.applied_versions().await?;
        Ok(self.migrations.iter().copied().filter(|m| !applied.contains(m.version())).collect())
    }

    async fn run(&self, m: &dyn Migration, up: bool) -> Result<()> {
        let mut schema = Schema::new();
        if up {
            m.up(&mut schema)
        } else {
            m.down(&mut schema)
        }
        let d = self.db.dialect();
        let statements = schema.to_sql(d).map_err(|e| Error::Migration(format!("{} ({}): {e}", m.name(), m.version())))?;
        let version = m.version().to_string();
        let body = |db: Db| {
            let statements = statements.clone();
            let version = version.clone();
            async move {
                for s in &statements {
                    db.execute(s, &[]).await.map_err(|e| Error::Migration(format!("{s}\n  {e}")))?;
                }
                if up {
                    db.execute("INSERT INTO schema_migrations (version) VALUES (?)", &[Value::Text(version)]).await?;
                } else {
                    db.execute("DELETE FROM schema_migrations WHERE version = ?", &[Value::Text(version)]).await?;
                }
                Ok(())
            }
        };
        if d.supports_ddl_transactions() { self.db.transaction(body).await } else { body(self.db.clone()).await }
    }

    /// Apply all pending migrations; returns the names applied.
    pub async fn migrate(&self) -> Result<Vec<String>> {
        let mut done = Vec::new();
        for m in self.pending().await? {
            log::info!("== {} {}: migrating", m.version(), m.name());
            self.run(m, true).await?;
            done.push(format!("{} {}", m.version(), m.name()));
        }
        Ok(done)
    }

    /// Apply or revert migrations so the schema is at `version`.
    pub async fn migrate_to(&self, version: &str) -> Result<Vec<String>> {
        let applied = self.applied_versions().await?;
        let mut done = Vec::new();
        for m in self.migrations.iter().rev() {
            if m.version() > version && applied.contains(m.version()) {
                self.run(*m, false).await?;
                done.push(format!("reverted {} {}", m.version(), m.name()));
            }
        }
        for m in &self.migrations {
            if m.version() <= version && !applied.contains(m.version()) {
                self.run(*m, true).await?;
                done.push(format!("{} {}", m.version(), m.name()));
            }
        }
        Ok(done)
    }

    /// Revert the last `steps` applied migrations.
    pub async fn rollback(&self, steps: usize) -> Result<Vec<String>> {
        let applied = self.applied_versions().await?;
        let mut done = Vec::new();
        for m in self.migrations.iter().rev().filter(|m| applied.contains(m.version())).take(steps) {
            log::info!("== {} {}: reverting", m.version(), m.name());
            self.run(*m, false).await?;
            done.push(format!("{} {}", m.version(), m.name()));
        }
        Ok(done)
    }

    /// Up/down status of every known migration.
    pub async fn status(&self) -> Result<Vec<MigrationStatus>> {
        let applied = self.applied_versions().await?;
        Ok(self
            .migrations
            .iter()
            .map(|m| MigrationStatus { version: m.version().into(), name: m.name().into(), applied: applied.contains(m.version()) })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct CreatePosts;
    impl Migration for CreatePosts {
        fn version(&self) -> &'static str {
            "20260101000001"
        }
        fn name(&self) -> &'static str {
            "CreatePosts"
        }
        fn change(&self, s: &mut Schema) {
            s.create_table("users", |t| {
                t.string("email").not_null().unique();
            });
            s.create_table("posts", |t| {
                t.string("title").not_null();
                t.boolean("published").default(false);
                t.references("user").on_delete(OnDelete::Cascade);
                t.timestamps();
            });
        }
    }

    struct AddViews;
    impl Migration for AddViews {
        fn version(&self) -> &'static str {
            "20260101000002"
        }
        fn name(&self) -> &'static str {
            "AddViews"
        }
        fn change(&self, s: &mut Schema) {
            s.add_column("posts", "views", ColumnType::Integer).default(0).not_null();
            s.add_index("posts", &["title"], false);
        }
    }

    #[test]
    fn ddl() {
        let mut s = Schema::new();
        CreatePosts.change(&mut s);
        let sql = s.to_sql(Dialect::Postgres).unwrap();
        assert!(sql[2].contains("\"user_id\" BIGINT"), "{}", sql[2]);
        assert!(sql[2].contains("FOREIGN KEY (\"user_id\") REFERENCES \"users\"(\"id\") ON DELETE CASCADE"));
        assert!(sql.iter().any(|s| s == "CREATE INDEX \"index_posts_on_user_id\" ON \"posts\" (\"user_id\")"));
        let mut down = Schema::new();
        CreatePosts.down(&mut down);
        assert_eq!(down.to_sql(Dialect::Sqlite).unwrap(), vec!["DROP TABLE \"posts\"", "DROP TABLE \"users\""]);
        let mut s = Schema::new();
        s.execute("SELECT 1");
        let mut d = Schema::new();
        d.revert(|x| x.execute("SELECT 1"));
        assert!(d.to_sql(Dialect::Sqlite).is_err());
    }

    #[tokio::test]
    async fn migrate_and_rollback() {
        let db = Db::memory().await.unwrap();
        let migrations: Vec<Box<dyn Migration>> = vec![Box::new(AddViews), Box::new(CreatePosts)];
        let m = Migrator::new(&db, &migrations);
        assert_eq!(m.pending().await.unwrap().len(), 2);
        let done = m.migrate().await.unwrap();
        assert_eq!(done, vec!["20260101000001 CreatePosts", "20260101000002 AddViews"]);
        db.execute("INSERT INTO users (email) VALUES ('a@b.c')", &[]).await.unwrap();
        db.execute("INSERT INTO posts (title, user_id, created_at, updated_at) VALUES ('x', 1, 'n', 'n')", &[]).await.unwrap();
        assert_eq!(db.scalar::<i64>("SELECT views FROM posts", &[]).await.unwrap(), 0);
        assert!(m.migrate().await.unwrap().is_empty());
        assert_eq!(m.rollback(1).await.unwrap(), vec!["20260101000002 AddViews"]);
        assert!(m.status().await.unwrap()[0].applied);
        assert!(!m.status().await.unwrap()[1].applied);
        m.rollback(1).await.unwrap();
        assert!(!db.table_exists("posts").await.unwrap());
        m.migrate_to("20260101000001").await.unwrap();
        assert!(db.table_exists("posts").await.unwrap());
    }
}
