use super::Post;
use noolara::prelude::*;

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Tag {
    pub id: Id,
    #[normalizes(squish, downcase)]
    #[validates(presence, length(max = 40), uniqueness)]
    pub name: String,
    #[has_and_belongs_to_many]
    pub posts: HasMany<Post>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Model for Tag {}

impl Tag {
    /// The tags with these names, such as "rust, web". Those that don't exist yet are made.
    pub async fn named(db: &Db, names: &str) -> Result<Vec<Tag>> {
        let mut tags: Vec<Tag> = Vec::new();
        for name in names.split(',').map(|name| name.squish().to_lowercase()).filter(|name| name.is_present()) {
            if tags.iter().all(|tag| tag.name != name) {
                let new = Tag { name: name.clone(), ..Default::default() };
                tags.push(Tag::where_eq("name", name).first_or_create(db, new).await?);
            }
        }
        Ok(tags)
    }

    /// Those that are used most, with the number of posts that everyone can read.
    pub async fn popular(db: &Db, limit: usize) -> Result<Vec<(String, i64)>> {
        let mut tags: Vec<(String, i64)> = Post::published().joins("tags").count_by(db, "tags.name").await?;
        tags.sort_by(|(a, m), (b, n)| n.cmp(m).then(a.cmp(b)));
        tags.truncate(limit);
        Ok(tags)
    }
}
