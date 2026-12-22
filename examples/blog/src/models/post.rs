use super::Comment;
use noolara::prelude::*;

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Post {
    pub id: Id,
    #[validates(presence, length(max = 120))]
    #[normalizes(squish)]
    pub title: String,
    pub body: String,
    pub published: bool,
    #[has_many(dependent = "destroy", scope = |comments| comments.order("comments.id"))]
    pub comments: HasMany<Comment>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Model for Post {}
