//! What a mail consists of (MIME): text, HTML and files, in parts that may have parts themselves.

use super::headers::{Field, Headers, line_at};
use super::words::{decode, from_base64, from_quoted_printable};

/// Deeper parts aren't taken apart.
const MAX_DEPTH: usize = 30;
/// The rest of the mail is ignored.
const MAX_PARTS: usize = 1_000;

/// What several parts have to do with each other.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    /// They say the same in different formats.
    Alternative,
    /// The first one shows the others.
    Related,
    /// Other mails.
    Digest,
    Mixed,
}

#[derive(Debug)]
pub enum Node<'a> {
    Part(Part<'a>),
    Several(Kind, Vec<Node<'a>>),
}

#[derive(Debug, Default)]
pub struct Part<'a> {
    pub kind: Field,
    disposition: Field,
    encoding: Field,
    /// The name that HTML has for it: `<img src="cid:logo@example.com">`.
    pub id: Option<String>,
    content: &'a [u8],
}

/// Several parts, while they are read.
struct Open<'a> {
    kind: Kind,
    boundary: String,
    start: usize,
    nodes: Vec<Node<'a>>,
}

/// The line between two parts, or after the last one.
struct Boundary {
    /// Which of the open ones it belongs to.
    level: usize,
    is_last: bool,
}

impl Boundary {
    fn read(line: &[u8], open: &[Open]) -> Option<Boundary> {
        let line = line.strip_prefix(b"--")?;
        open.iter().enumerate().rev().find_map(|(level, open)| {
            let rest = line.strip_prefix(open.boundary.as_bytes())?;
            (rest.is_empty() || rest.starts_with(b"--")).then_some(Boundary { level, is_last: !rest.is_empty() })
        })
    }

    /// The next one from a position on, with the end of the content before it and the start of
    /// what follows.
    fn find(source: &[u8], start: usize, open: &[Open]) -> Option<(usize, usize, Boundary)> {
        let mut at = start;
        while at < source.len() && !open.is_empty() {
            let line = line_at(source, at);
            if let Some(boundary) = Boundary::read(line.trim_ascii_end(), open) {
                // The line break in front of it belongs to it.
                let content = &source[start..at];
                let content = content.strip_suffix(b"\n").unwrap_or(content);
                let content = content.strip_suffix(b"\r").unwrap_or(content);
                return Some((start + content.len(), at + line.len(), boundary));
            }
            at += line.len();
        }
        None
    }
}

/// Take a mail apart. Every line is looked at once, whatever is in it.
pub fn read(source: &[u8]) -> (Headers, Node<'_>) {
    let (headers, mut start) = Headers::read(source, 0, |_| false);
    let (mut root, mut open, mut count) = (Vec::new(), Vec::<Open>::new(), 0);
    let mut part = Some(Part::new(&headers, None));
    fn close<'a>(open: &mut Vec<Open<'a>>, root: &mut Vec<Node<'a>>, source: &'a [u8], end: usize) {
        let Some(closed) = open.pop() else { return };
        let node = if closed.nodes.is_empty() {
            // The boundary never came. Better show everything than nothing.
            Node::Part(Part { kind: Field::read("text/plain"), content: &source[closed.start..end], ..Default::default() })
        } else {
            Node::Several(closed.kind, closed.nodes)
        };
        open.last_mut().map_or(root, |parent| &mut parent.nodes).push(node);
    }
    loop {
        if let Some((kind, boundary)) = part.as_ref().and_then(Part::boundary)
            && open.len() < MAX_DEPTH
        {
            open.push(Open { kind, boundary, start, nodes: Vec::new() });
            part = None;
        }
        let (end, next, boundary) =
            Boundary::find(source, start, &open).map_or((source.len(), 0, None), |(end, next, found)| (end, next, Some(found)));
        if let Some(part) = part.take() {
            let node = Node::Part(Part { content: &source[start..end], ..part });
            open.last_mut().map_or(&mut root, |parent| &mut parent.nodes).push(node);
        }
        count += 1;
        let Some(boundary) = boundary.filter(|_| count <= MAX_PARTS) else {
            while !open.is_empty() {
                close(&mut open, &mut root, source, end);
            }
            break;
        };
        while open.len() > boundary.level + usize::from(!boundary.is_last) {
            close(&mut open, &mut root, source, end);
        }
        start = next;
        if !boundary.is_last {
            let (headers, content) = Headers::read(source, next, |line| Boundary::read(line, &open).is_some());
            part = Some(Part::new(&headers, open.last().map(|open| open.kind)));
            start = content;
        } else if open.is_empty() {
            break;
        }
    }
    (headers, root.pop().unwrap_or_else(|| Node::Several(Kind::Mixed, Vec::new())))
}

