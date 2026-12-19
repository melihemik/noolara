use noolara::prelude::*;

/// Enqueue with `app.jobs().perform_later(PublishPostJob { .. }).await?`.
#[derive(Debug, Serialize, Deserialize)]
pub struct PublishPostJob {
    // arguments go here
}

impl Job for PublishPostJob {
    async fn perform(self, _app: App) -> noolara::Result<()> {
        // Do something later
        Ok(())
    }
}
