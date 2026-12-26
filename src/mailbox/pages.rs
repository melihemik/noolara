//! Mails in the browser of a developer (`Rails::Conductor::ActionMailbox`).

use super::message::{Message, normal_id, shown};
use super::records::InboundEmail;
use crate::app::App;
use crate::controller::{Context, settle};
use crate::error::{Error, Result};
use crate::http::{Request, Response};
use crate::mailer::{Attachment, Mail};
use crate::record::Record;
use crate::routing::{Handler, handler};
use crate::support::html::{Node, write};
use crate::support::number::number_to_human_size;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Serialize;
use std::fmt::Display;

const PATH: &str = "/noolara/mailbox";
const PAGE: &str = include_str!("pages.html");

/// The page for a request, if it's about these.
pub(super) fn find(request: &Request) -> Option<(&'static str, Handler)> {
    let rest = request.path.strip_prefix(PATH)?;
    if !rest.is_empty() && !rest.starts_with('/') {
        return None;
    }
    let mut parts = rest.trim_matches('/').splitn(2, '/');
    let id = parts.next().unwrap_or_default();
    let id = if id.is_empty() { None } else { Some(id.parse::<i64>().ok()?) };
    let is_post = request.method == "POST";
    Some(match (id, parts.next()) {
        (None, None) if is_post => ("create", settle(handler(create))),
        (None, None) if request.is_get() => ("index", settle(handler(index))),
        (Some(id), None) if request.is_get() => ("show", settle(handler(move |c| show(c, id)))),
        (Some(id), Some("route")) if is_post => ("route", settle(handler(move |c| route_again(c, id)))),
        (Some(id), Some("delete")) if is_post => ("destroy", settle(handler(move |c| delete(c, id)))),
        _ => return None,
    })
}

fn url(mail: &InboundEmail) -> String {
    format!("{PATH}/{}", mail.id)
}

fn page(c: &Context, data: minijinja::Value) -> Result<Response> {
    let common = minijinja::context! {
        path => PATH,
        authenticity_token => c.authenticity_token(),
        notice => c.flash_get("notice"),
        alert => c.flash_get("alert"),
    };
    let html = crate::view::render_own("mailbox.html", PAGE, minijinja::context! { ..data, ..common })?;
    let policy = "default-src 'none'; style-src 'unsafe-inline'; frame-src 'self'; form-action 'self'";
    Ok(Response::html(html).with_header("content-security-policy", policy))
}

/// A line of the list.
#[derive(Serialize)]
struct Line {
    url: String,
    status: &'static str,
    mailbox: Option<String>,
    received_at: String,
    from: String,
    subject: String,
}

/// What the fields of the form have in them.
#[derive(Serialize)]
struct Form {
    from: String,
    to: String,
    cc: String,
    in_reply_to: String,
    subject: String,
    body: String,
}

impl Form {
    fn of(c: &Context) -> Form {
        let field = |name: &str| c.param(name).unwrap_or_default().trim().to_string();
        let [from, to, cc, in_reply_to, subject] = ["from", "to", "cc", "in_reply_to", "subject"].map(field);
        Form { from, to, cc, in_reply_to, subject, body: c.param("body").unwrap_or_default() }
    }

    fn mail(&self, c: &Context) -> Mail {
        let some = |text: &String| (!text.is_empty()).then(|| text.clone());
        let mut mail = Mail::new().from(&self.from).subject(&self.subject).text(&self.body);
        (mail.to, mail.cc) = (some(&self.to).into_iter().collect(), some(&self.cc).into_iter().collect());
        mail.headers.extend(some(&self.in_reply_to).map(|id| ("In-Reply-To".into(), id)));
        mail.attachments = c.files().iter().map(attachment).collect();
        mail
    }
}

async fn index(c: Context) -> Result<Response> {
    let form = Form { from: "developer@example.com".into(), ..Form::of(&c) };
    list_with(&c, form).await
}

async fn list_with(c: &Context, form: Form) -> Result<Response> {
    let mut lines = Vec::new();
    for mail in InboundEmail::query().includes("raw_email").order("id DESC").limit(50).all(c.db()?).await? {
        let head = mail.beginning(c.app()).await.unwrap_or_default();
        lines.push(Line {
            url: url(&mail),
            status: mail.status.as_str(),
            mailbox: mail.mailbox.clone(),
            received_at: mail.created_at.format("%Y-%m-%d %H:%M:%S UTC").to_string(),
            from: head.from().to_string(),
            subject: head.subject().to_string(),
        });
    }
    let routes = c.app().mailboxes().routes.iter().map(|route| (&route.mailbox, route.condition.to_string()));
    page(c, minijinja::context! { mails => lines, mailboxes => routes.collect::<Vec<_>>(), form })
}

/// A mail from the form, or its source.
async fn create(c: Context) -> Result<Response> {
    let (form, mailboxes) = (Form::of(&c), c.app().mailboxes());
    let received = match c.param("source") {
        Some(source) => mailboxes.store(source.trim_start(), false).await,
        None => mailboxes.store(form.mail(&c), false).await,
    };
    match received {
        Ok((mut mail, true)) => process(&c, &mut mail).await,
        Ok((mail, false)) => {
            c.flash("notice", "This mail has been here before");
            Ok(c.redirect_to(url(&mail)))
        }
        Err(problem @ Error::Undeliverable(_)) => {
            c.flash_now("alert", problem.to_string());
            Ok(list_with(&c, form).await?.with_status(422))
        }
        Err(error) => Err(error),
    }
}

