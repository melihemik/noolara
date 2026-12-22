//! HTML from other people: taking tags out, and letting only harmless ones through.

/// Escape text for HTML, also inside of attributes (`html_escape`).
///
/// ```
/// # use noolara::support::escape_html;
/// assert_eq!(escape_html("<b title='x'>R&B</b>"), "&lt;b title=&#39;x&#39;&gt;R&amp;B&lt;/b&gt;");
/// ```
pub fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// The text of some HTML (`strip_tags`). Escape it before it becomes part of a page again, as
/// templates do.
///
/// ```
/// # use noolara::support::strip_tags;
/// assert_eq!(strip_tags("<p>1 &lt; 2 and <b>3 > 2</b></p><script>evil()</script>"), "1 < 2 and 3 > 2");
/// ```
pub fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    for token in Tokens::new(html, |_| false) {
        if let Token::Text(text) = token {
            out.push_str(&decode(text));
        }
    }
    out
}

/// Let only harmless HTML through (`sanitize`), for text with formatting that visitors have
/// written. Everything else is removed: scripts, styles, forms, event handlers, `javascript:`
/// links and unknown tags, of which only the text stays.
///
/// ```
/// # use noolara::support::sanitize;
/// let comment = r#"<b onclick="evil()">Hi</b> <a href="javascript:evil()">there</a><script>evil()</script>"#;
/// assert_eq!(sanitize(comment), "<b>Hi</b> <a>there</a>");
/// ```
pub fn sanitize(html: &str) -> String {
    Sanitizer::default().clean(html)
}

/// Which tags and attributes [`sanitize`] lets through.
///
/// ```
/// use noolara::support::Sanitizer;
/// let mut sanitizer = Sanitizer::default();
/// sanitizer.tags.extend(["table", "tr", "td"].map(String::from));
/// assert_eq!(sanitizer.clean("<table><tr><td>1"), "<table><tr><td>1</td></tr></table>");
/// ```
#[derive(Debug, Clone)]
pub struct Sanitizer {
    pub tags: Vec<String>,
    /// Attributes that every tag may have. Links must lead to web pages, mail addresses or phone
    /// numbers.
    pub attributes: Vec<String>,
}

const TAGS: &str = "a abbr acronym address b big blockquote br cite code dd del dfn div dl dt em h1 h2 h3 h4 h5 h6 hr i img ins kbd li \
                    mark ol p pre samp small span strong sub sup time tt u ul var";
const ATTRIBUTES: &str = "href src width height alt cite datetime title class name lang dir abbr";
const URL_ATTRIBUTES: [&str; 10] =
    ["href", "src", "cite", "action", "formaction", "poster", "data", "background", "longdesc", "xlink:href"];
const PROTOCOLS: [&str; 9] = ["http", "https", "mailto", "tel", "sms", "ftp", "sftp", "webcal", "xmpp"];
const IMAGES: [&str; 5] = ["data:image/png;", "data:image/jpeg;", "data:image/gif;", "data:image/webp;", "data:image/avif;"];

pub(crate) const VOID_TAGS: [&str; 13] =
    ["area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track", "wbr"];

/// What is in them isn't HTML, and isn't meant to be read either.
const RAW_TAGS: [&str; 7] = ["script", "style", "iframe", "noembed", "noframes", "noscript", "xmp"];
/// What is in them is text, whatever it looks like.
const TEXT_TAGS: [&str; 2] = ["textarea", "title"];
/// They run code, or change the page around them, whoever asks for them.
const FORBIDDEN_TAGS: [&str; 10] = ["script", "style", "noembed", "noframes", "noscript", "xmp", "plaintext", "base", "meta", "template"];

/// A paragraph ends where one of these starts.
const BLOCKS: [&str; 20] = [
    "address",
    "blockquote",
    "div",
    "dl",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "hr",
    "ol",
    "p",
    "pre",
    "table",
    "ul",
    "section",
    "article",
    "figure",
    "details",
];

impl Default for Sanitizer {
    fn default() -> Self {
        let list = |names: &str| names.split_whitespace().map(String::from).collect();
        Sanitizer { tags: list(TAGS), attributes: list(ATTRIBUTES) }
    }
}

impl Sanitizer {
    fn allows(&self, tag: &str) -> bool {
        self.tags.iter().any(|known| known == tag) && !FORBIDDEN_TAGS.contains(&tag)
    }

