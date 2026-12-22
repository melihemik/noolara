use noolara::prelude::*;

pub struct NotificationMailer;

impl NotificationMailer {
    /// Send it with `NotificationMailer::comment_created("to@example.org")?.deliver_later().await?`. Its subject is the
    /// translation of `notification_mailer.comment_created.subject`, or "Comment created".
    pub fn comment_created(to: &str) -> noolara::Result<Mail> {
        let greeting = "Hi";
        Ok(Mail::render("notification_mailer/comment_created", context! { greeting })?.to(to))
    }
}
