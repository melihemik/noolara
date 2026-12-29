//! The names of types.

use sqlx::TypeInfo;
use sqlx::postgres::PgTypeInfo;

/// The name of a type without that of its schema, for those that extensions bring along.
pub fn plain(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

/// The name of a type in a statement.
pub fn name(kind: &PgTypeInfo) -> String {
    let (item, list) = kind.name().strip_suffix("[]").map_or((kind.name(), ""), |item| (item, "[]"));
    let item = match item {
        // Without a length, these words stand for a single letter or bit.
        "CHAR" => "bpchar",
        "BIT" => "\"bit\"",
        "\"CHAR\"" => "\"char\"",
        // Only as long as a name can be. But a longer text can't be equal to one.
        "NAME" => "text",
        item => item,
    };
    format!("{item}{list}")
}
