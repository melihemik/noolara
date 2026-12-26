//! What is new in a mail that answers another one. Mail programs put the older one next to it, each
//! in its own way and in the language of its user.

use crate::rich_text::RichText;
use crate::support::html::{Element, Node, escape_html, write};
use regex::Regex;
use std::sync::LazyLock;

/// `On Sat, Dec 26, 2026 at 10:00 AM Ada <ada@example.com> wrote:` never has more lines.
const MAX_INTRODUCTION: usize = 4;
/// So many headers of an older mail, one of which has the same subject, are no coincidence.
const MIN_HEADERS: usize = 3;
/// Programs may shorten subjects, but not to less than this.
const MIN_SUBJECT: usize = 20;

macro_rules! patterns {
    ($($(#[$doc:meta])* $name:ident = $pattern:literal;)+) => {
        $($(#[$doc])* static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($pattern).expect("a valid pattern"));)+
    };
}

patterns! {
    /// A year, or a date in numbers.
    DATE = r"(?:^|\D)(?:19|20)\d\d(?:\D|$)|\d[./-]\d{1,2}[./-]\d\d";
    ADDRESS = r"<\S+@\S+>";
    /// `-----Original Message-----`, or only a line.
    SEPARATOR = r"^\s*(?:[-_=*]{5,}|-{2,}[^-]{1,40}-{2,})\s*$";
    /// `Subject: Hello`, `*Konu:* Hello`, `Objet : Hello`.
    HEADER = r"^[\s*]*\p{L}[\p{L} .'-]{0,30}[\s*]*[::][\s*]*(\S.*)$";
    /// `Re: `, `YNT: `, `Re[2]: `.
    PREFIXES = r"^(?:\s*\p{L}{1,5}(?:\[\d+\])?\s?[::])+";
}

/// The text without the older mails that are quoted before or after it, and without the signature.
/// Quotes that are in the middle stay, because the answers to them make no sense otherwise.
pub fn own_text(text: &str, subject: &str) -> String {
    let mut lines: Vec<&str> = text.lines().collect();
    lines.truncate(lines.iter().position(|line| *line == "-- ").unwrap_or(lines.len()));
    lines.truncate(copied_mail(&lines, subject).unwrap_or(lines.len()));
    while let Some(last) = lines.iter().rposition(|line| !is_blank(line)).filter(|last| is_quoted(lines[*last])) {
        let before = lines[..last].iter().rposition(|line| is_own(line)).map_or(0, |at| at + 1);
        lines.truncate(before_introduction(&lines[..before]));
    }
    let mut own = &lines[..];
    if let Some(quote) = own.iter().position(|line| is_quoted(line))
        && own[..before_introduction(&own[..quote])].iter().all(|line| is_blank(line))
    {
        let after = own[quote..].iter().position(|line| is_own(line)).map_or(own.len(), |at| quote + at);
        if !own[after..].iter().any(|line| is_quoted(line)) {
            own = &own[after..];
        }
    }
    own.join("\n").trim().to_string()
}

fn is_blank(line: &str) -> bool {
    line.trim().is_empty()
}

fn is_quoted(line: &str) -> bool {
    line.trim_start().starts_with('>')
}

fn is_own(line: &str) -> bool {
    !is_blank(line) && !is_quoted(line)
}

/// How many lines there are before the introduction of a quote, `On Dec 26, 2026, Ada wrote:`, which
/// may be broken into several lines. In all languages it has a date and ends with a colon.
fn before_introduction(lines: &[&str]) -> usize {
    let last = lines.iter().rposition(|line| !is_blank(line)).filter(|last| lines[*last].trim_end().ends_with([':', '\u{ff1a}']));
    let Some(last) = last else { return lines.len() };
    let (mut start, mut has_date) = (last + 1, false);
    for line in lines[..=last].iter().rev().take(MAX_INTRODUCTION).take_while(|line| is_own(line)) {
        // Before the date there can only be who has written it.
        if has_date && !ADDRESS.is_match(line) {
            break;
        }
        has_date |= DATE.is_match(line);
        start -= 1;
    }
    if has_date { before_separator(lines, start) } else { lines.len() }
}

/// Where there is a copy of an older mail with its headers, which is how Outlook does it: `From:`,
/// `Sent:`, `To:` and `Subject:` in some language. The subject is the one that the answer has, too.
fn copied_mail(lines: &[&str], subject: &str) -> Option<usize> {
    let subject = without_prefixes(subject);
    if subject.is_empty() {
        return None;
    }
    let is_subject = |value: &str| {
        let value = without_prefixes(value.trim_end_matches('*'));
        value == subject || (value.len() >= MIN_SUBJECT && subject.starts_with(&value))
    };
    let mut at = 0;
    for paragraph in lines.split(|line| is_blank(line)) {
        let value = |line: &&str| HEADER.captures(line).and_then(|parts| parts.get(1)).map(|value| value.as_str().to_string());
        let headers: Vec<(usize, String)> =
            paragraph.iter().enumerate().filter_map(|(index, line)| Some((at + index, value(line)?))).collect();
        if headers.len() >= MIN_HEADERS && headers.iter().any(|(_, value)| is_subject(value)) {
            return Some(before_separator(lines, headers[0].0));
        }
        at += paragraph.len() + 1;
    }
    None
}

fn without_prefixes(subject: &str) -> String {
    PREFIXES.replace(subject, "").split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// Lines such as `-----Original Message-----` belong to the older mail after them.
fn before_separator(lines: &[&str], end: usize) -> usize {
    lines[..end].iter().rposition(|line| !is_blank(line) && !SEPARATOR.is_match(line)).map_or(0, |at| at + 1)
}

/// Write quotes in HTML the way they are written in texts: with `> ` in front of each line. Quotes
/// in quotes are only text.
pub fn mark_quotes(nodes: &mut [Node]) {
    for node in nodes {
        let Node::Element(element) = node else { continue };
        if element.name != "blockquote" {
            mark_quotes(&mut element.children);
            continue;
        }
        let text = RichText::from(write(&element.children)).to_plain_text();
        let marked = |line: &str| [Node::Text(format!("&gt; {}", escape_html(line))), Node::Element(Element::new("br"))];
        *element = Element::new("div");
        element.children = text.lines().flat_map(marked).collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mailbox::Message;
    use crate::support::growth::assert_steady;

    const QUOTE: &str = "> Grace has commented:\n>\n> Nice!\n";

    fn check(text: &str, expected: &str) {
        assert_eq!(own_text(text, "Re: New comment"), expected, "{text}");
        assert_eq!(own_text(&text.replace('\n', "\r\n"), "Re: New comment"), expected.replace("\r\n", "\n"), "{text}");
    }

    #[test]
    fn answers_above_a_quote() {
        for introduction in [
            "On Sat, Dec 26, 2026 at 10:00 AM Blog <replies+k3m9@example.com> wrote:",
            "On Sat, Dec 26, 2026 at 10:00 AM Blog <replies+k3m9x7q2w8e4@example.com>\nwrote:",
            "On Sat, Dec 26, 2026 at 10:00 AM The Blog of all People\n<replies+k3m9x7q2w8e4@mail.blog.example.com> wrote:",
            "Blog <replies+k3m9@example.com>, 26 Ara 2026 Cmt, 10:00 tarihinde \u{15f}unu yazd\u{131}:",
            "Blog <replies+k3m9x7q2w8e4r6t1@mail.blog.example.com>,\n26 Ara 2026 Cmt, 10:00 tarihinde \u{15f}unu\nyazd\u{131}:",
            "Am Sa., 26. Dez. 2026 um 10:00 Uhr schrieb Blog <replies+k3m9@example.com>:",
            "Le sam. 26 d\u{e9}c. 2026 \u{e0} 10:00, Blog <replies+k3m9@example.com> a \u{e9}crit :",
            "2026\u{5e74}12\u{6708}26\u{65e5}(\u{571f}) 10:00 Blog <replies+k3m9@example.com>\u{ff1a}",
            "On 12/26/26 10:00, Blog wrote:",
            "------- Original Message -------\nOn Saturday, December 26th, 2026 at 10:00, Blog <replies@example.com> wrote:",
            "",
        ] {
            check(&format!("I agree!\n\nReally.\n\n{introduction}\n\n{QUOTE}"), "I agree!\n\nReally.");
            check(&format!("I agree!\n{introduction}\n{QUOTE}\n\n"), "I agree!");
            check(&format!("I agree!\n\n-- \nAda\n\n{introduction}\n{QUOTE}"), "I agree!");
            check(&format!("{introduction}\n{QUOTE}\nI agree!\n\n-- \nAda"), "I agree!");
            check(&format!("{introduction}\n{QUOTE}\n"), "");
        }
        // Apple has the introduction in the quote, and there can be several of them.
        check(&format!("Yes\n\n> On 26 Dec 2026, at 10:00, Blog <x@example.com> wrote:\n> \n{QUOTE}"), "Yes");
        check(&format!("Yes\n\nOn 26.12.2026 Ada wrote:\n{QUOTE}\nOn 25.12.2026 Bob wrote:\n{QUOTE}"), "Yes");
    }

    #[test]
    fn copies_of_older_mails() {
        for copy in [
            "From: Blog <x@example.com>\nSent: Saturday, December 26, 2026 10:00 AM\nTo: Ada <ada@example.com>\nSubject: New comment",
            "________________________________\nKimden: Blog <x@example.com>\nG\u{f6}nderilme: 26 Aral\u{131}k 2026 Cumartesi 10:00\nKime: Ada\nKonu: New comment",
            "-----Urspr\u{fc}ngliche Nachricht-----\nVon: Blog <x@example.com>\nGesendet: Samstag, 26. Dezember 2026 10:00\nAn: Ada\nBetreff: AW: New comment",
            "*From:* Blog\n*Sent:* today\n*To:* ada@example.com;\nbob@example.com\n*Subject:* RE: new  comment",
            "De : Blog\nEnvoy\u{e9} : samedi\n\u{c0} : Ada\nObjet : New comment",
        ] {
            check(&format!("I agree!\n\n{copy}\n\nGrace has commented:\n\nNice!\n"), "I agree!");
        }
        // Something like that can also be what somebody wants to say.
        let own = "Name: Ada\nMail: ada@example.com\nPhone: 123";
        check(own, own);
        assert_eq!(own_text(&format!("{own}\nSubject: "), "Re: "), format!("{own}\nSubject:"));
        let long = "New comment on a post with a very long title";
        let copy = "Yes\n\nFrom: Blog\nTo: Ada\nSubject: New comment on a post with a\nvery long title\n\nNice!";
        assert_eq!(own_text(copy, long), "Yes");
    }

    #[test]
    fn quotes_that_belong_to_the_answer() {
        let between = "On Dec 26, 2026, Ada wrote:\n> Do you like it?\nYes.\n> And the pictures?\nNo.";
        check(&format!("{between}\n\n> Bye"), between);
        for own in ["Look:\n\nx > y", "1.\n\n--\n\n2.", "Dear all,\n\nin 2026:\n\nnothing", "", "a\n-----\nb"] {
            check(own, own);
        }
        // Without a date it's a sentence like any other.
        check("You asked me:\n> Why?", "You asked me:");
    }

    #[test]
    fn mails_that_are_only_html() {
        let gmail = "<div dir=\"ltr\">I <b>agree</b>!</div><br><div class=\"gmail_quote\"><div dir=\"ltr\" class=\"gmail_attr\">\
            On Sat, Dec 26, 2026 at 10:00 AM Blog &lt;<a href=\"mailto:x@example.com\">x@example.com</a>&gt; wrote:<br></div>\
            <blockquote class=\"gmail_quote\" style=\"margin:0\"><p>Nice &amp; new</p><blockquote>older</blockquote></blockquote></div>";
        let mail = |html: &str| Message::parse(format!("Subject: Re: New\nContent-Type: text/html\n\n{html}"));
        assert_eq!(mail(gmail).own_text(), "I agree!");
        assert_eq!(
            mail(gmail).text(),
            "I agree!\n\nOn Sat, Dec 26, 2026 at 10:00 AM Blog <x@example.com> wrote:\n> Nice & new\n>\n> \u{201c}older\u{201d}"
        );
        let outlook = "<div class=\"WordSection1\"><p class=\"MsoNormal\">I agree!</p><div style=\"border-top:solid\"><p class=\"MsoNormal\">\
            <b>From:</b> Blog &lt;x@example.com&gt; <br><b>Sent:</b> Saturday, December 26, 2026 10:00 AM<br><b>To:</b> Ada<br>\
            <b>Subject:</b> New</p></div><p class=\"MsoNormal\">Nice</p></div>";
        assert_eq!(mail(outlook).own_text(), "I agree!");
    }

    #[test]
    fn long_texts() {
        for text in ["> a\n\n", "On 2026 wrote:\n> a\n", "a: b\n", "\n", "-----\n", "x\n> a\n", "<a@b>\n:\n", "2026:\n"] {
            assert_steady(text, |lines| drop(own_text(&text.repeat(lines), "Re: b c")));
        }
        assert_steady("quotes in quotes", |depth| {
            let nested = "<blockquote>a<br>".repeat(depth);
            Message::parse(format!("Content-Type: text/html\n\n{nested}x")).own_text();
        });
    }
}
