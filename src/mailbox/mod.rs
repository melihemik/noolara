//! Mails that the app gets (Action Mailbox). A [`Mailbox`] says what to do with them, for example
//! to add answers to a discussion:
//!
//! ```
//! use noolara::prelude::*;
//! # #[derive(Model, Debug, Clone, Default, Serialize)] struct Post { id: Id, token: String }
//! # impl Model for Post {}
//! # #[derive(Model, Debug, Clone, Default, Serialize)] struct Comment { id: Id, post_id: Id, author: String, body: String }
//! # impl Model for Comment {}
//!
//! pub struct RepliesMailbox;
//!
//! impl Mailbox for RepliesMailbox {
//!     async fn process(mail: IncomingMail) -> Result<()> {
//!         let db = mail.db()?;
//!         let post = Post::find_by(db, "token", mail.param("token")).await?;
//!         let post = post.ok_or_else(|| mail.bounce())?;
//!         let comment = Comment { post_id: post.id, author: mail.from().address.clone(), body: mail.own_text(), ..Default::default() };
//!         Comment::create(db, comment).await?;
//!         Ok(())
//!     }
//! }
//!
//! # fn f(config: Config) -> Application {
//! Application::with_config(config).mailbox::<RepliesMailbox>("reply+:token@example.com")
//! # }
//! ```
//!
//! `noolara generate mailbox replies` writes one of these, with a test.
//!
//! # Which mail goes where
//!
//! The mailboxes are asked in the order in which the application has them, and the first one that
//! is right for a mail gets it:
//!
//! | Rule | Which mails |
//! |---|---|
//! | `"support@example.com"` | those to this address, in capital or small letters |
//! | `"support"` | the same for all domains |
//! | `"reply+:token@example.com"` | `mail.param("token")` is what is in this place |
//! | `"*@help.example.com"` | those to any address there |
//! | `["support", "help"]` | those for which one of several rules is right |
//! | `Regex::new(r"^\d+@")?` | those to an address that fits. Named groups are parameters |
//! | [`when`]`(\|mail\| mail.has_html())` | those for which the function says yes |
//! | `"*"` | all that are left |
//!
//! A mail to several addresses is delivered to each of them, and so it comes several times. If the
//! mail server tells which of them it is about this time, and there is a mailbox for this address,
//! the others don't matter.
//!
//! Mails that no mailbox wants are [bounced](records::Status::Bounced): they are kept, and nothing
//! else happens. Mail programs may change capital letters in addresses to small ones, so don't use
//! both in tokens.
//!
//! # What to do with a mail
//!
//! An [`IncomingMail`] knows what is in the [`Message`]: [`from`](Message::from),
//! [`subject`](Message::subject), [`text`](Message::text),
//! [`attachments`](Message::attachments) and more. [`own_text`](Message::own_text) is for answers:
//! mail programs add the mail that they answer, and here it's left out.
//! [`rich_text`](IncomingMail::rich_text) is for fields with formatting and pictures.
//!
//! * [`mail.bounce()`](IncomingMail::bounce) is the error for mails that the mailbox doesn't want,
//!   [`mail.bounce_with(..)`](IncomingMail::bounce_with) the same with an answer.
//! * [`mail.answer()`](Message::answer) begins an answer to the sender.
//! * Any other error means that the mailbox has failed. It's reported like that of a job, and
//!   `cargo run -- jobs:retry` gives the mail to the mailbox again.
//!
//! **Everybody can write any sender into a mail**, so [`from`](Message::from) is no proof of
//! anything. Whoever should be allowed to do something needs an address that others can't guess,
//! such as one with a token.
//!
//! # Where mails come from
//!
//! They are stored first, and a [job](crate::jobs) gives them to the mailboxes. The same mail isn't
//! taken twice. There are several ways, for all of which the app needs a database and a
//! [storage](crate::storage).
//!
//! ## A service on the Internet
//!
//! It sends the mails to a URL of the app. `[mailbox] ingress` says which one it is, and `secret`
//! belongs into the credentials (`cargo run -- credentials:edit`):
//!
//! ```toml
//! [mailbox]
//! ingress = "postmark"
//! ```
//!
//! | `ingress` | URL | `secret` |
//! |---|---|---|
//! | `postmark` | `https://mail:SECRET@example.com/noolara/mailbox/postmark` | up to you. Check "Include raw email content in JSON payload" |
//! | `sendgrid` | `https://mail:SECRET@example.com/noolara/mailbox/sendgrid` | up to you. Check "POST the raw, full MIME message" |
//! | `mailgun` | `https://example.com/noolara/mailbox/mailgun/mime` | the "HTTP webhook signing key" |
//! | `mandrill` | `https://example.com/noolara/mailbox/mandrill` | the key of the webhook |
//! | `relay` | `https://mail:SECRET@example.com/noolara/mailbox/relay` | up to you. Takes the mail as it is, with the type `message/rfc822` |
//!
//! `cargo run -- secret` makes one up.
//!
//! ## A mail server on the same computer
//!
//! It runs `mailbox:receive`, which reads a mail from the standard input. For Postfix that's a
//! service in `master.cf`, with `transport_maps` or `virtual_transport` leading to it:
//!
//! ```text
//! blog  unix  -  n  n  -  -  pipe
//!   flags=DOR user=blog argv=/usr/bin/env NOOLARA_ENV=production NOOLARA_ROOT=/srv/blog /srv/blog/blog mailbox:receive
//! ```
//!
//! and `blog_destination_recipient_limit = 1` in `main.cf`. If something goes wrong, the mail server
//! tries again later.
//!
//! ## A mail server on another computer
//!
//! With `ingress = "relay"` it can send mails with curl, here from a pipe of Postfix, too:
//!
//! ```text
//! curl --silent --show-error --fail --user mail:SECRET --header "Content-Type: message/rfc822"
//!   --data-binary @- https://example.com/noolara/mailbox/relay || exit 75
//! ```
//!
//! ## You
//!
//! In development `/noolara/mailbox` has a form for writing mails to the app, and shows what has
//! become of them.
//!
//! # How long they are kept
//!
//! There may be private things in mails, so they are deleted 30 days after a mailbox has processed
//! them. That's `mailbox.keep_days`. What the mailbox has made of a mail stays, of course.
//!
//! # Tests
//!
//! ```no_run
//! # use noolara::prelude::*;
//! # use noolara::testing::TestClient;
//! # #[derive(Model, Debug, Clone, Default, Serialize)] struct Post { id: Id, token: String }
//! # impl Model for Post {}
//! # #[derive(Model, Debug, Clone, Default, Serialize)] struct Comment { id: Id, body: String }
//! # impl Model for Comment {}
//! # async fn f(client: TestClient) -> Result<()> {
//! let post: Post = client.fixture("first").await;
//! let mail = Mail::new().from("ada@example.com").to(format!("reply+{}@example.com", post.token)).text("I agree!");
//! let received = client.receive_mail(mail).await?;
//! assert!(received.is_delivered());
//! assert_eq!(Comment::query().last(client.db()).await?.unwrap().body, "I agree!");
//! # Ok(())
//! # }
//! ```
//!
//! [`receive_mail`](crate::testing::TestClient::receive_mail) also takes the source of a mail:
//! `include_str!("fixtures/reply.eml")`.

