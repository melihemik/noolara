//! Constraints: what the database makes sure of about the rows of a table.

use super::index::IndexDef;
use crate::error::{Error, Result};
use crate::record::columns;
use crate::record::db::{Dialect, ForeignKeyInfo};
use crate::support::singularize;

/// PostgreSQL silently cuts names after 63 bytes and MySQL refuses more than 64.
const MAX_NAME: usize = 62;

/// A name that is too long is cut and made unique with a digest of the whole.
pub(super) fn limited(name: &str, short: &str) -> String {
    if name.len() <= MAX_NAME {
        return name.to_string();
    }
    let mut end = short.len().min(MAX_NAME - DIGEST - 1);
    while !short.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}_{}", &short[..end], digest(name))
}

const DIGEST: usize = 10;

fn digest(text: &str) -> String {
    let mut digest = crate::security::sha256_hex(text.as_bytes());
    digest.truncate(DIGEST);
    digest
}

/// What happens to a row when the one it refers to is deleted (or gets another key).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OnDelete {
    /// It is deleted (or changed) as well.
    Cascade,
    /// Its foreign key becomes NULL.
    Nullify,
    /// The database refuses.
    Restrict,
}

impl OnDelete {
    fn sql(self) -> &'static str {
        match self {
            OnDelete::Cascade => "CASCADE",
            OnDelete::Nullify => "SET NULL",
            OnDelete::Restrict => "RESTRICT",
        }
    }
}

/// When a constraint that can wait is checked. MySQL has none of them.
///
/// ```
/// # use noolara::record::{Deferrable, Schema};
/// # let mut s = Schema::new();
/// // Now the captain of a team can be one of its players, whoever is written first.
/// s.add_foreign_key("teams", "players").column("captain_id").deferrable(Deferrable::Deferred);
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Deferrable {
    /// After each statement as usual, unless the transaction begins with
    /// `SET CONSTRAINTS ALL DEFERRED`, or `PRAGMA defer_foreign_keys = ON` on SQLite.
    Immediate,
    /// When the transaction ends.
    Deferred,
}

impl Deferrable {
    fn sql(deferrable: Option<Self>) -> &'static str {
        match deferrable {
            Some(Deferrable::Immediate) => " DEFERRABLE INITIALLY IMMEDIATE",
            Some(Deferrable::Deferred) => " DEFERRABLE INITIALLY DEFERRED",
            None => "",
        }
    }
}

/// The other end of a foreign key.
#[derive(Debug, Clone, PartialEq)]
pub struct Reference {
    pub table: String,
    /// `id`, or a list such as `store_id, sku`.
    pub column: String,
    pub on_delete: Option<OnDelete>,
    pub on_update: Option<OnDelete>,
    pub deferrable: Option<Deferrable>,
}

impl Reference {
    pub fn new(table: &str, column: &str) -> Self {
        Reference { table: table.to_string(), column: columns::tidy(column), on_delete: None, on_update: None, deferrable: None }
    }

    pub(super) fn sql(&self, d: Dialect) -> String {
        let columns = columns::map(&self.column, |column| d.quote_ident(column));
        let mut sql = format!("REFERENCES {}({columns})", d.quote_ident(&self.table));
        for (event, action) in [("DELETE", self.on_delete), ("UPDATE", self.on_update)] {
            if let Some(action) = action {
                sql.push_str(&format!(" ON {event} {}", action.sql()));
            }
        }
        sql + Deferrable::sql(self.deferrable)
    }
}

/// A foreign key between two tables, with chainable options.
#[derive(Debug, Clone, PartialEq)]
pub struct ForeignKeyDef {
    pub table: String,
    /// `user_id`, or a list such as `store_id, product_sku`.
    pub column: String,
    pub references: Reference,
    pub name: Option<String>,
    /// Whether the rows that are there already are checked.
    pub validate: bool,
}

