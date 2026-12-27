//! What a test can ask of the HTML that the app has written.

use crate::support::StringExt;
use crate::support::html::{Element, Node, Selector, decode, parse_page, write};
use std::fmt;
use std::ops::{Bound, Range, RangeBounds, RangeFrom, RangeInclusive, RangeTo, RangeToInclusive};

/// No failure shows more elements than this.
const MAX_EXAMPLES: usize = 10;

/// HTML, or an element of it. Its parts are found with CSS selectors.
///
/// [`TestResponse::page`](super::TestResponse::page) has that of a response, and [`new`](Self::new)
/// takes that of a mail or a helper:
///
/// ```
/// # use noolara::testing::HtmlPart;
/// let list = HtmlPart::new("<ul><li class='done'>Write it</li><li>Read <b>it</b></li></ul>");
/// list.assert_select("li", 2).assert_select("li:not(.done) b", "it").assert_select("li", ["Write it", "Read it"]);
/// assert_eq!(list.select("li")[0].attribute("class").as_deref(), Some("done"));
/// ```
///
/// Two of them are equal if browsers would show the same: spaces and the order of attributes don't
/// matter (`assert_dom_equal`).
///
/// ```
/// # use noolara::testing::HtmlPart;
/// let link = "<a href=\"/posts\" class=\"button\">All posts</a>";
/// assert_eq!(HtmlPart::new(link), HtmlPart::new("<a class='button' href='/posts'>\n  All posts\n</a>"));
/// ```
#[derive(Clone)]
pub struct HtmlPart {
    nodes: Vec<Node>,
    /// Whether the only node is what a selector has found, and not where it looks for something.
    is_element: bool,
}

impl HtmlPart {
    pub fn new(html: &str) -> Self {
        HtmlPart { nodes: parse_page(html), is_element: false }
    }

    fn element(&self) -> Option<&Element> {
        match self.nodes.first() {
            Some(Node::Element(element)) if self.is_element => Some(element),
            _ => None,
        }
    }

    /// The elements in it that match a CSS selector, in the order in which they are written
    /// (`css_select`). It knows all that style sheets use, except for what depends on people:
    /// `li:not(.done):first-child > a[href^="/posts"]`, `tr:has(input:checked) + tr`.
    #[track_caller]
    pub fn select(&self, css: &str) -> Vec<HtmlPart> {
        let selector = Selector::parse(css).unwrap_or_else(|problem| panic!("{problem}"));
        let found = self.element().map_or_else(|| selector.find(&self.nodes), |element| selector.find_in(element));
        found.into_iter().map(|element| HtmlPart { nodes: vec![Node::Element(element.clone())], is_element: true }).collect()
    }

    /// Fail unless the elements for a CSS selector are as [expected](Expected) (`assert_select`):
    ///
    /// ```
    /// # use noolara::testing::HtmlPart;
    /// # let page = HtmlPart::new("<h1>Posts</h1><ol><li>One</li><li>Two</li></ol>");
    /// page.assert_select("h1", "Posts").assert_select("ol li", 2).assert_select("form", false);
    /// for list in page.select("ol, ul") {
    ///     list.assert_select("li", 1..);
    /// }
    /// ```
    #[track_caller]
    pub fn assert_select(&self, css: &str, expected: impl Into<Expected>) -> &Self {
        let found = self.select(css);
        if let Err(problem) = expected.into().check(css, &found) {
            panic!("{problem}{}", if found.is_empty() { format!(" in\n{self:?}") } else { String::new() });
        }
        self
    }

    /// What can be read there, with single spaces between the words. Nobody knows here what style
    /// sheets hide, so that's part of it. A script says what is written in it if it's asked for
    /// itself.
    pub fn text(&self) -> String {
        let element = self.element();
        let nodes = element.map_or(&self.nodes, |element| &element.children);
        if let (Some(_), [Node::Html(script)]) = (element, nodes.as_slice()) {
            return script.clone();
        }
        let mut text = String::new();
        read(nodes, true, &mut text);
        match element.map(|element| element.name.as_str()) {
            Some("pre" | "textarea") => text.strip_prefix('\n').map(String::from).unwrap_or(text),
            _ => text.squish(),
        }
    }

