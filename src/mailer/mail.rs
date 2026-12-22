//! What is in a mail.

use super::message::Message;
use super::{DeliverMailJob, Mailer};
use crate::app::App;
use crate::error::Result;
use crate::http::mime_for_path;
use crate::jobs::Enqueue;
use crate::support::number::number_to_human_size;
use crate::support::strip_tags;
use crate::support::time::now;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;

/// A mail.
///
/// ```no_run
/// # use noolara::prelude::*;
/// # async fn f(invoice: Vec<u8>, logo: Vec<u8>) -> noolara::Result<()> {
/// Mail::new()
///     .to("Ada Lovelace <ada@example.com>")
///     .bcc(["accounts@example.com", "archive@example.com"])
///     .subject("Your invoice")
///     .html("<img src=\"cid:logo.png\"><p>Thank you!</p>")
///     .attach_inline("logo.png", logo)
///     .attach("invoice.pdf", invoice)
///     .deliver_later()
///     .await?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Mail {
    /// `Ada <ada@example.com>`. If it's empty when the mail is delivered, `mailer.default_from`
    /// takes its place.
    pub from: String,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    /// They get the mail as well, but the others don't see that.
    pub bcc: Vec<String>,
    pub reply_to: Option<String>,
    /// The address for notices that the mail couldn't be delivered, if it isn't the sender's.
    pub return_path: Option<String>,
    pub subject: String,
    pub text_body: Option<String>,
    pub html_body: Option<String>,
    /// More headers: `("List-Unsubscribe", "<https://example.com/unsubscribe>")`.
    pub headers: Vec<(String, String)>,
    pub attachments: Vec<Attachment>,
    /// Made up when it's delivered, unless there is one.
    pub message_id: Option<String>,
}

/// A file in a mail.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Attachment {
    pub filename: String,
    pub content_type: String,
    #[serde(with = "base64_data")]
    pub data: Vec<u8>,
    /// Shown in the text, where `cid:` and the name of the file stand for its address.
    #[serde(default)]
    pub is_inline: bool,
}

/// One mail address or several: `"ada@example.com"`, `"Ada <ada@example.com>, joe@example.com"`,
/// or a list of those.
pub trait Addresses {
    fn into_list(self) -> Vec<String>;
}

impl Addresses for &str {
    fn into_list(self) -> Vec<String> {
        vec![self.to_string()]
    }
}

impl Addresses for String {
    fn into_list(self) -> Vec<String> {
        vec![self]
    }
}

impl Addresses for &String {
    fn into_list(self) -> Vec<String> {
        vec![self.clone()]
    }
}

impl<T: Into<String>> Addresses for Vec<T> {
    fn into_list(self) -> Vec<String> {
        self.into_iter().map(Into::into).collect()
    }
}

impl<T: Into<String>, const N: usize> Addresses for [T; N] {
    fn into_list(self) -> Vec<String> {
        self.into_iter().map(Into::into).collect()
    }
}

impl<T: Into<String> + Clone> Addresses for &[T] {
    fn into_list(self) -> Vec<String> {
        self.iter().cloned().map(Into::into).collect()
    }
}

impl Mail {
    pub fn new() -> Self {
        Mail::default()
    }

    /// A mail from templates, in the language of the current request or job, see
    /// [`Mailer::compose`].
    pub fn render<S: Serialize>(template: &str, data: S) -> Result<Mail> {
        App::current()?.mailer().compose(template, data)
    }

    pub fn from(mut self, from: impl Into<String>) -> Self {
        self.from = from.into();
        self
    }

    pub fn to(mut self, to: impl Addresses) -> Self {
        self.to.extend(to.into_list());
        self
    }

    pub fn cc(mut self, cc: impl Addresses) -> Self {
        self.cc.extend(cc.into_list());
        self
    }

