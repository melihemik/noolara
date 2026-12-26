//! Tables and constraints.

use super::column::{ColumnDef, ColumnType, OnDelete, Reference};
use super::index::IndexDef;
use crate::error::Result;
use crate::record::db::{Dialect, ForeignKeyInfo};
use crate::support::{pluralize, singularize};

/// PostgreSQL silently cuts names after 63 bytes and MySQL refuses more than 64.
const MAX_NAME: usize = 62;

/// A name that is too long is cut and made unique with a digest of the whole.
pub(super) fn limited(name: &str, short: &str) -> String {
    if name.len() <= MAX_NAME {
        return name.to_string();
    }
    let digest = &crate::security::sha256_hex(name.as_bytes())[..10];
    let mut end = short.len().min(MAX_NAME - digest.len() - 1);
    while !short.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}_{digest}", &short[..end])
}

/// A foreign key between two tables, with chainable options.
#[derive(Debug, Clone, PartialEq)]
pub struct ForeignKeyDef {
    pub table: String,
    pub column: String,
    pub references: Reference,
    pub name: Option<String>,
}

impl ForeignKeyDef {
    /// `posts` and `users`: from `posts.user_id` to `users.id`.
    pub fn new(table: &str, to_table: &str) -> Self {
        ForeignKeyDef {
            table: table.to_string(),
            column: format!("{}_id", singularize(to_table)),
            references: Reference::new(to_table, "id"),
            name: None,
        }
    }

    pub(super) fn existing(table: &str, key: &ForeignKeyInfo) -> Self {
        ForeignKeyDef {
            table: table.to_string(),
            column: key.column.clone(),
            references: Reference::new(&key.to_table, &key.to_column),
            name: Some(key.name.clone()),
        }
    }

    /// The column that refers to the other table, if it isn't called `user_id`.
    pub fn column(&mut self, column: &str) -> &mut Self {
        self.column = column.to_string();
        self
    }

    /// The column it refers to, if it isn't called `id`.
    pub fn primary_key(&mut self, column: &str) -> &mut Self {
        self.references.column = column.to_string();
        self
    }

    pub fn on_delete(&mut self, action: OnDelete) -> &mut Self {
        self.references.on_delete = Some(action);
        self
    }

    pub fn on_update(&mut self, action: OnDelete) -> &mut Self {
        self.references.on_update = Some(action);
        self
    }

    pub fn name(&mut self, name: &str) -> &mut Self {
        self.name = Some(name.to_string());
        self
    }

    pub(super) fn sql(&self, d: Dialect) -> String {
        let conventional = format!("fk_{}_{}", self.table, self.column);
        let name = self.name.clone().unwrap_or_else(|| limited(&conventional, &conventional));
        format!("CONSTRAINT {} FOREIGN KEY ({}) {}", d.quote_ident(&name), d.quote_ident(&self.column), self.references.sql(d))
    }
}

/// A condition that all rows of a table have to meet.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckDef {
    pub table: String,
    pub expression: String,
    pub name: String,
}

impl CheckDef {
    pub fn new(table: &str, expression: &str) -> Self {
        let digest = &crate::security::sha256_hex(format!("{table}_{expression}").as_bytes())[..10];
        CheckDef { table: table.to_string(), expression: expression.to_string(), name: format!("chk_{digest}") }
    }

    pub fn name(&mut self, name: &str) -> &mut Self {
        self.name = name.to_string();
        self
    }

    pub(super) fn sql(&self, d: Dialect) -> String {
        format!("CONSTRAINT {} CHECK ({})", d.quote_ident(&self.name), self.expression)
    }
}

/// Body of `create_table`.
#[derive(Debug, Clone, PartialEq)]
pub struct TableBuilder {
    pub name: String,
    pub columns: Vec<ColumnDef>,
    pub indexes: Vec<IndexDef>,
    pub checks: Vec<CheckDef>,
}

macro_rules! column_methods {
    ($($method:ident => $ty:expr),* $(,)?) => {$(
        pub fn $method(&mut self, name: &str) -> &mut ColumnDef {
            self.column(name, $ty)
        }
    )*};
}

impl TableBuilder {
    pub(super) fn empty(name: &str) -> Self {
        TableBuilder { name: name.to_string(), columns: Vec::new(), indexes: Vec::new(), checks: Vec::new() }
    }

    pub(super) fn new(name: &str) -> Self {
        let mut table = Self::empty(name);
        table.id(ColumnType::BigInt);
        table
    }

    /// Another type for the primary key `id` than a number: `id: :uuid`.
    pub fn id(&mut self, ty: ColumnType) -> &mut Self {
        self.primary_key("id", ty)
    }

