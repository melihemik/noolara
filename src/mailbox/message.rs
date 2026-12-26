//! Mails that have been read.

use super::mime::{Address, Headers, Part, read, read_addresses, read_date, read_ids};
use super::quotes::{self, mark_quotes};
use crate::mailer::Mail;
use crate::rich_text::RichText;
use crate::storage::{Attachable, tidy_filename};
use crate::support::html::{Node, parse, write};
use bytes::Bytes;
use chrono::{DateTime, Utc};
use std::collections::HashSet;
use std::sync::OnceLock;

/// What is in a mail.
///
/// ```
/// use noolara::mailbox::Message;
///
/// let mail = Message::parse(
///     "From: Ada Lovelace <ada@example.com>\nTo: help@example.com\nSubject: =?utf-8?q?Caf=C3=A9?=\n\nIt's closed.\n",
/// );
/// assert_eq!(mail.from().address, "ada@example.com");
/// assert_eq!((mail.subject(), mail.text()), ("Café", "It's closed."));
/// ```
///
/// Whatever has been sent can be read, although parts of it may be missing or make no sense. Never
/// trust it: everybody can write everything into a mail, also that it's from somebody else.
#[derive(Debug, Clone, Default)]
pub struct Message {
    source: Bytes,
    headers: Vec<(String, String)>,
    from: Address,
    to: Vec<Address>,
    cc: Vec<Address>,
    bcc: Vec<Address>,
    reply_to: Vec<Address>,
    delivered_to: Vec<Address>,
    date: Option<DateTime<Utc>>,
    message_id: Option<String>,
    in_reply_to: Vec<String>,
    references: Vec<String>,
    /// What it says, for those who prefer text, and for those who prefer HTML.
    text: Vec<Content>,
    html: Vec<Content>,
    attachments: Vec<Attachment>,
    as_text: OnceLock<String>,
    as_html: OnceLock<String>,
}

/// A piece of what a mail says.
#[derive(Debug, Clone)]
struct Content {
    is_html: bool,
    text: String,
}

/// A file in a mail. It can be attached to a record: `report.files.set(mail.attachments())`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Attachment {
    pub filename: String,
    /// What the sender says it is. A file that is attached to a record gets the type that its
    /// content has.
    pub content_type: String,
    pub data: Bytes,
    /// The name of a picture in the HTML: `<img src="cid:logo@example.com">` shows the one with
    /// the id `logo@example.com`.
    pub content_id: Option<String>,
    /// Whether the HTML shows it. The others are just there.
    pub is_inline: bool,
}

impl From<&Attachment> for Attachable {
    fn from(file: &Attachment) -> Self {
        Attachable::new(&file.filename, file.data.clone())
    }
}

impl From<Attachment> for Attachable {
    fn from(file: Attachment) -> Self {
        (&file).into()
    }
}

/// Where a mail has been delivered to, as opposed to what it says about that.
const DELIVERED_TO: [&str; 4] = ["X-Original-To", "Delivered-To", "X-Forwarded-To", "Envelope-To"];

impl Message {
    /// Read the source of a mail, as it comes from a mail server or out of an `.eml` file.
    pub fn parse(source: impl AsRef<[u8]>) -> Message {
        Self::of(Bytes::copy_from_slice(source.as_ref()))
    }

    pub(super) fn of(source: Bytes) -> Message {
        let (headers, content) = read(&source);
        let sorted = content.sort();
        let html = contents(&sorted.html);
        let shown = shown_in(&html);
        let attachments = sorted.files.iter().map(|part| Attachment::read(part, &shown)).collect();
        let text = contents(&sorted.text);
        Message { text, html, attachments, ..Self::with(headers, source.clone()) }
    }

    /// Only the headers, for those who don't need more.
    pub(super) fn parse_headers(source: &Bytes) -> Message {
        Self::with(Headers::read(source, 0, |_| false).0, source.clone())
    }

    fn with(headers: Headers, source: Bytes) -> Message {
        let addresses = |name: &str| headers.all(name).flat_map(read_addresses).collect::<Vec<_>>();
        let ids = |name: &str| headers.all(name).flat_map(read_ids).collect::<Vec<_>>();
        let date = headers.all("Date").find_map(read_date);
        Message {
            from: addresses("From").into_iter().chain(addresses("Sender")).next().unwrap_or_default(),
            to: addresses("To"),
            cc: addresses("Cc"),
            bcc: addresses("Bcc"),
            reply_to: addresses("Reply-To"),
            delivered_to: DELIVERED_TO.iter().flat_map(|name| addresses(name)).collect(),
            date,
            message_id: ids("Message-ID").into_iter().next(),
            in_reply_to: ids("In-Reply-To"),
            references: ids("References"),
            headers: headers.into_text(),
            source,
            ..Default::default()
        }
    }