    pub fn bcc(mut self, bcc: impl Addresses) -> Self {
        self.bcc.extend(bcc.into_list());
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

    /// `attachments["invoice.pdf"] = data`. What kind of file it is follows from its name.
    pub fn attach(self, filename: &str, data: impl Into<Vec<u8>>) -> Self {
        self.attach_as(filename, mime_for_path(filename), data)
    }

    pub fn attach_as(mut self, filename: &str, content_type: &str, data: impl Into<Vec<u8>>) -> Self {
        let (filename, content_type) = (filename.to_string(), content_type.to_string());
        self.attachments.push(Attachment { filename, content_type, data: data.into(), is_inline: false });
        self
    }

    /// Attach a picture that the HTML shows: `<img src="cid:logo.png">`
    /// (`attachments.inline["logo.png"] = data`).
    pub fn attach_inline(self, filename: &str, data: impl Into<Vec<u8>>) -> Self {
        let mut mail = self.attach(filename, data);
        if let Some(attachment) = mail.attachments.last_mut() {
            attachment.is_inline = true;
        }
        mail
    }

    /// All who get it.
    pub fn recipients(&self) -> impl Iterator<Item = &str> {
        self.to.iter().chain(&self.cc).chain(&self.bcc).map(String::as_str)
    }

    /// The text, or that of the HTML if there is no other.
    pub fn body_text(&self) -> String {
        match (&self.text_body, &self.html_body) {
            (Some(text), _) => text.clone(),
            (None, Some(html)) => strip_tags(html),
            (None, None) => String::new(),
        }
    }

    /// The mail the way it's sent, for services that want it like that (RFC 5322). Fails if
    /// something is wrong with an address or a header.
    pub fn to_rfc822(&self) -> Result<String> {
        Ok(Message::new(self, now())?.text)
    }

    /// Send it (`deliver_now`), as [`Mailer::deliver`] does.
    pub async fn deliver_now(self) -> Result<()> {
        App::current()?.mailer().deliver(self).await
    }

    /// Send it in the background, as [`Mailer::deliver_later`] does.
    pub async fn deliver_later(self) -> Result<()> {
        App::current()?.mailer().deliver_later(self).await
    }

    /// `deliver_later(wait: 5.minutes)`
    pub async fn deliver_in(self, wait: Duration) -> Result<()> {
        self.deliver_at(now() + wait).await
    }

    /// `deliver_later(wait_until: time)`
    pub async fn deliver_at(self, time: DateTime<Utc>) -> Result<()> {
        let app = App::current()?;
        let (jobs, mailer): (Enqueue, &Mailer) = (app.jobs().wait_until(time), app.mailer());
        jobs.perform_later(DeliverMailJob::new(mailer.ready(self)?)).await
    }
}

/// The mail for people, as in the log.
impl fmt::Display for Mail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (name, value) in self.summary() {
            writeln!(f, "{name}: {value}")?;
        }
        write!(f, "\n{}", self.body_text().trim_end())
    }
}

impl Mail {
    /// What there is besides the text.
    pub(super) fn summary(&self) -> Vec<(&str, String)> {
        let files = self.attachments.iter().map(|file| format!("{} ({})", file.filename, number_to_human_size(file.data.len() as u64)));
        let mut lines = vec![
            ("From", self.from.clone()),
            ("Reply-To", self.reply_to.clone().unwrap_or_default()),
            ("To", self.to.join(", ")),
            ("Cc", self.cc.join(", ")),
            ("Bcc", self.bcc.join(", ")),
            ("Subject", self.subject.clone()),
        ];
        lines.extend(self.headers.iter().map(|(name, value)| (name.as_str(), value.clone())));
        lines.push(("Attachments", files.collect::<Vec<_>>().join(", ")));
        lines.retain(|(_, value)| !value.is_empty());
        lines
    }
}

/// Files are kept as Base64 in the queue, not as lists of numbers.
mod base64_data {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(data: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(data))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        STANDARD.decode(String::deserialize(deserializer)?).map_err(D::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_a_job() {
        let mail =
            Mail::new().to(["a@x.com", "b@x.com"]).to("c@x.com").subject("Ğ").attach("a.pdf", vec![0, 255]).attach_inline("b.png", "x");
        let json = serde_json::to_string(&mail).unwrap();
        assert!(json.contains(r#""data":"AP8=""#), "{json}");
        assert_eq!(serde_json::from_str::<Mail>(&json).unwrap(), mail);
        assert_eq!(mail.attachments.iter().map(|a| a.is_inline).collect::<Vec<_>>(), [false, true]);
        assert_eq!(serde_json::from_str::<Mail>(r#"{"to": ["a@x.com"]}"#).unwrap(), Mail::new().to("a@x.com"));
    }

    #[test]
    fn for_people() {
        let mail = Mail::new().from("a@x.com").to("b@x.com").bcc("c@x.com").subject("Hi").html("<p>Tom &amp; Jerry</p>\n");
        let mail = mail.attach("a.pdf", vec![0; 1500]).header("X-Campaign", "winter");
        let expected =
            "From: a@x.com\nTo: b@x.com\nBcc: c@x.com\nSubject: Hi\nX-Campaign: winter\nAttachments: a.pdf (1.46 KB)\n\nTom & Jerry";
        assert_eq!(mail.to_string(), expected);
    }
}
