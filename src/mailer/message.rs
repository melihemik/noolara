//! Mails the way they travel: RFC 5322 for the headers, MIME for everything that isn't ASCII.

use super::address::Address;
use super::{Attachment, Mail};
use crate::error::{Error, Result};
use crate::http::url::content_disposition;
use crate::support::secure_random_hex;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, Utc};

/// Lines should be no longer than this, and must not be longer than 998.
const LINE: usize = 76;

/// Headers that every mail has from its fields.
const OWN_HEADERS: [&str; 9] =
    ["From", "To", "Cc", "Bcc", "Reply-To", "Subject", "MIME-Version", "Content-Type", "Content-Transfer-Encoding"];

/// A mail that is ready to be sent.
#[derive(Debug, Clone)]
pub(super) struct Message {
    /// Where complaints go when it can't be delivered. Only mail servers want to know.
    #[cfg_attr(not(feature = "smtp"), allow(dead_code))]
    pub sender: Address,
    pub recipients: Vec<Address>,
    pub text: String,
}

impl Message {
    pub fn new(mail: &Mail, date: DateTime<Utc>) -> Result<Message> {
        let from = Address::parse_list(&mail.from)?;
        let Some(author) = from.first().cloned() else { return Err(undeliverable("it has no sender")) };
        let all =
            |addresses: &[String]| addresses.iter().map(|text| Address::parse_list(text)).collect::<Result<Vec<_>>>().map(|a| a.concat());
        let (to, cc, bcc) = (all(&mail.to)?, all(&mail.cc)?, all(&mail.bcc)?);
        let reply_to = all(mail.reply_to.as_slice())?;
        let sender = mail.return_path.as_deref().map_or(Ok(author.clone()), Address::parse)?;
        let recipients = [&to[..], &cc, &bcc].concat();
        if recipients.is_empty() {
            return Err(undeliverable("it has no recipients"));
        }

        let mut text = String::new();
        let is_missing = |name: &str| !mail.headers.iter().any(|(header, _)| header.eq_ignore_ascii_case(name));
        if is_missing("Date") {
            header(&mut text, "Date", &[date.to_rfc2822()]);
        }
        for (name, addresses) in [("From", &from), ("Reply-To", &reply_to), ("To", &to), ("Cc", &cc)] {
            if !addresses.is_empty() {
                header(&mut text, name, &address_words(addresses));
            }
        }
        if is_missing("Message-ID") {
            let id = mail.message_id.clone().unwrap_or_else(|| new_message_id(&author));
            header(&mut text, "Message-ID", &[format!("<{}>", id.trim_matches(['<', '>']))]);
        }
        header(&mut text, "Subject", &words(&mail.subject).ok_or_else(|| undeliverable("its subject has a line break"))?);
        for (name, value) in &mail.headers {
            if OWN_HEADERS.iter().any(|own| own.eq_ignore_ascii_case(name)) {
                return Err(undeliverable(format!("{name} is no additional header, Mail has a field for it")));
            }
            let is_name = !name.is_empty() && name.bytes().all(|b| b.is_ascii_graphic() && b != b':');
            let words = words(value).filter(|_| is_name);
            header(&mut text, name, &words.ok_or_else(|| undeliverable(format!("{name:?} can't be a header with the value {value:?}")))?);
        }
        header(&mut text, "MIME-Version", &["1.0".into()]);
        text.push_str(&body(mail));
        Ok(Message { sender, recipients, text })
    }
}

fn undeliverable(problem: impl Into<String>) -> Error {
    Error::Undeliverable(problem.into())
}

pub(super) fn new_message_id(author: &Address) -> String {
    format!("{}@{}", secure_random_hex(16), author.domain())
}

fn address_words(addresses: &[Address]) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    for address in addresses {
        if let Some(last) = words.last_mut() {
            last.push(',');
        }
        words.extend(address.to_words());
    }
    words
}

/// Write a header, with line breaks between words where it gets too long.
fn header(out: &mut String, name: &str, words: &[String]) {
    out.push_str(name);
    out.push(':');
    let mut width = name.len() + 1;
    for word in words {
        if width + 1 + word.len() > LINE + 2 && width > name.len() + 1 && !word.is_empty() {
            out.push_str("\r\n");
            width = 0;
        }
        out.push(' ');
        out.push_str(word);
        width += 1 + word.len();
    }
    out.push_str("\r\n");
}

