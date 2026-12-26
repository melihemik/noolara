//! Mails on their way through a mailbox.

use super::message::{Message, has_header, normal_id, shown};
use super::records::InboundEmail;
use crate::app::App;
use crate::error::{Error, Result};
use crate::http::Params;
use crate::mailer::Mail;
use crate::record::Db;
use crate::rich_text::{Embeddable, RichText};
use crate::support::html::{Node, parse, write};
use std::collections::HashMap;
use std::ops::Deref;

/// What a [mailbox](super::Mailbox) gets. It knows everything that the [`Message`] does:
/// `mail.from()`, `mail.subject()`, `mail.text()`.
#[derive(Clone)]
pub struct IncomingMail {
    pub(super) app: App,
    pub(super) record: InboundEmail,
    pub(super) message: Message,
    pub(super) params: Params,
}

impl Deref for IncomingMail {
    type Target = Message;
    fn deref(&self) -> &Message {
        &self.message
    }
}

impl std::fmt::Debug for IncomingMail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IncomingMail").field("record", &self.record).field("params", &self.params).finish_non_exhaustive()
    }
}

impl IncomingMail {
    pub fn app(&self) -> &App {
        &self.app
    }

    pub fn db(&self) -> Result<&Db> {
        self.app.db()
    }

    /// The mail in the database.
    pub fn record(&self) -> &InboundEmail {
        &self.record
    }

    /// What a name in the address stands for: for a mailbox with the rule `reply+:token`, the
    /// `token` of a mail to `reply+k3m9@example.com` is `k3m9`.
    pub fn param(&self, name: &str) -> Option<String> {
        self.params.get_str(name)
    }

    pub fn params(&self) -> &Params {
        &self.params
    }

    /// Say that the mailbox doesn't want this mail. Nobody gets to know about it.
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # #[derive(Model, Debug, Clone, Default, Serialize)] struct Post { id: Id, token: String }
    /// # impl Model for Post {}
    /// # async fn process(mail: IncomingMail) -> Result<()> {
    /// let post = Post::find_by(mail.db()?, "token", mail.param("token")).await?;
    /// let post = post.ok_or_else(|| mail.bounce())?;
    /// # Ok(()) }
    /// ```
    ///
    /// This isn't a failure like other errors. What the mailbox has done until now stays.
    pub fn bounce(&self) -> Error {
        Error::Bounced(None)
    }

    /// The same, and tell the sender why (`bounce_with`). The answer goes to whoever has written
    /// the mail, unless it says something else:
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # #[derive(Model, Debug, Clone, Default, Serialize)] struct User { id: Id, email: String }
    /// # impl Model for User {}
    /// # async fn process(mail: IncomingMail) -> Result<()> {
    /// let Some(author) = User::find_by(mail.db()?, "email", mail.from()).await? else {
    ///     return Err(mail.bounce_with(Mail::render("mailboxes/unknown", context! { subject => mail.subject() })?));
    /// };
    /// # Ok(()) }
    /// ```
    ///
    /// [Programs](Message::is_automatic) get no answer. Everybody can write any sender into a mail,
    /// so better don't repeat what is in it: the answer may go to somebody who has never heard of
    /// the app.
    pub fn bounce_with(&self, mut answer: Mail) -> Error {
        if self.is_automatic() {
            log::debug!("Nobody would read an answer to this mail, so there is none");
            return Error::Bounced(None);
        }
        if answer.to.is_empty() {
            answer.to = self.answer().to;
        }
        self.refer_to(&mut answer);
        if !has_header(&answer, "Auto-Submitted") {
            answer.headers.push(("Auto-Submitted".into(), "auto-replied".into()));
        }
        Error::Bounced(Some(Box::new(answer)))
    }

    /// The mail as a [text](crate::rich_text) with its formatting, for a field [`HasRichText`].
    /// Pictures are where they are in the mail, and its other files are at the end.
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # #[derive(Model, Debug, Clone, Default, Serialize)] struct Article { id: Id, title: String, body: HasRichText }
    /// # impl Model for Article {}
    /// # async fn process(mail: IncomingMail) -> Result<()> {
    /// let mut article = Article { title: mail.subject().into(), ..Default::default() };
    /// article.body.set(mail.rich_text().await?);
    /// article.save(mail.db()?).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// [`HasRichText`]: crate::rich_text::HasRichText
    pub async fn rich_text(&self) -> Result<RichText> {
        let (storage, db) = (self.app.storage(), self.db()?);
        let (mut shown_files, mut others) = (HashMap::new(), Vec::new());
        for file in self.attachments() {
            let blob = storage.upload(db, file).await?;
            match file.content_id.as_deref().filter(|_| file.is_inline) {
                Some(id) => {
                    shown_files.insert(normal_id(id), parse(&blob.attachment_html()?));
                }
                None => others.push(blob),
            }
        }
        let mut nodes = shown(self.html());
        place(&mut nodes, &shown_files);
        let mut text = RichText::from(write(&nodes));
        for file in others {
            text.embed(&file)?;
        }
        text.load(db).await?;
        Ok(text)
    }
}

/// Put files where the HTML shows them: `<img src="cid:logo@example.com">`.
fn place(nodes: &mut Vec<Node>, files: &HashMap<String, Vec<Node>>) {
    let mut placed = Vec::with_capacity(nodes.len());
    for mut node in nodes.drain(..) {
        if let Node::Element(element) = &mut node {
            let id = element.get("src").and_then(|source| source.trim().strip_prefix("cid:").map(normal_id));
            if let Some(id) = id.filter(|_| element.name == "img") {
                placed.extend(files.get(&id).into_iter().flatten().cloned());
                continue;
            }
            place(&mut element.children, files);
        }
        placed.push(node);
    }
    *nodes = placed;
}
