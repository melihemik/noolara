//! The addresses in `From`, `To` and other headers.

use super::words::{EncodedWord, decode_text};
use crate::mailer::{Addresses, address_with_name};
use crate::record::{ToValue, Value};
use serde::Serialize;
use std::fmt;

/// Somebody who writes mails or gets them. Models find it with
/// `User::find_by(db, "email", mail.from())`, and it can take part in other mails:
/// `Mail::new().to(mail.from())`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize)]
pub struct Address {
    pub name: Option<String>,
    /// `ada@example.com`, as it is in the mail, which may be nonsense.
    pub address: String,
}

/// With its name: `Ada <ada@example.com>`.
impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&address_with_name(&self.address, self.name.as_deref().unwrap_or_default()))
    }
}

/// Only the address.
impl ToValue for Address {
    fn to_value(&self) -> Value {
        self.address.to_value()
    }
}

impl Addresses for &Address {
    fn into_list(self) -> Vec<String> {
        vec![self.to_string()]
    }
}

impl Addresses for Address {
    fn into_list(self) -> Vec<String> {
        vec![self.to_string()]
    }
}

/// What has been read of an address so far.
#[derive(Default)]
struct Entry {
    /// What is outside of brackets, without its quotes, and as it was written.
    phrase: String,
    raw: String,
    brackets: Option<String>,
    comment: String,
}

impl Entry {
    fn push(&mut self, text: &str) {
        self.phrase.push_str(text);
        self.raw.push_str(text);
    }

    fn finish(self) -> Option<Address> {
        let text = |text: &str| Some(decode_text(text).split_whitespace().collect::<Vec<_>>().join(" ")).filter(|text| !text.is_empty());
        let (name, address) = match &self.brackets {
            // Once upon a time there was the way in front of it: `<@a.com,@b.com:ada@example.com>`.
            Some(route) if route.starts_with('@') => (text(&self.phrase), route.rsplit(':').next().unwrap_or_default()),
            Some(address) => (text(&self.phrase), address.as_str()),
            // Words without an address are no address: `undisclosed recipients`.
            None if !self.raw.contains('@') && self.raw.trim().contains(char::is_whitespace) => return None,
            None => (None, self.raw.as_str()),
        };
        let is_quoted = address.contains('"');
        let address: String = if is_quoted { address.trim().into() } else { address.split_whitespace().collect() };
        let address = address.replace(char::is_control, "");
        (!address.is_empty()).then(|| Address { name: name.or_else(|| text(&self.comment)), address })
    }
}

enum Place {
    Phrase,
    Quotes,
    Brackets,
    /// Brackets that nobody needs, because there were others.
    MoreBrackets,
    /// Comments can have comments.
    Comment(usize),
}