fn attachment(file: &crate::http::UploadedFile) -> Attachment {
    let (filename, content_type) = (file.filename.clone(), file.content_type.clone());
    Attachment { filename, content_type, data: file.data.to_vec(), is_inline: false }
}

async fn process(c: &Context, mail: &mut InboundEmail) -> Result<Response> {
    match c.app().mailboxes().route(mail).await {
        Ok(()) => {}
        Err(error @ Error::Mailbox(..)) => c.flash("alert", error.to_string()),
        Err(error) => return Err(error),
    }
    Ok(c.redirect_to(url(mail)))
}

async fn route_again(c: Context, id: i64) -> Result<Response> {
    process(&c, &mut InboundEmail::find(c.db()?, id).await?).await
}

async fn delete(c: Context, id: i64) -> Result<Response> {
    InboundEmail::find(c.db()?, id).await?.destroy(c.db()?).await?;
    c.flash("notice", format!("The mail #{id} is deleted"));
    Ok(c.redirect_to(PATH))
}

#[derive(Serialize)]
struct File {
    name: String,
    size: String,
    url: String,
}

fn list<T: Display>(items: &[T]) -> String {
    items.iter().map(T::to_string).collect::<Vec<_>>().join(", ")
}

async fn show(c: Context, id: i64) -> Result<Response> {
    let mail = InboundEmail::find(c.db()?, id).await?;
    let message = mail.message(c.db()?).await?;
    if let Some(index) = c.param("attachment") {
        let file = index.parse().ok().and_then(|index: usize| message.attachments().get(index));
        let file = file.ok_or_else(|| Error::Status(404, "There is no such attachment".into()))?;
        return Ok(Response::send_data(file.data.clone(), "application/octet-stream", Some(&file.filename), false));
    }
    if c.param("frame").is_some() {
        return Ok(framed(&message));
    }
    let query = |name: &str, value: &str| format!("{}?{name}={value}", url(&mail));
    let mut parts = vec!["text", "headers", "source"];
    if message.has_html() {
        parts.insert(0, "html");
    }
    let part = c.param("part").and_then(|part| parts.iter().copied().find(|known| *known == part)).unwrap_or(parts[0]);
    let content = match part {
        "text" => message.text().to_string(),
        "headers" => message.headers().map(|(name, value)| format!("{name}: {value}\n")).collect(),
        "source" => String::from_utf8_lossy(message.source()).into_owned(),
        _ => String::new(),
    };
    let files = message.attachments().iter().enumerate().map(|(index, file)| File {
        name: file.filename.clone(),
        size: number_to_human_size(file.data.len() as u64),
        url: query("attachment", &index.to_string()),
    });
    let mut facts = vec![
        ("From", message.from().to_string()),
        ("Reply-To", list(message.reply_to())),
        ("To", list(message.to())),
        ("Cc", list(message.cc())),
        ("Delivered to", list(message.delivered_to())),
        ("Subject", message.subject().to_string()),
        ("Mailbox", mail.mailbox.clone().unwrap_or_else(|| "none".into())),
    ];
    facts.retain(|(_, value)| !value.is_empty());
    page(
        &c,
        minijinja::context! {
            mail => minijinja::context! { id, status => mail.status.as_str(), url => url(&mail) },
            facts,
            files => files.collect::<Vec<_>>(),
            parts => parts.iter().map(|part| (part, query("part", part))).collect::<Vec<_>>(),
            part,
            frame => query("frame", "1"),
            content,
        },
    )
}

/// The HTML of a mail for a frame. Nothing in it can run, or tell its author that somebody reads it.
fn framed(message: &Message) -> Response {
    fn show_pictures(nodes: &mut [Node], message: &Message) {
        for node in nodes {
            let Node::Element(element) = node else { continue };
            let id = element.get("src").and_then(|source| source.trim().strip_prefix("cid:").map(normal_id));
            let is_it = |file: &&super::Attachment| file.content_id.as_deref().map(normal_id) == id;
            if let Some(file) = id.as_ref().and_then(|_| message.attachments().iter().find(is_it)) {
                element.set("src", &format!("data:{};base64,{}", file.content_type, STANDARD.encode(&file.data)));
            }
            show_pictures(&mut element.children, message);
        }
    }
    let mut nodes = shown(message.html());
    show_pictures(&mut nodes, message);
    let policy = "default-src 'none'; img-src data:; style-src 'unsafe-inline'; sandbox allow-popups allow-popups-to-escape-sandbox";
    Response::html(format!("<!DOCTYPE html><base target=\"_blank\">{}", write(&nodes)))
        .with_header("content-security-policy", policy)
        .with_header("x-frame-options", "SAMEORIGIN")
}

impl InboundEmail {
    /// Its headers, without reading all of a long mail.
    async fn beginning(&self, app: &App) -> Result<Message> {
        let file = self.raw_email.required()?.blob();
        let end = file.byte_size.clamp(0, 64 << 10) as u64;
        Ok(Message::parse_headers(&app.storage().open(file, Some(0..end)).await?.into_bytes().await?))
    }
}
