use noolara::prelude::*;

#[derive(Debug, Clone, Default, Serialize, Deserialize, Model)]
pub struct Comment {
    pub id: Option<i64>,
    #[validates(presence)]
    pub post_id: Option<i64>,
    pub author: String,
    pub body: String,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl noolara::record::Model for Comment {
    // fn validate(&self, errors: &mut Errors) {}
    // fn before_save(&mut self) -> noolara::Result<()> { Ok(()) }
}

impl Comment {
    /// `belongs_to :post`
    pub async fn post(&self, db: &Db) -> noolara::Result<Option<super::Post>> {
        self.belongs_to::<super::Post>(db, self.post_id).await
    }
}