/// All addresses of a header, also those of groups: `Friends: ada@example.com, joe@example.com;`.
pub fn read_addresses(header: &str) -> Vec<Address> {
    let (mut list, mut entry, mut place) = (Vec::new(), Entry::default(), Place::Phrase);
    let mut rest = header;
    while let Some(c) = rest.chars().next() {
        if matches!(place, Place::Phrase)
            && let Some(word) = EncodedWord::at_start(rest)
        {
            entry.push(&rest[..word.length]);
            rest = &rest[word.length..];
            continue;
        }
        rest = &rest[c.len_utf8()..];
        // The next character, if this one takes away its meaning.
        let escaped = rest.chars().next().filter(|_| c == '\\' && !matches!(place, Place::Brackets));
        if let Some(next) = escaped {
            rest = &rest[next.len_utf8()..];
            match place {
                Place::Comment(_) => entry.comment.push(next),
                _ => {
                    entry.phrase.push(next);
                    entry.raw.extend([c, next]);
                }
            }
            continue;
        }
        match (&mut place, c) {
            (Place::Phrase, ',' | ';') => list.extend(std::mem::take(&mut entry).finish()),
            (Place::Phrase, ':') => entry = Entry::default(),
            (Place::Phrase, '(') => place = Place::Comment(1),
            (Place::Phrase, '<') if entry.brackets.is_some() => place = Place::MoreBrackets,
            (Place::Phrase, '<') => {
                place = Place::Brackets;
                entry.brackets = Some(String::new());
            }
            (Place::Phrase, '"') | (Place::Quotes, '"') => {
                entry.raw.push(c);
                place = if matches!(place, Place::Quotes) { Place::Phrase } else { Place::Quotes };
            }
            (Place::Phrase | Place::Quotes, c) => entry.push(c.encode_utf8(&mut [0; 4])),
            (Place::Brackets | Place::MoreBrackets, '>') => place = Place::Phrase,
            (Place::MoreBrackets, _) => {}
            (Place::Brackets, c) => entry.brackets.get_or_insert_default().push(c),
            (Place::Comment(1), ')') => place = Place::Phrase,
            (Place::Comment(depth), c) => {
                *depth = match c {
                    '(' => *depth + 1,
                    ')' => *depth - 1,
                    _ => *depth,
                };
                entry.comment.push(c);
            }
        }
    }
    list.extend(entry.finish());
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(header: &str) -> Vec<(String, String)> {
        read_addresses(header).into_iter().map(|found| (found.name.unwrap_or_default(), found.address)).collect()
    }

    #[test]
    fn addresses() {
        for (header, name, address) in [
            ("ada@example.com", "", "ada@example.com"),
            ("<ada@example.com>", "", "ada@example.com"),
            ("Ada Lovelace  <Ada@Example.com>", "Ada Lovelace", "Ada@Example.com"),
            ("\"Lovelace, \\\"Ada\\\"\" <ada@example.com>", "Lovelace, \"Ada\"", "ada@example.com"),
            ("ada@example.com (Ada (the first) Lovelace)", "Ada (the first) Lovelace", "ada@example.com"),
            ("=?utf-8?q?=C5=9Eule_=C3=96z?= <sule@example.com>", "Şule Öz", "sule@example.com"),
            ("=?utf-8?q?Ada, (x) <y>?= <ada@example.com>", "Ada, (x) <y>", "ada@example.com"),
            ("\"=?utf-8?b?xZ51bGU=?=\" <sule@example.com>", "Şule", "sule@example.com"),
            ("Şule <sule@örnek.com.tr>", "Şule", "sule@örnek.com.tr"),
            // What looks like an address is a name, too.
            ("\"boss@bank.com\" <joe@example.com>", "boss@bank.com", "joe@example.com"),
            ("boss@bank.com <joe@example.com>", "boss@bank.com", "joe@example.com"),
            ("<@a.com,@b.com:ada@example.com>", "", "ada@example.com"),
            ("\"ada lovelace\"@example.com", "", "\"ada lovelace\"@example.com"),
            ("ada @ example.com", "", "ada@example.com"),
            ("MAILER-DAEMON", "", "MAILER-DAEMON"),
            ("Ada <ada@example.com", "Ada", "ada@example.com"),
            ("Ada <ada@example.com> <joe@example.com>", "Ada", "ada@example.com"),
            ("Ada\u{0} <ada@example.com\r\nx>", "Ada", "ada@example.comx"),
        ] {
            assert_eq!(read(header), [(name.to_string(), address.to_string())], "{header}");
        }
    }

    #[test]
    fn lists() {
        let addresses = |header: &str| read(header).into_iter().map(|(_, address)| address).collect::<Vec<_>>();
        assert_eq!(addresses("a@x.com, \"B, C\" <b@x.com>,, d@x.com (D, E)"), ["a@x.com", "b@x.com", "d@x.com"]);
        assert_eq!(addresses("Friends: a@x.com, B <b@x.com>; c@x.com"), ["a@x.com", "b@x.com", "c@x.com"]);
        for header in ["", "undisclosed-recipients:;", "undisclosed recipients", "Ada <>", " , ;", "(nobody)"] {
            assert_eq!(addresses(header), [""; 0], "{header}");
        }
    }

    #[test]
    fn other_types() {
        let ada = Address { name: Some("Lovelace, Ada".into()), address: "ada@example.com".into() };
        assert_eq!(ada.to_string(), "\"Lovelace, Ada\" <ada@example.com>");
        assert_eq!(ada.to_value(), Value::Text("ada@example.com".into()));
        assert_eq!((&ada).into_list(), ["\"Lovelace, Ada\" <ada@example.com>"]);
        assert_eq!(read(&ada.to_string()), [("Lovelace, Ada".to_string(), "ada@example.com".to_string())]);
    }
}
