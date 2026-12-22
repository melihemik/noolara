use noolara::prelude::*;

#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct User {
    pub id: Id,
    #[validates(presence, email, uniqueness(case_sensitive = false))]
    #[normalizes(strip, downcase)]
    pub email_address: String,
    #[serde(skip)]
    pub password_digest: String,
    /// Not saved itself: `password_digest` is made of it.
    #[model(attribute)]
    #[serde(skip)]
    #[validates(presence, on = "create")]
    #[validates(length(min = 8, max = 72), confirmation, allow_blank)]
    pub password: Option<String>,
    #[model(attribute)]
    #[serde(skip)]
    pub password_confirmation: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Model for User {}
