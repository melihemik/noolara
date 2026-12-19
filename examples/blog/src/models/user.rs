use noolara::prelude::*;

#[derive(Debug, Clone, Default, Serialize, Deserialize, Model)]
pub struct User {
    pub id: Option<i64>,
    #[validates(presence, email, uniqueness(case_sensitive = false))]
    pub email_address: String,
    #[serde(skip_serializing, default)]
    pub password_digest: Option<String>,
    /// Virtual attributes: `password` sets `password_digest` (has_secure_password).
    #[model(attribute)]
    #[serde(skip)]
    #[validates(confirmation)]
    pub password: Option<String>,
    #[model(attribute)]
    #[serde(skip)]
    pub password_confirmation: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl noolara::record::Model for User {
    fn before_validation(&mut self) {
        self.email_address = self.email_address.trim().to_lowercase();
    }

    fn validate(&self, errors: &mut Errors) {
        if self.password_digest.is_none() {
            errors.add("password", "can't be blank");
        }
        if self.password.as_ref().is_some_and(|p| p.chars().count() < 8) {
            errors.add("password", "is too short (minimum is 8 characters)");
        }
    }
}
