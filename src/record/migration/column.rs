//! Columns and their types.

use super::constraint::{Deferrable, OnDelete, Reference};
use super::literal::fitted;
use crate::error::Result;
use crate::record::db::Dialect;
use crate::record::db::lexer::tokens;
use crate::record::value::{FromValue, ToValue, Value};
use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use rust_decimal::Decimal;
use uuid::Uuid;

/// The types of columns (`t.string`, `t.integer`, ...).
#[derive(Debug, Clone, PartialEq)]
pub enum ColumnType {
    /// Text of a limited length, 255 characters by default.
    String(Option<u32>),
    Text,
    SmallInt,
    Integer,
    BigInt,
    Float,
    /// Exact numbers, optionally with `(precision, scale)`. SQLite has no exact type and keeps
    /// about 15 significant digits.
    Decimal(Option<(u32, u32)>),
    Boolean,
    /// `TIMESTAMPTZ`, `DATETIME(6)`; sortable ISO-8601 text on SQLite.
    DateTime,
    Date,
    Time,
    Binary,
    /// `JSONB`, `JSON`; text on SQLite.
    Json,
    /// `UUID`; text on SQLite and MySQL.
    Uuid,
    /// One of the values that [`create_enum`](super::Schema::create_enum) has listed under this
    /// name; text on SQLite and MySQL.
    Enum(String),
    /// Several values of a type: `TEXT[]`. That's JSON on SQLite and MySQL.
    Array(Box<ColumnType>),
    /// Any other type of the database, by its own name. Texts stand for these:
    /// `t.column("address", "inet")`.
    Custom(String),
}

impl From<&str> for ColumnType {
    fn from(name: &str) -> Self {
        ColumnType::Custom(name.to_string())
    }
}

impl ColumnType {
    /// Parse generator-style type names (`string`, `text`, `references`, `decimal{10,2}`, ...).
    pub fn parse(name: &str) -> Option<ColumnType> {
        let (name, options) = match name.split_once('{') {
            Some((n, rest)) => (n, rest.trim_end_matches('}')),
            None => (name, ""),
        };
        let numbers: Vec<u32> = options.split([',', '.', '-']).filter_map(|n| n.trim().parse().ok()).collect();
        Some(match name {
            "string" => ColumnType::String(numbers.first().copied()),
            "text" | "rich_text" => ColumnType::Text,
            "smallint" => ColumnType::SmallInt,
            "integer" | "int" => ColumnType::Integer,
            "bigint" | "references" | "belongs_to" => ColumnType::BigInt,
            "float" | "double" => ColumnType::Float,
            "decimal" | "numeric" => ColumnType::Decimal(match numbers[..] {
                [precision, scale, ..] => Some((precision, scale)),
                [precision] => Some((precision, 0)),
                [] => None,
            }),
            "boolean" | "bool" => ColumnType::Boolean,
            "datetime" | "timestamp" => ColumnType::DateTime,
            "date" => ColumnType::Date,
            "time" => ColumnType::Time,
            "binary" | "blob" => ColumnType::Binary,
            "json" | "jsonb" => ColumnType::Json,
            "uuid" => ColumnType::Uuid,
            _ => return None,
        })
    }

    /// The type's name in the database.
    pub fn sql(&self, d: Dialect) -> String {
        use Dialect::{MySql, Postgres, Sqlite};
        let name = match (self, d) {
            (ColumnType::Enum(name), Postgres) => return d.quote(name),
            (ColumnType::Array(item), Postgres) => return format!("{}[]", item.sql(d)),
            (ColumnType::Enum(_), _) => return ColumnType::String(None).sql(d),
            (ColumnType::String(limit), _) => return format!("VARCHAR({})", limit.unwrap_or(255)),
            (ColumnType::Text, MySql) => "LONGTEXT",
            (ColumnType::Text, _) => "TEXT",
            (ColumnType::SmallInt, _) => "SMALLINT",
            (ColumnType::Integer, _) => "INTEGER",
            (ColumnType::BigInt, _) => "BIGINT",
            (ColumnType::Float, Sqlite) => "REAL",
            (ColumnType::Float, Postgres) => "DOUBLE PRECISION",
            (ColumnType::Float, MySql) => "DOUBLE",
            (ColumnType::Decimal(Some((p, s))), _) => return format!("DECIMAL({p}, {s})"),
            // MySQL's own default is DECIMAL(10, 0), which silently drops the fraction.
            (ColumnType::Decimal(None), MySql) => "DECIMAL(30, 10)",
            (ColumnType::Decimal(None), _) => "DECIMAL",
            (ColumnType::Boolean, _) => "BOOLEAN",
            (ColumnType::DateTime, Postgres) => "TIMESTAMPTZ",
            (ColumnType::DateTime, MySql) => "DATETIME(6)",
            (ColumnType::DateTime, Sqlite) => "DATETIME",
            (ColumnType::Date, _) => "DATE",
            (ColumnType::Time, MySql) => "TIME(6)",
            (ColumnType::Time, _) => "TIME",
            (ColumnType::Binary, Postgres) => "BYTEA",
            (ColumnType::Binary, MySql) => "LONGBLOB",
            (ColumnType::Binary, Sqlite) => "BLOB",
            (ColumnType::Json, Postgres) => "JSONB",
            (ColumnType::Json | ColumnType::Array(_), _) => "JSON",
            (ColumnType::Uuid, Postgres) => "UUID",
            (ColumnType::Uuid, _) => "CHAR(36)",
            (ColumnType::Custom(name), _) => name,
        };
        name.to_string()
    }

