//! Texts without their formatting.

use super::attachment::{TAG, What};
use super::content::RichText;
use crate::support::html::{Element, Node, decode, parse};

/// The text as people would type it: lists with bullets, paragraphs with an empty line between
/// them.
pub(super) fn plain_text(text: &RichText) -> String {
    let mut writer = Writer { text, out: String::new(), breaks: 0, gap: 0, is_new_line: true };
    writer.nodes(&text.nodes(), Place::default());
    writer.trim();
    writer.out
}

/// What is around a node.
#[derive(Clone, Copy, Default)]
struct Place {
    is_preformatted: bool,
    /// How many lists it is in.
    depth: usize,
    /// The position in a numbered list, or `None` in one with bullets.
    number: Option<usize>,
}

struct Writer<'a> {
    text: &'a RichText,
    out: String,
    /// Line breaks since the last text.
    breaks: usize,
    /// How many line breaks blocks want before the next text.
    gap: usize,
    /// Whether there is nothing in the line that a block would have to be apart from.
    is_new_line: bool,
}

impl Writer<'_> {
    fn nodes(&mut self, nodes: &[Node], place: Place) {
        for node in nodes {
            match node {
                Node::Text(text) if place.is_preformatted => self.preformatted(&decode(text)),
                Node::Text(text) => self.words(&decode(text)),
                Node::Element(element) => self.element(element, place),
                Node::Html(_) => {}
            }
        }
    }

    /// Take away spaces at the end of a line.
    fn trim(&mut self) {
        self.out.truncate(self.out.trim_end_matches(' ').len());
    }

    /// Write something that isn't empty.
    fn push(&mut self, text: &str) {
        let lines = self.gap + self.breaks;
        if lines > 0 && !self.out.is_empty() {
            self.trim();
            self.out.extend(std::iter::repeat_n('\n', lines));
        }
        (self.gap, self.breaks, self.is_new_line) = (0, 0, false);
        self.out.push_str(text);
    }

    /// Browsers show any white space as a single space, and none at the start of a line.
    fn words(&mut self, text: &str) {
        let is_space = |c: char| c.is_ascii_whitespace();
        let mut words = text.split(is_space).filter(|word| !word.is_empty()).peekable();
        let is_at_start = self.is_new_line || self.gap + self.breaks > 0 || self.out.is_empty();
        if text.starts_with(is_space) && !is_at_start && !self.out.ends_with(' ') {
            self.out.push(' ');
        }
        while let Some(word) = words.next() {
            self.push(&word.replace('\u{a0}', " "));
            if words.peek().is_some() || text.ends_with(is_space) {
                self.out.push(' ');
            }
        }
    }

    fn preformatted(&mut self, text: &str) {
        for (index, line) in text.split('\n').enumerate() {
            self.breaks += usize::from(index > 0);
            if !line.is_empty() {
                self.push(line);
            }
        }
    }

    /// A block with this many line breaks around it.
    fn block(&mut self, margin: usize, write: impl FnOnce(&mut Self)) {
        if !self.is_new_line {
            self.gap = self.gap.max(margin);
        }
        let before = self.out.len();
        write(self);
        if self.out.len() > before {
            // Browsers don't show those at the end.
            self.breaks = 0;
        }
        self.is_new_line = false;
        self.gap = self.gap.max(margin);
    }

    fn element(&mut self, element: &Element, place: Place) {
        let children = &element.children;
        match element.name.as_str() {
            TAG => self.attachment(element),
            "br" => self.breaks += 1,
            "img" => {
                if let Some(alt) = element.get("alt").filter(|alt| !alt.trim().is_empty()) {
                    self.push(&format!("[{}]", alt.trim()));
                }
            }
            "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "hr" | "table" | "dl" => self.block(2, |w| w.nodes(children, place)),
            "div" | "tr" | "dt" | "dd" | "address" | "section" | "article" | "figure" | "details" => {
                self.block(1, |w| w.nodes(children, place));
            }
            "pre" => self.block(2, |w| w.nodes(children, Place { is_preformatted: true, ..place })),
            "td" | "th" => {
                if !self.is_new_line && self.gap == 0 && !self.out.is_empty() {
                    self.out.push('\t');
                }
                self.nodes(children, place);
            }
            "figcaption" => self.enclosed("[", children, place, "]"),
            "blockquote" => self.block(2, |w| w.enclosed("“", children, place, "”")),
            "ul" | "ol" => {
                let margin = if place.depth > 0 { 1 } else { 2 };
                self.block(margin, |w| w.list(element, place.depth + 1));
            }
            "li" => self.item(element, place),
            _ => self.nodes(children, place),
        }
    }

    /// Something in brackets or quotes, which are directly around the text.
    fn enclosed(&mut self, start: &str, nodes: &[Node], place: Place, end: &str) {
        self.push(start);
        self.is_new_line = true;
        self.nodes(nodes, place);
        self.trim();
        (self.gap, self.breaks) = (0, 0);
        self.push(end);
    }

    fn list(&mut self, list: &Element, depth: usize) {
        let first = list.get("start").and_then(|start| start.trim().parse().ok()).unwrap_or(1);
        let mut number = (list.name == "ol").then_some(first);
        for node in &list.children {
            self.nodes(std::slice::from_ref(node), Place { depth, number, is_preformatted: false });
            if matches!(node, Node::Element(item) if item.name == "li") {
                number = number.map(|number: usize| number.saturating_add(1));
            }
        }
    }

    fn item(&mut self, item: &Element, place: Place) {
        self.block(1, |w| {
            let bullet = place.number.map_or("•".to_string(), |number| format!("{number}."));
            w.push(&format!("{}{bullet} ", "  ".repeat(place.depth.saturating_sub(1))));
            w.is_new_line = true;
            w.nodes(&item.children, place);
            w.trim();
            // Items stay together, also if there are paragraphs in them.
            w.gap = 0;
        });
    }

    fn attachment(&mut self, attachment: &Element) {
        let caption = attachment.get("caption").filter(|caption| !caption.trim().is_empty());
        let text = match self.text.what(attachment) {
            What::Record(record) => record.plain_text.clone(),
            What::File(blob) => format!("[{}]", caption.as_deref().unwrap_or(&blob.filename)),
            What::Image(_) => format!("[{}]", caption.as_deref().unwrap_or("Image")),
            What::Content(html) => {
                self.nodes(&parse(&html), Place::default());
                return;
            }
            What::Missing | What::Unknown => match caption.or_else(|| attachment.get("filename")) {
                Some(name) => format!("[{name}]"),
                None => super::MISSING.to_string(),
            },
        };
        if !text.is_empty() {
            if self.out.ends_with(']') && text.starts_with('[') && self.gap + self.breaks == 0 {
                self.out.push(' ');
            }
            self.push(&text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(html: &str) -> String {
        plain_text(&RichText::from(html))
    }

    #[test]
    fn blocks_and_lines() {
        for (html, expected) in [
            ("", ""),
            ("Hello &amp; <b>good</b>\n   <i>bye</i>", "Hello & good bye"),
            ("<div>One<br>Two<br><br>Three</div>", "One\nTwo\n\nThree"),
            ("<div>One<br></div><div><br></div><div>Two</div>", "One\n\nTwo"),
            ("<p>One</p>\n<p>Two</p>\n", "One\n\nTwo"),
            ("<h1>Title</h1><div>Text</div><h2>Other</h2>", "Title\n\nText\n\nOther"),
            ("One<p> Two </p>Three", "One\n\nTwo\n\nThree"),
            ("<div>a&nbsp; b</div>", "a  b"),
            ("<pre>fn main() {\n    x\n\n}\n</pre><div>end</div>", "fn main() {\n    x\n\n}\n\nend"),
            ("<div>a<script>x</script><style>y</style>b</div>", "ab"),
            ("<p>a</p><hr><p>b</p>", "a\n\nb"),
            ("<table><tr><th>a</th><td>b</td></tr><tr><td>c</td><td>d</td></tr></table>", "a\tb\nc\td"),
            ("<a href=\"/x\">link</a>, <img src=\"/x.png\" alt=\"Logo\"> <img src=\"/y.png\">", "link, [Logo]"),
        ] {
            assert_eq!(text(html), expected, "{html}");
        }
    }

    #[test]
    fn lists_and_quotes() {
        for (html, expected) in [
            ("<ul><li>a</li><li>b</li></ul><div>c</div>", "• a\n• b\n\nc"),
            (
                "<ol><li>a</li><li>b<ul><li>c<ol start=\"3\"><li>d</li></ol></li></ul></li><li>e</li></ol>",
                "1. a\n2. b\n  • c\n    3. d\n3. e",
            ),
            ("<ul>\n  <li><p>a</p></li>\n  <li></li>\n  <li>b</li>\n</ul>", "• a\n•\n• b"),
            ("<div>x</div><blockquote>a<br>b</blockquote><div>y</div>", "x\n\n“a\nb”\n\ny"),
            ("<blockquote><p>a</p><p>b </p></blockquote>", "“a\n\nb”"),
            ("<blockquote></blockquote>", "“”"),
            ("<figure><img src=\"/x\"><figcaption>a <b>b</b> </figcaption></figure>c", "[a b]\nc"),
        ] {
            assert_eq!(text(html), expected, "{html}");
        }
    }

    #[test]
    fn attachments() {
        let image = |more: &str| format!("<{TAG} content-type=\"image/png\" url=\"https://x.y/z.png\"{more}></{TAG}>");
        assert_eq!(text(&format!("<div>a {}</div>", image(""))), "a [Image]");
        assert_eq!(text(&format!("{}{}", image(" caption=\"1 &lt; 2\""), image(""))), "[1 < 2] [Image]");
        assert_eq!(text(&format!("<{TAG} content=\"&lt;p&gt;x&lt;/p&gt;\"></{TAG}>")), "x");
        assert_eq!(text(&format!("<{TAG}></{TAG}>")), "☒");
        assert_eq!(text(&format!("<{TAG} filename=\"a.pdf\"></{TAG}>")), "[a.pdf]");
    }
}