    /// A primary key of another name: `t.primary_key("code", ColumnType::String(Some(2)))`.
    pub fn primary_key(&mut self, name: &str, ty: ColumnType) -> &mut Self {
        self.without_id();
        self.columns.insert(0, ColumnDef { primary_key: true, ..ColumnDef::new(name, ty) });
        self
    }

    /// No primary key, as for join tables (`id: false`).
    pub fn without_id(&mut self) -> &mut Self {
        self.columns.retain(|c| !c.primary_key);
        self
    }

    pub fn column(&mut self, name: &str, ty: ColumnType) -> &mut ColumnDef {
        self.columns.push(ColumnDef::new(name, ty));
        self.columns.last_mut().expect("just pushed")
    }

    column_methods! {
        string => ColumnType::String(None),
        text => ColumnType::Text,
        smallint => ColumnType::SmallInt,
        integer => ColumnType::Integer,
        bigint => ColumnType::BigInt,
        float => ColumnType::Float,
        decimal => ColumnType::Decimal(None),
        boolean => ColumnType::Boolean,
        datetime => ColumnType::DateTime,
        timestamp => ColumnType::DateTime,
        date => ColumnType::Date,
        time => ColumnType::Time,
        binary => ColumnType::Binary,
        json => ColumnType::Json,
        uuid => ColumnType::Uuid,
    }

    /// `t.references :user` – the column `user_id`, an index and a foreign key to `users`.
    ///
    /// ```
    /// # use noolara::record::{ColumnType, OnDelete, Schema};
    /// # let mut s = Schema::new();
    /// s.create_table("reviews", |t| {
    ///     t.references("user").not_null().on_delete(OnDelete::Cascade);
    ///     t.references("editor").foreign_key("users");
    ///     t.references("product").of_type(ColumnType::Uuid);
    ///     t.references("subject").polymorphic().not_null(); // subject_type and subject_id
    /// });
    /// ```
    pub fn references(&mut self, name: &str) -> &mut ColumnDef {
        let column = self.column(&format!("{name}_id"), ColumnType::BigInt);
        column.index().foreign_key(&pluralize(name))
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
    pub fn index(&mut self, columns: &[&str], unique: bool) -> &mut IndexDef {
        self.indexes.push(IndexDef::new(&self.name, columns, unique));
        self.indexes.last_mut().expect("just pushed")
    }

    /// `t.check_constraint "price > 0"`
    pub fn check_constraint(&mut self, expression: &str) -> &mut CheckDef {
        self.checks.push(CheckDef::new(&self.name, expression));
        self.checks.last_mut().expect("just pushed")
    }

    pub(super) fn statements(&self, d: Dialect) -> Result<Vec<String>> {
        let (mut definitions, mut constraints, mut indexes) = (Vec::new(), Vec::new(), Vec::new());
        for column in &self.columns {
            let parts = AddedColumn::new(&self.name, column);
            definitions.extend(parts.columns.iter().map(|column| match (&column.references, d) {
                (Some(reference), Dialect::Sqlite) => format!("{} {}", column.sql(d), reference.sql(d)),
                _ => column.sql(d),
            }));
            constraints.extend(parts.foreign_key.filter(|_| d != Dialect::Sqlite).map(|key| key.sql(d)));
            indexes.extend(parts.index);
        }
        definitions.extend(constraints);
        definitions.extend(self.checks.iter().map(|check| check.sql(d)));
        let mut statements = vec![format!("CREATE TABLE {} (\n  {}\n)", d.quote_ident(&self.name), definitions.join(",\n  "))];
        for index in indexes.iter().chain(&self.indexes) {
            statements.push(index.sql(d)?);
        }
        Ok(statements)
    }
}

/// Everything one [`ColumnDef`] brings to its table.
pub(super) struct AddedColumn {
    /// Two of them if it is polymorphic.
    pub columns: Vec<ColumnDef>,
    pub foreign_key: Option<ForeignKeyDef>,
    pub index: Option<IndexDef>,
}

impl AddedColumn {
    pub fn new(table: &str, column: &ColumnDef) -> Self {
        let type_column = column.type_column();
        let mut indexed: Vec<&str> = type_column.iter().map(|c| c.name.as_str()).collect();
        indexed.push(&column.name);
        AddedColumn {
            index: column.index.then(|| IndexDef::new(table, &indexed, column.unique)),
            foreign_key: column.references.as_ref().map(|references| ForeignKeyDef {
                table: table.to_string(),
                column: column.name.clone(),
                references: references.clone(),
                name: None,
            }),
            columns: type_column.into_iter().chain([column.clone()]).collect(),
        }
    }
}