    /// The harmless part. All tags in it are closed, so that it can't change the page around it.
    pub fn clean(&self, html: &str) -> String {
        // Nothing is copied: tags are written anew, so whatever is misunderstood here is text to
        // browsers.
        let mut out = String::with_capacity(html.len());
        let mut open: Vec<String> = Vec::new();
        for token in Tokens::new(html, |tag| self.allows(tag)) {
            match token {
                Token::Text(text) => out.push_str(&escape_once(text)),
                Token::Start(name, attributes) if self.allows(&name) => {
                    if let Some(position) = implied_end(&open, &name) {
                        close(&mut out, &mut open, position);
                    }
                    out.push_str(&format!("<{name}"));
                    for (attribute, value) in attributes {
                        if let Some(value) = self.attribute(&attribute, &value) {
                            out.push_str(&format!(" {attribute}=\"{value}\""));
                        }
                    }
                    out.push('>');
                    if !VOID_TAGS.contains(&name.as_str()) {
                        open.push(name);
                    }
                }
                Token::End(name) => {
                    if let Some(position) = open.iter().rposition(|tag| *tag == name) {
                        close(&mut out, &mut open, position);
                    }
                }
                Token::Start(..) => {}
            }
        }
        close(&mut out, &mut open, 0);
        out
    }

    /// The escaped value of an attribute, if it may stay.
    fn attribute(&self, name: &str, value: &str) -> Option<String> {
        if !self.attributes.iter().any(|known| known == name) || name.starts_with("on") {
            return None;
        }
        if !URL_ATTRIBUTES.contains(&name) {
            return Some(escape_once(value));
        }
        let url = decode(value);
        is_harmless_url(&url, name).then(|| escape_html(&url))
    }
}

/// Close open tags down to this one.
fn close(out: &mut String, open: &mut Vec<String>, position: usize) {
    for name in open.drain(position..).rev() {
        out.push_str(&format!("</{name}>"));
    }
}

/// The open tag that ends because another one starts: a list item with the next one.
fn implied_end(open: &[String], name: &str) -> Option<usize> {
    let last = |ends: &[&str], within: &[&str]| {
        let position = open.iter().rposition(|tag| ends.contains(&tag.as_str()) || within.contains(&tag.as_str()))?;
        ends.contains(&open[position].as_str()).then_some(position)
    };
    match name {
        "li" => last(&["li"], &["ul", "ol"]),
        "dt" | "dd" => last(&["dt", "dd"], &["dl"]),
        "tr" => last(&["tr"], &["table"]),
        "td" | "th" => last(&["td", "th"], &["tr", "table"]),
        "a" => last(&["a"], &[]),
        _ if BLOCKS.contains(&name) => last(&["p"], &["li", "td", "th", "dd", "blockquote", "div"]),
        _ => None,
    }
}

fn is_harmless_url(url: &str, attribute: &str) -> bool {
    // Browsers overlook these.
    let url: String = url.chars().filter(|c| !c.is_whitespace() && !c.is_control()).collect::<String>().to_lowercase();
    match url.split_once(':') {
        Some((scheme, _)) if !scheme.contains(['/', '?', '#']) => {
            PROTOCOLS.contains(&scheme) || (attribute == "src" && IMAGES.iter().any(|start| url.starts_with(start)))
        }
        _ => true,
    }
}

/// The character reference at the start of some text (`&amp;`, `&#39;`).
fn reference(text: &str) -> Option<&str> {
    let end = text.find(';').filter(|end| *end <= 32)?;
    let name = &text[1..end];
    let is_name = name.starts_with(|c: char| c.is_ascii_alphabetic()) && name.bytes().all(|b| b.is_ascii_alphanumeric());
    let is_number = |digits: &str| match digits.strip_prefix(['x', 'X']) {
        Some(hex) => !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()),
        None => !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()),
    };
    (is_name || name.strip_prefix('#').is_some_and(is_number)).then(|| &text[..=end])
}

/// Escape text that may have character references already: `&amp;` stays as it is
/// (`ERB::Util.html_escape_once`).
///
/// ```
/// # use noolara::support::escape_once;
/// assert_eq!(escape_once("1 < 2 &amp; 3"), "1 &lt; 2 &amp; 3");
/// ```
pub fn escape_once(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    each_reference(text, |plain, reference| {
        out.push_str(&escape_html(plain));
        out.push_str(reference);
    });
    out
}

/// Replace character references by what they stand for. Those with uncommon names stay.
fn decode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    each_reference(text, |plain, reference| {
        out.push_str(plain);
        match decode_reference(reference) {
            Some(c) => out.push(c),
            None => out.push_str(reference),
        }
    });
    out
}