    /// The type that a database calls by this name, as [`Db::columns`](crate::record::Db::columns)
    /// tells it.
    pub(crate) fn from_database(name: &str, d: Dialect) -> ColumnType {
        if let Some(item) = name.strip_suffix("[]").filter(|_| d == Dialect::Postgres) {
            return ColumnType::Array(Box::new(Self::from_database(item, d)));
        }
        let lower = name.to_ascii_lowercase();
        let (options, base) = match (lower.find('('), lower.find(')')) {
            (Some(open), Some(close)) if open < close => (&lower[open + 1..close], [&lower[..open], &lower[close + 1..]].concat()),
            _ => ("", lower.clone()),
        };
        let numbers: Vec<u32> = options.split(',').filter_map(|n| n.trim().parse().ok()).collect();
        match base.trim().trim_end_matches(" unsigned") {
            "varchar" | "character varying" => ColumnType::String(numbers.first().copied().filter(|limit| *limit != 255)),
            "text" | "tinytext" | "mediumtext" | "longtext" => ColumnType::Text,
            "tinyint" if options == "1" => ColumnType::Boolean,
            "smallint" | "tinyint" => ColumnType::SmallInt,
            "integer" | "int" | "mediumint" => ColumnType::Integer,
            "bigint" => ColumnType::BigInt,
            "real" | "float" | "double" | "double precision" => ColumnType::Float,
            "decimal" | "numeric" => ColumnType::Decimal(match numbers[..] {
                // What stands for no limits there.
                [30, 10] if d == Dialect::MySql => None,
                [precision, scale] => Some((precision, scale)),
                _ => None,
            }),
            "boolean" | "bool" => ColumnType::Boolean,
            "datetime" | "timestamp" | "timestamp with time zone" | "timestamp without time zone" => ColumnType::DateTime,
            "date" => ColumnType::Date,
            "time" | "time without time zone" => ColumnType::Time,
            "blob" | "tinyblob" | "mediumblob" | "longblob" | "bytea" | "binary" | "varbinary" => ColumnType::Binary,
            "json" | "jsonb" => ColumnType::Json,
            "uuid" => ColumnType::Uuid,
            "char" if options == "36" => ColumnType::Uuid,
            _ => ColumnType::Custom(name.to_string()),
        }
    }

    /// Give a value the type of the column.
    pub(crate) fn cast(&self, value: Value) -> Result<Value> {
        fn typed<T: FromValue + ToValue>(value: Value) -> Result<Value> {
            Option::<T>::from_value(value).map(|value| value.to_value())
        }
        match self {
            ColumnType::String(_) | ColumnType::Text | ColumnType::Enum(_) => typed::<String>(value),
            ColumnType::SmallInt | ColumnType::Integer | ColumnType::BigInt => typed::<i64>(value),
            ColumnType::Float => typed::<f64>(value),
            ColumnType::Decimal(_) => typed::<Decimal>(value),
            ColumnType::Boolean => typed::<bool>(value),
            ColumnType::DateTime => typed::<DateTime<Utc>>(value),
            ColumnType::Date => typed::<NaiveDate>(value),
            ColumnType::Time => typed::<NaiveTime>(value),
            ColumnType::Binary => typed::<Vec<u8>>(value),
            ColumnType::Json => typed::<serde_json::Value>(value),
            ColumnType::Uuid => typed::<Uuid>(value),
            // A text can say an array, too: `{a,b}`.
            ColumnType::Array(_) | ColumnType::Custom(_) => Ok(value),
        }
    }

