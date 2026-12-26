//! ActionMailer: mails made of templates, and how they are delivered.
//!
//! ```no_run
//! use noolara::prelude::*;
//!
//! #[derive(Serialize)]
//! struct User { name: String, email: String }
//!
//! pub struct UserMailer;
//!
//! impl UserMailer {
//!     // app/views/user_mailer/welcome.html and app/views/user_mailer/welcome.text
//!     pub fn welcome(user: &User) -> noolara::Result<Mail> {
//!         Ok(Mail::render("user_mailer/welcome", context! { user })?.to(&user.email))
//!     }
//! }
//!
//! async fn create(c: Context) -> noolara::Result<Response> {
//!     let user = User { name: "Ada".into(), email: "ada@example.com".into() };
//!     UserMailer::welcome(&user)?.deliver_later().await?;
//!     Ok(c.redirect_to("/"))
//! }
//! ```
//!
//! # Templates
//!
//! One of them is enough. With both, whoever reads the mail sees the HTML, or the text if that is
//! all their program can show. They are put into `layouts/mailer.html` and `layouts/mailer.text`,
//! if there are such files. `welcome.tr.html` is the Turkish one.
//!
//! The subject is the translation of `user_mailer.welcome.subject`, where `%{name}` stands for a
//! variable of the template, or else the name of the template, here "Welcome". To write in another
//! language than that of the visitor, use [`in_locale`](crate::i18n::in_locale).
//!
//! Links need the name of the site, as there is no request to take it from: that is
//! `mailer.default_url_host`.
//!
//! # Delivery
//!
//! ```toml
//! [mailer]
//! default_from = "Blog <blog@example.com>"
//! default_url_host = "https://blog.example.com"
//! delivery_method = "smtp"    # or "log" (default), "file", "test" and "custom"
//!
//! [mailer.smtp]               # needs the feature `smtp`
//! host = "smtp.example.com"
//! port = 587
//! username = "blog"           # better in the credentials, as is the password
//! ```
//!
//! | | |
//! | --- | --- |
//! | `log` | only writes them to the log |
//! | `file` | adds them to `tmp/mails/ada@example.com` |
//! | `test` | keeps them for [`Mailer::deliveries`] |
//! | `custom` | gives them to [`Application::deliver_mail_with`](crate::app::Application::deliver_mail_with), for services with an API of their own |
//!
//! [`Mail::deliver_later`] is a job in the queue `mailers`. If the server can't be reached, it's
//! tried again up to ten times, over some hours. Mails that nobody will ever take aren't.
//!
//! # Previews
//!
//! In development, `/noolara/mailers` shows what mails look like:
//!
//! ```no_run
//! # use noolara::prelude::*;
//! # struct UserMailer;
//! # impl UserMailer { fn welcome(name: &str) -> noolara::Result<Mail> { Ok(Mail::new()) } }
//! # fn f(app: Application) -> Application {
//! app.mail_preview("user_mailer/welcome", |_app| async { UserMailer::welcome("Ada") })
//! # }
//! ```

mod address;
mod mail;
mod message;
pub(crate) mod preview;
mod smtp;

pub use address::address_with_name;
pub use mail::{Addresses, Attachment, Mail};

use crate::app::{App, AppInner};
use crate::config::{Config, MailerConfig};
use crate::error::{Error, Result};
use crate::jobs::{Job, Retry};
use crate::monitoring;
use crate::record::boxed;
use crate::routing::BoxFuture;
use crate::support::time::now;
use crate::support::{current, humanize};
use crate::view::to_value;
use address::Address;
use message::{Message, new_message_id};
use minijinja::value::ValueKind;
use preview::Preview;
use serde::{Deserialize, Serialize};
use serde_json::json;
use smtp::Smtp;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::Instant;
use tokio::io::AsyncWriteExt;

/// What happens to mails, see [the module](self).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeliveryMethod {
    #[default]
    Log,
    Test,
    File,
    Smtp,
    Custom,
}

type Interceptor = Box<dyn Fn(Mail) -> Option<Mail> + Send + Sync>;
type Observer = Box<dyn Fn(&Mail) + Send + Sync>;
type Delivery = Arc<dyn Fn(Mail) -> BoxFuture<Result<()>> + Send + Sync>;

/// What an app adds to the delivery of mails.
#[derive(Default)]
pub(crate) struct Hooks {
    pub interceptors: Vec<Interceptor>,
    pub observers: Vec<Observer>,
    pub delivery: Option<Delivery>,
    pub previews: Vec<Preview>,
}

