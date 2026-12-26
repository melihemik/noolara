use crate::models::Comment;
use noolara::prelude::*;

pub struct CommentsMailer;

impl CommentsMailer {
    /// Tell the author of a post what somebody has to say about it. The subject is in
    /// `config/locales`, and takes `title` from here. An answer goes to `RepliesMailbox`.
    pub fn new_comment(comment: &Comment) -> Result<Mail> {
        let post = comment.post.required()?;
        let data = context! { comment, post, title => post.title, author => comment.user.required()?.name };
        let domain: String = App::current()?.config().get("replies.domain").unwrap_or_default();
        let mail = Mail::render("comments_mailer/new_comment", data)?.to(&post.user.required()?.email_address);
        Ok(mail.reply_to(format!("Blog <replies+{}@{domain}>", comment.reply_token)))
    }
}