    /// The database's own words for the type, as [`Db::columns`](crate::record::Db::columns)
    /// tells them.
    pub(super) fn shown_by(&self, d: Dialect) -> String {
        let name = match (self, d) {
            (_, Dialect::Sqlite) | (ColumnType::Custom(_), _) => return self.sql(d),
            (ColumnType::Array(item), Dialect::Postgres) => return format!("{}[]", item.shown_by(d)),
            (ColumnType::String(limit), Dialect::Postgres) => return format!("character varying({})", limit.unwrap_or(255)),
            (ColumnType::Decimal(Some((precision, scale))), Dialect::Postgres) => return format!("numeric({precision},{scale})"),
            (ColumnType::Decimal(None), Dialect::Postgres) => "numeric",
            (ColumnType::DateTime, Dialect::Postgres) => "timestamp with time zone",
            (ColumnType::Time, Dialect::Postgres) => "time without time zone",
            (ColumnType::Integer, Dialect::MySql) => "int",
            (ColumnType::Boolean, Dialect::MySql) => "tinyint(1)",
            _ => return self.sql(d).to_lowercase().replace(", ", ","),
        };
        name.to_string()
    }

    /// The type as a primary key that the database numbers itself, if it does that.
    fn numbered_sql(&self, d: Dialect) -> Option<&'static str> {
        Some(match (self, d) {
            (ColumnType::Integer | ColumnType::BigInt, Dialect::Sqlite) => "INTEGER PRIMARY KEY AUTOINCREMENT",
            (ColumnType::BigInt, Dialect::Postgres) => "BIGSERIAL PRIMARY KEY",
            (ColumnType::Integer, Dialect::Postgres) => "SERIAL PRIMARY KEY",
            (ColumnType::BigInt, Dialect::MySql) => "BIGINT AUTO_INCREMENT PRIMARY KEY",
            (ColumnType::Integer, Dialect::MySql) => "INTEGER AUTO_INCREMENT PRIMARY KEY",
            _ => return None,
        })
    }

    /// MySQL accepts only expressions as defaults for these.
    fn is_large(&self) -> bool {
        matches!(self, ColumnType::Text | ColumnType::Binary | ColumnType::Json | ColumnType::Array(_))
    }

    /// The type of one value.
    fn of_item(&mut self) -> &mut ColumnType {
        match self {
            ColumnType::Array(item) => item.of_item(),
            ty => ty,
        }
    }
}

/// A column definition with chainable options.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnDef {
    pub name: String,
    pub ty: ColumnType,
    /// Whether NULL is allowed. It is, unless you say otherwise.
    pub null: Option<bool>,
    pub default: Option<ColumnDefault>,
    pub unique: bool,
    pub index: bool,
    pub references: Option<Reference>,
    pub primary_key: bool,
    /// `references` to records of several models: there is a column for the type as well.
    pub polymorphic: bool,
    /// The expression that computes the column.
    pub generated: Option<String>,
    /// Whether that happens when the column is read, instead of keeping the value.
    pub is_virtual: bool,
    pub collation: Option<String>,
    pub comment: Option<String>,
    /// The expression that makes a new value from the one before, when the type changes.
    pub using: Option<String>,
}

/// The value of a column that isn't given one.
#[derive(Debug, Clone, PartialEq)]
pub enum ColumnDefault {
    Value(Value),
    /// An SQL expression.
    Sql(String),
}

impl<T: ToValue> From<T> for ColumnDefault {
    fn from(value: T) -> Self {
        ColumnDefault::Value(value.to_value())
    }
}

impl ColumnDefault {
    pub(super) fn sql(&self, d: Dialect, ty: Option<&ColumnType>) -> String {
        match self {
            ColumnDefault::Value(value) if d == Dialect::MySql && !value.is_null() && ty.is_some_and(ColumnType::is_large) => {
                format!("({})", d.literal(value))
            }
            ColumnDefault::Value(value) => d.literal(&fitted(value, ty, d)),
            ColumnDefault::Sql(sql) if d == Dialect::MySql && is_time_of_change(sql, ty) => sql.clone(),
            ColumnDefault::Sql(sql) => format!("({sql})"),
        }
    }

    /// NULL stands for no default, where there may have been one before.
    pub(super) fn is_none(&self) -> bool {
        matches!(self, ColumnDefault::Value(Value::Null))
    }
}

