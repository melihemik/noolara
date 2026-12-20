//! ActionMailer: compose mails from `app/views/<mailer>/<action>.{html,text}`
//! templates (inside `layouts/mailer`) and deliver them via `log`, `test`, `file`
//! or `smtp` (feature `smtp`).
//!
//! ```no_run
//! use noolara::prelude::*;
//!
//! async fn welcome(app: &App, email: &str, name: &str) -> noolara::Result<()> {
//!     let mail = app
//!         .mailer()
//!         .compose(app, "user_mailer/welcome", context! { name })?
//!         .to(email)
//!         .subject("Welcome!");
//!     app.mailer().deliver_later(app, mail).await
//! }
//! ```

use crate::app::App;
use crate::config::{Config, SmtpConfig};
use crate::error::{Error, Result};
use crate::jobs::Job;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Mutex;

/// A file attached to a mail.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Attachment {
    pub filename: String,
    pub content_type: String,
    pub data: Vec<u8>,
}

/// An email message.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Mail {
    pub from: String,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub reply_to: Option<String>,
    pub subject: String,
    pub text_body: Option<String>,
    pub html_body: Option<String>,
    pub headers: Vec<(String, String)>,
    pub attachments: Vec<Attachment>,
}

impl Mail {
    pub fn new() -> Self {
        Mail::default()
    }
    pub fn from(mut self, from: impl Into<String>) -> Self {
        self.from = from.into();
        self
    }
    pub fn to(mut self, to: impl Into<String>) -> Self {
        self.to.push(to.into());
        self
    }
    pub fn cc(mut self, cc: impl Into<String>) -> Self {
        self.cc.push(cc.into());
        self
    }
    pub fn bcc(mut self, bcc: impl Into<String>) -> Self {
        self.bcc.push(bcc.into());
        self
    }
    pub fn reply_to(mut self, reply_to: impl Into<String>) -> Self {
        self.reply_to = Some(reply_to.into());
        self
    }
    pub fn subject(mut self, subject: impl Into<String>) -> Self {
        self.subject = subject.into();
        self
    }
    pub fn text(mut self, body: impl Into<String>) -> Self {
        self.text_body = Some(body.into());
        self
    }
    pub fn html(mut self, body: impl Into<String>) -> Self {
        self.html_body = Some(body.into());
        self
    }
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }
    /// `attachments["invoice.pdf"] = data`
    pub fn attach(mut self, filename: impl Into<String>, content_type: impl Into<String>, data: impl Into<Vec<u8>>) -> Self {
        self.attachments.push(Attachment { filename: filename.into(), content_type: content_type.into(), data: data.into() });
        self
    }

    /// The best body for display (text, or HTML with tags stripped).
    pub fn body_text(&self) -> String {
        match (&self.text_body, &self.html_body) {
            (Some(t), _) => t.clone(),
            (None, Some(h)) => crate::support::strip_tags(h),
            _ => String::new(),
        }
    }

    fn validate(&self) -> Result<()> {
        if self.to.is_empty() && self.cc.is_empty() && self.bcc.is_empty() {
            return Err(Error::msg("mail has no recipients"));
        }
        for addr in self.to.iter().chain(&self.cc).chain(&self.bcc).chain(std::iter::once(&self.from)) {
            if addr.contains('\n') || addr.contains('\r') {
                return Err(Error::msg("invalid mail address"));
            }
        }
        if self.subject.contains('\n') || self.subject.contains('\r') {
            return Err(Error::msg("invalid subject"));
        }
        Ok(())
    }

    /// Render as an RFC 5322 message (used by the `file` and `log` methods).
    pub fn to_rfc822(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("From: {}\r\n", self.from));
        if !self.to.is_empty() {
            out.push_str(&format!("To: {}\r\n", self.to.join(", ")));
        }
        if !self.cc.is_empty() {
            out.push_str(&format!("Cc: {}\r\n", self.cc.join(", ")));
        }
        if let Some(r) = &self.reply_to {
            out.push_str(&format!("Reply-To: {r}\r\n"));
        }
        out.push_str(&format!("Subject: {}\r\n", self.subject));
        out.push_str(&format!("Date: {}\r\n", chrono::Utc::now().to_rfc2822()));
        out.push_str("MIME-Version: 1.0\r\n");
        for (k, v) in &self.headers {
            out.push_str(&format!("{k}: {v}\r\n"));
        }
        let boundary = format!("--==noolara{}", crate::support::secure_random_hex(8));
        match (&self.text_body, &self.html_body) {
            (Some(t), Some(h)) => {
                out.push_str(&format!("Content-Type: multipart/alternative; boundary=\"{boundary}\"\r\n\r\n"));
                out.push_str(&format!("--{boundary}\r\nContent-Type: text/plain; charset=UTF-8\r\n\r\n{t}\r\n"));
                out.push_str(&format!("--{boundary}\r\nContent-Type: text/html; charset=UTF-8\r\n\r\n{h}\r\n"));
                out.push_str(&format!("--{boundary}--\r\n"));
            }
            (None, Some(h)) => out.push_str(&format!("Content-Type: text/html; charset=UTF-8\r\n\r\n{h}\r\n")),
            (t, None) => out.push_str(&format!("Content-Type: text/plain; charset=UTF-8\r\n\r\n{}\r\n", t.clone().unwrap_or_default())),
        }
        for a in &self.attachments {
            out.push_str(&format!("[attachment: {} ({}, {} bytes)]\r\n", a.filename, a.content_type, a.data.len()));
        }
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryMethod {
    Log,
    Test,
    File,
    Smtp,
}

