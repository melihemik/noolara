//! Work that is done in the background. `cargo run -- generate job` adds more.

mod announce_post_job;
mod forget_sessions_job;

pub use announce_post_job::AnnouncePostJob;
pub use forget_sessions_job::ForgetSessionsJob;

use noolara::prelude::*;

/// All jobs, so that those that wait in the database are recognized.
pub fn register(app: Application) -> Application {
    app.job::<AnnouncePostJob>().job::<ForgetSessionsJob>().recurring("every day at 4am", ForgetSessionsJob { days: 90 })
    // noolara:jobs
}
