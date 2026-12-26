use super::{Post, User};
use crate::mailers::CommentsMailer;
use noolara::cable::Broadcastable;
use noolara::prelude::*;

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Comment {
    pub id: Id,
    pub post_id: i64,
    #[belongs_to(counter_cache, touch)]
    pub post: BelongsTo<Post>,
    pub user_id: i64,
    pub user: BelongsTo<User>,
    #[validates(presence, length(max = 2000))]
    pub body: String,
    /// Whoever has it can answer by mail, see `RepliesMailbox`.
    #[secure_token]
    #[normalizes(downcase)]
    #[serde(skip)]
    pub reply_token: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Model for Comment {
    /// Everyone who is reading the post sees it at once, and its author gets a mail.
    async fn after_create_commit(&self, db: &Db) -> Result<()> {
        let comment = Comment::query().includes("user, post.user").find(db, self.id.required()?).await?;
        let post = comment.post.required()?;
        comment.broadcast_to(post).append().await?;
        if post.user_id != comment.user_id {
            CommentsMailer::new_comment(&comment)?.deliver_later().await?;
        }
        Ok(())
    }

    async fn after_destroy_commit(&self, db: &Db) -> Result<()> {
        self.broadcast_to(&self.post(db).await?).remove().await
    }
}

impl Comment {
    /// Whoever wrote it, or the post.
    pub fn is_deletable_by(&self, user: &User) -> Result<bool> {
        Ok(user.id == self.user_id || user.id == self.post.required()?.user_id)
    }
}