impl DeliveryMethod {
    pub fn parse(s: &str) -> DeliveryMethod {
        match s {
            "test" => DeliveryMethod::Test,
            "file" => DeliveryMethod::File,
            "smtp" => DeliveryMethod::Smtp,
            _ => DeliveryMethod::Log,
        }
    }
}

/// The app's mail delivery service.
pub struct Mailer {
    method: Mutex<DeliveryMethod>,
    deliveries: Mutex<Vec<Mail>>,
    default_from: String,
    file_location: PathBuf,
    #[allow(dead_code)]
    smtp: SmtpConfig,
    pub default_url_host: String,
}

impl Mailer {
    pub(crate) fn new(config: &Config) -> Self {
        Mailer {
            method: Mutex::new(DeliveryMethod::parse(&config.mailer.delivery_method)),
            deliveries: Mutex::new(Vec::new()),
            default_from: config.mailer.default_from.clone(),
            file_location: config.path(&config.mailer.file_location),
            smtp: config.mailer.smtp.clone(),
            default_url_host: config.mailer.default_url_host.clone(),
        }
    }

    pub fn delivery_method(&self) -> DeliveryMethod {
        *self.method.lock().unwrap()
    }

    pub fn set_delivery_method(&self, method: DeliveryMethod) {
        *self.method.lock().unwrap() = method;
    }

    /// A new mail with the default `from`.
    pub fn mail(&self) -> Mail {
        Mail::new().from(self.default_from.clone())
    }

    /// Render `<template>.html` and/or `<template>.text` (each inside `layouts/mailer`)
    /// into a new mail. At least one of them must exist.
    pub fn compose<S: Serialize>(&self, app: &App, template: &str, data: S) -> Result<Mail> {
        self.compose_with_locale(app, template, data, app.i18n().default_locale())
    }

    pub fn compose_with_locale<S: Serialize>(&self, app: &App, template: &str, data: S, locale: &str) -> Result<Mail> {
        let views = app.views();
        let mut mail = self.mail();
        let html_name = format!("{template}.html");
        let text_name = format!("{template}.text");
        if views.template_exists(&html_name) {
            mail.html_body = Some(views.render_standalone(template, "html", &data, Some("mailer"), locale)?);
        }
        if views.template_exists(&text_name) {
            mail.text_body = Some(views.render_standalone(template, "text", &data, Some("mailer"), locale)?);
        }
        if mail.html_body.is_none() && mail.text_body.is_none() {
            return Err(Error::MissingTemplate(format!("{html_name} or {text_name}")));
        }
        Ok(mail)
    }