    /// The value of an attribute, if the element has it.
    pub fn attribute(&self, name: &str) -> Option<String> {
        self.element()?.get(name)
    }

    /// All tags are closed there, and what is written in attributes is in double quotes.
    pub fn html(&self) -> String {
        write(&self.nodes)
    }
}

impl fmt::Debug for HtmlPart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.html())
    }
}

impl PartialEq for HtmlPart {
    fn eq(&self, other: &Self) -> bool {
        are_same(&self.nodes, &other.nodes)
    }
}

/// Templates only wait for something, unless they are part of a stream.
fn read(nodes: &[Node], has_templates: bool, out: &mut String) {
    for node in nodes {
        let Node::Element(element) = node else {
            if let Node::Text(text) = node {
                out.push_str(&decode(text));
            }
            continue;
        };
        let is_hidden = match element.name.as_str() {
            "head" | "noscript" => true,
            "template" => !has_templates,
            _ => false,
        };
        if !is_hidden {
            let space = if element.is_apart() { " " } else { "" };
            out.push_str(space);
            read(&element.children, element.name == "turbo-stream", out);
            out.push_str(space);
        }
    }
}

fn are_same(one: &[Node], other: &[Node]) -> bool {
    // It doesn't matter how the code is indented.
    let shown = |nodes: &[Node]| -> Vec<Node> {
        let is_shown = |node: &&Node| !matches!(node, Node::Text(text) if text.trim().is_empty());
        nodes.iter().filter(is_shown).cloned().collect()
    };
    let (one, other) = (shown(one), shown(other));
    one.len() == other.len()
        && one.iter().zip(&other).all(|nodes| match nodes {
            (Node::Text(one), Node::Text(other)) => decode(one).squish() == decode(other).squish(),
            (Node::Element(one), Node::Element(other)) => {
                one.name == other.name && one.has_same_attributes(other) && are_same(&one.children, &other.children)
            }
            (one, other) => one == other,
        })
}

/// What [`assert_select`](HtmlPart::assert_select) expects of the elements that it has found:
///
/// | | |
/// |---|---|
/// | `true` | there is at least one |
/// | `false` | there is none |
/// | `3`, `1..`, `2..=4` | there are that many |
/// | `"Posts"` | one of them has this text |
/// | `["One", "Two"]` | they have these texts, in this order |
///
/// Spaces between words and lines don't matter in texts.
#[derive(Debug, Clone)]
pub struct Expected(What);

#[derive(Debug, Clone)]
enum What {
    /// At least and at most that many.
    Count(usize, usize),
    Text(String),
    Texts(Vec<String>),
}

impl Expected {
    fn check(self, css: &str, found: &[HtmlPart]) -> Result<(), String> {
        let texts = || found.iter().map(|part| part.text().squish()).collect::<Vec<_>>();
        let has_nothing = || Err(format!("there is no element for {css:?}"));
        match self.0 {
            What::Count(least, most) if (least..=most).contains(&found.len()) => Ok(()),
            What::Count(..) if found.is_empty() => has_nothing(),
            What::Count(least, most) => {
                let there = if found.len() == 1 { "there is 1 element".into() } else { format!("there are {} elements", found.len()) };
                let instead = match (least, most) {
                    (_, 0) => String::new(),
                    (_, usize::MAX) => format!(" instead of at least {least}"),
                    _ if least == most => format!(" instead of {least}"),
                    _ => format!(" instead of {least} to {most}"),
                };
                Err(format!("{there} for {css:?}{instead}:{}", list(found)))
            }
            What::Text(text) if texts().contains(&text.squish()) => Ok(()),
            What::Texts(expected) if texts() == expected.iter().map(|text| text.squish()).collect::<Vec<_>>() => Ok(()),
            _ if found.is_empty() => has_nothing(),
            What::Text(text) => {
                let texts: Vec<String> = texts().iter().take(MAX_EXAMPLES).map(|text| format!("{text:?}")).collect();
                Err(format!("no element for {css:?} has the text {text:?}, only {}", texts.join(", ")))
            }
            What::Texts(expected) => Err(format!("what can be read in {css:?} is {:?} instead of {expected:?}", texts())),
        }
    }
}

