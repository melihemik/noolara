use noolara::prelude::*;

pub struct NotificationMailer;

impl NotificationMailer {
    /// Deliver with `app.mailer().deliver_later(&app, NotificationMailer::comment_created(&app, "to@example.org")?).await`.
    pub fn comment_created(app: &App, to: &str) -> noolara::Result<Mail> {
        let greeting = "Hi";
        Ok(app.mailer().compose(app, "notification_mailer/comment_created", context! { greeting })?.to(to).subject("Comment created"))
    }
}
