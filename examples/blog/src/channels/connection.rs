use crate::controllers::authentication::resume_session;
use crate::models::User;
use noolara::cable;
use noolara::prelude::*;

/// Who is at the other end of a WebSocket. Everyone may read the blog, so this can be a visitor.
pub struct Connection {
    pub user: Option<User>,
}

impl cable::Connection for Connection {
    async fn connect(c: &Context) -> Result<Self> {
        resume_session(c).await?;
        Ok(Connection { user: c.local::<User>() })
    }

    /// For `app.cable().disconnect(&user)`.
    fn identifier(&self) -> String {
        self.user.as_ref().map(User::dom_id).unwrap_or_default()
    }
}