impl Part<'_> {
    fn new(headers: &Headers, parent: Option<Kind>) -> Self {
        let mut kind = headers.field("Content-Type").unwrap_or_default();
        if !kind.value.contains('/') {
            kind.value = if parent == Some(Kind::Digest) && kind.value.is_empty() { "message/rfc822" } else { "text/plain" }.into();
        }
        let id = headers.get("Content-ID").map(|id| id.trim_matches(|c: char| c.is_whitespace() || "<>".contains(c)).to_string());
        Part {
            kind,
            disposition: headers.field("Content-Disposition").unwrap_or_default(),
            encoding: headers.field("Content-Transfer-Encoding").unwrap_or_default(),
            id: id.filter(|id| !id.is_empty()),
            content: &[],
        }
    }

    /// What is between the parts of this one, if it has some.
    fn boundary(&self) -> Option<(Kind, String)> {
        let kind = match self.kind.value.strip_prefix("multipart/")? {
            "alternative" => Kind::Alternative,
            "related" => Kind::Related,
            "digest" => Kind::Digest,
            _ => Kind::Mixed,
        };
        // It may have 70 characters.
        let boundary = self.kind.param("boundary").filter(|boundary| boundary.len() < 256)?;
        Some((kind, boundary.to_string()))
    }

    pub fn filename(&self) -> Option<&str> {
        self.disposition.param("filename").or_else(|| self.kind.param("name"))
    }

    pub fn is_html(&self) -> bool {
        self.kind.value == "text/html"
    }

    fn is_text(&self) -> bool {
        self.is_html() || self.kind.value == "text/plain"
    }

    pub fn data(&self) -> Vec<u8> {
        match self.encoding.value.as_str() {
            "base64" => from_base64(self.content),
            "quoted-printable" => from_quoted_printable(self.content),
            _ => self.content.to_vec(),
        }
    }

    pub fn text(&self) -> String {
        let text = decode(self.kind.param("charset"), &self.data());
        // Some databases don't take NUL in texts.
        let text = text.replace("\r\n", "\n").replace('\r', "\n").replace('\0', "");
        let is = |name: &str, value: &str| self.kind.param(name).is_some_and(|given| given.eq_ignore_ascii_case(value));
        if is("format", "flowed") && !self.is_html() { unwrapped(&text, is("delsp", "yes")) } else { text }
    }
}

/// Text whose lines go on in the next one if they end with a space (RFC 3676).
fn unwrapped(text: &str, drops_space: bool) -> String {
    let mut out = String::with_capacity(text.len());
    // How many people are quoted in the line that goes on.
    let mut last = None;
    for (index, line) in text.split('\n').enumerate() {
        let content = line.trim_start_matches('>');
        let depth = line.len() - content.len();
        let content = content.strip_prefix(' ').unwrap_or(content);
        let goes_on = content.ends_with(' ') && content != "-- ";
        if last != Some(depth) || content == "-- " {
            if index > 0 {
                out.push('\n');
            }
            out.push_str(&line[..depth]);
            if depth > 0 {
                out.push(' ');
            }
        }
        out.push_str(if goes_on && drops_space { &content[..content.len() - 1] } else { content });
        last = goes_on.then_some(depth);
    }
    out
}

/// The parts by what they are for.
#[derive(Default)]
pub struct Sorted<'n, 'a> {
    /// What the mail says, for those who prefer text. There may be HTML in it, too, if there is
    /// nothing else.
    pub text: Vec<&'n Part<'a>>,
    /// The same for those who prefer HTML.
    pub html: Vec<&'n Part<'a>>,
    pub files: Vec<&'n Part<'a>>,
}

impl<'a> Node<'a> {
    /// The way JMAP does it (RFC 8621, section 4.1.4), except that pictures are always files.
    pub fn sort(&self) -> Sorted<'_, 'a> {
        let mut sorted = Sorted::default();
        let Sorted { text, html, files } = &mut sorted;
        match self {
            Node::Several(kind, nodes) => sort(nodes, *kind, *kind == Kind::Alternative, Some(text), Some(html), files),
            node => sort(std::slice::from_ref(node), Kind::Mixed, false, Some(text), Some(html), files),
        }
        sorted
    }
}

