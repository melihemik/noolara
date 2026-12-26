//! Mails that a mail server or a service sends with HTTP.

use super::mime::from_hex_after;
use crate::config::MailboxConfig;
use crate::controller::Context;
use crate::error::{Error, Result};
use crate::http::{Request, Response};
use crate::routing::{Handler, handler};
use crate::security::secure_compare;
use crate::support::time::now;
use crate::support::unblock;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use hmac::{Hmac, Mac};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::Sha256;
use std::collections::BTreeMap;

/// For how many seconds a signature is valid.
const SIGNED_FOR: i64 = 120;

/// Who sends mails to the app, see [where mails come from](super#where-mails-come-from).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Ingress {
    /// A mail server, or whoever knows the password.
    Relay,
    Postmark,
    Sendgrid,
    Mailgun,
    Mandrill,
}

impl Ingress {
    fn name(self) -> &'static str {
        match self {
            Ingress::Relay => "relay",
            Ingress::Postmark => "postmark",
            Ingress::Sendgrid => "sendgrid",
            Ingress::Mailgun => "mailgun",
            Ingress::Mandrill => "mandrill",
        }
    }

    pub(super) fn path(self) -> &'static str {
        match self {
            Ingress::Relay => "/noolara/mailbox/relay",
            Ingress::Postmark => "/noolara/mailbox/postmark",
            Ingress::Sendgrid => "/noolara/mailbox/sendgrid",
            // It only sends the mail as it is to addresses that end like this.
            Ingress::Mailgun => "/noolara/mailbox/mailgun/mime",
            Ingress::Mandrill => "/noolara/mailbox/mandrill",
        }
    }

    /// Whether to have a look at what is in a request. If it's signed, only that can tell whether
    /// it's genuine.
    pub(super) fn is_allowed(self, request: &Request, settings: &MailboxConfig) -> bool {
        let is_secret = |password: String| secure_compare(password.as_bytes(), settings.secret.as_bytes());
        let knows_secret = || request.basic_credentials().is_some_and(|(_, password)| is_secret(password));
        !settings.secret.is_empty() && (matches!(self, Ingress::Mailgun | Ingress::Mandrill) || knows_secret())
    }

    /// What there is at its path.
    pub(super) fn answer(self, request: &Request) -> Option<(&'static str, Handler)> {
        match (self, request.method.as_str()) {
            (_, "POST") => Some((self.name(), handler(receive))),
            // It asks whether anybody is there before it sends something.
            (Ingress::Mandrill, "GET" | "HEAD") => Some((self.name(), handler(|_| async { Ok(Response::text("")) }))),
            _ => None,
        }
    }

    /// The mails in a request, if it comes from who it should.
    async fn read(self, request: &Request, secret: &str) -> Result<Vec<Bytes>> {
        match self {
            Ingress::Relay if !request.content_type().to_ascii_lowercase().starts_with("message/rfc822") => {
                Err(Error::Status(415, "Mails have the content type message/rfc822".into()))
            }
            Ingress::Relay if request.body.is_empty() => Err(Error::Status(422, "There is no mail in this request".into())),
            Ingress::Relay => Ok(vec![request.body.clone()]),
            Ingress::Postmark => {
                #[derive(Deserialize)]
                #[serde(rename_all = "PascalCase")]
                struct Message {
                    #[serde(default)]
                    raw_email: String,
                    original_recipient: Option<String>,
                }
                let Message { raw_email, original_recipient } = from_json(request.body.clone()).await?;
                if raw_email.is_empty() {
                    return Err(incomplete("RawEmail", "Include raw email content in JSON payload"));
                }
                Ok(vec![delivered_to(raw_email.as_bytes(), original_recipient.as_slice())])
            }
            Ingress::Sendgrid => {
                #[derive(Default, Deserialize)]
                struct Envelope {
                    #[serde(default)]
                    to: Vec<String>,
                }
                let mut fields = fields(request).await?;
                let source = fields.remove("email").ok_or_else(|| incomplete("email", "POST the raw, full MIME message"))?;
                let envelope: Envelope = fields.get("envelope").and_then(|json| serde_json::from_slice(json).ok()).unwrap_or_default();
                Ok(vec![delivered_to(&source, &envelope.to)])
            }
            Ingress::Mailgun => {
                let mut fields = fields(request).await?;
                let field = |name: &str| fields.get(name).map(|value| &value[..]).unwrap_or_default();
                let (time, token, signature) = (field("timestamp"), field("token"), field("signature"));
                let expected = hex::encode(sign::<Hmac<Sha256>>(secret, &[time, token].concat()));
                let age = std::str::from_utf8(time).ok().and_then(|time| time.parse::<i64>().ok()).map(|time| now().timestamp() - time);
                if !secure_compare(signature, expected.as_bytes()) || !age.is_some_and(|age| age.abs() <= SIGNED_FOR) {
                    return Err(Error::Unauthorized);
                }
                let recipient = String::from_utf8_lossy(field("recipient")).into_owned();
                let source = fields.remove("body-mime").ok_or_else(|| incomplete("body-mime", "a URL that ends with /mime"))?;
                Ok(vec![delivered_to(&source, &[recipient])])
            }
            Ingress::Mandrill => {
                #[derive(Deserialize)]
                struct Event {
                    #[serde(default)]
                    event: String,
                    msg: Option<Message>,
                }
                #[derive(Deserialize)]
                struct Message {
                    raw_msg: Option<String>,
                    email: Option<String>,
                }
                let mut fields = fields(request).await?;
                let mut signed = request.url().into_bytes();
                fields.iter().for_each(|(name, value)| signed.extend([name.as_bytes(), value].concat()));
                let expected = STANDARD.encode(sign::<Hmac<Sha1>>(secret, &signed));
                if !secure_compare(request.header("x-mandrill-signature").unwrap_or_default().as_bytes(), expected.as_bytes()) {
                    return Err(Error::Unauthorized);
                }
                let events: Vec<Event> = from_json(fields.remove("mandrill_events").unwrap_or_default()).await?;
                let mails = events.into_iter().filter(|event| event.event == "inbound").filter_map(|event| event.msg);
                Ok(mails.filter_map(|mail| Some(delivered_to(mail.raw_msg?.as_bytes(), mail.email.as_slice()))).collect())
            }
        }
    }
}

