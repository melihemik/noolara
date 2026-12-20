use noolara::prelude::*;

/// Register job types (needed by the database adapter's worker).
pub fn register(app: Application) -> Application {
    app.job::<publish_post_job::PublishPostJob>()
    // noolara:jobs
}
pub mod publish_post_job;