mod incoming;
mod ingress;
pub(crate) mod jobs;
mod message;
mod migrations;
mod mime;
mod pages;
mod quotes;
pub mod records;
mod rules;

pub use incoming::IncomingMail;
pub use ingress::Ingress;
pub use jobs::{IncinerationJob, RoutingJob};
pub use message::{Attachment, Message};
pub use migrations::migrations;
pub use mime::Address;
pub use records::{InboundEmail, Status};
pub use rules::{Rule, when};

use crate::app::{App, AppInner};
use crate::config::{Config, MailboxConfig};
use crate::controller::Target;
use crate::error::{Error, Result, catch_panic};
use crate::http::{Params, Request};
use crate::mailer::Mail;
use crate::monitoring;
use crate::record::{Db, Record};
use crate::routing::{BoxFuture, Handler};
use crate::security::sha256_hex;
use crate::storage::Attachable;
use crate::support::time::now;
use crate::support::unblock;
use bytes::Bytes;
use chrono::Duration;
use rules::Condition;
use serde_json::json;
use std::future::Future;
use std::sync::Weak;
use std::time::Instant;

/// Does something with the mails that it gets, see [the module](self).
pub trait Mailbox: Send + 'static {
    /// What to do with a mail.
    fn process(mail: IncomingMail) -> impl Future<Output = Result<()>> + Send;
}

/// Which mails a mailbox gets, and what it does with them.
struct Route {
    mailbox: String,
    condition: Condition,
    process: fn(IncomingMail) -> BoxFuture<Result<()>>,
}

/// The mailboxes of an application that is being put together.
#[derive(Default)]
pub(crate) struct Registry(Vec<Route>);

