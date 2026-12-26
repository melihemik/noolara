//! Which mailbox gets which mail.

use super::message::Message;
use super::mime::Address;
use crate::http::Params;
use regex::{Regex, RegexBuilder};
use std::fmt;

/// Which mails a [mailbox](super::Mailbox) gets, see [the module](super#which-mail-goes-where).
/// It's made from a pattern for addresses, from a [`Regex`] for them, from several of these, or
/// with [`when`].
pub struct Rule(Result<Vec<Condition>, String>);

pub(super) enum Condition {
    Everything,
    /// The pattern, and how it was written.
    Address(Regex, String),
    Function(Box<dyn Fn(&Message) -> bool + Send + Sync>),
}

/// The mails for which a function says yes:
///
/// ```no_run
/// # use noolara::prelude::*;
/// # struct BillsMailbox;
/// # impl Mailbox for BillsMailbox { async fn process(_: IncomingMail) -> Result<()> { Ok(()) } }
/// use noolara::mailbox::when;
///
/// # fn f(app: Application) -> Application {
/// app.mailbox::<BillsMailbox>(when(|mail| mail.attachments().iter().any(|file| file.content_type == "application/pdf")))
/// # }
/// ```
pub fn when(is_right: impl Fn(&Message) -> bool + Send + Sync + 'static) -> Rule {
    Rule(Ok(vec![Condition::Function(Box::new(is_right))]))
}

impl From<&str> for Rule {
    fn from(pattern: &str) -> Self {
        if pattern == "*" {
            return Rule(Ok(vec![Condition::Everything]));
        }
        Rule(compile(pattern).map(|compiled| vec![Condition::Address(compiled, pattern.into())]))
    }
}

impl From<String> for Rule {
    fn from(pattern: String) -> Self {
        pattern.as_str().into()
    }
}

impl From<Regex> for Rule {
    fn from(pattern: Regex) -> Self {
        let text = format!("/{pattern}/");
        Rule(Ok(vec![Condition::Address(pattern, text)]))
    }
}

impl<T: Into<Rule>> From<Vec<T>> for Rule {
    fn from(rules: Vec<T>) -> Self {
        Rule(rules.into_iter().map(|rule| rule.into().0).collect::<Result<Vec<_>, _>>().map(|rules| rules.into_iter().flatten().collect()))
    }
}

impl<T: Into<Rule>, const N: usize> From<[T; N]> for Rule {
    fn from(rules: [T; N]) -> Self {
        Vec::from(rules).into()
    }
}

impl Rule {
    /// Its conditions, one of which is enough, or what is wrong with it.
    pub(super) fn conditions(self) -> Result<Vec<Condition>, String> {
        self.0
    }
}

/// `reply+:token@example.com` as a regular expression. Without a domain, any will do.
fn compile(pattern: &str) -> Result<Regex, String> {
    let (local, domain) = pattern.split_once('@').unwrap_or((pattern, "*"));
    if local.is_empty() || domain.is_empty() || domain.contains('@') || pattern.contains(char::is_whitespace) {
        return Err(format!("{pattern:?} is no pattern for mail addresses, such as \"support@example.com\" or \"reply+:token\""));
    }
    let expression = format!("^{}@{}$", expression_for(local), expression_for(domain));
    // Mail servers don't tell capital letters from small ones.
    let compiled = RegexBuilder::new(&expression).case_insensitive(true).build();
    compiled.map_err(|_| format!("the pattern {pattern:?} uses a name twice"))
}

fn expression_for(pattern: &str) -> String {
    let mut out = String::new();
    let mut rest = pattern;
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        let length = rest.find(|c: char| !c.is_ascii_alphanumeric() && c != '_').unwrap_or(rest.len());
        let name = &rest[..length];
        if c == ':' && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
            out.push_str(&format!("(?P<{name}>[^@]+?)"));
            rest = &rest[length..];
        } else if c == '*' {
            out.push_str("[^@]*");
        } else {
            out.push_str(&regex::escape(c.encode_utf8(&mut [0; 4])));
        }
    }
    out
}

