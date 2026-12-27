//! HTML as a tree of elements.

use super::references::{decode, escape_html, escape_once};
use super::tokens::{Token, Tokens};

/// They have no content, and no end tag.
pub(crate) const VOID_TAGS: [&str; 13] =
    ["area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track", "wbr"];

/// A paragraph ends where one of these starts.
const BLOCKS: [&str; 34] = [
    "address",
    "article",
    "aside",
    "blockquote",
    "details",
    "dialog",
    "div",
    "dl",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hgroup",
    "hr",
    "main",
    "menu",
    "nav",
    "ol",
    "p",
    "pre",
    "search",
    "section",
    "summary",
    "table",
    "ul",
    "xmp",
];

/// What else starts a new line, or has at least some space around it.
const APART: [&str; 23] = [
    "body",
    "br",
    "caption",
    "dd",
    "dt",
    "head",
    "html",
    "legend",
    "li",
    "optgroup",
    "option",
    "select",
    "tbody",
    "td",
    "template",
    "textarea",
    "tfoot",
    "th",
    "thead",
    "title",
    "tr",
    "turbo-frame",
    "turbo-stream",
];

/// How many elements can be inside of each other. The tags of deeper ones are left out, as browsers
/// have a limit too: whatever goes through the tree needs some of the stack for each level.
const MAX_DEPTH: usize = 200;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Node {
    /// Text that is escaped already.
    Text(String),
    Element(Element),
    /// HTML that comes from the app itself, and stays as it is.
    Html(String),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Element {
    pub name: String,
    /// The values are escaped.
    pub(super) attributes: Vec<(String, String)>,
    pub children: Vec<Node>,
}

impl Element {
    pub fn new(name: &str) -> Element {
        Element { name: name.into(), ..Element::default() }
    }

    /// The value of an attribute, without character references.
    pub fn get(&self, name: &str) -> Option<String> {
        self.attributes.iter().find(|(known, _)| known == name).map(|(_, value)| decode(value))
    }

    pub fn set(&mut self, name: &str, value: &str) {
        let value = escape_html(value);
        match self.attributes.iter_mut().find(|(known, _)| known == name) {
            Some((_, old)) => *old = value,
            None => self.attributes.push((name.into(), value)),
        }
    }

    pub fn remove(&mut self, name: &str) {
        self.attributes.retain(|(known, _)| known != name);
    }

    /// Whether another one has the same attributes, no matter in which order.
    pub fn has_same_attributes(&self, other: &Element) -> bool {
        let has = |(name, value): &(String, String)| other.get(name).is_some_and(|other| other == decode(value));
        self.attributes.len() == other.attributes.len() && self.attributes.iter().all(has)
    }

    pub fn is_void(&self) -> bool {
        VOID_TAGS.contains(&self.name.as_str())
    }

    /// Whether its text isn't in one line with the text before and after it.
    pub fn is_apart(&self) -> bool {
        BLOCKS.contains(&self.name.as_str()) || APART.contains(&self.name.as_str())
    }

    fn write(&self, out: &mut String) {
        out.push('<');
        out.push_str(&self.name);
        for (name, value) in &self.attributes {
            for part in [" ", name, "=\"", value, "\""] {
                out.push_str(part);
            }
        }
        out.push('>');
        if !self.is_void() {
            write_all(&self.children, out);
            for part in ["</", &self.name, ">"] {
                out.push_str(part);
            }
        }
    }
}

fn write_all(nodes: &[Node], out: &mut String) {
    for node in nodes {
        match node {
            Node::Text(html) | Node::Html(html) => out.push_str(html),
            Node::Element(element) => element.write(out),
        }
    }
}

/// The HTML of a tree. All tags in it are closed.
pub(crate) fn write(nodes: &[Node]) -> String {
    let mut out = String::new();
    write_all(nodes, &mut out);
    out
}

/// Read HTML. Tags that are missing are added, those that are too many left out.
pub(crate) fn parse(html: &str) -> Vec<Node> {
    Tree::of(Tokens::new(html))
}

/// Read a page of the app itself: with scripts, and what is in templates.
pub(crate) fn parse_page(html: &str) -> Vec<Node> {
    Tree::of(Tokens::of_page(html))
}

struct Tree {
    nodes: Vec<Node>,
    /// The elements that haven't ended yet, each in the one before.
    open: Vec<Element>,
}

impl Tree {
    fn of(tokens: Tokens<'_>) -> Vec<Node> {
        let mut tree = Tree { nodes: Vec::new(), open: Vec::new() };
        for token in tokens {
            tree.add(token);
        }
        tree.close(0);
        tree.nodes
    }

    fn add(&mut self, token: Token<'_>) {
        match token {
            Token::Text(text) => self.push(Node::Text(escape_once(text))),
            Token::Raw(text) => self.push(Node::Html(text.into())),
            Token::Start { name, attributes, is_closed } => {
                if let Some(position) = self.implied_end(&name) {
                    self.close(position);
                }
                let attributes = attributes.into_iter().map(|(name, value)| (name, escape_once(&value))).collect();
                let element = Element { name, attributes, children: Vec::new() };
                // The slash at the end of a tag only means something in drawings and formulas.
                let is_drawing = || self.open.iter().any(|element| matches!(element.name.as_str(), "svg" | "math"));
                if element.is_void() || (is_closed && is_drawing()) {
                    self.push(Node::Element(element));
                } else if self.open.len() < MAX_DEPTH {
                    self.open.push(element);
                }
            }
            Token::End(name) => {
                if let Some(position) = self.open.iter().rposition(|element| element.name == name) {
                    self.close(position);
                }
            }
        }
    }

    fn push(&mut self, node: Node) {
        let siblings = self.open.last_mut().map_or(&mut self.nodes, |parent| &mut parent.children);
        match (siblings.last_mut(), node) {
            (Some(Node::Text(before)), Node::Text(text)) => before.push_str(&text),
            (_, node) => siblings.push(node),
        }
    }

    /// Close open elements down to this one.
    fn close(&mut self, position: usize) {
        while self.open.len() > position {
            if let Some(element) = self.open.pop() {
                self.push(Node::Element(element));
            }
        }
    }

    /// The open element that ends because another one starts: a list item with the next one.
    fn implied_end(&self, name: &str) -> Option<usize> {
        let last = |ends: &[&str], within: &[&str]| {
            let is_one_of = |names: &[&str], element: &Element| names.contains(&element.name.as_str());
            let is_limit = |element: &Element| is_one_of(within, element) || element.name == "template";
            let position = self.open.iter().rposition(|element| is_one_of(ends, element) || is_limit(element))?;
            is_one_of(ends, &self.open[position]).then_some(position)
        };
        match name {
            "li" => last(&["li"], &["ul", "ol", "menu"]),
            "dt" | "dd" => last(&["dt", "dd"], &["dl"]),
            "thead" | "tbody" | "tfoot" => last(&["thead", "tbody", "tfoot"], &["table"]),
            "tr" => last(&["tr"], &["table"]),
            "td" | "th" => last(&["td", "th"], &["tr", "table"]),
            "option" => last(&["option"], &["select", "datalist"]),
            "optgroup" => last(&["optgroup"], &["select"]).or_else(|| last(&["option"], &["select"])),
            "a" => last(&["a"], &[]),
            _ if BLOCKS.contains(&name) => last(&["p"], &["li", "td", "th", "dd", "caption", "button", "object"]),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_and_back() {
        for html in ["<p>a <b class=\"x &amp; y\">b</b> &lt;c&gt;<br>d</p>", "x<img src=\"/a.png\" hidden=\"\">", "<a\"b c<d=\"e\"></a\"b>"]
        {
            assert_eq!(write(&parse(html)), html);
        }
        let nodes = parse("1 < 2 <p class='it&#39;s \"x\"'>&eacute;");
        assert_eq!(nodes.len(), 2, "{nodes:?}");
        let Node::Element(element) = &nodes[1] else { panic!("{nodes:?}") };
        assert_eq!(element.get("class").as_deref(), Some("it's \"x\""));
        assert_eq!(write(&nodes), "1 &lt; 2 <p class=\"it&#39;s &quot;x&quot;\">&eacute;</p>");
    }

    #[test]
    fn attributes() {
        let mut element = Element::new("a");
        element.set("href", "/?a=1&b=\"2\"");
        element.set("title", "x");
        element.set("title", "&amp;");
        element.remove("class");
        assert_eq!(write(&[Node::Element(element.clone())]), "<a href=\"/?a=1&amp;b=&quot;2&quot;\" title=\"&amp;amp;\"></a>");
        assert_eq!((element.get("title").as_deref(), element.get("class")), (Some("&amp;"), None));
        element.remove("title");
        assert_eq!(element.get("title"), None);
    }

    #[test]
    fn missing_tags() {
        let written = |html: &str| write(&parse_page(html));
        assert_eq!(written("<ul><li>a<ul><li>b</ul><li>c</ul>"), "<ul><li>a<ul><li>b</li></ul></li><li>c</li></ul>");
        assert_eq!(written("<p>a<form><p>b</form><p>c"), "<p>a</p><form><p>b</p></form><p>c</p>");
        let table = "<table><thead><tr><th>a<tbody><tr><td>b<td>c<tr><td><p>d<table><tr><td>e</table></table>";
        let whole = "<table><thead><tr><th>a</th></tr></thead><tbody><tr><td>b</td><td>c</td></tr>\
                     <tr><td><p>d</p><table><tr><td>e</td></tr></table></td></tr></tbody></table>";
        assert_eq!(written(table), whole);
        let select = "<select><option>a<option>b<optgroup label=x><option>c<optgroup label=y><option>d</select>";
        let whole = "<select><option>a</option><option>b</option><optgroup label=\"x\"><option>c</option></optgroup>\
                     <optgroup label=\"y\"><option>d</option></optgroup></select>";
        assert_eq!(written(select), whole);
    }

    #[test]
    fn whole_pages() {
        let html = "<script>if (a < b) \"</p>\"</script><template><li>a</li></template><noscript><p>b</p></noscript><style></style>";
        assert_eq!(write(&parse_page(html)), html);
        assert_eq!(write(&parse(html)), "<script></script><template></template><noscript></noscript><style></style>");
        // Nothing ends because of what is in a template.
        let html = "<ul><li><template><li>a</li></template>b</li></ul>";
        assert_eq!(write(&parse_page(html)), html);
        let html = "<p><svg><path d=\"M0\" /><g><path/></g></svg><b/>c";
        assert_eq!(write(&parse_page(html)), "<p><svg><path d=\"M0\"></path><g><path></path></g></svg><b>c</b></p>");
    }

    #[test]
    fn depth_has_a_limit() {
        let html = format!("{}x{}y", "<b>".repeat(100_000), "</b>".repeat(100_000));
        assert_eq!(write(&parse(&html)), format!("{}x{}y", "<b>".repeat(MAX_DEPTH), "</b>".repeat(MAX_DEPTH)));
    }
}
