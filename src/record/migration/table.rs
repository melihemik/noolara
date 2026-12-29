//! Tables.

use super::column::{ColumnDef, ColumnType};
use super::constraint::{CheckDef, ExclusionDef, ForeignKeyDef, UniqueDef};
use super::index::IndexDef;
use crate::error::Result;
use crate::record::db::Dialect;
use crate::support::pluralize;

/// Body of `create_table`.
#[derive(Debug, Clone, PartialEq)]
pub struct TableBuilder {
    pub name: String,
    pub columns: Vec<ColumnDef>,
    /// The columns of a primary key that isn't part of one of them.
    pub primary_key: Vec<String>,
    pub indexes: Vec<IndexDef>,
    pub foreign_keys: Vec<ForeignKeyDef>,
    pub checks: Vec<CheckDef>,
    pub uniques: Vec<UniqueDef>,
    pub exclusions: Vec<ExclusionDef>,
    pub options: Option<String>,
    pub comment: Option<String>,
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
        TableBuilder {
            name: name.to_string(),
            columns: Vec::new(),
            primary_key: Vec::new(),
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            checks: Vec::new(),
            uniques: Vec::new(),
            exclusions: Vec::new(),
            options: None,
            comment: None,
        }
    }

    pub(super) fn new(name: &str) -> Self {
        let mut table = Self::empty(name);
        table.id(ColumnType::BigInt);
        table
    }

    /// Another type for the primary key `id` than a number: `id: :uuid`. Models make up UUIDs
    /// themselves; for what others insert, the database can do it too:
    /// `t.id(ColumnType::Uuid).default_sql("gen_random_uuid()")`.
    pub fn id(&mut self, ty: impl Into<ColumnType>) -> &mut ColumnDef {
        self.primary_key("id", ty)
    }

    /// A primary key of another name: `t.primary_key("code", ColumnType::String(Some(2)))`. The
    /// database numbers the rows if it's an `Integer` or a `BigInt`.
    pub fn primary_key(&mut self, name: &str, ty: impl Into<ColumnType>) -> &mut ColumnDef {
        self.without_id();
        self.columns.insert(0, ColumnDef { primary_key: true, ..ColumnDef::new(name, ty.into()) });
        &mut self.columns[0]
    }

    /// Make columns of the table its primary key, several (`primary_key: [:shop_id, :number]`) or
    /// one that the database shouldn't number.
    ///
    /// ```
    /// # let mut s = noolara::record::Schema::new();
    /// s.create_table("orders", |t| {
    ///     t.bigint("shop_id").not_null();
    ///     t.integer("number").not_null();
    ///     t.primary_key_on(&["shop_id", "number"]);
    /// });
    /// ```
    pub fn primary_key_on(&mut self, columns: &[&str]) -> &mut Self {
        self.without_id();
        self.primary_key = columns.iter().map(|column| column.to_string()).collect();
        self
    }

    /// No primary key, as for join tables (`id: false`).
    pub fn without_id(&mut self) -> &mut Self {
        self.columns.retain(|c| !c.primary_key);
        self.primary_key.clear();
        self
    }

    /// What follows the list of columns: `ENGINE=MEMORY` on MySQL, `STRICT` on SQLite.
    pub fn options(&mut self, sql: &str) -> &mut Self {
        self.options = Some(sql.to_string());
        self
    }

    /// Say what the table is for, to those who look into the database. SQLite has no place for
    /// that.
    pub fn comment(&mut self, text: &str) -> &mut Self {
        self.comment = Some(text.to_string());
        self
    }

    /// A column of any type, also one that only this database has: `t.column("address", "inet")`.
    pub fn column(&mut self, name: &str, ty: impl Into<ColumnType>) -> &mut ColumnDef {
        self.columns.push(ColumnDef::new(name, ty.into()));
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

    /// `t.enum :mood, enum_type: :mood` – one of the values that
    /// [`create_enum`](super::Schema::create_enum) has listed; text on SQLite and MySQL.
    pub fn enumeration(&mut self, name: &str, enumeration: &str) -> &mut ColumnDef {
        self.column(name, ColumnType::Enum(enumeration.to_string()))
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

    /// `t.foreign_key :users` – for the column `user_id`, if [`TableBuilder::references`] hasn't
    /// made it; otherwise say its name with [`column`](ForeignKeyDef::column).
    pub fn foreign_key(&mut self, to_table: &str) -> &mut ForeignKeyDef {
        self.foreign_keys.push(ForeignKeyDef::new(&self.name, to_table));
        self.foreign_keys.last_mut().expect("just pushed")
    }

    /// `t.check_constraint "price > 0"`
    pub fn check_constraint(&mut self, expression: &str) -> &mut CheckDef {
        self.checks.push(CheckDef::new(&self.name, expression));
        self.checks.last_mut().expect("just pushed")
    }

    /// `t.unique_constraint :position, deferrable: :deferred`
    pub fn unique_constraint(&mut self, columns: &[&str]) -> &mut UniqueDef {
        self.uniques.push(UniqueDef::new(&self.name, columns));
        self.uniques.last_mut().expect("just pushed")
    }

    /// `t.exclusion_constraint "room_id WITH =, during WITH &&"`, on PostgreSQL.
    pub fn exclusion_constraint(&mut self, expression: &str) -> &mut ExclusionDef {
        self.exclusions.push(ExclusionDef::new(&self.name, expression));
        self.exclusions.last_mut().expect("just pushed")
    }

    pub(super) fn statements(&self, d: Dialect) -> Result<Vec<String>> {
        let (mut definitions, mut constraints, mut indexes) = (Vec::new(), Vec::new(), Vec::new());
        for column in &self.columns {
            let parts = AddedColumn::new(&self.name, column);
            definitions.extend(parts.columns.iter().map(|column| match (&column.references, d) {
                (Some(reference), Dialect::Sqlite) => format!("{} {}", column.sql(d), reference.sql(d)),
                _ => column.sql(d),
            }));
            constraints.extend(parts.foreign_key.filter(|_| d != Dialect::Sqlite).map(|key| key.sql(d)).transpose()?);
            indexes.extend(parts.index);
        }
        if !self.primary_key.is_empty() {
            let columns: Vec<String> = self.primary_key.iter().map(|column| d.quote_ident(column)).collect();
            definitions.push(format!("PRIMARY KEY ({})", columns.join(", ")));
        }
        definitions.extend(constraints);
        for key in &self.foreign_keys {
            definitions.push(key.sql(d)?);
        }
        definitions.extend(self.checks.iter().map(|check| check.sql(d)));
        for unique in &self.uniques {
            match d {
                Dialect::Postgres => definitions.push(unique.sql()),
                _ => indexes.push(unique.index()?),
            }
        }
        for exclusion in &self.exclusions {
            definitions.push(exclusion.sql(d)?);
        }
        let mut statement = format!("CREATE TABLE {} (\n  {}\n)", d.quote_ident(&self.name), definitions.join(",\n  "));
        if let Some(options) = &self.options {
            statement.push_str(&format!(" {options}"));
        }
        let mut comments: Vec<String> = self.columns.iter().filter_map(|column| column.comment_sql(&self.name, d)).collect();
        match (&self.comment, d) {
            (Some(comment), Dialect::MySql) => statement.push_str(&format!(" COMMENT={}", d.literal(&comment.as_str().into()))),
            (Some(comment), Dialect::Postgres) => comments.push(comment_on_table(&self.name, Some(comment))),
            _ => {}
        }
        let mut statements = vec![statement];
        for index in indexes.iter().chain(&self.indexes) {
            statements.push(index.sql(d)?);
        }
        statements.extend(comments);
        Ok(statements)
    }
}

/// PostgreSQL's statement about a table; `None` removes the comment.
pub(super) fn comment_on_table(table: &str, comment: Option<&str>) -> String {
    let d = Dialect::Postgres;
    format!("COMMENT ON TABLE {} IS {}", d.quote_ident(table), comment.map_or("NULL".into(), |comment| d.literal(&comment.into())))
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
                column: column.name.clone(),
                references: references.clone(),
                ..ForeignKeyDef::new(table, &references.table)
            }),
            columns: type_column.into_iter().chain([column.clone()]).collect(),
        }
    }
}