    /// The mail the way it was sent.
    pub fn source(&self) -> &Bytes {
        &self.source
    }

    /// Who has written it, or so it says. The address is empty if it doesn't.
    pub fn from(&self) -> &Address {
        &self.from
    }

    pub fn to(&self) -> &[Address] {
        &self.to
    }

    pub fn cc(&self) -> &[Address] {
        &self.cc
    }

    /// Those that the others don't know about. Most mails don't tell.
    pub fn bcc(&self) -> &[Address] {
        &self.bcc
    }

    /// Who wants to get the answers, if that isn't the one who has written it.
    pub fn reply_to(&self) -> &[Address] {
        &self.reply_to
    }

    /// The addresses that the mail was delivered to, if the mail server has written them into it.
    /// They are the reason why it's here, even if it doesn't mention them otherwise.
    pub fn delivered_to(&self) -> &[Address] {
        &self.delivered_to
    }

    /// All who get it, as far as it tells: those that it was delivered to come first.
    pub fn recipients(&self) -> impl Iterator<Item = &Address> {
        self.delivered_to.iter().chain(&self.to).chain(&self.cc).chain(&self.bcc)
    }

    pub fn subject(&self) -> &str {
        self.header("Subject").unwrap_or_default()
    }

    /// When it was written, or so it says.
    pub fn date(&self) -> Option<DateTime<Utc>> {
        self.date
    }

    /// What answers call this mail, without the brackets around it.
    pub fn message_id(&self) -> Option<&str> {
        self.message_id.as_deref()
    }

    /// The [`message_id`](Self::message_id) of the mail that this one answers, or several.
    pub fn in_reply_to(&self) -> &[String] {
        &self.in_reply_to
    }

    /// The ids of the whole conversation before it, beginning with the first mail.
    pub fn references(&self) -> &[String] {
        &self.references
    }

