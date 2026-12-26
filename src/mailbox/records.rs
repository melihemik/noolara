//! Mails in the database.

use super::message::Message;
use crate::app::App;
use crate::error::Result;
use crate::record::{Db, Id, Model, Record};
use crate::storage::HasOneAttached;
use crate::support::unblock;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use noolara_macros::Model;

crate::db_enum! {
    /// What has become of a mail.
    pub enum Status {
        /// No mailbox has seen it yet.
        Pending = "pending",
        Processing = "processing",
        /// Its mailbox has done what there was to do.
        Delivered = "delivered",
        /// Its mailbox has ended with an error.
        Failed = "failed",
        /// Its mailbox doesn't want it, or there is none for it.
        Bounced = "bounced",
    }
}

/// A mail that the app has received (`ActionMailbox::InboundEmail`). It's deleted some time after
/// its mailbox has processed it, see [`MailboxConfig::keep_days`](crate::config::MailboxConfig).
#[derive(Model, Debug, Clone, Default)]
#[model(table = "action_mailbox_inbound_emails", name = "ActionMailbox::InboundEmail")]
pub struct InboundEmail {
    pub id: Id,
    pub status: Status,
    /// The mailbox that has got it, as `RepliesMailbox`.
    pub mailbox: Option<String>,
    /// Empty if it has none.
    pub message_id: String,
    /// The SHA-256 hash of its source. The same mail isn't taken twice.
    pub message_checksum: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// The mail the way it came.
    pub raw_email: HasOneAttached,
}

impl Model for InboundEmail {}

impl InboundEmail {
    /// Whether its mailbox has done what there was to do.
    pub fn is_delivered(&self) -> bool {
        self.status == Status::Delivered
    }

    /// Whether its mailbox didn't want it, or there was none for it.
    pub fn is_bounced(&self) -> bool {
        self.status == Status::Bounced
    }

    /// The mail the way it came.
    pub async fn source(&self, db: &Db) -> Result<Bytes> {
        let file = if self.raw_email.is_loaded() {
            self.raw_email.required()?.clone()
        } else {
            let mut mail = self.clone();
            mail.load(db, "raw_email").await?;
            mail.raw_email.required()?.clone()
        };
        App::of(db)?.storage().download(file.blob()).await
    }

    /// What is in it.
    pub async fn message(&self, db: &Db) -> Result<Message> {
        let source = self.source(db).await?;
        unblock(move || Message::of(source)).await
    }
}
