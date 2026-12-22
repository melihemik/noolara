//! Mail addresses, with or without a name.

use super::message::encoded_words;
use crate::error::{Error, Result};

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Address {
    pub name: Option<String>,
    local: String,
    /// In ASCII.
    domain: String,
}

/// An address with a name in front of it (`email_address_with_name`), whatever the name is made
/// of.
///
/// ```
/// use noolara::mailer::address_with_name;
/// assert_eq!(address_with_name("ada@example.com", "Ada Lovelace"), "Ada Lovelace <ada@example.com>");
/// assert_eq!(address_with_name("ada@example.com", "Lovelace, Ada"), "\"Lovelace, Ada\" <ada@example.com>");
/// ```
pub fn address_with_name(address: &str, name: &str) -> String {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() { address.trim().to_string() } else { format!("{} <{}>", quoted(&name), address.trim()) }
}

/// In quotes if it needs them.
fn quoted(name: &str) -> String {
    let is_plain = |c: char| c.is_alphanumeric() || " !#$%&'*+-/=?^_`{|}~".contains(c) || !c.is_ascii();
    if name.chars().all(is_plain) {
        return name.to_string();
    }
    format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
}

impl Address {
    /// All addresses in a text like `ada@example.com, "Hopper, Grace" <grace@example.com>`.
    pub fn parse_list(text: &str) -> Result<Vec<Address>> {
        let (mut parts, mut in_quotes, mut in_brackets, mut escaped) = (vec![String::new()], false, false, false);
        for c in text.chars() {
            match c {
                ',' if !in_quotes && !in_brackets => {
                    parts.push(String::new());
                    continue;
                }
                '"' if !escaped => in_quotes = !in_quotes,
                '<' if !in_quotes => in_brackets = true,
                '>' if !in_quotes => in_brackets = false,
                _ => {}
            }
            escaped = c == '\\' && !escaped;
            parts.last_mut().expect("there is always one").push(c);
        }
        parts.iter().map(|part| part.trim()).filter(|part| !part.is_empty()).map(Address::parse).collect()
    }

    /// A single address.
    pub fn parse(text: &str) -> Result<Address> {
        let invalid = || Error::Undeliverable(format!("{text:?} is no mail address"));
        // Whoever can write a header line could write others as well.
        if text.chars().any(char::is_control) {
            return Err(invalid());
        }
        let (name, address) = match text.trim().strip_suffix('>').and_then(|rest| rest.rsplit_once('<')) {
            Some((name, address)) => (unquoted(name.trim()), address.trim()),
            None => (String::new(), text.trim()),
        };
        let (local, domain) = address.rsplit_once('@').ok_or_else(invalid)?;
        let is_allowed = |c: char| !c.is_whitespace() && !"()<>[]\\,;:\"@".contains(c);
        if local.is_empty() || !local.chars().all(is_allowed) {
            return Err(invalid());
        }
        let is_ip = domain.starts_with('[') && domain.ends_with(']');
        let is_label = |label: &str| !label.is_empty() && label.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_');
        let domain = match is_ip {
            true if domain.chars().all(|c| c.is_ascii_alphanumeric() || "[].:".contains(c)) => domain.to_string(),
            false if domain.split('.').all(is_label) => idna::domain_to_ascii(domain).map_err(|_| invalid())?,
            _ => return Err(invalid()),
        };
        Ok(Address { name: Some(name).filter(|name| !name.is_empty()), local: local.to_string(), domain })
    }

    /// `ada@example.com`
    pub fn mailbox(&self) -> String {
        format!("{}@{}", self.local, self.domain)
    }

    #[cfg(feature = "smtp")]
    pub fn local(&self) -> &str {
        &self.local
    }

    pub fn domain(&self) -> &str {
        &self.domain
    }

    /// The words of a header with this address.
    pub fn to_words(&self) -> Vec<String> {
        let mut words = match &self.name {
            None => return vec![self.mailbox()],
            Some(name) if !name.is_ascii() || name.contains("=?") => encoded_words(name),
            Some(name) => match quoted(name) {
                quoted if quoted.starts_with('"') => vec![quoted],
                plain => plain.split(' ').map(String::from).collect(),
            },
        };
        words.push(format!("<{}>", self.mailbox()));
        words
    }
}

fn unquoted(name: &str) -> String {
    let Some(inner) = name.strip_prefix('"').and_then(|name| name.strip_suffix('"')) else { return name.to_string() };
    let mut escaped = false;
    let keep = |c: &char| {
        escaped = *c == '\\' && !escaped;
        !escaped
    };
    inner.chars().filter(keep).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Vec<(String, String)> {
        let read = Address::parse_list(text).unwrap();
        read.into_iter().map(|address| (address.name.clone().unwrap_or_default(), address.mailbox())).collect()
    }

    #[test]
    fn reading() {
        let one = |name: &str, mailbox: &str| vec![(name.to_string(), mailbox.to_string())];
        assert_eq!(read("ada@example.com"), one("", "ada@example.com"));
        assert_eq!(read(" <ada+news@example.com> "), one("", "ada+news@example.com"));
        assert_eq!(read("Ada Lovelace <ada@example.com>"), one("Ada Lovelace", "ada@example.com"));
        assert_eq!(read("Şule Öz <sule@örnek.com.tr>"), one("Şule Öz", "sule@xn--rnek-4qa.com.tr"));
        assert_eq!(read(r#""O\"Hara, <Jo>" <jo@example.com>"#), one("O\"Hara, <Jo>", "jo@example.com"));
        assert_eq!(read("root@localhost"), one("", "root@localhost"));
        assert_eq!(read("a@[127.0.0.1]"), one("", "a@[127.0.0.1]"));
        let several = read("a@x.com, \"B, C\" <b@x.com>,, D <d@x.com>");
        assert_eq!(several, [("", "a@x.com"), ("B, C", "b@x.com"), ("D", "d@x.com")].map(|(a, b)| (a.to_string(), b.to_string())));
        assert_eq!(read(""), []);
    }

    #[test]
    fn mistakes() {
        for text in [
            "ada",
            "@example.com",
            "ada@",
            "ada@example..com",
            "a b@example.com",
            "ada@exam ple.com",
            "ada@example.com\r\nBcc: all@example.com",
            "Ada\n <ada@example.com>",
            "a@b@example.com",
            "Ada <ada@example.com> x",
        ] {
            let error = Address::parse_list(text).unwrap_err().to_string();
            assert!(error.ends_with("is no mail address"), "{text}: {error}");
        }
    }

    #[test]
    fn writing() {
        let written = |text: &str| Address::parse(text).unwrap().to_words().join(" ");
        for text in ["ada@example.com", "Ada Lovelace <ada@example.com>", r#""Lovelace, \"Ada\"" <ada@example.com>"#] {
            assert_eq!(written(text), text);
        }
        assert_eq!(written("Çağ <c@example.com>"), "=?UTF-8?B?w4dhxJ8=?= <c@example.com>");
        for name in ["Ada", "Lovelace, Ada", "a\\b \"c\"", "Çağ, Ö.", "x@y"] {
            let address = Address::parse(&address_with_name("a@example.com", name)).unwrap();
            assert_eq!((address.name.as_deref(), address.mailbox().as_str()), (Some(name), "a@example.com"));
        }
        assert_eq!(address_with_name("a@example.com", " "), "a@example.com");
    }
}