    /// Another header, by its name in capital or small letters. If there are several, it's the
    /// first one.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers().find(|(known, _)| known.eq_ignore_ascii_case(name)).map(|(_, value)| value)
    }

    pub fn headers(&self) -> impl Iterator<Item = (&str, &str)> {
        self.headers.iter().map(|(name, value)| (name.as_str(), value.as_str()))
    }

    /// What it says. If there is only HTML, it's the text of that.
    pub fn text(&self) -> &str {
        self.as_text.get_or_init(|| {
            let text = |content: &Content| {
                if !content.is_html {
                    return content.text.clone();
                }
                let mut nodes = shown(&content.text);
                mark_quotes(&mut nodes);
                RichText::from(write(&nodes)).to_plain_text()
            };
            self.text.iter().map(text).map(|text| text.trim().to_string()).collect::<Vec<_>>().join("\n\n").trim().to_string()
        })
    }

    /// What its author has to say: the text without the older mails that mail programs add to an
    /// answer, and without the signature.
    ///
    /// ```
    /// # use noolara::mailbox::Message;
    /// let mail = Message::parse(
    ///     "Subject: Re: New comment
    ///
    /// I agree!
    ///
    /// On Sat, Dec 26, 2026 at 10:00 AM Blog <replies@example.com> wrote:
    /// > Grace has commented on your post:
    /// > Nice!
    /// ",
    /// );
    /// assert_eq!(mail.own_text(), "I agree!");
    /// ```
    ///
    /// Every program does this in another way, and there are no rules. This knows the usual ones in
    /// all languages, and leaves too much rather than too little. Quotes in the middle of an answer
    /// are a part of it.
    pub fn own_text(&self) -> String {
        quotes::own_text(self.text(), self.subject())
    }

    /// The same as [`text`](Self::text) in HTML. If there is only text, its lines stay lines.
    ///
    /// It's **not for pages**, because it may do harm. A field [`HasRichText`] takes it and shows
    /// only what is harmless, see [`IncomingMail::rich_text`](super::IncomingMail::rich_text).
    ///
    /// [`HasRichText`]: crate::rich_text::HasRichText
    pub fn html(&self) -> &str {
        self.as_html.get_or_init(|| {
            let html = |content: &Content| {
                if content.is_html { content.text.clone() } else { RichText::from_plain_text(content.text.trim()).source().to_string() }
            };
            self.html.iter().map(html).collect::<Vec<_>>().join("\n")
        })
    }

    /// Whether its author has written HTML, and not only text.
    pub fn has_html(&self) -> bool {
        self.html.iter().any(|content| content.is_html)
    }

    /// The files in it, also the pictures that the HTML shows.
    pub fn attachments(&self) -> &[Attachment] {
        &self.attachments
    }

    /// Whether a program has written it, such as a mail server that couldn't deliver a mail, an
    /// assistant for holidays, or a mailing list. Nobody reads what they get back, and two
    /// programs that answer each other never stop.
    pub fn is_automatic(&self) -> bool {
        let is = |name: &str, values: &[&str]| {
            self.header(name).is_some_and(|value| values.iter().any(|known| value.to_ascii_lowercase().starts_with(known)))
        };
        let sender = self.from.address.to_ascii_lowercase();
        self.header("Auto-Submitted").is_some_and(|value| !value.to_ascii_lowercase().starts_with("no"))
            || is("Precedence", &["bulk", "junk", "list", "auto_reply"])
            || is("X-Auto-Response-Suppress", &["all", "autoreply", "oof"])
            || ["List-Id", "List-Unsubscribe", "X-Autoreply", "X-Autorespond"].iter().any(|name| self.header(name).is_some())
            || self.header("Return-Path") == Some("<>")
            || !sender.contains('@')
            || ["mailer-daemon@", "postmaster@", "no-reply@", "noreply@"].iter().any(|name| sender.starts_with(name))
    }

    /// The beginning of an answer, which goes to whoever wants to get it:
    ///
    /// ```no_run
    /// # async fn f(mail: noolara::mailbox::IncomingMail) -> noolara::Result<()> {
    /// if !mail.is_automatic() {
    ///     let answer = mail.answer().header("Auto-Submitted", "auto-replied");
    ///     answer.text("Thank you, we'll have a look at it.").deliver_later().await?;
    /// }
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// The header says that nobody has written this answer, so that no program answers it. It isn't
    /// for answers that people write.
    pub fn answer(&self) -> Mail {
        let author = std::slice::from_ref(&self.from);
        let to = if self.reply_to.is_empty() { author } else { &self.reply_to };
        let subject = self.subject();
        let is_answer = subject.get(..3).is_some_and(|start| start.eq_ignore_ascii_case("re:"));
        let mut mail = Mail::new().subject(if is_answer { subject.to_string() } else { format!("Re: {subject}") });
        mail.to = to.iter().filter(|address| !address.address.is_empty()).map(Address::to_string).collect();
        self.refer_to(&mut mail);
        mail
    }

    /// Say in an answer which mail it answers, so that mail programs show them together.
    pub(super) fn refer_to(&self, mail: &mut Mail) {
        if has_header(mail, "In-Reply-To") {
            return;
        }
        // Long ones are made up by somebody who wants to see what happens.
        let is_id = |id: &&String| id.len() < 250 && id.bytes().all(|byte| byte.is_ascii_graphic());
        let bracketed = |id: &String| format!("<{id}>");
        let Some(id) = self.message_id.as_ref().filter(is_id) else { return };
        let before = self.references.iter().filter(is_id).collect::<Vec<_>>();
        let conversation = before[before.len().saturating_sub(20)..].iter().map(|id| bracketed(id)).chain([bracketed(id)]);
        mail.headers.push(("In-Reply-To".into(), bracketed(id)));
        mail.headers.push(("References".into(), conversation.collect::<Vec<_>>().join(" ")));
    }
}

pub(super) fn has_header(mail: &Mail, name: &str) -> bool {
    mail.headers.iter().any(|(known, _)| known.eq_ignore_ascii_case(name))
}

/// What people see of some HTML. The title of a page isn't in it.
pub(super) fn shown(html: &str) -> Vec<Node> {
    fn take_titles(nodes: &mut Vec<Node>) {
        nodes.retain(|node| !matches!(node, Node::Element(element) if element.name == "title"));
        for node in nodes {
            if let Node::Element(element) = node {
                take_titles(&mut element.children);
            }
        }
    }
    let mut nodes = parse(html);
    take_titles(&mut nodes);
    nodes
}