/// The words of a header. None if there are line breaks: what comes after them could be another
/// header.
fn words(value: &str) -> Option<Vec<String>> {
    if value.chars().any(|c| c.is_control() && c != '\t') {
        return None;
    }
    let is_plain = value.is_ascii() && !value.contains("=?") && value.split(' ').all(|word| word.len() < 900);
    Some(if is_plain { value.split(' ').map(String::from).collect() } else { encoded_words(value) })
}

/// Text in a header (RFC 2047). Readers put the pieces together again, without the spaces between
/// them.
pub(super) fn encoded_words(text: &str) -> Vec<String> {
    let is_plain = |b: &u8| b.is_ascii_alphanumeric() || b"!*+-/".contains(b);
    let q_width = |c: char| c.to_string().bytes().map(|b| if is_plain(&b) || b == b' ' { 1 } else { 3 }).sum::<usize>();
    // Letters stay legible in most European languages. The others get shorter with Base64.
    let is_legible = text.chars().map(q_width).sum::<usize>() < text.len().div_ceil(3) * 4;
    let mut pieces = vec![(String::new(), 0)];
    for c in text.chars() {
        let width = if is_legible { q_width(c) } else { c.len_utf8() };
        let limit = if is_legible { 48 } else { 36 };
        if pieces.last().is_some_and(|(_, used)| used + width > limit) {
            pieces.push((String::new(), 0));
        }
        let (piece, used) = pieces.last_mut().expect("there is always one");
        piece.push(c);
        *used += width;
    }
    let encode = |(piece, _): (String, usize)| {
        if !is_legible {
            return format!("=?UTF-8?B?{}?=", STANDARD.encode(piece));
        }
        let encoded = piece.bytes().map(|b| match b {
            b' ' => "_".to_string(),
            b if is_plain(&b) => (b as char).to_string(),
            b => format!("={b:02X}"),
        });
        format!("=?UTF-8?Q?{}?=", encoded.collect::<String>())
    };
    pieces.into_iter().map(encode).collect()
}

/// The headers that describe the content, an empty line, and the content.
fn body(mail: &Mail) -> String {
    let (inline, attached): (Vec<&Attachment>, Vec<&Attachment>) = mail.attachments.iter().partition(|a| a.is_inline);
    let mut related = Vec::new();
    let mut html = mail.html_body.clone();
    for attachment in inline {
        let id = format!("{}@noolara", secure_random_hex(12));
        // In the page it goes by the name of the file.
        html = html.map(|html| replace_reference(&html, &attachment.filename, &format!("cid:{id}")));
        related.push(file(attachment, Some(&id)));
    }
    let html = html.map(|html| {
        let html = text("html", &html);
        if related.is_empty() { html } else { multipart("related", [vec![html], std::mem::take(&mut related)].concat()) }
    });
    let content = match (&mail.text_body, html) {
        (Some(plain), Some(html)) => multipart("alternative", vec![text("plain", plain), html]),
        (None, Some(html)) => html,
        (plain, None) => text("plain", plain.as_deref().unwrap_or_default()),
    };
    // Those that are left belong to no page.
    let attached: Vec<String> = attached.into_iter().map(|attachment| file(attachment, None)).chain(related).collect();
    if attached.is_empty() { content } else { multipart("mixed", [vec![content], attached].concat()) }
}

/// Replace `cid:logo.png`, but not `cid:logo.png2`.
pub(super) fn replace_reference(html: &str, filename: &str, address: &str) -> String {
    let reference = format!("cid:{filename}");
    let mut parts = html.split(&reference);
    let mut out = parts.next().unwrap_or_default().to_string();
    for part in parts {
        let goes_on = part.starts_with(|c: char| c.is_alphanumeric() || "._-@".contains(c));
        out.push_str(if goes_on { &reference } else { address });
        out.push_str(part);
    }
    out
}

fn multipart(kind: &str, parts: Vec<String>) -> String {
    // Neither Base64 nor quoted-printable text can have "=_" in it.
    let boundary = format!("=_{}", secure_random_hex(12));
    let mut out = format!("Content-Type: multipart/{kind}; boundary=\"{boundary}\"\r\n\r\n");
    for part in parts {
        out.push_str(&format!("--{boundary}\r\n{part}\r\n"));
    }
    out.push_str(&format!("--{boundary}--\r\n"));
    out
}