/// Go through text and the character references after it.
fn each_reference(text: &str, mut each: impl FnMut(&str, &str)) {
    let (mut start, mut from) = (0, 0);
    while let Some(found) = text[from..].find('&') {
        let position = from + found;
        match reference(&text[position..]) {
            Some(reference) => {
                each(&text[start..position], reference);
                from = position + reference.len();
                start = from;
            }
            None => from = position + 1,
        }
    }
    each(&text[start..], "");
}

fn decode_reference(reference: &str) -> Option<char> {
    let name = reference.strip_prefix('&')?.strip_suffix(';')?;
    if let Some(number) = name.strip_prefix('#') {
        let code = match number.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16),
            None => number.parse(),
        };
        return code.ok().and_then(char::from_u32).filter(|c| *c != '\0');
    }
    Some(match name {
        "amp" | "AMP" => '&',
        "lt" | "LT" => '<',
        "gt" | "GT" => '>',
        "quot" | "QUOT" => '"',
        "apos" => '\'',
        "nbsp" => '\u{a0}',
        "colon" => ':',
        "sol" => '/',
        "Tab" => '\t',
        "NewLine" => '\n',
        "hellip" => '…',
        "ndash" => '–',
        "mdash" => '—',
        "lsquo" => '‘',
        "rsquo" => '’',
        "ldquo" => '“',
        "rdquo" => '”',
        "laquo" => '«',
        "raquo" => '»',
        "copy" => '©',
        "euro" => '€',
        _ => return None,
    })
}

#[derive(Debug, PartialEq)]
enum Token<'a> {
    Text(&'a str),
    /// The name and the attributes, whose values still have their character references.
    Start(String, Vec<(String, String)>),
    End(String),
}

/// Splits HTML the way browsers do.
struct Tokens<'a, F> {
    rest: &'a str,
    /// The tag that has to end before there are tags again.
    raw: Option<String>,
    allows: F,
}

impl<'a, F: Fn(&str) -> bool> Tokens<'a, F> {
    fn new(html: &'a str, allows: F) -> Self {
        Tokens { rest: html, raw: None, allows }
    }

