use crate::models::Comment;
use noolara::prelude::*;

/// Answers to mails about comments. They become comments, too: `CommentsMailer` gives each of its
/// mails an address for that.
pub struct RepliesMailbox;

impl Mailbox for RepliesMailbox {
    async fn process(mail: IncomingMail) -> Result<()> {
        let db = mail.db()?;
        let answered = Comment::query().includes("post").where_eq("reply_token", mail.param("token")).first(db).await?;
        // Nobody wants to read that somebody is on holiday.
        let answered = answered.filter(|_| !mail.is_automatic()).ok_or_else(|| mail.bounce())?;
        let post = answered.post.required()?;
        // The mail can say whatever it wants about its sender. Only the author of the post has got
        // this address.
        let mut comment = Comment { post_id: answered.post_id, user_id: post.user_id, body: mail.own_text(), ..Default::default() };
        match comment.save(db).await {
            Err(Error::RecordInvalid(errors)) => {
                Err(mail.bounce_with(Mail::render("replies_mailbox/invalid", context! { errors, title => post.title })?))
            }
            saved => saved,
        }
    }
}