fn text(kind: &str, text: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let is_plain = text.bytes().all(|b| b == b'\n' || b == b'\t' || (b' '..=b'~').contains(&b));
    let (encoding, content) = if is_plain && text.lines().all(|line| line.len() <= 900) {
        ("7bit", text.replace('\n', "\r\n"))
    } else {
        let (legible, short) = (quoted_printable(&text), base64_lines(text.replace('\n', "\r\n").as_bytes()));
        if legible.len() <= short.len() * 5 / 4 { ("quoted-printable", legible) } else { ("base64", short) }
    };
    format!("Content-Type: text/{kind}; charset=UTF-8\r\nContent-Transfer-Encoding: {encoding}\r\n\r\n{content}")
}

fn file(attachment: &Attachment, id: Option<&str>) -> String {
    let content_type = attachment.content_type.trim();
    let is_type = content_type.contains('/') && content_type.bytes().all(|b| (b' '..=b'~').contains(&b));
    let content_type = if is_type { content_type } else { "application/octet-stream" };
    let mut out = String::new();
    header(&mut out, "Content-Type", &[content_type.to_string()]);
    header(&mut out, "Content-Transfer-Encoding", &["base64".into()]);
    let disposition = content_disposition(if id.is_some() { "inline" } else { "attachment" }, &attachment.filename);
    let parameters: Vec<String> = disposition.replace("; ", ";\n").split('\n').map(String::from).collect();
    header(&mut out, "Content-Disposition", &parameters);
    if let Some(id) = id {
        header(&mut out, "Content-ID", &[format!("<{id}>")]);
    }
    out.push_str("\r\n");
    out.push_str(&base64_lines(&attachment.data));
    out
}

fn base64_lines(data: &[u8]) -> String {
    let encoded = STANDARD.encode(data);
    let mut out = String::with_capacity(encoded.len() + encoded.len() / 38 + 2);
    for start in (0..encoded.len()).step_by(LINE) {
        out.push_str(&encoded[start..encoded.len().min(start + LINE)]);
        out.push_str("\r\n");
    }
    out
}

