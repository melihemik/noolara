//! Splitting HTML into tags and text, the way browsers do.

/// What is in them isn't HTML, and isn't meant to be read either.
const RAW_TAGS: [&str; 8] = ["script", "style", "iframe", "noembed", "noframes", "noscript", "template", "xmp"];
/// What is in these is HTML after all, but browsers only care about it later, or not at all.
const LATER_TAGS: [&str; 2] = ["noscript", "template"];
/// What is in them is text, whatever it looks like.
const TEXT_TAGS: [&str; 2] = ["textarea", "title"];

/// Nobody needs more attributes for one tag, and all are compared with each other.
const MAX_ATTRIBUTES: usize = 100;

#[derive(Debug, PartialEq)]
pub(super) enum Token<'a> {
    /// With its character references.
    Text(&'a str),
    /// What isn't HTML, such as a script.
    Raw(&'a str),
    /// The name and the attributes, whose values still have their character references.
    Start {
        name: String,
        attributes: Vec<(String, String)>,
        is_closed: bool,
    },
    End(String),
}

pub(super) struct Tokens<'a> {
    rest: &'a str,
    /// The tag that has to end before there are tags again.
    raw: Option<String>,
    /// Whether to go through everything that is there.
    is_page: bool,
}

impl<'a> Tokens<'a> {
    /// HTML from other people: what is hidden from readers is left out.
    pub fn new(html: &'a str) -> Self {
        Tokens { rest: html, raw: None, is_page: false }
    }

    /// A page of the app itself, with everything that is in it.
    pub fn of_page(html: &'a str) -> Self {
        Tokens { rest: html, raw: None, is_page: true }
    }

    fn take(&mut self, length: usize) -> &'a str {
        let (taken, rest) = self.rest.split_at(length);
        self.rest = rest;
        taken
    }

    /// Skip a comment, and what browsers take for one.
    fn skip_comment(&mut self) {
        let end = match self.rest.strip_prefix("<!--") {
            Some(text) if text.starts_with('>') => Some(5),
            Some(text) if text.starts_with("->") => Some(6),
            Some(text) => end_of_comment(text).map(|end| end + 4),
            None => self.rest.find('>').map(|end| end + 1),
        };
        self.take(end.unwrap_or(self.rest.len()));
    }

    /// The tag that starts here. None if it never ends.
    fn tag(&mut self) -> Option<Token<'a>> {
        let is_end = self.rest.starts_with("</");
        let text = &self.rest[if is_end { 2 } else { 1 }..];
        let length = text.find(|c: char| c.is_ascii_whitespace() || c == '/' || c == '>')?;
        let name = text[..length].to_ascii_lowercase();
        let mut attributes = Vec::new();
        let mut text = &text[length..];
        loop {
            let before = text;
            text = text.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '/');
            if let Some(rest) = text.strip_prefix('>') {
                self.rest = rest;
                let is_closed = before[..before.len() - text.len()].ends_with('/');
                return Some(if is_end { Token::End(name) } else { Token::Start { name, attributes, is_closed } });
            }
            // An equals sign at the start is part of the name.
            let ends = |c: char| c.is_ascii_whitespace() || matches!(c, '/' | '>' | '=');
            let first = text.chars().next()?.len_utf8();
            let length = first + text[first..].find(ends)?;
            let attribute = text[..length].to_ascii_lowercase();
            text = text[length..].trim_start_matches(|c: char| c.is_ascii_whitespace());
            let mut value = "";
            if let Some(rest) = text.strip_prefix('=') {
                let rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace());
                let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''));
                let start = usize::from(quote.is_some());
                let length = match quote {
                    Some(quote) => rest[start..].find(quote)?,
                    None => rest.find(|c: char| c.is_ascii_whitespace() || c == '>')?,
                };
                value = &rest[start..start + length];
                text = &rest[start + length + start..];
            }
            if attributes.len() < MAX_ATTRIBUTES && !attributes.iter().any(|(known, _)| *known == attribute) {
                attributes.push((attribute, value.to_string()));
            }
        }
    }
}

/// The length of what is left of a comment, with its end.
fn end_of_comment(text: &str) -> Option<usize> {
    let mut from = 0;
    loop {
        let end = from + text[from..].find("--")? + 2;
        if text[end..].starts_with('>') {
            return Some(end + 1);
        } else if text[end..].starts_with("!>") {
            return Some(end + 2);
        }
        from = end - 1;
    }
}

/// Where the end tag of a raw element starts.
fn end_of_raw(text: &str, name: &str) -> Option<usize> {
    let mut from = 0;
    loop {
        let start = from + text[from..].find("</")?;
        let after = &text[start + 2..];
        let is_name = after.get(..name.len()).is_some_and(|found| found.eq_ignore_ascii_case(name));
        if is_name && after[name.len()..].starts_with(|c: char| c.is_ascii_whitespace() || c == '/' || c == '>') {
            return Some(start);
        }
        from = start + 2;
    }
}

impl<'a> Iterator for Tokens<'a> {
    type Item = Token<'a>;

    fn next(&mut self) -> Option<Token<'a>> {
        if let Some(name) = self.raw.take() {
            let content = self.take(end_of_raw(self.rest, &name).unwrap_or(self.rest.len()));
            if TEXT_TAGS.contains(&name.as_str()) && !content.is_empty() {
                return Some(Token::Text(content));
            } else if self.is_page && !content.is_empty() {
                return Some(Token::Raw(content));
            }
        }
        loop {
            if self.rest.is_empty() {
                return None;
            }
            let mut after = self.rest.chars().skip(1);
            let is_tag = match (self.rest.starts_with('<'), after.next(), after.next()) {
                (true, Some('/'), Some(c)) | (true, Some(c), _) if c.is_ascii_alphabetic() => true,
                (true, Some('!' | '?' | '/'), _) => false,
                _ => {
                    // Text goes on until something that may be a tag.
                    let first = self.rest.chars().next().map_or(0, char::len_utf8);
                    let length = self.rest[first..].find('<').map_or(self.rest.len(), |position| first + position);
                    return Some(Token::Text(self.take(length)));
                }
            };
            if !is_tag {
                self.skip_comment();
                continue;
            }
            let Some(tag) = self.tag() else {
                self.rest = "";
                return None;
            };
            if let Token::Start { name, .. } = &tag {
                let is_one_of = |tags: &[&str]| tags.contains(&name.as_str());
                if is_one_of(&TEXT_TAGS) || (is_one_of(&RAW_TAGS) && !(self.is_page && is_one_of(&LATER_TAGS))) {
                    self.raw = Some(name.clone());
                }
            }
            return Some(tag);
        }
    }
}
