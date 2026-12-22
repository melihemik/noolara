use super::Post;
use noolara::prelude::*;

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Comment {
    pub id: Id,
    pub post_id: i64,
    #[belongs_to(touch)]
    pub post: BelongsTo<Post>,
    pub author: String,
    pub body: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Model for Comment {}