fn quoted_printable(text: &str) -> String {
    let mut out = String::new();
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            out.push_str("\r\n");
        }
        let (mut width, mut chars) = (0, line.chars().peekable());
        while let Some(c) = chars.next() {
            // Spaces at the end of a line may get lost.
            let is_plain = matches!(c, '!'..='~') && c != '=' || (c == ' ' || c == '\t') && chars.peek().is_some();
            let written = if is_plain { c.to_string() } else { c.to_string().bytes().map(|b| format!("={b:02X}")).collect() };
            if width + written.len() >= LINE {
                out.push_str("=\r\n");
                width = 0;
            }
            width += written.len();
            out.push_str(&written);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(mail: Mail) -> String {
        let mail = Mail { from: "Shop <shop@example.com>".into(), message_id: Some("1@example.com".into()), ..mail };
        let text = Message::new(&mail.to("ada@example.com"), "2026-12-22T10:20:30Z".parse().unwrap()).unwrap().text;
        assert!(text.split("\r\n").all(|line| line.len() <= 998 && !line.contains(['\r', '\n'])), "{text}");
        assert!(text.is_ascii());
        text
    }

    #[test]
    fn plain_mails() {
        let mail = Mail::new().subject("Hello, Ada").text("Hi!\nHow are you?").header("X-Campaign", "winter");
        let expected = "Date: Tue, 22 Dec 2026 10:20:30 +0000\r\nFrom: Shop <shop@example.com>\r\nTo: ada@example.com\r\n\
             Message-ID: <1@example.com>\r\nSubject: Hello, Ada\r\nX-Campaign: winter\r\nMIME-Version: 1.0\r\n\
             Content-Type: text/plain; charset=UTF-8\r\nContent-Transfer-Encoding: 7bit\r\n\r\nHi!\r\nHow are you?";
        assert_eq!(message(mail), expected);
    }

    #[test]
    fn letters_of_other_languages() {
        assert_eq!(encoded_words("Hoş geldiniz"), ["=?UTF-8?Q?Ho=C5=9F_geldiniz?="]);
        assert_eq!(encoded_words("こんにちは"), ["=?UTF-8?B?44GT44KT44Gr44Gh44Gv?="]);
        let long = encoded_words(&"ğüşiöç ".repeat(20));
        assert!(long.len() > 3 && long.iter().all(|word| word.len() <= 75), "{long:?}");
        let text = message(Mail::new().subject("Ğ".repeat(60)).text("Şimdi = şu an"));
        assert!(text.contains("\r\nSubject: =?UTF-8?B?"), "{text}");
        assert!(text.split("\r\n").all(|line| line.len() <= 78), "{text}");
        assert!(text.ends_with("Content-Transfer-Encoding: quoted-printable\r\n\r\n=C5=9Eimdi =3D =C5=9Fu an"), "{text}");
        let text = message(Mail::new().subject("=?UTF-8?Q?tricky?=").text("漢字".repeat(50)));
        assert!(text.contains("\r\nSubject: =?UTF-8?B?PT9VVEYtOD9RP3RyaWNreT89?=\r\n"), "{text}");
        assert!(text.contains("Content-Transfer-Encoding: base64\r\n\r\n5ryi5a2X"), "{text}");
    }

    #[test]
    fn quoted_printable_lines() {
        assert_eq!(quoted_printable("a=b \nç\t\n\n"), "a=3Db=20\r\n=C3=A7=09\r\n\r\n");
        let long = quoted_printable(&"ü".repeat(40));
        assert!(long.split("\r\n").all(|line| line.len() <= 76), "{long}");
        assert_eq!(long.replace("=\r\n", ""), "=C3=BC".repeat(40));
        assert_eq!(quoted_printable(&"x".repeat(76)), format!("{}=\r\nx", "x".repeat(75)));
    }

    #[test]
    fn long_headers() {
        let to: Vec<String> = (0..9).map(|n| format!("Somebody Else <somebody{n}@example.com>")).collect();
        let text = message(Mail { to, ..Mail::new().subject("word ".repeat(40)) });
        assert!(text.split("\r\n").all(|line| line.len() <= 78), "{text}");
        let unfolded = text.replace("\r\n ", " ");
        assert_eq!(unfolded.matches("Somebody Else <somebody").count(), 9);
        assert!(unfolded.contains(&format!("\r\nSubject: {}\r\n", "word ".repeat(40))), "{text}");
    }

    #[test]
    fn mails_with_parts() {
        let mail = Mail::new().text("Hi").html("<img src=\"cid:logo.png\"> <img src='cid:logo.png2'>").subject("x");
        let mail = mail.attach("Şubat.pdf", vec![7; 100]).attach_inline("logo.png", "png").attach("notes.txt", "one");
        let text = message(mail);
        let kinds: Vec<&str> = text.split("multipart/").skip(1).map(|rest| rest.split(';').next().unwrap()).collect();
        assert_eq!(kinds, ["mixed", "alternative", "related"]);
        let id = text.split("Content-ID: <").nth(1).unwrap().split('>').next().unwrap();
        assert!(text.contains(&format!("<img src=\"cid:{id}\"> <img src='cid:logo.png2'>")), "{text}");
        assert!(text.contains("Content-Type: application/pdf\r\nContent-Transfer-Encoding: base64\r\n"), "{text}");
        let name = "Content-Disposition: attachment; filename=\"Subat.pdf\"; filename*=UTF-8''%C5%9Eubat.pdf\r\n\r\nBwcH";
        assert!(text.replace(";\r\n ", "; ").contains(name), "{text}");
        assert!(text.contains("Content-Disposition: inline; filename=\"logo.png\"\r\nContent-ID: <"), "{text}");
        assert!(text.contains("filename=\"notes.txt\"\r\n\r\nb25l\r\n"), "{text}");
        // Without a page there is nowhere to show it.
        let text = message(Mail::new().text("Hi").attach_inline("logo.png", "png"));
        assert!(text.contains("multipart/mixed") && text.contains("logo.png"), "{text}");
    }

    #[test]
    fn nobody_can_add_headers() {
        let new = |mail: Mail| Message::new(&Mail { from: "a@example.com".into(), ..mail }.to("b@example.com"), Utc::now()).err();
        assert!(new(Mail::new().subject("a")).is_none());
        for mail in [
            Mail::new().subject("a\r\nBcc: c@example.com"),
            Mail::new().header("X-A", "a\nBcc: c@example.com"),
            Mail::new().header("X-A: 1\r\nBcc", "c@example.com"),
            Mail::new().reply_to("c@example.com\r\nX: y"),
            Mail::new().cc("c@example.com\nX: y"),
            Mail::new().header("bcc", "c@example.com"),
        ] {
            assert!(new(mail.clone()).is_some(), "{mail:?}");
        }
        let text = message(Mail::new().attach_as("a\r\nX: y.txt", "text/plain\r\nX: y", "z").text(""));
        assert!(!text.contains("\r\nX: y"), "{text}");
    }
}