fn sort<'n, 'a>(
    nodes: &'n [Node<'a>],
    kind: Kind,
    in_alternative: bool,
    mut text: Option<&mut Vec<&'n Part<'a>>>,
    mut html: Option<&mut Vec<&'n Part<'a>>>,
    files: &mut Vec<&'n Part<'a>>,
) {
    let length = |parts: &Option<&mut Vec<_>>| parts.as_ref().map_or(0, |parts| parts.len());
    let before = (length(&text), length(&html));
    for (index, node) in nodes.iter().enumerate() {
        let part = match node {
            Node::Several(kind, nodes) => {
                let in_alternative = in_alternative || *kind == Kind::Alternative;
                sort(nodes, *kind, in_alternative, text.as_deref_mut(), html.as_deref_mut(), files);
                continue;
            }
            Node::Part(part) => part,
        };
        let can_be_text = index == 0 || kind != Kind::Related && part.filename().is_none();
        if !part.is_text() || part.disposition.value == "attachment" || !can_be_text {
            // Formats that only some programs know, but not invitations to a date.
            let is_for_others = kind == Kind::Alternative && part.kind.value.starts_with("text/") && part.kind.value != "text/calendar";
            if !is_for_others {
                files.push(part);
            }
            continue;
        }
        if kind != Kind::Alternative && in_alternative {
            // The other one is somewhere else.
            if part.is_html() {
                text = None;
            } else {
                html = None;
            }
        }
        if let Some(text) = text.as_deref_mut().filter(|_| kind != Kind::Alternative || !part.is_html()) {
            text.push(part);
        }
        if let Some(html) = html.as_deref_mut().filter(|_| kind != Kind::Alternative || part.is_html()) {
            html.push(part);
        }
    }
    // There is only one alternative.
    if let (Kind::Alternative, Some(text), Some(html)) = (kind, text, html) {
        match (text.len() > before.0, html.len() > before.1) {
            (false, true) => text.extend(&html[before.1..]),
            (true, false) => html.extend(&text[before.0..]),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::support::growth::assert_steady;

    /// The mail as an outline: `mixed(text/plain "Hello", image/png "...")`.
    fn outline(source: &str) -> String {
        fn write(node: &Node) -> String {
            match node {
                Node::Part(part) => format!("{} {:?}", part.kind.value, part.text()),
                Node::Several(kind, nodes) => {
                    format!("{}({})", format!("{kind:?}").to_lowercase(), nodes.iter().map(write).collect::<Vec<_>>().join(", "))
                }
            }
        }
        write(&read(source.as_bytes()).1)
    }

    const PARTS: &str = "Subject: Hi\r
Content-Type: multipart/mixed; boundary=\"a b\"\r
\r
This is for programs that don't know parts.\r
--a b\r
Content-Type: multipart/alternative; boundary=c\r
\r
--c\r
\r
Hello\r
\r
--c  \r
Content-Type: text/html\r
Content-Transfer-Encoding: base64\r
\r
PGI+SGVsbG88L2I+\r
--c--\r
\r
--a b\r
Content-Type: image/png; name=x.png\r
\r
\r
--a b--\r
The end\r
--a b\r
\r
No, this is the end\r
";

    #[test]
    fn parts() {
        let expected = r#"mixed(alternative(text/plain "Hello\n", text/html "<b>Hello</b>"), image/png "")"#;
        assert_eq!(outline(PARTS), expected);
        assert_eq!(outline(&PARTS.replace("\r\n", "\n")), expected);
        assert_eq!(outline("Hello"), r#"text/plain """#);
        assert_eq!(outline("\nHello\n--a\n"), r#"text/plain "Hello\n--a\n""#);
        assert_eq!(outline(""), r#"text/plain """#);
        assert_eq!(outline("Content-Type: TEXT\n\nHello"), r#"text/plain "Hello""#);
        assert_eq!(
            outline("Content-Type: multipart/digest; boundary=a\n\n--a\n\nSubject: 1\n\n1\n--a\nContent-Type: text/plain\n\n2\n--a--"),
            r#"digest(message/rfc822 "Subject: 1\n\n1", text/plain "2")"#
        );
    }

    #[test]
    fn broken_parts() {
        let start = "Content-Type: multipart/mixed; boundary=a\n\n";
        // The end is missing, the last part has no headers, and one has nothing but headers.
        assert_eq!(outline(&format!("{start}--a\n\n1")), r#"mixed(text/plain "1")"#);
        assert_eq!(outline(&format!("{start}--a\nX: 1\n--a\n\n2")), r#"mixed(text/plain "", text/plain "2")"#);
        assert_eq!(outline(&format!("{start}--a")), r#"mixed(text/plain "")"#);
        // The inner ones never end, but the outer ones do.
        let inner = "Content-Type: multipart/mixed; boundary=ab\n\n--ab\n\n1\n";
        assert_eq!(outline(&format!("{start}--a\n{inner}--a\n\n2\n--a--")), r#"mixed(mixed(text/plain "1"), text/plain "2")"#);
        // It isn't there at all, or isn't even mentioned.
        assert_eq!(outline(&format!("{start}--b\nHello\n")), r#"text/plain "--b\nHello\n""#);
        assert_eq!(outline("Content-Type: multipart/mixed\n\n--b\nHello"), r#"multipart/mixed "--b\nHello""#);
    }

    #[test]
    fn mails_that_mean_no_good() {
        fn deep(depth: usize) -> String {
            (0..depth).map(|i| format!("Content-Type: multipart/mixed; boundary=b{i}\n\n--b{i}\n")).collect()
        }
        fn parts(count: usize, headers: &str) -> String {
            format!("Content-Type: multipart/mixed; boundary=a\n\n{}", format!("--a\n{headers}\n").repeat(count))
        }
        let mails: [(&str, fn(usize) -> String); 11] = [
            ("mails in mails", |count| "Content-Type: message/rfc822\n\n".repeat(count)),
            ("parts in parts", deep),
            ("many parts", |count| parts(count, "")),
            ("boundaries that never come", |count| parts(count, "Content-Type: multipart/mixed; boundary=b\n\nx")),
            ("many boundaries", |count| format!("{}{}", deep(MAX_DEPTH), "--b\n".repeat(count))),
            ("a long boundary", |length| format!("Content-Type: multipart/mixed; boundary={0}\n\n--{0}\n\n1", "-".repeat(20 * length))),
            ("addresses", |count| format!("To: {}\n\n", "a@b.c,".repeat(count))),
            ("comments", |count| format!("To: {}\n\n", "(".repeat(20 * count))),
            ("words", |count| format!("Subject: {}\n\n", "=?utf-8?q?".repeat(count))),
            ("parameters", |count| format!("Content-Type: text/plain{}\n\n", "; a*1=b".repeat(count))),
            ("different parameters", |count| {
                format!("Content-Type: text/plain{}\n\n", (0..count).map(|i| format!("; a{i}=b")).collect::<String>())
            }),
        ];
        for (name, mail) in mails {
            assert_steady(name, |count| {
                let mail = mail(count);
                let (headers, node) = read(mail.as_bytes());
                node.sort();
                headers.into_text();
            });
        }
        let mail = parts(5_000, "");
        let Node::Several(_, nodes) = read(mail.as_bytes()).1 else { panic!() };
        assert_eq!(nodes.len(), MAX_PARTS);
    }

    #[test]
    fn lines_that_go_on() {
        let text = "Hello, \nhow are \nyou?\n\n> I'm \n> fine\n>> And you? \n Fine\n-- \nAda ";
        assert_eq!(unwrapped(text, false), "Hello, how are you?\n\n> I'm fine\n>> And you? \nFine\n-- \nAda ");
        assert_eq!(unwrapped("Don \n't\n", true), "Don't\n");
        let part = Part { kind: Field::read("text/plain; format=Flowed"), content: b"a \r\nb", ..Default::default() };
        assert_eq!(part.text(), "a b");
    }

    /// The parts by their first letters: text, HTML and files.
    fn sorted(tree: &Node) -> String {
        let names = |parts: &[&Part]| parts.iter().map(|part| part.id.clone().unwrap_or_default()).collect::<Vec<_>>().join(" ");
        let Sorted { text, html, files } = tree.sort();
        format!("{} | {} | {}", names(&text), names(&html), names(&files))
    }

    #[test]
    fn what_parts_are_for() {
        let part = |kind: &str, id: &str| Node::Part(Part { kind: Field::read(kind), id: Some(id.into()), ..Default::default() });
        let attached = |kind: &str, id: &str| {
            Node::Part(Part { kind: Field::read(kind), disposition: Field::read("attachment"), id: Some(id.into()), ..Default::default() })
        };
        let (text, html) = (|| part("text/plain", "text"), || part("text/html", "html"));
        use Node::Several;
        for (tree, expected) in [
            (text(), "text | text | "),
            (html(), "html | html | "),
            (part("application/pdf", "pdf"), " |  | pdf"),
            (Several(Kind::Alternative, vec![text(), html()]), "text | html | "),
            (Several(Kind::Alternative, vec![html()]), "html | html | "),
            (Several(Kind::Alternative, vec![text(), part("text/x-amp-html", "amp"), part("text/calendar", "ics")]), "text | text | ics"),
            (
                Several(Kind::Alternative, vec![text(), Several(Kind::Related, vec![html(), part("image/png", "png"), text()])]),
                "text | html | png text",
            ),
            (
                Several(
                    Kind::Mixed,
                    vec![
                        Several(Kind::Alternative, vec![text(), html()]),
                        attached("text/plain", "file"),
                        part("text/plain; name=notes.txt", "notes"),
                        part("text/plain", "footer"),
                    ],
                ),
                "text footer | html footer | file notes",
            ),
            (
                Several(Kind::Alternative, vec![text(), Several(Kind::Mixed, vec![html(), part("application/pdf", "pdf")])]),
                "text | html | pdf",
            ),
        ] {
            assert_eq!(sorted(&tree), expected);
        }
    }
}