/// The start of each element, one per line.
fn list(found: &[HtmlPart]) -> String {
    let line = |part: &HtmlPart| format!("\n  {}", part.html().squish().truncate_with(120, "…"));
    let more = found.len().saturating_sub(MAX_EXAMPLES);
    let lines: String = found.iter().take(MAX_EXAMPLES).map(line).collect();
    if more > 0 { format!("{lines}\n  and {more} more") } else { lines }
}

impl From<bool> for Expected {
    fn from(is_there: bool) -> Self {
        if is_there { (1..).into() } else { 0.into() }
    }
}

impl From<usize> for Expected {
    fn from(count: usize) -> Self {
        Expected(What::Count(count, count))
    }
}

macro_rules! from_ranges {
    ($($range:ty),*) => { $(
        impl From<$range> for Expected {
            fn from(range: $range) -> Self {
                let least = match range.start_bound() {
                    Bound::Included(least) => *least,
                    Bound::Excluded(before) => before + 1,
                    Bound::Unbounded => 0,
                };
                let most = match range.end_bound() {
                    Bound::Included(most) => *most,
                    // Nothing is in a range that ends at 0.
                    Bound::Excluded(0) => return Expected(What::Count(1, 0)),
                    Bound::Excluded(after) => after - 1,
                    Bound::Unbounded => usize::MAX,
                };
                Expected(What::Count(least, most))
            }
        }
    )* };
}

from_ranges!(Range<usize>, RangeFrom<usize>, RangeInclusive<usize>, RangeTo<usize>, RangeToInclusive<usize>);

impl From<&str> for Expected {
    fn from(text: &str) -> Self {
        text.to_string().into()
    }
}

impl From<&String> for Expected {
    fn from(text: &String) -> Self {
        text.clone().into()
    }
}

impl From<String> for Expected {
    fn from(text: String) -> Self {
        Expected(What::Text(text))
    }
}

impl<T: Into<String>, const N: usize> From<[T; N]> for Expected {
    fn from(texts: [T; N]) -> Self {
        Vec::from(texts).into()
    }
}

