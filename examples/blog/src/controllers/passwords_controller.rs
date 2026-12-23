use crate::mailers::PasswordsMailer;
use crate::models::User;
use noolara::prelude::*;

/// A new password for those who forgot theirs.
pub struct PasswordsController;

impl Controller for PasswordsController {}

impl Resource for PasswordsController {
    /// GET /passwords/new
    async fn new(c: Context) -> Result<Response> {
        c.render("new", context! {})
    }

    /// POST /passwords. The answer doesn't tell whether there is such a user.
    async fn create(c: Context) -> Result<Response> {
        if c.rate_limit(10, 3.minutes()).await.is_err() {
            return Ok(c.redirect_to(c.path_for("new_password", &[])?).alert(c.t("sessions.too_many")));
        }
        let email = c.param("email_address").unwrap_or_default();
        if let Some(user) = User::find_by(c.db()?, "email_address", email).await? {
            PasswordsMailer::reset(&user)?.deliver_later().await?;
        }
        Ok(c.redirect_to(c.path_for("new_session", &[])?).notice(c.t(".done")))
    }

    /// GET /passwords/:token/edit
    async fn edit(c: Context) -> Result<Response> {
        let user = find_user(&c).await?;
        c.render("edit", context! { user, token => c.param("token") })
    }

    /// PATCH /passwords/:token
    async fn update(c: Context) -> Result<Response> {
        let mut user = find_user(&c).await?;
        let params = c.params().expect("user", &["password", "password_confirmation"])?;
        match user.update(c.db()?, &params).await {
            Ok(()) => {
                // Whoever knew the old one is signed out.
                user.sessions().destroy_all(c.db()?).await?;
                Ok(c.redirect_to(c.path_for("new_session", &[])?).notice(c.t(".done")))
            }
            Err(Error::RecordInvalid(errors)) => c.render_status(422, "edit", context! { user, errors, token => c.param("token") }),
            Err(e) => Err(e),
        }
    }
}

/// The user who got the mail with this token.
async fn find_user(c: &Context) -> Result<User> {
    let token = c.param("token").unwrap_or_default();
    match User::find_by_password_reset_token(c.db()?, &token).await? {
        Some(user) => Ok(user),
        None => {
            let page = c.path_for("new_password", &[])?;
            Err(Error::halt(c.redirect_to(page).alert(c.t("passwords.wrong"))))
        }
    }
}