/// `CURRENT_TIMESTAMP(6) ON UPDATE CURRENT_TIMESTAMP(6)`: MySQL has a rule of its own for this,
/// which is not an expression.
fn is_time_of_change(sql: &str, ty: Option<&ColumnType>) -> bool {
    let words = tokens(sql, Dialect::MySql);
    let words: Vec<String> = words.iter().map(|word| word.to_ascii_uppercase()).collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let ty = ty.map(|ty| ty.sql(Dialect::MySql)).unwrap_or_default();
    let same_precision = |digits: &str| ty.find('(').map_or("", |start| &ty[start..]) == digits;
    match words[..] {
        ["CURRENT_TIMESTAMP"] => same_precision(""),
        ["CURRENT_TIMESTAMP", digits] => same_precision(digits),
        _ => words.windows(2).any(|pair| pair == ["ON", "UPDATE"]),
    }
}

/// PostgreSQL's statement about a column; `None` removes the comment.
pub(super) fn comment_on_column(table: &str, column: &str, comment: Option<&str>) -> String {
    let d = Dialect::Postgres;
    let text = comment.map_or("NULL".into(), |comment| d.literal(&comment.into()));
    format!("COMMENT ON COLUMN {}.{} IS {text}", d.quote_ident(table), d.quote_ident(column))
}

impl ColumnDef {
    pub fn new(name: &str, ty: ColumnType) -> Self {
        ColumnDef {
            name: name.to_string(),
            ty,
            null: None,
            default: None,
            unique: false,
            index: false,
            references: None,
            primary_key: false,
            polymorphic: false,
            generated: None,
            is_virtual: false,
            collation: None,
            comment: None,
            using: None,
        }
    }

    /// `null: false` / `null: true`
    pub fn null(&mut self, allowed: bool) -> &mut Self {
        self.null = Some(allowed);
        self
    }

    /// Shortcut for `null(false)`.
    pub fn not_null(&mut self) -> &mut Self {
        self.null(false)
    }

    /// `default: value`
    pub fn default(&mut self, value: impl ToValue) -> &mut Self {
        self.default = Some(ColumnDefault::Value(value.to_value()));
        self
    }

    /// A default that the database computes: `default_sql("CURRENT_TIMESTAMP")`. On MySQL it can
    /// also do that whenever the row changes:
    /// `default_sql("CURRENT_TIMESTAMP(6) ON UPDATE CURRENT_TIMESTAMP(6)")`.
    pub fn default_sql(&mut self, expression: &str) -> &mut Self {
        self.default = Some(ColumnDefault::Sql(expression.to_string()));
        self
    }

    /// A column that always has the value of an expression over other columns of the row:
    /// `t.string("full_name").generated_as("first_name || ' ' || last_name")`. In the model, make
    /// it an `Option` with `#[model(readonly)]`.
    pub fn generated_as(&mut self, expression: &str) -> &mut Self {
        self.generated = Some(expression.to_string());
        self
    }

    /// Like [`ColumnDef::generated_as`], but the value isn't kept in the table: it's computed
    /// whenever it is read (`t.virtual`). PostgreSQL can do that since version 18.
    pub fn virtual_as(&mut self, expression: &str) -> &mut Self {
        self.is_virtual = true;
        self.generated_as(expression)
    }

    /// How texts are compared and sorted: `NOCASE` on SQLite, `utf8mb4_bin` on MySQL, `C` or
    /// `tr-TR-x-icu` on PostgreSQL.
    pub fn collation(&mut self, name: &str) -> &mut Self {
        self.collation = Some(name.to_string());
        self
    }

    /// Say what the column is for, to those who look into the database. SQLite has no place for
    /// that.
    pub fn comment(&mut self, text: &str) -> &mut Self {
        self.comment = Some(text.to_string());
        self
    }

    /// Another type than the usual one, for `t.references("product").of_type(ColumnType::Uuid)`.
    pub fn of_type(&mut self, ty: impl Into<ColumnType>) -> &mut Self {
        self.ty = ty.into();
        self
    }

    /// Several of these values in one column (`array: true`), which is a `Vec` in the model:
    /// `t.string("tags").array().not_null().default(json!([]))`. That's an array on PostgreSQL, and
    /// JSON on SQLite and MySQL.
    pub fn array(&mut self) -> &mut Self {
        if !matches!(self.ty, ColumnType::Array(_)) {
            let item = std::mem::replace(&mut self.ty, ColumnType::Json);
            self.ty = ColumnType::Array(Box::new(item));
        }
        self
    }

