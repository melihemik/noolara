//! What is done with files in the background.

use super::blob::Blob;
use super::service::FileInfo;
use super::variation::Variation;
use crate::app::App;
use crate::error::{Error, Result};
use crate::jobs::{Job, JobRegistry, Retry};
use crate::record::Record;
use chrono::Duration;
use serde::{Deserialize, Serialize};

pub(crate) fn register(registry: &mut JobRegistry) -> Result<()> {
    registry.register::<PurgeJob>()?;
    registry.register::<MirrorJob>()?;
    registry.register::<TransformJob>()?;
    registry.register::<AnalyzeJob>()?;
    registry.register::<PurgeUnattachedJob>()
}

/// Deletes a file, unless it is attached to a record. Enqueued for files that are removed from one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PurgeJob {
    pub blob_id: i64,
}

impl Job for PurgeJob {
    fn job_name() -> String {
        "ActiveStorage::PurgeJob".into()
    }

    async fn perform(self, app: App) -> Result<()> {
        let db = app.db()?;
        match Blob::find(db, self.blob_id).await {
            Ok(blob) => app.storage().purge(db, &blob).await,
            Err(Error::RecordNotFound(_)) => Ok(()),
            Err(e) => Err(e),
        }
    }
}

/// Copies a new file to the mirrors of its service.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MirrorJob {
    pub service_name: String,
    pub file: FileInfo,
}

impl Job for MirrorJob {
    fn job_name() -> String {
        "ActiveStorage::MirrorJob".into()
    }

    async fn perform(self, app: App) -> Result<()> {
        match app.storage().service(&self.service_name)?.mirror(&self.file).await {
            // It has been deleted in the meantime.
            Err(Error::RecordNotFound(_)) => Ok(()),
            outcome => outcome,
        }
    }
}

/// Whether to try something again with a file.
fn after_failure<J: Job>(error: &Error, attempt: u32) -> Retry {
    match error {
        // The file is broken, or gone. Another attempt can't change that.
        Error::Status(422, _) | Error::RecordNotFound(_) | Error::InvalidForeignKey(_) => Retry::Discard,
        _ if attempt < J::max_attempts() => Retry::later(attempt),
        _ => Retry::Never,
    }
}

/// Finds out more about a file that was attached to a record, see [`Blob::analyze`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnalyzeJob {
    pub blob_id: i64,
}

impl Job for AnalyzeJob {
    fn job_name() -> String {
        "ActiveStorage::AnalyzeJob".into()
    }

    fn after_failure(error: &Error, attempt: u32) -> Retry {
        after_failure::<Self>(error, attempt)
    }

    async fn perform(self, app: App) -> Result<()> {
        let db = app.db()?;
        Blob::find(db, self.blob_id).await?.analyze(db).await
    }
}

/// Makes a variant of an image, or a preview of another file, before anybody asks for it, if a model
/// says `preprocessed`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransformJob {
    pub blob_id: i64,
    pub variation: Variation,
}

impl Job for TransformJob {
    fn job_name() -> String {
        "ActiveStorage::TransformJob".into()
    }

    fn after_failure(error: &Error, attempt: u32) -> Retry {
        after_failure::<Self>(error, attempt)
    }

    async fn perform(self, app: App) -> Result<()> {
        let db = app.db()?;
        Blob::find(db, self.blob_id).await?.representation(self.variation)?.process(db).await
    }
}

/// Deletes files that don't belong to any record, because a form was never sent, for example.
///
/// ```no_run
/// # use noolara::prelude::*;
/// use noolara::storage::PurgeUnattachedJob;
///
/// # fn f(app: Application) -> Application {
/// app.recurring("every day at 4am", PurgeUnattachedJob::default())
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PurgeUnattachedJob {
    /// The age from which on nobody is going to need them anymore: 48 by default.
    pub after_hours: u32,
}

impl Default for PurgeUnattachedJob {
    fn default() -> Self {
        PurgeUnattachedJob { after_hours: 48 }
    }
}

impl Job for PurgeUnattachedJob {
    fn job_name() -> String {
        "ActiveStorage::PurgeUnattachedJob".into()
    }

    async fn perform(self, app: App) -> Result<()> {
        let purged = app.storage().purge_unattached(app.db()?, Duration::hours(self.after_hours.into())).await?;
        log::info!("{purged} files that nobody needs are deleted");
        Ok(())
    }
}