fn contents(parts: &[&Part]) -> Vec<Content> {
    parts.iter().map(|part| Content { is_html: part.is_html(), text: part.text() }).collect()
}

/// The ids of all pictures that the HTML shows.
fn shown_in(html: &[Content]) -> HashSet<String> {
    let of = |content: &Content| {
        let addresses = content.text.split("cid:").skip(1);
        let id = |rest: &str| rest.split(|c: char| c.is_whitespace() || "\"'<>()".contains(c)).next().unwrap_or_default().to_string();
        addresses.map(id).collect::<Vec<_>>()
    };
    html.iter().filter(|content| content.is_html).flat_map(of).map(|id| normal_id(&id)).collect()
}

/// In addresses some characters look different: `cid:logo%40example.com`.
pub(super) fn normal_id(id: &str) -> String {
    crate::http::url::decode(&crate::support::html::decode(id)).to_string()
}

impl Attachment {
    fn read(part: &Part, shown: &HashSet<String>) -> Attachment {
        let data = part.data();
        let content_type = part.kind.value.clone();
        let filename = part.filename().map(tidy_filename).unwrap_or_else(|| made_up_name(&content_type, &data));
        let is_inline = part.id.as_ref().is_some_and(|id| shown.contains(&normal_id(id)));
        Attachment { filename, content_type, data: data.into(), content_id: part.id.clone(), is_inline }
    }
}

