use noolara::prelude::*;

#[derive(Debug, Clone, Default, Serialize, Deserialize, Model)]
pub struct Post {
    pub id: Option<i64>,
    #[validates(presence, length(max = 120))]
    pub title: String,
    pub body: String,
    pub published: bool,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl noolara::record::Model for Post {
    /// `has_many :comments, dependent: :destroy`
    async fn destroy_dependents(&self, db: &Db) -> noolara::Result<()> {
        self.comments().delete_all(db).await?;
        Ok(())
    }
}

impl Post {
    /// `has_many :comments`
    pub fn comments(&self) -> Query<super::Comment> {
        self.has_many::<super::Comment>("post_id").order_asc("id")
    }
}