impl ForeignKeyDef {
    /// `posts` and `users`: from `posts.user_id` to `users.id`.
    pub fn new(table: &str, to_table: &str) -> Self {
        ForeignKeyDef {
            table: table.to_string(),
            column: format!("{}_id", singularize(to_table)),
            references: Reference::new(to_table, "id"),
            name: None,
            validate: true,
        }
    }

    pub(super) fn existing(table: &str, key: &ForeignKeyInfo) -> Self {
        ForeignKeyDef {
            column: key.column.clone(),
            references: Reference::new(&key.to_table, &key.to_column),
            name: Some(key.name.clone()),
            ..Self::new(table, &key.to_table)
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

    /// Check later than after each statement, so that rows that refer to each other can be written
    /// in any order.
    pub fn deferrable(&mut self, when: Deferrable) -> &mut Self {
        self.references.deferrable = Some(when);
        self
    }

    /// With `false`, PostgreSQL doesn't look at the rows that are there already, which takes a while
    /// in a large table and blocks it. [`Schema::validate_foreign_key`] does that later, without
    /// getting in the way.
    ///
    /// [`Schema::validate_foreign_key`]: super::Schema::validate_foreign_key
    pub fn validate(&mut self, validate: bool) -> &mut Self {
        self.validate = validate;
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

    pub(super) fn sql(&self, d: Dialect) -> Result<String> {
        let name = self.name.clone().unwrap_or_else(|| self.usual_name());
        if d == Dialect::MySql && self.references.deferrable.is_some() {
            return Err(Error::Migration(format!("MySQL checks foreign keys at once: {name} can't be deferrable")));
        }
        let columns = columns::map(&self.column, |column| d.quote_ident(column));
        Ok(format!("CONSTRAINT {} FOREIGN KEY ({columns}) {}", d.quote_ident(&name), self.references.sql(d)))
    }
}

/// A condition that all rows of a table have to meet.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckDef {
    pub table: String,
    pub expression: String,
    pub name: String,
    /// Whether the rows that are there already are checked.
    pub validate: bool,
}

impl CheckDef {
    pub fn new(table: &str, expression: &str) -> Self {
        let name = format!("chk_{}", digest(&format!("{table}_{expression}")));
        CheckDef { table: table.to_string(), expression: expression.to_string(), name, validate: true }
    }

    pub fn name(&mut self, name: &str) -> &mut Self {
        self.name = name.to_string();
        self
    }

    /// With `false`, PostgreSQL doesn't look at the rows that are there already. See
    /// [`ForeignKeyDef::validate`]; here it's [`Schema::validate_check_constraint`] that does it
    /// later.
    ///
    /// [`Schema::validate_check_constraint`]: super::Schema::validate_check_constraint
    pub fn validate(&mut self, validate: bool) -> &mut Self {
        self.validate = validate;
        self
    }

    pub(super) fn sql(&self, d: Dialect) -> String {
        format!("CONSTRAINT {} CHECK ({})", d.quote_ident(&self.name), self.expression)
    }
}

/// Columns that no two rows have the same values in.
///
/// That's what a unique index is for, too. A constraint can also be
/// [deferrable](UniqueDef::deferrable) on PostgreSQL. SQLite and MySQL get an index.
#[derive(Debug, Clone, PartialEq)]
pub struct UniqueDef {
    pub table: String,
    pub columns: Vec<String>,
    pub name: String,
    pub deferrable: Option<Deferrable>,
    pub nulls_not_distinct: bool,
}

impl UniqueDef {
    pub fn new(table: &str, columns: &[&str]) -> Self {
        let name = |start: &str| format!("{start}_on_{}", columns.join("_and_"));
        UniqueDef {
            table: table.to_string(),
            columns: columns.iter().map(|column| column.to_string()).collect(),
            name: limited(&name(&format!("unique_{table}")), &name("unique")),
            deferrable: None,
            nulls_not_distinct: false,
        }
    }

    /// Another name than `unique_sections_on_position`.
    pub fn name(&mut self, name: &str) -> &mut Self {
        self.name = name.to_string();
        self
    }

    /// Check later than after each row, so that rows can swap their values. Only PostgreSQL can.
    pub fn deferrable(&mut self, when: Deferrable) -> &mut Self {
        self.deferrable = Some(when);
        self
    }

    /// Accept only one row with NULL, on PostgreSQL. The others can't.
    pub fn nulls_not_distinct(&mut self) -> &mut Self {
        self.nulls_not_distinct = true;
        self
    }

    /// For the databases that have nothing else.
    pub(super) fn index(&self) -> Result<IndexDef> {
        if self.deferrable.is_some() {
            return Err(Error::Migration(format!("{} can't be deferrable: only PostgreSQL lets two rows be equal for a while", self.name)));
        }
        let columns: Vec<&str> = self.columns.iter().map(String::as_str).collect();
        let (name, nulls_not_distinct) = (self.name.clone(), self.nulls_not_distinct);
        Ok(IndexDef { name, nulls_not_distinct, ..IndexDef::new(&self.table, &columns, true) })
    }

    /// The words of PostgreSQL.
    pub(super) fn sql(&self) -> String {
        let d = Dialect::Postgres;
        let columns: Vec<String> = self.columns.iter().map(|column| d.quote_ident(column)).collect();
        let nulls = if self.nulls_not_distinct { " NULLS NOT DISTINCT" } else { "" };
        let deferrable = Deferrable::sql(self.deferrable);
        format!("CONSTRAINT {} UNIQUE{nulls} ({}){deferrable}", d.quote_ident(&self.name), columns.join(", "))
    }
}

/// Rows that exclude each other: no two of them may be alike in all that the expression compares.
/// Only PostgreSQL has these.
///
/// ```
/// # use noolara::record::{Dialect, Schema};
/// # let mut s = Schema::new();
/// s.only(Dialect::Postgres, |s| {
///     // This lets numbers and texts be compared next to ranges.
///     s.enable_extension("btree_gist");
///     s.add_exclusion_constraint("bookings", "room_id WITH =, during WITH &&").filter("NOT canceled");
/// });
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct ExclusionDef {
    pub table: String,
    pub expression: String,
    pub name: String,
    /// The kind of index that finds such rows.
    pub using: String,
    /// Which rows this is about, if not all.
    pub filter: Option<String>,
    pub deferrable: Option<Deferrable>,
}

impl ExclusionDef {
    pub fn new(table: &str, expression: &str) -> Self {
        ExclusionDef {
            table: table.to_string(),
            expression: expression.to_string(),
            name: format!("excl_{}", digest(&format!("{table}_{expression}"))),
            using: "gist".to_string(),
            filter: None,
            deferrable: None,
        }
    }

    pub fn name(&mut self, name: &str) -> &mut Self {
        self.name = name.to_string();
        self
    }

    /// Another kind of index than `gist`.
    pub fn using(&mut self, method: &str) -> &mut Self {
        self.using = method.to_string();
        self
    }

    /// Only for some rows (`where: "NOT canceled"`).
    pub fn filter(&mut self, condition: &str) -> &mut Self {
        self.filter = Some(condition.to_string());
        self
    }

    /// Check later than after each row, so that rows can be changed one after the other.
    pub fn deferrable(&mut self, when: Deferrable) -> &mut Self {
        self.deferrable = Some(when);
        self
    }

    pub(super) fn sql(&self, d: Dialect) -> Result<String> {
        if d != Dialect::Postgres {
            let hint = "put it into `s.only(Dialect::Postgres, ..)`";
            return Err(Error::Migration(format!("only PostgreSQL has exclusion constraints: {hint}")));
        }
        let filter = self.filter.as_ref().map(|condition| format!(" WHERE ({condition})")).unwrap_or_default();
        let (name, deferrable) = (d.quote_ident(&self.name), Deferrable::sql(self.deferrable));
        Ok(format!("CONSTRAINT {name} EXCLUDE USING {} ({}){filter}{deferrable}", self.using, self.expression))
    }
}