async fn receive(c: Context) -> Result<Response> {
    let settings = &c.config().mailbox;
    let ingress = settings.ingress.filter(|ingress| ingress.is_allowed(c.request(), settings)).ok_or(Error::Unauthorized)?;
    for mail in ingress.read(c.request(), &settings.secret).await? {
        c.app().mailboxes().receive(mail).await?;
    }
    Ok(Response::text(""))
}

fn incomplete(field: &str, setting: &str) -> Error {
    Error::Status(422, format!("There is no {field} in this request. The service needs the setting: {setting}"))
}

async fn from_json<T: DeserializeOwned + Send + 'static>(json: Bytes) -> Result<T> {
    let read = unblock(move || serde_json::from_slice(&json)).await?;
    read.map_err(|e| Error::BadRequest(format!("invalid JSON: {e}")))
}

fn sign<M: Mac + hmac::digest::KeyInit>(key: &str, text: &[u8]) -> Vec<u8> {
    let mut mac = <M as Mac>::new_from_slice(key.as_bytes()).expect("keys can have any length");
    mac.update(text);
    mac.finalize().into_bytes().to_vec()
}

/// The fields of a form. A mail in one of them may have any bytes.
async fn fields(request: &Request) -> Result<BTreeMap<String, Bytes>> {
    const MOST: usize = 1000;
    let mut fields = BTreeMap::new();
    if request.is_form() && !request.content_type().to_ascii_lowercase().starts_with("multipart/") {
        let decode = |text: &[u8]| {
            let text: Vec<u8> = text.iter().map(|byte| if *byte == b'+' { b' ' } else { *byte }).collect();
            from_hex_after(b'%', &text)
        };
        for pair in request.body.split(|byte| *byte == b'&').take(MOST) {
            let at = pair.iter().position(|byte| *byte == b'=').unwrap_or(pair.len());
            let (name, value) = (&pair[..at], pair.get(at + 1..).unwrap_or_default());
            fields.insert(String::from_utf8_lossy(&decode(name)).into_owned(), decode(value).into());
        }
        return Ok(fields);
    }
    let unreadable = |e: multer::Error| Error::BadRequest(e.to_string());
    let boundary = multer::parse_boundary(request.content_type()).map_err(unreadable)?;
    let body = request.body.clone();
    let mut parts = multer::Multipart::new(futures_util::stream::once(async { Ok::<Bytes, std::io::Error>(body) }), boundary);
    while let Some(part) = parts.next_field().await.map_err(unreadable)? {
        let name = part.name().unwrap_or_default().to_string();
        let value = part.bytes().await.map_err(unreadable)?;
        if fields.len() < MOST {
            fields.insert(name, value);
        }
    }
    Ok(fields)
}