impl fmt::Display for Condition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Condition::Everything => "*",
            Condition::Address(_, text) => text,
            Condition::Function(_) => "a function",
        })
    }
}

impl Condition {
    /// Whether one of these addresses is the right one, with what the names in the pattern stand
    /// for.
    pub(super) fn fits_address(&self, addresses: &[&Address]) -> Option<Params> {
        let Condition::Address(pattern, _) = self else { return None };
        addresses.iter().find_map(|address| {
            let found = pattern.captures(&address.address)?;
            let mut params = Params::new();
            for name in pattern.capture_names().flatten() {
                if let Some(value) = found.name(name) {
                    params.insert(name, value.as_str());
                }
            }
            Some(params)
        })
    }

    /// The same for a mail to these addresses.
    pub(super) fn fits(&self, mail: &Message, addresses: &[&Address]) -> Option<Params> {
        match self {
            Condition::Everything => Some(Params::new()),
            Condition::Address(..) => self.fits_address(addresses),
            Condition::Function(is_right) => is_right(mail).then(Params::new),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(rule: impl Into<Rule>, address: &str) -> Option<String> {
        let mail = Message::parse(format!("To: joe@example.org, {address}\n\n"));
        let addresses: Vec<&Address> = mail.recipients().collect();
        let conditions = rule.into().conditions().unwrap();
        conditions.iter().find_map(|condition| condition.fits(&mail, &addresses)).map(|params| params.to_value().to_string())
    }

    #[test]
    fn patterns() {
        for (pattern, address, params) in [
            ("support@example.com", "support@example.com", Some("{}")),
            ("support@example.com", "Ada <SUPPORT@Example.com>", Some("{}")),
            ("support@example.com", "support@example.org", None),
            ("support@example.com", "xsupport@example.com", None),
            ("support@example.com", "support@exampleXcom", None),
            // Any domain will do.
            ("support", "support@example.com", Some("{}")),
            ("support", "support@localhost", Some("{}")),
            ("support", "support2@example.com", None),
            ("reply+:token@example.com", "reply+Abc123@example.com", Some(r#"{"token":"Abc123"}"#)),
            ("reply+:token@example.com", "reply+@example.com", None),
            (":kind-:id", "posts-12-7@example.com", Some(r#"{"kind":"posts","id":"12-7"}"#)),
            (":user@:tenant.example.com", "ada@acme.example.com", Some(r#"{"user":"ada","tenant":"acme"}"#)),
            ("*@replies.example.com", "a.b@replies.example.com", Some("{}")),
            ("sales*", "sales-eu@example.com", Some("{}")),
            ("*", "", Some("{}")),
        ] {
            assert_eq!(found(pattern, address).as_deref(), params, "{pattern} {address}");
        }
    }

    #[test]
    fn other_rules() {
        assert_eq!(found(["help", "support"], "support@example.com").as_deref(), Some("{}"));
        assert_eq!(found(vec!["help".to_string()], "support@example.com"), None);
        let pattern = || Regex::new(r"^(?<name>\w+)\+(?<id>\d+)@").unwrap();
        assert_eq!(found(pattern(), "ada+7@example.com").as_deref(), Some(r#"{"name":"ada","id":"7"}"#));
        assert_eq!(found(pattern(), "ada@example.com"), None);
        assert_eq!(found(when(|mail| mail.to().len() == 2), "ada@example.com").as_deref(), Some("{}"));
    }

    #[test]
    fn mistakes() {
        for pattern in ["", "@example.com", "a@", "a@b@c", "a b@example.com"] {
            let problem = Rule::from(pattern).conditions().err().unwrap();
            assert!(problem.starts_with(&format!("{pattern:?} is no pattern")), "{problem}");
        }
        assert!(Rule::from([":a-:a", "x"]).conditions().is_err_and(|problem| problem.contains("a name twice")));
    }
}
