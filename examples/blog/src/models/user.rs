use super::{Comment, Post, Session};
use noolara::prelude::*;

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct User {
    pub id: Id,
    #[normalizes(squish)]
    #[validates(presence, length(max = 60))]
    pub name: String,
    #[normalizes(strip, downcase)]
    #[validates(presence, email, uniqueness)]
    pub email_address: String,
    #[serde(skip)]
    pub password_digest: String,
    /// Isn't saved itself: `password_digest` is made of it.
    #[model(attribute)]
    #[serde(skip)]
    #[validates(presence, on = "create")]
    #[validates(length(min = 8, max = 72), confirmation, allow_blank)]
    pub password: Option<String>,
    #[model(attribute)]
    #[serde(skip)]
    pub password_confirmation: Option<String>,
    #[has_many(dependent = "destroy")]
    pub sessions: HasMany<Session>,
    #[has_many(dependent = "destroy")]
    pub posts: HasMany<Post>,
    #[has_many(dependent = "destroy")]
    pub comments: HasMany<Comment>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Model for User {}
