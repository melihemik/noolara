//! Mails. `cargo run -- generate mailer` adds more.

mod comments_mailer;
mod passwords_mailer;

pub use comments_mailer::CommentsMailer;
pub use passwords_mailer::PasswordsMailer;

use crate::models::{Comment, User};
use noolara::prelude::*;

/// Examples of all mails, which are at `/noolara/mailers` in development.
pub fn register(app: Application) -> Application {
    app.mail_preview("passwords_mailer/reset", |app| async move { PasswordsMailer::reset(&User::query().first_or_err(app.db()?).await?) })
        .mail_preview("comments_mailer/new_comment", |app| async move {
            CommentsMailer::new_comment(&Comment::query().includes("user, post.user").first_or_err(app.db()?).await?)
        })
    // noolara:mailers
}
