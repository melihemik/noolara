//! Letting only harmless HTML through.

use super::references::{decode, escape_html};
use super::tree::{Element, Node, parse, write};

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

/// They run code, or change the page around them, whoever asks for them.
const FORBIDDEN_TAGS: [&str; 10] = ["script", "style", "noembed", "noframes", "noscript", "xmp", "plaintext", "base", "meta", "template"];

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
        write(&self.filter(parse(html)))
    }

    /// The same for a tree. HTML of the app itself stays as it is.
    pub(crate) fn filter(&self, nodes: Vec<Node>) -> Vec<Node> {
        let mut clean = Vec::with_capacity(nodes.len());
        for node in nodes {
            let Node::Element(Element { name, attributes, children }) = node else {
                clean.push(node);
                continue;
            };
            let children = self.filter(children);
            if self.allows(&name) {
                let attributes = attributes.into_iter().filter_map(|(name, value)| Some((self.attribute(&name, &value)?, name)));
                let attributes = attributes.map(|(value, name)| (name, value)).collect();
                clean.push(Node::Element(Element { name, attributes, children }));
            } else {
                clean.extend(children);
            }
        }
        clean
    }

    /// The escaped value of an attribute, if it may stay.
    fn attribute(&self, name: &str, value: &str) -> Option<String> {
        if !self.attributes.iter().any(|known| known == name) || name.starts_with("on") {
            return None;
        }
        if !URL_ATTRIBUTES.contains(&name) {
            return Some(value.to_string());
        }
        let url = decode(value);
        is_harmless_url(&url, name == "src").then(|| escape_html(&url))
    }
}

/// Whether nothing happens when somebody follows a link, or a page loads an image.
pub(crate) fn is_harmless_url(url: &str, is_source: bool) -> bool {
    // Browsers overlook these.
    let url: String = url.chars().filter(|c| !c.is_whitespace() && !c.is_control()).collect::<String>().to_lowercase();
    match url.split_once(':') {
        Some((scheme, _)) if !scheme.contains(['/', '?', '#']) => {
            PROTOCOLS.contains(&scheme) || (is_source && IMAGES.iter().any(|start| url.starts_with(start)))
        }
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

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
            ("<a href=\"&#106avascript:alert(1)\">x</a>", "<a href=\"&amp;#106avascript:alert(1)\">x</a>"),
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
            ("<!-- - -- --!><img src=x onerror=alert(1)>--->", "<img src=\"x\">---&gt;"),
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

    /// Nobody can keep the server busy with a text.
    #[test]
    fn it_takes_no_longer_for_strange_html() {
        let attributes: String = (0..50_000).map(|n| format!(" a{n}=1")).collect();
        let pieces =
            ["<b>", "<li>", "<p>", "<b></i>", "</b>", "&", "<", "<!---->", "<!-- -- ", "<a b", "<a b=c>", "<script>", "<script></x>"];
        let strange = pieces.iter().map(|piece| piece.repeat(50_000)).chain([format!("<p{attributes}>")]);
        for html in strange {
            let started = Instant::now();
            sanitize(&html);
            assert!(started.elapsed() < Duration::from_secs(10), "{}", &html[..20]);
        }
    }
}
