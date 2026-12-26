use super::{Comment, Tag, User};
use crate::jobs::AnnouncePostJob;
use noolara::prelude::*;

/// An article. Everyone can read it from `published_at` on, until then only its author.
#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Post {
    pub id: Id,
    pub user_id: i64,
    pub user: BelongsTo<User>,
    #[normalizes(squish)]
    #[validates(presence, length(max = 120))]
    pub title: String,
    /// With formatting, pictures and files.
    #[validates(presence)]
    pub body: HasRichText,
    /// The same without all of that, for lists and for the search.
    #[model(protected)]
    pub words: String,
    pub published_at: Option<DateTime<Utc>>,
    #[has_one_attached(
        variant(name = "wide", resize_to_fill = [1200, 500], format = "webp"),
        variant(name = "small", resize_to_fill = [320, 200], format = "webp", preprocessed)
    )]
    #[validates(content_type(in = "image/*"), size(max = "8 MB"))]
    pub cover: HasOneAttached,
    #[has_and_belongs_to_many(scope = |tags| tags.order("tags.name"))]
    pub tags: HasMany<Tag>,
    /// The tags as the form has them: "rust, web".
    #[model(attribute)]
    pub tag_names: Option<String>,
    #[has_many(dependent = "destroy", scope = |comments| comments.order("comments.id"))]
    pub comments: HasMany<Comment>,
    pub comments_count: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Model for Post {
    /// `/posts/12-hello-world`: the number is what counts.
    fn to_param(&self) -> String {
        format!("{}-{}", self.id, self.title.parameterize())
    }

    async fn before_save(&mut self, _db: &Db) -> Result<()> {
        if self.body.has_changes() {
            self.words = self.body.get()?.to_plain_text();
        }
        Ok(())
    }

    async fn after_save(&mut self, db: &Db) -> Result<()> {
        if let Some(names) = self.tag_names.take() {
            let tags = Tag::named(db, &names).await?;
            let ids: Vec<_> = tags.iter().map(|tag| tag.id_value()).collect();
            self.tags().replace_ids(db, &ids).await?;
            self.tags = tags.into();
        }
        Ok(())
    }

    async fn after_commit(&self, _db: &Db) -> Result<()> {
        if let (Some(at), true) = (self.published_at, self.saved_change_to("published_at").is_some()) {
            AnnouncePostJob { post_id: self.id.required()? }.perform_at(at).await?;
        }
        Ok(())
    }
}

impl Post {
    pub fn is_published(&self) -> bool {
        self.published_at.is_some_and(|at| at <= now())
    }

    pub fn published() -> Query<Post> {
        Post::query().where_lte("published_at", now())
    }

    /// What someone may read: all that is published, and their own drafts.
    pub fn visible_to(user: Option<&User>) -> Query<Post> {
        match user {
            Some(user) => Post::published().or(user.posts()),
            None => Post::published(),
        }
    }

    pub fn containing(text: &str) -> Query<Post> {
        Post::query().where_contains("title", text).or(Post::query().where_contains("words", text))
    }

    pub fn tagged(name: &str) -> Query<Post> {
        Post::query().where_in_query("id", Post::query().joins("tags").where_eq("tags.name", name).select("posts.id"))
    }

    /// What others get as JSON. The user has more than they need to know.
    pub fn to_json(&self) -> Result<serde_json::Value> {
        Ok(json!({
            "id": self.id,
            "title": self.title,
            "body": self.body,
            "author": self.user.required()?.name,
            "tags": self.tags.get()?.iter().map(|tag| &tag.name).collect::<Vec<_>>(),
            "published_at": self.published_at,
            "comments_count": self.comments_count,
        }))
    }
}
