use super::authentication::start_session;
use crate::models::User;
use noolara::prelude::*;

/// Signing up.
pub struct RegistrationsController;

impl Controller for RegistrationsController {}

impl Resource for RegistrationsController {
    /// GET /registration/new
    async fn new(c: Context) -> Result<Response> {
        c.render("new", context! { user => User::default() })
    }

    /// POST /registration
    async fn create(c: Context) -> Result<Response> {
        let params = c.params().expect("user", &["name", "email_address", "password", "password_confirmation"])?;
        let mut user = User::new_from(&params)?;
        match user.save(c.db()?).await {
            Ok(()) => {
                start_session(&c, &user).await?;
                Ok(c.redirect_to("/").notice(c.t_with(".done", &[("name", &user.name)])))
            }
            Err(Error::RecordInvalid(errors)) => c.render_status(422, "new", context! { user, errors }),
            Err(e) => Err(e),
        }
    }
}
