use crate::controllers::authentication::start_session;
use crate::models::User;
use noolara::prelude::*;

pub struct RegistrationsController;

impl Controller for RegistrationsController {}

impl Resource for RegistrationsController {
    /// GET /registration/new
    async fn new(c: Context) -> noolara::Result<Response> {
        c.render("registrations/new", context! { user => User::default() })
    }

    /// POST /registration
    async fn create(c: Context) -> noolara::Result<Response> {
        let params = c.params().expect("user", &["email_address", "password", "password_confirmation"])?;
        let mut user = User::new_from(&params)?;
        match user.save(c.db()?).await {
            Ok(()) => {
                start_session(&c, &user);
                Ok(c.redirect_to("/").notice("Welcome! You have signed up successfully."))
            }
            Err(Error::RecordInvalid(errors)) => {
                c.render_status(422, "registrations/new", context! { user => &user, errors => errors.to_json() })
            }
            Err(e) => Err(e),
        }
    }
}
