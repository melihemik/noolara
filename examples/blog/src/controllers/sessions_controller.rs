use super::authentication::{end_session, return_to, start_session};
use crate::models::User;
use noolara::prelude::*;

/// Signing in and out.
pub struct SessionsController;

impl Controller for SessionsController {}

impl Resource for SessionsController {
    /// GET /session/new
    async fn new(c: Context) -> Result<Response> {
        c.render("new", context! {})
    }

    /// POST /session
    async fn create(c: Context) -> Result<Response> {
        let page = c.path_for("new_session", &[])?;
        if c.rate_limit(10, 3.minutes()).await.is_err() {
            return Ok(c.redirect_to(page).alert(c.t("sessions.too_many")));
        }
        let email = c.param("email_address").unwrap_or_default();
        let password = c.param("password").unwrap_or_default();
        match User::authenticate_by(c.db()?, "email_address", email, &password).await? {
            Some(user) => {
                start_session(&c, &user).await?;
                Ok(c.redirect_to(return_to(&c)))
            }
            None => Ok(c.redirect_to(page).alert(c.t("sessions.wrong"))),
        }
    }

    /// DELETE /session
    async fn destroy(c: Context) -> Result<Response> {
        end_session(&c).await?;
        Ok(c.redirect_to(c.path_for("new_session", &[])?).notice(c.t(".done")))
    }
}
