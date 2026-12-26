//! What is done with mails in the background.

use super::records::InboundEmail;
use crate::app::App;
use crate::error::{Error, Result};
use crate::jobs::{Job, JobRegistry, Retry};
use crate::record::Record;
use serde::{Deserialize, Serialize};

pub(crate) fn register(registry: &mut JobRegistry) -> Result<()> {
    registry.register::<RoutingJob>()?;
    registry.register::<IncinerationJob>()
}

/// Lets a mail be processed by its mailbox. If the mailbox fails, only `jobs:retry` tries it again:
/// nobody knows what it has done before.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoutingJob {
    pub mail_id: i64,
}

impl Job for RoutingJob {
    fn job_name() -> String {
        "ActionMailbox::RoutingJob".into()
    }

    fn concurrency_key(&self) -> Option<String> {
        Some(self.mail_id.to_string())
    }

    fn after_failure(error: &Error, attempt: u32) -> Retry {
        match error {
            Error::Mailbox(..) => Retry::Never,
            _ if attempt < Self::max_attempts() => Retry::later(attempt),
            _ => Retry::Never,
        }
    }

    async fn perform(self, app: App) -> Result<()> {
        let Some(mut mail) = InboundEmail::find_by(app.db()?, "id", self.mail_id).await? else { return Ok(()) };
        // The process may have ended after that, but before the job did.
        if mail.is_delivered() || mail.is_bounced() { Ok(()) } else { app.mailboxes().route(&mut mail).await }
    }
}

/// Deletes the mails that have been kept for long enough. It runs every night in all apps with
/// mailboxes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct IncinerationJob {}

impl Job for IncinerationJob {
    fn job_name() -> String {
        "ActionMailbox::IncinerationJob".into()
    }

    async fn perform(self, app: App) -> Result<()> {
        let count = app.mailboxes().incinerate().await?;
        log::info!("{count} old mails are deleted");
        Ok(())
    }
}