/// A name for a file that has none.
fn made_up_name(content_type: &str, data: &[u8]) -> String {
    let (kind, format) = content_type.split_once('/').unwrap_or_default();
    let name = if kind == "message" {
        let subject = Headers::read(data, 0, |_| false).0.into_text().into_iter().find(|(name, _)| name.eq_ignore_ascii_case("subject"));
        return tidy_filename(&format!(
            "{}.eml",
            subject.map(|(_, subject)| subject).filter(|text| !text.is_empty()).unwrap_or(kind.into())
        ));
    } else if ["image", "audio", "video"].contains(&kind) {
        kind
    } else {
        "file"
    };
    let extension = match format {
        "jpeg" => "jpg",
        "svg+xml" => "svg",
        "calendar" => "ics",
        "plain" => "txt",
        "pgp-signature" => "asc",
        format if format.len() <= 5 && format.bytes().all(|byte| byte.is_ascii_alphanumeric()) => format,
        _ => return name.into(),
    };
    format!("{name}.{extension}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAIL: &str = "Return-Path: <ada@example.com>
Delivered-To: inbox@example.org
Received: from a by b; Sat, 26 Dec 2026 10:00:00 +0300
From: =?utf-8?q?Ada_L=C3=B6velace?= <ada@example.com>
To: Help <help@example.org>, \"Joe, Jr.\" <joe@example.org>
Cc: Friends: eve@example.org;
Subject: =?utf-8?b?Q2Fmw6k=?=
 and more
Date: Sat, 26 Dec 2026 10:00:00 +0300 (TRT)
Message-ID: <3@example.com>
In-Reply-To: <2@example.org>
References: <1@example.org>
 <2@example.org>
MIME-Version: 1.0
Content-Type: multipart/mixed; boundary=outer

--outer
Content-Type: multipart/related; boundary=inner

--inner
Content-Type: text/html; charset=iso-8859-9
Content-Transfer-Encoding: quoted-printable

<html><head><title>x</title></head><body><p>=DEule &amp; I<br>were there:</p><img src=3D\"cid:pic%40x\"></body></html>
--inner
Content-Type: image/png
Content-ID: <pic@x>
Content-Transfer-Encoding: base64

iVBORw0KGgo=
--inner--
--outer
Content-Type: application/pdf; name=\"../../bill.pdf\"
Content-Disposition: attachment

%PDF-
--outer
Content-Type: message/rfc822

Subject: Old: news

Hello
--outer--
";

    #[test]
    fn reading() {
        let mail = Message::parse(MAIL);
        assert_eq!(mail.from().to_string(), "Ada Lövelace <ada@example.com>");
        assert_eq!(
            mail.to().iter().map(Address::to_string).collect::<Vec<_>>(),
            ["Help <help@example.org>", "\"Joe, Jr.\" <joe@example.org>"]
        );
        let recipients: Vec<&str> = mail.recipients().map(|address| address.address.as_str()).collect();
        assert_eq!(recipients, ["inbox@example.org", "help@example.org", "joe@example.org", "eve@example.org"]);
        assert_eq!((mail.subject(), mail.date().unwrap().to_rfc3339()), ("Café and more", "2026-12-26T07:00:00+00:00".to_string()));
        assert_eq!((mail.message_id(), mail.in_reply_to()), (Some("3@example.com"), &["2@example.org".to_string()][..]));
        assert_eq!(mail.references(), ["1@example.org", "2@example.org"]);
        assert_eq!((mail.header("mime-version"), mail.header("X-Other")), (Some("1.0"), None));
        assert_eq!(mail.source(), MAIL.as_bytes());

        assert!(mail.has_html() && mail.html().contains("<p>Şule &amp; I<br>were there:</p>"));
        assert_eq!(mail.text(), "Şule & I\nwere there:");
        let files: Vec<_> =
            mail.attachments().iter().map(|file| (file.filename.as_str(), file.content_type.as_str(), file.is_inline)).collect();
        let expected =
            [("image.png", "image/png", true), ("bill.pdf", "application/pdf", false), ("Old: news.eml", "message/rfc822", false)];
        assert_eq!(files, expected);
        assert_eq!((&mail.attachments()[0].data[..], &mail.attachments()[1].data[..]), (&b"\x89PNG\r\n\x1a\n"[..], &b"%PDF-"[..]));
        assert_eq!(Attachable::from(&mail.attachments()[1]).blob().content_type, "application/pdf");
        assert_eq!(Message::parse(&mail.attachments()[2].data).text(), "Hello");
        assert_eq!(Message::parse_headers(&Bytes::from(MAIL)).message_id(), Some("3@example.com"));
    }

    #[test]
    fn only_text() {
        let mail = Message::parse("From: ada@example.com\r\n\r\n1 < 2\r\nand so on\r\n");
        assert_eq!((mail.text(), mail.html(), mail.has_html()), ("1 < 2\nand so on", "<div>1 &lt; 2<br>and so on</div>", false));
        let nothing = Message::parse("");
        assert_eq!((nothing.text(), nothing.html(), nothing.subject(), nothing.date()), ("", "", "", None));
        assert_eq!((nothing.from(), nothing.message_id(), nothing.attachments().len()), (&Address::default(), None, 0));
    }

    #[test]
    fn answers() {
        let answer = Message::parse(MAIL).answer();
        assert_eq!(answer.to, ["Ada Lövelace <ada@example.com>"]);
        assert_eq!(answer.subject, "Re: Café and more");
        let headers = [("In-Reply-To", "<3@example.com>"), ("References", "<1@example.org> <2@example.org> <3@example.com>")];
        assert_eq!(answer.headers, headers.map(|(name, value)| (name.to_string(), value.to_string())));
        let source = answer.from("help@example.org").text("Thanks").to_rfc822().unwrap();
        let answer = Message::parse(source);
        assert_eq!(
            (answer.subject(), answer.text(), answer.in_reply_to()),
            ("Re: Café and more", "Thanks", &["3@example.com".to_string()][..])
        );

        let source = format!("From: a@x.com\nReply-To: b@x.com, c@x.com\nSubject: RE: Hi\nMessage-ID: <{}>\n\n", "x".repeat(5_000));
        let answer = Message::parse(source).answer();
        assert_eq!((answer.to, answer.subject, answer.headers), (vec!["b@x.com".into(), "c@x.com".into()], "RE: Hi".into(), vec![]));
        assert!(Message::parse("Subject: Hi").answer().to.is_empty());
    }

    #[test]
    fn programs() {
        let is_automatic = |headers: &str| Message::parse(headers).is_automatic();
        assert!(!is_automatic("From: ada@example.com"));
        assert!(!is_automatic("From: ada@example.com\nAuto-Submitted: No\nReturn-Path: <ada@example.com>\nPrecedence: first-class"));
        for headers in [
            "From: ada@example.com\nAuto-Submitted: auto-replied",
            "From: ada@example.com\nPrecedence: Bulk",
            "From: ada@example.com\nList-Id: <friends.example.com>",
            "From: ada@example.com\nX-Auto-Response-Suppress: All",
            "Return-Path: <>\nFrom: ada@example.com",
            "From: Mail Delivery System <MAILER-DAEMON@example.com>",
            "Subject: Nobody has written this",
        ] {
            assert!(is_automatic(headers), "{headers}");
        }
    }
}
