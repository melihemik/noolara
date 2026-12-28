//! Tables and constraints.

use super::column::{ColumnDef, ColumnType, OnDelete, Reference};
use super::index::IndexDef;
use crate::error::Result;
use crate::record::columns;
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
    /// `user_id`, or a list such as `store_id, product_sku`.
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

    /// The column that refers to the other table, if it isn't called `user_id`. Several can do it
    /// together: `.column("store_id, product_sku").primary_key("store_id, sku")`.
    pub fn column(&mut self, column: &str) -> &mut Self {
        self.column = columns::tidy(column);
        self
    }

    /// The column it refers to, if it isn't called `id`, or those of a key of several.
    pub fn primary_key(&mut self, column: &str) -> &mut Self {
        self.references.column = columns::tidy(column);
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

    /// The one it gets if nobody has said another.
    pub(super) fn usual_name(&self) -> String {
        let name = format!("fk_{}_{}", self.table, columns::split(&self.column).join("_"));
        limited(&name, &name)
    }

    pub(super) fn sql(&self, d: Dialect) -> String {
        let name = self.name.clone().unwrap_or_else(|| self.usual_name());
        let columns = columns::map(&self.column, |column| d.quote_ident(column));
        format!("CONSTRAINT {} FOREIGN KEY ({columns}) {}", d.quote_ident(&name), self.references.sql(d))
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
    /// The columns of a primary key that isn't part of one of them.
    pub primary_key: Vec<String>,
    pub indexes: Vec<IndexDef>,
    pub foreign_keys: Vec<ForeignKeyDef>,
    pub checks: Vec<CheckDef>,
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
    pub fn id(&mut self, ty: ColumnType) -> &mut ColumnDef {
        self.primary_key("id", ty)
    }

    /// A primary key of another name: `t.primary_key("code", ColumnType::String(Some(2)))`. The
    /// database numbers the rows if it's an `Integer` or a `BigInt`.
    pub fn primary_key(&mut self, name: &str, ty: ColumnType) -> &mut ColumnDef {
        self.without_id();
        self.columns.insert(0, ColumnDef { primary_key: true, ..ColumnDef::new(name, ty) });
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
        if !self.primary_key.is_empty() {
            let columns: Vec<String> = self.primary_key.iter().map(|column| d.quote_ident(column)).collect();
            definitions.push(format!("PRIMARY KEY ({})", columns.join(", ")));
        }
        definitions.extend(constraints);
        definitions.extend(self.foreign_keys.iter().map(|key| key.sql(d)));
        definitions.extend(self.checks.iter().map(|check| check.sql(d)));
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
                table: table.to_string(),
                column: column.name.clone(),
                references: references.clone(),
                name: None,
            }),
            columns: type_column.into_iter().chain([column.clone()]).collect(),
        }
    }
}
