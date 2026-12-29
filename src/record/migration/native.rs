//! What only PostgreSQL has: enumerations and extensions.

use super::Schema;
use super::schema::Op;
use crate::record::db::Dialect;

/// A change to one of them. In the other databases there is nothing to do.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Native {
    CreateEnum(String, Vec<String>),
    DropEnum(String, Vec<String>),
    RenameEnum(String, String),
    AddEnumValue(EnumValueDef),
    /// The enumeration, the value before and the new one.
    RenameEnumValue(String, String, String),
    EnableExtension(String),
    DisableExtension(String),
}

/// A new value of an enumeration, which comes last unless you say otherwise.
#[derive(Debug, Clone, PartialEq)]
pub struct EnumValueDef {
    pub enumeration: String,
    pub value: String,
    /// The value that comes next.
    pub before: Option<String>,
    /// The value that comes before it.
    pub after: Option<String>,
}

impl EnumValueDef {
    pub fn before(&mut self, value: &str) -> &mut Self {
        (self.before, self.after) = (Some(value.to_string()), None);
        self
    }

    pub fn after(&mut self, value: &str) -> &mut Self {
        (self.before, self.after) = (None, Some(value.to_string()));
        self
    }
}

impl Native {
    /// The opposite, or what is in its way.
    pub fn invert(&self) -> Result<Native, String> {
        Ok(match self {
            Native::CreateEnum(name, values) => Native::DropEnum(name.clone(), values.clone()),
            Native::DropEnum(name, values) if values.is_empty() => {
                return Err(format!("drop_enum doesn't know which values `{name}` had"));
            }
            Native::DropEnum(name, values) => Native::CreateEnum(name.clone(), values.clone()),
            Native::RenameEnum(from, to) => Native::RenameEnum(to.clone(), from.clone()),
            Native::AddEnumValue(new) => return Err(format!("PostgreSQL can't take `{}` out of `{}`", new.value, new.enumeration)),
            Native::RenameEnumValue(name, from, to) => Native::RenameEnumValue(name.clone(), to.clone(), from.clone()),
            Native::EnableExtension(name) => Native::DisableExtension(name.clone()),
            Native::DisableExtension(name) => Native::EnableExtension(name.clone()),
        })
    }

    pub fn sql(&self) -> String {
        let d = Dialect::Postgres;
        let text = |text: &String| d.literal(&text.as_str().into());
        match self {
            Native::CreateEnum(name, values) => {
                format!("CREATE TYPE {} AS ENUM ({})", d.quote(name), values.iter().map(text).collect::<Vec<_>>().join(", "))
            }
            Native::DropEnum(name, _) => format!("DROP TYPE {}", d.quote(name)),
            Native::RenameEnum(from, to) => format!("ALTER TYPE {} RENAME TO {}", d.quote(from), d.quote(to)),
            Native::AddEnumValue(EnumValueDef { enumeration, value, before, after }) => {
                let before = before.as_ref().map(|next| format!(" BEFORE {}", text(next)));
                let place = before.or_else(|| after.as_ref().map(|last| format!(" AFTER {}", text(last)))).unwrap_or_default();
                format!("ALTER TYPE {} ADD VALUE IF NOT EXISTS {}{place}", d.quote(enumeration), text(value))
            }
            Native::RenameEnumValue(name, from, to) => {
                format!("ALTER TYPE {} RENAME VALUE {} TO {}", d.quote(name), text(from), text(to))
            }
            Native::EnableExtension(name) => format!("CREATE EXTENSION IF NOT EXISTS {}", d.quote_ident(name)),
            Native::DisableExtension(name) => format!("DROP EXTENSION IF EXISTS {}", d.quote_ident(name)),
        }
    }
}

impl std::fmt::Display for Native {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Native::CreateEnum(name, _) => write!(f, "create enum {name}"),
            Native::DropEnum(name, _) => write!(f, "drop enum {name}"),
            Native::RenameEnum(from, to) => write!(f, "rename enum {from} to {to}"),
            Native::AddEnumValue(new) => write!(f, "add value {} to enum {}", new.value, new.enumeration),
            Native::RenameEnumValue(name, from, to) => write!(f, "rename value {from} of enum {name} to {to}"),
            Native::EnableExtension(name) => write!(f, "enable extension {name}"),
            Native::DisableExtension(name) => write!(f, "disable extension {name}"),
        }
    }
}

fn owned(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

/// # Enumerations and extensions
impl Schema {
    /// `create_enum :mood, ["happy", "sad"]` – a type for columns that only take these values, and
    /// sort by their order here.
    ///
    /// ```
    /// # let mut s = noolara::record::Schema::new();
    /// s.create_enum("mood", &["sad", "ok", "happy"]);
    /// s.create_table("people", |t| {
    ///     t.string("name").not_null();
    ///     t.enumeration("mood", "mood").not_null().default("ok");
    /// });
    /// ```
    ///
    /// This and the other changes to enumerations are for PostgreSQL. SQLite and MySQL keep the
    /// values as texts and accept all of them, so there it's only the model that checks them, with
    /// a [`db_enum!`](crate::db_enum).
    pub fn create_enum(&mut self, name: &str, values: &[&str]) {
        self.ops.push(Op::Native(Native::CreateEnum(name.to_string(), owned(values))));
    }

    /// Say the values that it had, so that `down` can create it again.
    pub fn drop_enum(&mut self, name: &str, values: &[&str]) {
        self.ops.push(Op::Native(Native::DropEnum(name.to_string(), owned(values))));
    }

    pub fn rename_enum(&mut self, from: &str, to: &str) {
        self.ops.push(Op::Native(Native::RenameEnum(from.to_string(), to.to_string())));
    }

    /// `add_enum_value :mood, "angry", before: "sad"`
    ///
    /// ```
    /// # let mut s = noolara::record::Schema::new();
    /// // PostgreSQL never forgets a value, so there is no way back.
    /// s.up_only(|s| {
    ///     s.add_enum_value("mood", "angry").before("sad");
    /// });
    /// ```
    ///
    /// Rows can have the value once this migration is done, not yet in the same one.
    pub fn add_enum_value(&mut self, enumeration: &str, value: &str) -> &mut EnumValueDef {
        let new = EnumValueDef { enumeration: enumeration.to_string(), value: value.to_string(), before: None, after: None };
        self.ops.push(Op::Native(Native::AddEnumValue(new)));
        match self.ops.last_mut() {
            Some(Op::Native(Native::AddEnumValue(new))) => new,
            _ => unreachable!("just pushed"),
        }
    }

    /// `rename_enum_value :mood, from: "ok", to: "fine"`. It's in the rows as well then. SQLite and
    /// MySQL have texts there: change them with [`only`](Schema::only) and an `UPDATE`.
    pub fn rename_enum_value(&mut self, enumeration: &str, from: &str, to: &str) {
        self.ops.push(Op::Native(Native::RenameEnumValue(enumeration.to_string(), from.to_string(), to.to_string())));
    }

    /// `enable_extension "citext"`, unless it is there already. Only PostgreSQL has extensions.
    pub fn enable_extension(&mut self, name: &str) {
        self.ops.push(Op::Native(Native::EnableExtension(name.to_string())));
    }

    /// This fails while something uses the extension.
    pub fn disable_extension(&mut self, name: &str) {
        self.ops.push(Op::Native(Native::DisableExtension(name.to_string())));
    }
}
