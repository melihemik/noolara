use super::User;
use noolara::prelude::*;

/// A device that someone is signed in on. Without its record they aren't anymore.
#[derive(Model, Debug, Clone, Default, Serialize)]
pub struct Session {
    pub id: Id,
    pub user_id: i64,
    pub user: BelongsTo<User>,
    pub ip_address: String,
    pub user_agent: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl Model for Session {}
