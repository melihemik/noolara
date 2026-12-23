use crate::models::Session;
use noolara::prelude::*;

/// Sign out devices that nobody has used for a while.
#[derive(Debug, Serialize, Deserialize)]
pub struct ForgetSessionsJob {
    pub days: i64,
}

impl Job for ForgetSessionsJob {
    fn queue() -> &'static str {
        "low"
    }

    async fn perform(self, app: App) -> Result<()> {
        let forgotten = Session::query().where_lt("updated_at", self.days.days().ago()).delete_all(app.db()?).await?;
        log::info!("{forgotten} sessions are over");
        Ok(())
    }
}
