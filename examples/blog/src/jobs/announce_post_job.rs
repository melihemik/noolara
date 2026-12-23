use crate::models::Post;
use noolara::cable::Broadcastable;
use noolara::i18n::with_locale;
use noolara::prelude::*;

/// Put a post on the front page of those who are looking at it when it's published.
#[derive(Debug, Serialize, Deserialize)]
pub struct AnnouncePostJob {
    pub post_id: i64,
}

impl Job for AnnouncePostJob {
    async fn perform(self, app: App) -> Result<()> {
        // It may have been postponed or deleted since, so this isn't an error.
        let due = Post::published().includes("user, tags, cover").find_by(app.db()?, "id", self.post_id).await?;
        let Some(post) = due else { return Ok(()) };
        for locale in app.i18n().available_locales() {
            with_locale(&locale, post.broadcast_to(("posts", &locale)).prepend()).await?;
        }
        Ok(())
    }
}
