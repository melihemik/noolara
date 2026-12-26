//! The table for mails.

use crate::record::{ColumnType, Migration, Schema};

struct CreateActionMailboxTable;

impl Migration for CreateActionMailboxTable {
    fn version(&self) -> &'static str {
        "00000000000008"
    }
    fn name(&self) -> &'static str {
        "CreateActionMailboxTable"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table("action_mailbox_inbound_emails", |t| {
            t.string("status").not_null();
            t.string("mailbox");
            t.string("message_id").not_null();
            t.column("message_checksum", ColumnType::String(Some(64))).not_null();
            t.timestamps();
            t.index(&["message_id", "message_checksum"], true).name("index_action_mailbox_inbound_emails_uniqueness");
        });
    }
}

/// The framework's migration for Action Mailbox.
pub fn migrations() -> &'static [&'static dyn Migration] {
    &[&CreateActionMailboxTable]
}