    /// `limit: n` for string columns.
    pub fn limit(&mut self, n: u32) -> &mut Self {
        if let ty @ ColumnType::String(_) = self.ty.of_item() {
            *ty = ColumnType::String(Some(n));
        }
        self
    }

    /// `precision: 10, scale: 2` for decimal columns.
    pub fn precision(&mut self, precision: u32, scale: u32) -> &mut Self {
        if let ty @ ColumnType::Decimal(_) = self.ty.of_item() {
            *ty = ColumnType::Decimal(Some((precision, scale)));
        }
        self
    }

    /// How [`change_column`](super::Schema::change_column) makes the new value from the one before,
    /// if PostgreSQL doesn't know it: `.using("string_to_array(tags, ', ')")`. The others convert
    /// values in their own way.
    pub fn using(&mut self, expression: &str) -> &mut Self {
        self.using = Some(expression.to_string());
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

    /// Refer to the `id` of a table: `foreign_key: { to_table: table }`.
    pub fn foreign_key(&mut self, table: &str) -> &mut Self {
        self.foreign_key_to(table, "id")
    }

    /// Refer to another column: `foreign_key: { to_table: table, primary_key: column }`.
    pub fn foreign_key_to(&mut self, table: &str, column: &str) -> &mut Self {
        self.references = Some(Reference::new(table, column));
        self
    }

    /// `foreign_key: false` for `references`: the database doesn't check that the row exists.
    pub fn without_foreign_key(&mut self) -> &mut Self {
        self.references = None;
        self
    }

    /// `foreign_key: { on_delete: :cascade }`
    pub fn on_delete(&mut self, action: OnDelete) -> &mut Self {
        if let Some(reference) = &mut self.references {
            reference.on_delete = Some(action);
        }
        self
    }

    /// `foreign_key: { on_update: :cascade }`
    pub fn on_update(&mut self, action: OnDelete) -> &mut Self {
        if let Some(reference) = &mut self.references {
            reference.on_update = Some(action);
        }
        self
    }

    /// `foreign_key: { deferrable: :deferred }`
    pub fn deferrable(&mut self, when: Deferrable) -> &mut Self {
        if let Some(reference) = &mut self.references {
            reference.deferrable = Some(when);
        }
        self
    }

    /// `t.references :imageable, polymorphic: true` – the columns `imageable_type` and
    /// `imageable_id` with an index on both.
    pub fn polymorphic(&mut self) -> &mut Self {
        self.polymorphic = true;
        self.references = None;
        self
    }

    /// The column `imageable_type` that goes with a polymorphic `imageable_id`.
    pub(super) fn type_column(&self) -> Option<ColumnDef> {
        let name = self.name.strip_suffix("_id").unwrap_or(&self.name);
        self.polymorphic.then(|| ColumnDef { null: self.null, ..ColumnDef::new(&format!("{name}_type"), ColumnType::String(None)) })
    }

    /// The definition for `CREATE TABLE`, without the foreign key.
    pub(super) fn sql(&self, d: Dialect) -> String {
        let name = d.quote_ident(&self.name);
        let numbered = self.ty.numbered_sql(d).filter(|_| self.primary_key);
        let mut sql = format!("{name} {}", numbered.map_or_else(|| self.ty.sql(d), String::from));
        if let Some(collation) = &self.collation {
            sql.push_str(&format!(" COLLATE {}", d.quote_ident(collation)));
        }
        if let Some(expression) = &self.generated {
            let kept = if self.is_virtual { "VIRTUAL" } else { "STORED" };
            sql.push_str(&format!(" GENERATED ALWAYS AS ({expression}) {kept}"));
        }
        if numbered.is_none() {
            if self.null == Some(false) || self.primary_key {
                sql.push_str(" NOT NULL");
            }
            if let Some(default) = &self.default {
                sql.push_str(&format!(" DEFAULT {}", default.sql(d, Some(&self.ty))));
            }
            if self.primary_key {
                sql.push_str(" PRIMARY KEY");
            }
        }
        if let Some(comment) = self.comment.as_ref().filter(|_| d == Dialect::MySql) {
            sql.push_str(&format!(" COMMENT {}", d.literal(&comment.as_str().into())));
        }
        sql
    }

    /// The statement that says what the column is for, where that isn't part of the definition.
    pub(super) fn comment_sql(&self, table: &str, d: Dialect) -> Option<String> {
        let comment = self.comment.as_deref().filter(|_| d == Dialect::Postgres)?;
        Some(comment_on_column(table, &self.name, Some(comment)))
    }
}
