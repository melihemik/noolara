use super::Connection;
use crate::models::Post;
use noolara::prelude::*;

/// Tells the readers of a post how many they are.
#[derive(Default)]
pub struct ReadersChannel {
    post: Post,
}

impl Channel for ReadersChannel {
    async fn subscribed(&mut self, sub: &Subscription) -> Result<()> {
        let user = &sub.connection::<Connection>()?.user;
        self.post = Post::visible_to(user.as_ref()).find(sub.db()?, sub.params().id()?).await?;
        sub.stream_for(&self.post);
        self.tell(sub).await
    }

    async fn unsubscribed(&mut self, sub: &Subscription) {
        sub.stop_all_streams();
        if let Err(error) = self.tell(sub).await {
            log::warn!("the readers of {} are miscounted: {error}", self.post.dom_id());
        }
    }
}

impl ReadersChannel {
    async fn tell(&self, sub: &Subscription) -> Result<()> {
        let readers = sub.app().cable().subscriber_count(Self::broadcasting_for(&self.post));
        Self::broadcast_to(&self.post, &json!({ "readers": readers })).await
    }
}
