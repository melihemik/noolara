use crate::models::User;
use noolara::prelude::*;

pub struct PasswordsMailer;

impl PasswordsMailer {
    /// How to choose a new password.
    pub fn reset(user: &User) -> Result<Mail> {
        let token = user.password_reset_token()?;
        Ok(Mail::render("passwords_mailer/reset", context! { user, token })?.to(&user.email_address))
    }
}
