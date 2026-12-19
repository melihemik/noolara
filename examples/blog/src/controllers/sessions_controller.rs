use crate::controllers::authentication::{after_authentication_url, start_session, terminate_session};
use crate::models::User;
use noolara::prelude::*;

pub struct SessionsController;

impl Controller for SessionsController {}

impl Resource for SessionsController {
    /// GET /session/new
    async fn new(c: Context) -> noolara::Result<Response> {
        c.render("sessions/new", context! {})
    }

    /// POST /session
    async fn create(c: Context) -> noolara::Result<Response> {
        // rate_limit to: 10, within: 3.minutes
        if c.rate_limit(10, 3.minutes()).is_err() {
            return Ok(c.redirect_to("/session/new").alert("Try again later."));
        }
        let email = c.param("email_address").unwrap_or_default().trim().to_lowercase();
        let password = c.param("password").unwrap_or_default();
        let user = User::find_by(c.db()?, "email_address", email).await?;
        match user {
            Some(user) if user.authenticate(&password) => {
                start_session(&c, &user);
                Ok(c.redirect_to(after_authentication_url(&c)))
            }
            _ => Ok(c.redirect_to("/session/new").alert("Try another email address or password.")),
        }
    }

    /// DELETE /session
    async fn destroy(c: Context) -> noolara::Result<Response> {
        terminate_session(&c);
        Ok(c.redirect_to("/session/new").notice("Signed out."))
    }
}