    /// `deliver_now`.
    pub async fn deliver(&self, mail: Mail) -> Result<()> {
        mail.validate()?;
        match self.delivery_method() {
            DeliveryMethod::Test => self.deliveries.lock().unwrap().push(mail),
            DeliveryMethod::Log => {
                log::info!("Delivered mail to {} ({})\n{}", mail.to.join(", "), mail.subject, mail.to_rfc822());
            }
            DeliveryMethod::File => {
                std::fs::create_dir_all(&self.file_location)?;
                for to in mail.to.iter().chain(&mail.cc).chain(&mail.bcc) {
                    let safe: String = to.chars().map(|c| if c.is_ascii_alphanumeric() || "@.-_".contains(c) { c } else { '_' }).collect();
                    let path = self.file_location.join(safe);
                    use std::io::Write;
                    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
                    f.write_all(mail.to_rfc822().as_bytes())?;
                    f.write_all(b"\r\n")?;
                }
            }
            DeliveryMethod::Smtp => self.deliver_smtp(&mail).await?,
        }
        Ok(())
    }

    /// `deliver_later`: deliver through the job queue.
    pub async fn deliver_later(&self, app: &App, mail: Mail) -> Result<()> {
        mail.validate()?;
        app.jobs().perform_later(DeliverMailJob { mail }).await
    }

    /// Mails delivered with the `test` method (`ActionMailer::Base.deliveries`).
    pub fn deliveries(&self) -> Vec<Mail> {
        self.deliveries.lock().unwrap().clone()
    }

    pub fn clear_deliveries(&self) {
        self.deliveries.lock().unwrap().clear();
    }

    #[cfg(feature = "smtp")]
    async fn deliver_smtp(&self, mail: &Mail) -> Result<()> {
        use lettre::message::{Attachment as LAttachment, Mailbox, MultiPart, SinglePart, header::ContentType};
        use lettre::transport::smtp::authentication::Credentials;
        use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};

        let parse = |s: &str| s.parse::<Mailbox>().map_err(|e| Error::msg(format!("invalid address {s}: {e}")));
        let mut b = Message::builder().from(parse(&mail.from)?).subject(mail.subject.clone());
        for t in &mail.to {
            b = b.to(parse(t)?);
        }
        for t in &mail.cc {
            b = b.cc(parse(t)?);
        }
        for t in &mail.bcc {
            b = b.bcc(parse(t)?);
        }
        if let Some(r) = &mail.reply_to {
            b = b.reply_to(parse(r)?);
        }
        let body = match (&mail.text_body, &mail.html_body) {
            (Some(t), Some(h)) => MultiPart::alternative_plain_html(t.clone(), h.clone()),
            (None, Some(h)) => MultiPart::mixed().singlepart(SinglePart::html(h.clone())),
            (t, None) => MultiPart::mixed().singlepart(SinglePart::plain(t.clone().unwrap_or_default())),
        };
        let mut body = MultiPart::mixed().multipart(body);
        for a in &mail.attachments {
            let ct = ContentType::parse(&a.content_type).unwrap_or(ContentType::TEXT_PLAIN);
            body = body.singlepart(LAttachment::new(a.filename.clone()).body(a.data.clone(), ct));
        }
        let message = b.multipart(body).map_err(|e| Error::msg(e.to_string()))?;
        let s = &self.smtp;
        let mut transport = match s.security.as_str() {
            "none" => AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&s.host),
            "tls" => AsyncSmtpTransport::<Tokio1Executor>::relay(&s.host).map_err(|e| Error::msg(e.to_string()))?,
            _ => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&s.host).map_err(|e| Error::msg(e.to_string()))?,
        }
        .port(s.port);
        if let (Some(u), Some(p)) = (&s.username, &s.password) {
            transport = transport.credentials(Credentials::new(u.clone(), p.clone()));
        }
        transport.build().send(message).await.map_err(|e| Error::msg(format!("SMTP delivery failed: {e}")))?;
        Ok(())
    }

    #[cfg(not(feature = "smtp"))]
    async fn deliver_smtp(&self, _mail: &Mail) -> Result<()> {
        Err(Error::Config("SMTP delivery needs the `smtp` cargo feature".into()))
    }
}

/// The job used by [`Mailer::deliver_later`].
#[derive(Serialize, Deserialize)]
pub struct DeliverMailJob {
    pub mail: Mail,
}

impl Job for DeliverMailJob {
    fn job_name() -> String {
        "ActionMailer::MailDeliveryJob".into()
    }
    fn queue() -> &'static str {
        "mailers"
    }
    async fn perform(self, app: App) -> Result<()> {
        app.mailer().deliver(self.mail).await
    }
}