impl Registry {
    pub fn add<M: Mailbox>(&mut self, rule: Rule) -> Result<()> {
        let name = std::any::type_name::<M>();
        let name = name.rsplit("::").next().unwrap_or(name);
        let conditions = rule.conditions().map_err(|problem| Error::Config(format!("{name}: {problem}")))?;
        let process: fn(IncomingMail) -> BoxFuture<Result<()>> = |mail| Box::pin(M::process(mail));
        self.0.extend(conditions.into_iter().map(|condition| Route { mailbox: name.into(), condition, process }));
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// The mail server of an app: [`App::mailboxes`].
pub struct Mailboxes {
    routes: Vec<Route>,
    settings: MailboxConfig,
    app: Weak<AppInner>,
}

/// What can be [received](Mailboxes::receive): the source of a mail, or a [`Mail`].
pub trait IntoSource {
    /// `default_sender` is for a [`Mail`] that has none.
    fn into_source(self, default_sender: &str) -> Result<Bytes>;
}

macro_rules! sources {
    ($($type:ty: $convert:expr),+) => {
        $(impl IntoSource for $type {
            fn into_source(self, _: &str) -> Result<Bytes> {
                let convert: fn($type) -> Bytes = $convert;
                Ok(convert(self))
            }
        })+
    };
}

sources!(
    Bytes: |source| source,
    String: Bytes::from,
    Vec<u8>: Bytes::from,
    &str: |source| Bytes::copy_from_slice(source.as_bytes()),
    &[u8]: Bytes::copy_from_slice
);

impl<const N: usize> IntoSource for &[u8; N] {
    fn into_source(self, _: &str) -> Result<Bytes> {
        Ok(Bytes::copy_from_slice(self))
    }
}

impl IntoSource for Mail {
    fn into_source(mut self, default_sender: &str) -> Result<Bytes> {
        if self.from.trim().is_empty() {
            self.from = default_sender.into();
        }
        Ok(self.to_rfc822()?.into())
    }
}

impl Mailboxes {
    pub(crate) fn new(config: &Config, registry: Registry, app: Weak<AppInner>) -> Self {
        Mailboxes { routes: registry.0, settings: config.mailbox.clone(), app }
    }

    fn app(&self) -> Result<App> {
        App::upgrade(&self.app).ok_or_else(|| Error::msg("the app of these mailboxes has ended"))
    }

    /// Take a mail, and let its mailbox have it in the background. If the app has this one already,
    /// that's the one you get, and nothing happens.
    pub async fn receive(&self, mail: impl IntoSource) -> Result<InboundEmail> {
        self.store(mail, true).await.map(|(mail, _)| mail)
    }

    /// The same, but wait for the mailbox. If it fails, that's the error.
    pub async fn receive_now(&self, mail: impl IntoSource) -> Result<InboundEmail> {
        let (mut mail, is_new) = self.store(mail, false).await?;
        if is_new {
            self.route(&mut mail).await?;
        }
        Ok(mail)
    }

    /// Keep a mail, unless it's there already.
    async fn store(&self, mail: impl IntoSource, is_for_job: bool) -> Result<(InboundEmail, bool)> {
        let app = self.app()?;
        let db = app.db()?;
        let source = mail.into_source(&app.config().mailer.default_from)?;
        let read = source.clone();
        let identify = move || {
            let id = Message::parse_headers(&read).message_id().unwrap_or_default().chars().take(255).collect::<String>();
            (id, sha256_hex(&read))
        };
        let (message_id, message_checksum) = unblock(identify).await?;
        if let Some(known) = find(db, &message_id, &message_checksum).await? {
            log::info!("The mail #{} has come again", known.id);
            return Ok((known, false));
        }

        let jobs = app.jobs();
        let mut mail = InboundEmail { message_id: message_id.clone(), message_checksum: message_checksum.clone(), ..Default::default() };
        mail.raw_email
            .attach(Attachable::new("message.eml", source).with_content_type("message/rfc822").with_service(&self.settings.service));
        let stored = db
            .transaction(|tx| async move {
                mail.save(&tx).await?;
                if is_for_job {
                    jobs.perform_later(RoutingJob { mail_id: mail.id.required()? }).await?;
                }
                Ok(mail)
            })
            .await;
        match stored {
            Ok(mail) => {
                log::info!("Received the mail #{}", mail.id);
                Ok((mail, true))
            }
            // It has come twice at the same time.
            Err(error @ Error::RecordNotUnique(_)) => {
                find(db, &message_id, &message_checksum).await?.map(|known| (known, false)).ok_or(error)
            }
            Err(error) => Err(error),
        }
    }

    /// Give a mail to its mailbox, also if it has had it before. If the mailbox fails, that's an
    /// [`Error::Mailbox`].
    pub async fn route(&self, record: &mut InboundEmail) -> Result<()> {
        let app = self.app()?;
        let db = app.db()?;
        let message = record.message(db).await?;
        let Some((route, params)) = self.find_route(&message) else {
            log::warn!("There is no mailbox for the mail #{}", record.id);
            (record.status, record.mailbox) = (Status::Bounced, None);
            return record.save(db).await;
        };
        record.status = Status::Processing;
        record.mailbox = Some(route.mailbox.clone());
        record.save(db).await?;

        let started = Instant::now();
        let mail = IncomingMail { app: app.clone(), record: record.clone(), message, params };
        let processed = match app.ensure_scope(catch_panic((route.process)(mail))).await {
            Ok(()) => finish(&app, record, Status::Delivered, None).await,
            Err(Error::Bounced(answer)) => finish(&app, record, Status::Bounced, answer).await,
            Err(error) => Err(error),
        };
        let mut outcome = Ok(());
        if let Err(error) = processed {
            // Nobody knows what the mailbox has done before, so a job mustn't simply do it again.
            outcome = Err(Error::Mailbox(route.mailbox.clone(), Box::new(error)));
            if let Err(problem) = finish(&app, record, Status::Failed, None).await {
                monitoring::fault(Some(app.clone()), "mailbox", format!("The mail #{} should be marked as failed", record.id), &problem);
            }
        }
        let milliseconds = started.elapsed().as_secs_f64() * 1000.0;
        log::info!("{} is done with the mail #{}, which is {} ({milliseconds:.1}ms)", route.mailbox, record.id, record.status);
        monitoring::publish_in(
            &app,
            "process.mailbox",
            started,
            outcome.as_ref().err(),
            || json!({ "mailbox": route.mailbox, "id": *record.id, "status": record.status }),
        );
        outcome
    }

    /// The first mailbox that is right for a mail, with the parameters from its address.
    fn find_route(&self, mail: &Message) -> Option<(&Route, Params)> {
        let is_known = |addresses: &[&Address]| self.routes.iter().any(|route| route.condition.fits_address(addresses).is_some());
        let mut addresses: Vec<&Address> = mail.delivered_to().iter().collect();
        if !is_known(&addresses) {
            addresses = mail.recipients().collect();
        }
        self.routes.iter().find_map(|route| Some((route, route.condition.fits(mail, &addresses)?)))
    }

    /// Delete the mails that have been kept for long enough, and tell how many there were. That
    /// happens every night.
    pub async fn incinerate(&self) -> Result<u64> {
        let app = self.app()?;
        let db = app.db()?;
        let done = [Status::Delivered, Status::Failed, Status::Bounced];
        let end = now() - Duration::days(self.settings.keep_days.into());
        let mut count = 0;
        loop {
            let due = InboundEmail::query().where_in("status", done).where_lt("updated_at", end).order("id").limit(100);
            let due = due.all(db).await?;
            if due.is_empty() {
                return Ok(count);
            }
            for mail in due {
                mail.destroy(db).await?;
                count += 1;
            }
        }
    }

    /// Whether a request brings mails. They may be larger than other requests, and nothing of what
    /// is in them may get into the log.
    pub(crate) fn receives(&self, request: &Request) -> bool {
        request.method == "POST" && self.settings.ingress.is_some_and(|ingress| ingress.path() == request.path)
    }

    /// How large such a request may be. Those who don't know the password have to be brief.
    pub(crate) fn limit_for(&self, request: &Request) -> Option<usize> {
        let ingress = self.settings.ingress.filter(|_| self.receives(request))?;
        ingress.is_allowed(request, &self.settings).then_some(self.settings.max_megabytes << 20)
    }

    /// What answers a request that is about mails.
    pub(crate) fn find(&self, request: &Request) -> Option<(Target, Handler)> {
        let found = match self.settings.ingress.filter(|ingress| ingress.path() == request.path) {
            Some(ingress) => ingress.answer(request),
            None => pages::find(request).filter(|_| self.settings.pages),
        };
        let (action, handler) = found?;
        Some((Target { controller: "noolara/mailbox".into(), action: action.into(), ..Default::default() }, handler))
    }
}

async fn find(db: &Db, message_id: &str, checksum: &str) -> Result<Option<InboundEmail>> {
    InboundEmail::query().where_eq("message_id", message_id).where_eq("message_checksum", checksum).first(db).await
}

/// Remember what has become of a mail, and send the answer.
async fn finish(app: &App, record: &mut InboundEmail, status: Status, answer: Option<Box<Mail>>) -> Result<()> {
    app.db()?
        .transaction(|tx| async move {
            record.status = status;
            record.save(&tx).await?;
            match answer {
                Some(answer) => app.mailer().deliver_later(*answer).await,
                None => Ok(()),
            }
        })
        .await
}