impl<T: Into<String>> From<Vec<T>> for Expected {
    fn from(texts: Vec<T>) -> Self {
        Expected(What::Texts(texts.into_iter().map(Into::into).collect()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    const PAGE: &str = "<html><head><title>Shop &amp; more</title></head><body>
        <h1>All\n   products</h1>
        <ul id=products><li class='new sale'><a href='/products/1?a=1&amp;b=2'>Çay</a>&nbsp;<s>5</s>4<li>Simit</ul>
        <table><tr><td>1</td><td>2</td></tr></table>
        <pre>\n  a\n  b</pre><textarea>\nx  y</textarea>
        <script type='application/json'>{\"a\": \"<b>\"}</script>
        <noscript>Please turn on scripts</noscript><template><p>Later</p></template>
        </body></html>";

    fn failure(css: &str, expected: impl Into<Expected>) -> String {
        let page = HtmlPart::new(PAGE);
        let problem = catch_unwind(AssertUnwindSafe(|| page.assert_select(css, expected).text())).unwrap_err();
        *problem.downcast::<String>().unwrap()
    }

    #[test]
    fn texts() {
        let page = HtmlPart::new(PAGE);
        let text = |css: &str| page.select(css)[0].text();
        assert_eq!(page.text(), "All products Çay 54 Simit 1 2 a b x y");
        assert_eq!(text("ul"), "Çay 54 Simit");
        assert_eq!(text("title"), "Shop & more");
        assert_eq!(text("pre"), "  a\n  b");
        assert_eq!(text("textarea"), "x  y");
        assert_eq!(text("script"), "{\"a\": \"<b>\"}");
        assert_eq!((text("noscript").as_str(), text("template p").as_str()), ("Please turn on scripts", "Later"));
        let streams = HtmlPart::new("<turbo-stream action=append><template><li>a</li><li>b</li></template></turbo-stream>");
        assert_eq!(streams.text(), "a b");
    }

    #[test]
    fn parts() {
        let page = HtmlPart::new(PAGE);
        let items = page.select("li");
        assert_eq!(items[0].attribute("class").as_deref(), Some("new sale"));
        assert_eq!((items[1].attribute("class"), page.attribute("lang")), (None, None));
        assert_eq!(items[0].select("a")[0].attribute("href").as_deref(), Some("/products/1?a=1&b=2"));
        assert_eq!(items[1].html(), "<li>Simit</li>");
        assert_eq!((items[0].select("li").len(), items[0].select("li > a").len()), (0, 1));
    }

    #[test]
    fn same_ones() {
        let same = |one: &str, other: &str| HtmlPart::new(one) == HtmlPart::new(other);
        assert!(same("<a href='/' class=\"b\">x &amp; y</a>", "\n<a class=b href=/>\n  x &  y </a>\n"));
        assert!(same("<ul> <li>a</li> </ul>", "<ul><li>a</ul>"));
        for other in ["<a>y</a>", "<b>x</b>", "<a id=x>x</a>", "<a>x</a>x", "x", ""] {
            assert!(!same("<a>x</a>", other), "{other}");
        }
        assert!(!same("<a id=x>x</a>", "<a>x</a>"));
        assert!(!same("<a id=x>x</a>", "<a id=y>x</a>"));
    }

    #[test]
    fn expectations() {
        let page = HtmlPart::new(PAGE);
        page.assert_select("li", true).assert_select("li", 2).assert_select("ol", false).assert_select("ol", 0);
        page.assert_select("li", 1..)
            .assert_select("li", 2..=4)
            .assert_select("li", ..3)
            .assert_select("li", ..=2)
            .assert_select("li", 1..3);
        page.assert_select("li", "Simit").assert_select("li", String::from("Çay  54")).assert_select("li a", ["Çay"]);
        page.assert_select("td", vec!["1", "2"]).assert_select("pre", "  a\n  b").assert_select("ol", [""; 0]);
    }

    #[test]
    fn failures() {
        let items = "\n  <li class=\"new sale\"><a href=\"/products/1?a=1&amp;b=2\">Çay</a>&nbsp;<s>5</s>4</li>\n  <li>Simit</li>";
        assert_eq!(failure("li", 1), format!("there are 2 elements for \"li\" instead of 1:{items}"));
        assert_eq!(failure("li", 3..), format!("there are 2 elements for \"li\" instead of at least 3:{items}"));
        assert_eq!(failure("li", 3..=4), format!("there are 2 elements for \"li\" instead of 3 to 4:{items}"));
        assert_eq!(failure("li", false), format!("there are 2 elements for \"li\":{items}"));
        assert_eq!(failure("li + li", 0), "there is 1 element for \"li + li\":\n  <li>Simit</li>");
        assert_eq!(failure("li", "Kahve"), "no element for \"li\" has the text \"Kahve\", only \"Çay 54\", \"Simit\"");
        assert_eq!(failure("td", ["2", "1"]), "what can be read in \"td\" is [\"1\", \"2\"] instead of [\"2\", \"1\"]");
        for expected in [Expected::from(true), 2.into(), "x".into(), ["x"].into()] {
            assert!(failure("ol", expected).starts_with("there is no element for \"ol\" in\n<html><head>"));
        }
        assert_eq!(failure("li:hover", 1), "\"li:hover\" isn't a selector: \":hover\" isn't known here");
    }
}