/// The mail, with the addresses that it was really delivered to. It may not mention them itself.
fn delivered_to(source: &[u8], recipients: &[String]) -> Bytes {
    let is_address = |text: &&String| !text.trim().is_empty() && text.len() < 900 && !text.contains(char::is_control);
    let mut out = Vec::with_capacity(source.len() + 100);
    for recipient in recipients.iter().filter(is_address).take(100) {
        out.extend_from_slice(format!("X-Original-To: {}\r\n", recipient.trim()).as_bytes());
    }
    out.extend_from_slice(source);
    out.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipients() {
        let mail = |recipients: &[&str]| {
            let recipients: Vec<String> = recipients.iter().map(|address| address.to_string()).collect();
            String::from_utf8(delivered_to(b"To: a@b.c\n\nHi", &recipients).to_vec()).unwrap()
        };
        assert_eq!(mail(&["ada@example.com "]), "X-Original-To: ada@example.com\r\nTo: a@b.c\n\nHi");
        assert_eq!(
            mail(&["x@y.z", "a@b.c\r\nBcc: d@e.f", " ", "x@y.w"]),
            "X-Original-To: x@y.z\r\nX-Original-To: x@y.w\r\nTo: a@b.c\n\nHi"
        );
        assert_eq!(mail(&[]), "To: a@b.c\n\nHi");
    }

    #[tokio::test]
    async fn forms_with_any_bytes() {
        let form = |content_type: &str, body: &[u8]| {
            let request = Request::new("POST", "/").with_header("content-type", content_type).with_body(body.to_vec());
            async move {
                fields(&request).await.map(|fields| fields.into_iter().map(|(name, value)| (name, value.to_vec())).collect::<Vec<_>>())
            }
        };
        let expected = vec![("a b".to_string(), b"1 2".to_vec()), ("mail".into(), b"\xfc = \r\n".to_vec()), ("x".into(), vec![])];
        assert_eq!(form("application/x-www-form-urlencoded", b"mail=%FC+=+%0D%0A&a+b=1+2&x").await.unwrap(), expected);
        let body = b"--X\r\nContent-Disposition: form-data; name=\"mail\"\r\n\r\n\xfc = \r\n\r\n--X\r\nContent-Disposition: form-data; name=\"a b\"\r\n\r\n1 2\r\n--X\r\nContent-Disposition: form-data; name=\"x\"\r\n\r\n\r\n--X--\r\n";
        assert_eq!(form("multipart/form-data; boundary=X", body).await.unwrap(), expected);
        assert!(form("multipart/form-data; boundary=X", b"--X\r\n").await.is_err());
        assert!(form("text/plain", b"").await.is_err());
    }
}