    fn take(&mut self, length: usize) -> &'a str {
        let (taken, rest) = self.rest.split_at(length);
        self.rest = rest;
        taken
    }

    /// Skip a comment, and what browsers take for one.
    fn skip_comment(&mut self) {
        let comment = self.rest.strip_prefix("<!--");
        let end = match comment {
            Some(text) if text.starts_with('>') => Some(5),
            Some(text) if text.starts_with("->") => Some(6),
            Some(text) => [("-->", 3), ("--!>", 4)].iter().filter_map(|(end, len)| Some(text.find(end)? + 4 + len)).min(),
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
            text = text.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '/');
            if let Some(rest) = text.strip_prefix('>') {
                self.rest = rest;
                return Some(if is_end { Token::End(name) } else { Token::Start(name, attributes) });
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
            if !attributes.iter().any(|(known, _)| *known == attribute) {
                attributes.push((attribute, value.to_string()));
            }
        }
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

impl<'a, F: Fn(&str) -> bool> Iterator for Tokens<'a, F> {
    type Item = Token<'a>;

    fn next(&mut self) -> Option<Token<'a>> {
        if let Some(name) = self.raw.take() {
            let content = self.take(end_of_raw(self.rest, &name).unwrap_or(self.rest.len()));
            if TEXT_TAGS.contains(&name.as_str()) && !content.is_empty() {
                return Some(Token::Text(content));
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
            if let Token::Start(name, _) = &tag {
                let is_raw = RAW_TAGS.contains(&name.as_str()) || (name == "template" && !(self.allows)(name));
                if is_raw || TEXT_TAGS.contains(&name.as_str()) {
                    self.raw = Some(name.clone());
                }
            }
            return Some(tag);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text() {
        assert_eq!(strip_tags("<p>Hello <b>World</b></p>"), "Hello World");
        assert_eq!(strip_tags("1 < 2 <3 & a<b"), "1 < 2 <3 & a");
        assert_eq!(strip_tags("<a title=\"1 > 2\">x</a><!-- > <b> -->y<!DOCTYPE x>z<?php ?>"), "xyz");
        assert_eq!(strip_tags("Caf&eacute; &amp; &#199;ay &#x131;&hellip;"), "Caf&eacute; & Çay ı…");
        assert_eq!(strip_tags("a<style>b{}</style><script>c</scripty>d</script >e<title><i>f</i></title>"), "ae<i>f</i>");
        assert_eq!(strip_tags("a<b"), "a");
        assert_eq!(strip_tags("çok <b>güzel</b> <"), "çok güzel <");
    }

    #[test]
    fn harmless_html_stays() {
        for html in [
            "<p>Hi <a href=\"/x?a=1&amp;b=2\" title=\"R&amp;B\">there</a> &eacute; &lt;3</p>",
            "<ul><li>1</li><li>2</li></ul><br><img src=\"data:image/png;base64,AAAA\" alt=\"x\">",
            "<a href=\"mailto:a@b.c\">m</a><a href=\"HTTPS://x.y\">w</a><a href=\"x:y/..#a:b\"></a>".replace("x:y/..#a:b", "/a:b").as_str(),
            "ağ <time datetime=\"2026-12-22\">bugün</time>",
        ] {
            assert_eq!(sanitize(html), html);
        }
        assert_eq!(sanitize("<P CLASS=x>a<p>b<div>c"), "<p class=\"x\">a</p><p>b</p><div>c</div>");
        assert_eq!(sanitize("<ul><li>1<li>2<ul><li>3</ul></ul>"), "<ul><li>1</li><li>2<ul><li>3</li></ul></li></ul>");
        assert_eq!(sanitize("</div></p>x</b><i>y"), "x<i>y</i>", "the page around it stays whole");
        assert_eq!(sanitize("1 < 2 & \"3\""), "1 &lt; 2 &amp; &quot;3&quot;");
    }

    #[test]
    fn attacks() {
        for (html, clean) in [
            ("<script>alert(1)</script>x", "x"),
            ("<SCRIPT SRC=//evil.com/x.js></SCRIPT>", ""),
            ("<img src=x onerror=alert(1)>", "<img src=\"x\">"),
            ("<img src=\"x\"onerror=\"alert(1)\">", "<img src=\"x\">"),
            ("<a href=\"javascript:alert(1)\">x</a>", "<a>x</a>"),
            ("<a href=\" jav&#x09;ascript:alert(1)\">x</a>", "<a>x</a>"),
            ("<a href=\"&#106;avascript&colon;alert(1)\">x</a>", "<a>x</a>"),
            ("<a href=\"\u{1}javascript:alert(1)\">x</a>", "<a>x</a>"),
            ("<a href='java\nscript:alert(1)'>x</a>", "<a>x</a>"),
            ("<a href=\"data:text/html,<script>\">x</a>", "<a>x</a>"),
            ("<img src=\"data:image/svg+xml,x\">", "<img>"),
            ("<a href=\"vbscript:x\">x</a>", "<a>x</a>"),
            ("<svg><style><img src=x onerror=alert(1)></style></svg>", ""),
            (
                "<math><mtext><table><mglyph><style><!--</style><img title=\"--&gt;&lt;img src=1 onerror=alert(1)&gt;\">",
                "<img title=\"--&gt;&lt;img src=1 onerror=alert(1)&gt;\">",
            ),
            ("<noscript><p title=\"</noscript><img src=x onerror=alert(1)>\">", "<img src=\"x\">&quot;&gt;"),
            ("<!--><img src=x onerror=alert(1)>-->", "<img src=\"x\">--&gt;"),
            ("<a title='\"><script>alert(1)</script>'>x</a>", "<a title=\"&quot;&gt;&lt;script&gt;alert(1)&lt;/script&gt;\">x</a>"),
            ("<b/onclick=alert(1)//>x", "<b>x</b>"),
            ("<iframe src=//evil.com></iframe><form action=/x><input name=a>y</form>", "y"),
            ("<<b>script>alert(1)<</b>/script>", "&lt;<b>script&gt;alert(1)&lt;</b>/script&gt;"),
            ("<a href=\"javascript&unknown;:alert(1)\">x</a>", "<a>x</a>"),
            ("<img src=x", ""),
        ] {
            assert_eq!(sanitize(html), clean, "{html}");
        }
        let mut generous = Sanitizer::default();
        generous.tags.extend(["script", "style", "iframe", "textarea"].map(String::from));
        generous.attributes.extend(["onclick", "style"].map(String::from));
        assert_eq!(
            generous.clean("<script>x</script><style>y</style><b onclick=x style='color: red'>z</b>"),
            "<b style=\"color: red\">z</b>"
        );
        assert_eq!(generous.clean("<iframe src=https://v.com/1><b></iframe>"), "<iframe src=\"https://v.com/1\"></iframe>");
        assert_eq!(generous.clean("<textarea><b></textarea>"), "<textarea>&lt;b&gt;</textarea>");
    }
}
