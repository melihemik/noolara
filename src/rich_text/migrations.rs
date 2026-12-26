//! The table for texts.

use crate::record::{ColumnType, Migration, Schema};

pub(super) const TEXTS: &str = "action_text_rich_texts";

struct CreateActionTextTable;

impl Migration for CreateActionTextTable {
    fn version(&self) -> &'static str {
        "00000000000007"
    }
    fn name(&self) -> &'static str {
        "CreateActionTextTable"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table(TEXTS, |t| {
            t.string("name").not_null();
            t.text("body");
            t.string("record_type").not_null();
            // As long as MySQL allows with an index on all of these columns.
            t.column("record_id", ColumnType::String(Some(191))).not_null();
            t.timestamps();
            t.index(&["record_type", "record_id", "name"], true).name("index_action_text_rich_texts_uniqueness");
        });
    }
}

/// The framework's migration for Action Text.
pub fn migrations() -> &'static [&'static dyn Migration] {
    &[&CreateActionTextTable]
}