/// The mails of an app: `app.mailer()`.
pub struct Mailer {
    app: Weak<AppInner>,
    settings: MailerConfig,
    file_location: PathBuf,
    method: Mutex<DeliveryMethod>,
    hooks: Hooks,
    smtp: OnceLock<Smtp>,
    deliveries: Mutex<Vec<Mail>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Mailer {
    /// Fails if mails can't be delivered with these settings.
    pub(crate) fn new(config: &Config, hooks: Hooks) -> Result<Self> {
        let settings = config.mailer.clone();
        let mailer = Mailer {
            app: Weak::new(),
            file_location: config.path(&settings.file_location),
            method: Mutex::new(settings.delivery_method),
            smtp: OnceLock::new(),
            deliveries: Mutex::default(),
            hooks,
            settings,
        };
        match mailer.delivery_method() {
            DeliveryMethod::Smtp => mailer.smtp().map(|_| ())?,
            DeliveryMethod::Custom if mailer.hooks.delivery.is_none() => return Err(no_delivery()),
            _ => {}
        }
        Ok(mailer)
    }

    pub(crate) fn of_app(self, app: Weak<AppInner>) -> Self {
        Mailer { app, ..self }
    }

    fn app(&self) -> Result<App> {
        App::upgrade(&self.app).ok_or_else(|| Error::msg("the app of this mailer has ended"))
    }

    fn smtp(&self) -> Result<&Smtp> {
        if let Some(smtp) = self.smtp.get() {
            return Ok(smtp);
        }
        if self.settings.smtp.host.is_empty() {
            return Err(Error::Config("mailer.smtp.host is missing".into()));
        }
        let smtp = Smtp::new(&self.settings.smtp)?;
        Ok(self.smtp.get_or_init(|| smtp))
    }

    pub fn delivery_method(&self) -> DeliveryMethod {
        *lock(&self.method)
    }

    /// Deliver mails in another way from now on, for tests and consoles.
    pub fn set_delivery_method(&self, method: DeliveryMethod) {
        *lock(&self.method) = method;
    }

    /// A mail from `app/views/user_mailer/welcome.html` and `welcome.text`, in the language of the
    /// current request or job. See [the module](self) for its layout and its subject.
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # async fn f(app: App) -> noolara::Result<()> {
    /// let mail = app.mailer().compose("user_mailer/welcome", context! { name => "Ada" })?;
    /// app.mailer().deliver(mail.to("ada@example.com")).await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// [`Mail::render`] does the same where there is a current app.
    pub fn compose<S: Serialize>(&self, template: &str, data: S) -> Result<Mail> {
        let app = self.app()?;
        let region = current::region_here().unwrap_or_else(|| app.region());
        let data = to_value(&data);
        let [html_body, text_body] = ["html", "text"].map(|format| app.views().render_mail(template, format, &data, &region));
        let locale = &region.locale;
        let (html_body, text_body) = (html_body?, text_body?);
        if html_body.is_none() && text_body.is_none() {
            let dir = app.views().views_dir().display();
            return Err(Error::MissingTemplate(format!("{template}.html or {template}.text in {dir}")));
        }

        let is_simple = |value: &minijinja::Value| matches!(value.kind(), ValueKind::String | ValueKind::Number);
        let names = data.try_iter().into_iter().flatten().filter(|_| data.kind() == ValueKind::Map);
        let variables =
            names.filter_map(|name| data.get_item(&name).ok().filter(is_simple).map(|value| (name.to_string(), value.to_string())));
        let variables: Vec<(String, String)> = variables.collect();
        let variables: Vec<(&str, &str)> = variables.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect();
        let subject = app.i18n().translate(locale, &format!("{}.subject", template.replace('/', ".")), &variables);
        let subject = subject.unwrap_or_else(|| humanize(template.rsplit('/').next().unwrap_or(template)));
        Ok(Mail { subject, html_body, text_body, ..Mail::new() })
    }

    /// The mail with everything that is needed to send it. Fails if it can't be sent.
    fn ready(&self, mut mail: Mail) -> Result<Mail> {
        if mail.from.trim().is_empty() {
            mail.from = self.settings.default_from.clone();
        }
        if mail.message_id.is_none()
            && let Some(author) = Address::parse_list(&mail.from)?.first()
        {
            // It stays the same if it's sent again, so that nobody gets it twice.
            mail.message_id = Some(new_message_id(author));
        }
        Message::new(&mail, now())?;
        Ok(mail)
    }

    /// Send a mail (`deliver_now`), and wait until it's gone.
    pub async fn deliver(&self, mail: Mail) -> Result<()> {
        let started = Instant::now();
        let mail = self.ready(mail)?;
        let subject = mail.subject.clone();
        let Some(mail) = self.hooks.interceptors.iter().try_fold(mail, |mail, intercept| intercept(mail)) else {
            log::info!("Mail {subject:?} was held back");
            return Ok(());
        };
        let message = Message::new(&mail, now())?;
        let delivered = boxed(self.hand_over(&mail, &message)).await;
        if let Ok(app) = self.app() {
            let Mail { subject, from, to, cc, bcc, message_id, .. } = &mail;
            monitoring::publish_in(&app, "deliver.mailer", started, delivered.as_ref().err(), || {
                json!({ "subject": subject, "from": from, "to": to, "cc": cc, "bcc": bcc, "message_id": message_id,
                        "delivery_method": self.delivery_method() })
            });
        }
        delivered?;
        let recipients: Vec<String> = message.recipients.iter().map(Address::mailbox).collect();
        log::info!("Delivered mail {subject:?} to {} ({:.1}ms)", recipients.join(", "), started.elapsed().as_secs_f64() * 1000.0);
        self.hooks.observers.iter().for_each(|observe| observe(&mail));
        Ok(())
    }

    async fn hand_over(&self, mail: &Mail, message: &Message) -> Result<()> {
        match self.delivery_method() {
            DeliveryMethod::Test => lock(&self.deliveries).push(mail.clone()),
            DeliveryMethod::Log => log::info!("{mail}"),
            DeliveryMethod::File => self.append_to_files(message).await?,
            DeliveryMethod::Smtp => self.smtp()?.send(message).await?,
            DeliveryMethod::Custom => self.hooks.delivery.as_ref().ok_or_else(no_delivery)?(mail.clone()).await?,
        }
        Ok(())
    }

    /// Send a mail in the background (`deliver_later`). Fails at once if it can't be sent, for
    /// example because of an address.
    pub async fn deliver_later(&self, mail: Mail) -> Result<()> {
        let job = DeliverMailJob::new(self.ready(mail)?);
        self.app()?.jobs().perform_later(job).await
    }

    async fn append_to_files(&self, message: &Message) -> Result<()> {
        tokio::fs::create_dir_all(&self.file_location).await?;
        for recipient in &message.recipients {
            let is_safe = |c: char| c.is_alphanumeric() || "@.-_+".contains(c);
            let name: String = recipient.mailbox().chars().map(|c| if is_safe(c) { c } else { '_' }).collect();
            let mut file = tokio::fs::OpenOptions::new().create(true).append(true).open(self.file_location.join(name)).await?;
            file.write_all(format!("{}\r\n\r\n", message.text).as_bytes()).await?;
            file.flush().await?;
        }
        Ok(())
    }

    /// The mails that were sent with the delivery method `test` (`ActionMailer::Base.deliveries`).
    pub fn deliveries(&self) -> Vec<Mail> {
        lock(&self.deliveries).clone()
    }

    pub fn clear_deliveries(&self) {
        lock(&self.deliveries).clear();
    }
}

fn no_delivery() -> Error {
    Error::Config("mailer.delivery_method = \"custom\" needs a function: Application::deliver_mail_with".into())
}

/// The job of [`Mail::deliver_later`]. Enqueue it yourself for another queue or priority:
/// `app.jobs().queue("urgent").perform_later(DeliverMailJob::new(mail))`.
#[derive(Debug, Serialize, Deserialize)]
pub struct DeliverMailJob {
    pub mail: Mail,
}

impl DeliverMailJob {
    pub fn new(mail: Mail) -> Self {
        DeliverMailJob { mail }
    }
}

impl Job for DeliverMailJob {
    fn job_name() -> String {
        "ActionMailer::MailDeliveryJob".into()
    }

    fn queue() -> &'static str {
        "mailers"
    }

    /// Some servers want to be asked again after half an hour.
    fn max_attempts() -> u32 {
        10
    }

    fn after_failure(error: &Error, attempt: u32) -> Retry {
        match error {
            Error::Undeliverable(_) => Retry::Never,
            _ if attempt < Self::max_attempts() => Retry::later(attempt),
            _ => Retry::Never,
        }
    }

    async fn perform(self, app: App) -> Result<()> {
        app.mailer().deliver(self.mail).await
    }
}
