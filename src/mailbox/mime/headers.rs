//! Headers: their lines, and those with parameters, such as `Content-Type`.

use super::words::{decode, decode_text, decode_words, from_hex_after};
use chrono::{DateTime, Utc};

/// More than this is no header anymore. The rest is ignored.
const LIMIT: usize = 1024 * 1024;
/// The others are ignored, too.
const MAX_PARAMS: usize = 100;

/// The headers of a mail or of one of its parts, in their order. Values are in one line, but
/// otherwise as they were sent.
#[derive(Debug, Clone, Default)]
pub struct Headers(Vec<(String, String)>);

impl Headers {
    /// Read headers from a position on. The content begins after the empty line at their end, or
    /// where another part does.
    pub fn read(source: &[u8], start: usize, is_boundary: impl Fn(&[u8]) -> bool) -> (Headers, usize) {
        let (mut headers, mut at) = (Headers::default(), start);
        let mut value: Vec<u8> = Vec::new();
        let mut name = None;
        let mut finish = |name: Option<String>, value: &mut Vec<u8>| {
            if let Some(name) = name {
                headers.0.push((name, decode(None, value).trim().to_string()));
            }
            value.clear();
        };
        while at < source.len() {
            let line = line_at(source, at);
            let content = line.trim_ascii_end();
            if is_boundary(content) {
                break;
            }
            let next = at + line.len();
            if content.is_empty() && !source.get(next).is_some_and(|byte| b" \t".contains(byte)) {
                at = next;
                break;
            }
            at = next;
            if at - start > LIMIT {
                continue;
            }
            if line.starts_with(b" ") || line.starts_with(b"\t") {
                value.extend(content);
                continue;
            }
            finish(name.take(), &mut value);
            // Lines without a name are no headers. Mailboxes begin with `From ada@example.com Sat Dec 26`.
            let Some(colon) = content.iter().position(|byte| *byte == b':') else { continue };
            let is_name = |name: &[u8]| !name.is_empty() && name.iter().all(u8::is_ascii_graphic);
            name = Some(content[..colon].trim_ascii_end()).filter(|name| is_name(name)).map(|name| decode(None, name));
            value.extend(&content[colon + 1..]);
        }
        finish(name, &mut value);
        (headers, at)
    }

    /// The values of all headers with this name.
    pub fn all<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> {
        self.0.iter().filter(move |(known, _)| known.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.iter().find(|(known, _)| known.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }

    /// Those for people: without the encodings that aren't ASCII needs.
    pub fn into_text(self) -> Vec<(String, String)> {
        self.0.into_iter().map(|(name, value)| (name, decode_text(&value))).collect()
    }

    /// `Content-Type` and `Content-Disposition`.
    pub fn field(&self, name: &str) -> Option<Field> {
        self.get(name).map(Field::read)
    }
}

/// The line at a position, with its end.
pub fn line_at(source: &[u8], at: usize) -> &[u8] {
    let rest = &source[at..];
    rest.iter().position(|byte| *byte == b'\n').map_or(rest, |end| &rest[..end + 1])
}

/// The time in `Date`. The name of the day doesn't matter, not even if it's wrong.
pub fn read_date(header: &str) -> Option<DateTime<Utc>> {
    let date = match header.split_once(',') {
        Some((day, date)) if day.trim().chars().all(char::is_alphabetic) => date,
        _ => header,
    };
    let read = |date: &str| DateTime::parse_from_rfc2822(date.trim()).ok();
    Some(read(date).or_else(|| read(&format!("{} +0000", date.trim())))?.to_utc())
}

/// The ids in `Message-ID`, `In-Reply-To` and `References`, without their brackets.
pub fn read_ids(header: &str) -> Vec<String> {
    let mut ids: Vec<&str> = header.split('<').skip(1).filter_map(|rest| rest.split_once('>')).map(|(id, _)| id).collect();
    if ids.is_empty() {
        ids = header.split_whitespace().collect();
    }
    let tidy = |id: &str| id.replace(|c: char| c.is_whitespace() || c.is_control(), "");
    ids.into_iter().map(tidy).filter(|id| !id.is_empty()).collect()
}

/// A header like `text/plain; charset=utf-8`.
#[derive(Debug, Clone, Default)]
pub struct Field {
    /// In small letters.
    pub value: String,
    params: Vec<(String, String)>,
}

/// A piece of a parameter (RFC 2231): `filename*0*=utf-8''Caf%C3%A9`.
struct Piece {
    name: String,
    number: u32,
    /// Whether it says which charset it has, and bytes are written as `%C3`.
    is_extended: bool,
    value: String,
}

impl Field {
    pub fn read(header: &str) -> Field {
        let mut pieces = split(header).into_iter();
        let value = pieces.next().map(|piece| piece.replace(char::is_whitespace, "").to_ascii_lowercase()).unwrap_or_default();
        let mut pieces: Vec<Piece> = pieces.take(MAX_PARAMS).filter_map(|piece| Piece::read(&piece)).collect();
        // Those that say more about their value come first, and otherwise the first one counts.
        pieces.sort_by_key(|piece| !piece.is_extended && piece.number == 0);
        let mut params: Vec<(String, String)> = Vec::new();
        while let Some(first) = pieces.first() {
            let (name, is_plain) = (first.name.clone(), !first.is_extended && first.number == 0);
            let (mut same, others): (Vec<Piece>, Vec<Piece>) = pieces.into_iter().partition(|piece| piece.name == name);
            pieces = others;
            if is_plain {
                same.truncate(1);
            }
            let value = join(same);
            params.push((name, value.replace(char::is_control, " ").trim().to_string()));
        }
        Field { value, params }
    }

    pub fn param(&self, name: &str) -> Option<&str> {
        self.params.iter().find(|(known, _)| known == name).map(|(_, value)| value.as_str()).filter(|value| !value.is_empty())
    }
}

impl Piece {
    fn read(text: &str) -> Option<Piece> {
        let (name, value) = text.split_once('=')?;
        let name = name.trim().to_ascii_lowercase();
        let (name, is_extended) = name.strip_suffix('*').map_or((name.as_str(), false), |name| (name, true));
        let (name, number) = match name.split_once('*') {
            Some((name, number)) => (name, number.parse().ok()?),
            None => (name, 0),
        };
        Some(Piece { name: name.to_string(), number, is_extended, value: value.to_string() })
    }
}

fn join(mut pieces: Vec<Piece>) -> String {
    pieces.sort_by_key(|piece| (piece.number, !piece.is_extended));
    pieces.dedup_by_key(|piece| piece.number);
    let is_extended = pieces.iter().any(|piece| piece.is_extended);
    if !is_extended {
        // They aren't allowed here, but frequent.
        return decode_words(&pieces.iter().map(|piece| piece.value.as_str()).collect::<String>());
    }
    let (mut charset, mut bytes) = (None, Vec::new());
    for (index, piece) in pieces.iter().enumerate() {
        let mut value = piece.value.as_str();
        if index == 0
            && piece.is_extended
            && let [name, _, text] = value.splitn(3, '\'').collect::<Vec<_>>()[..]
        {
            (charset, value) = (Some(name), text);
        }
        bytes.extend(if piece.is_extended { from_hex_after(b'%', value.as_bytes()) } else { value.as_bytes().to_vec() });
    }
    decode(charset, &bytes)
}

/// Split at semicolons, but not at those in quotes. Quotes and comments go, and so does space around
/// them.
fn split(header: &str) -> Vec<String> {
    let (mut pieces, mut piece, mut in_quotes, mut comments) = (Vec::new(), String::new(), false, 0usize);
    // The length up to the last quotes. Space in them stays.
    let mut quoted = 0;
    let mut finish = |mut piece: String, quoted: usize| {
        piece.truncate(piece.trim_end().len().max(quoted));
        pieces.push(piece);
    };
    let mut chars = header.chars();
    while let Some(c) = chars.next() {
        match c {
            // Programs that have no idea of quotes write paths: `C:\file.txt`.
            '\\' if in_quotes => match chars.clone().next() {
                Some(next @ ('"' | '\\')) => {
                    chars.next();
                    piece.push(next);
                }
                _ => piece.push(c),
            },
            '"' if comments == 0 => {
                in_quotes = !in_quotes;
                quoted = piece.len();
            }
            '(' if !in_quotes && !has_value(&piece) => comments += 1,
            ')' if comments > 0 => comments -= 1,
            _ if comments > 0 => {}
            ';' if !in_quotes => finish(std::mem::take(&mut piece), std::mem::take(&mut quoted)),
            c if c.is_whitespace() && !in_quotes && (piece.is_empty() || piece.ends_with('=')) => {}
            _ => piece.push(c),
        }
    }
    finish(piece, quoted);
    pieces
}

/// Names of files may have brackets, even without quotes. Names of parameters are short.
fn has_value(piece: &str) -> bool {
    piece.bytes().take(100).any(|byte| byte == b'=')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(source: &str) -> (Vec<(String, String)>, String) {
        let (headers, at) = Headers::read(source.as_bytes(), 0, |line| line == b"--x");
        (headers.into_text(), source[at..].to_string())
    }

    #[test]
    fn lines() {
        let source = "From ada@example.com Sat Dec 26\r\nSubject: One\r\n\ttwo\r\n  three\r\nTO :  a@example.com \r\nno header\r\n\
            Empty:\r\n: x\r\nA b: c\r\n\r\nHello:\r\n\r\nWorld";
        let headers = [("Subject", "One two  three"), ("TO", "a@example.com"), ("Empty", "")];
        let headers = headers.map(|(name, value)| (name.to_string(), value.to_string()));
        assert_eq!(read(source), (headers.to_vec(), "Hello:\r\n\r\nWorld".to_string()));
        assert_eq!(read("\nHello"), (vec![], "Hello".to_string()));
        assert_eq!(read("A: 1\n \nB: 2"), (vec![("A".into(), "1".into())], "B: 2".to_string()));
        assert_eq!(read("A: 1\n \n 2\n\nB"), (vec![("A".into(), "1 2".into())], "B".to_string()));
        // The next part begins, although this one has no empty line.
        assert_eq!(read("A: 1\n--x\n"), (vec![("A".into(), "1".into())], "--x\n".to_string()));
        assert_eq!(read(""), (vec![], String::new()));

        let (headers, _) = Headers::read(b"Subject: Caf\xE9\nsubject: 2\n", 0, |_| false);
        assert_eq!((headers.get("SUBJECT"), headers.all("subject").count()), (Some("Café"), 2));
    }

    #[test]
    fn many_lines() {
        let source = format!("A: 1\n{}B: 2\n\nHello", "X: y\n".repeat(LIMIT / 5));
        let (headers, at) = Headers::read(source.as_bytes(), 0, |_| false);
        assert_eq!((headers.get("A"), headers.get("B"), &source[at..]), (Some("1"), None, "Hello"));
    }

    #[test]
    fn dates() {
        for (header, date) in [
            ("Sat, 26 Dec 2026 10:00:00 +0300", Some("2026-12-26T07:00:00+00:00")),
            ("26 Dec 2026 10:00 GMT (yes)", Some("2026-12-26T10:00:00+00:00")),
            ("Mon, 26 Dec 2026 10:00:00 -0000", Some("2026-12-26T10:00:00+00:00")),
            ("Sat, 26 Dec 2026 10:00:00", Some("2026-12-26T10:00:00+00:00")),
            ("Sat, 26 Dec 26 10:00:00 EST", Some("2026-12-26T15:00:00+00:00")),
            ("2026-12-26", None),
            ("", None),
        ] {
            assert_eq!(read_date(header).map(|date| date.to_rfc3339()).as_deref(), date, "{header}");
        }
    }

    #[test]
    fn ids() {
        assert_eq!(read_ids("<a@x> <b@x>\t<c @x>"), ["a@x", "b@x", "c@x"]);
        assert_eq!(read_ids("a@x"), ["a@x"]);
        assert_eq!(read_ids("Your message <a@x> of today"), ["a@x"]);
        assert_eq!(read_ids(" <> "), [""; 0]);
        assert_eq!(read_ids(""), [""; 0]);
    }

    #[test]
    fn parameters() {
        let of = |header: &str, name: &str| Field::read(header).param(name).map(String::from);
        let field = Field::read("Text/Plain (yes); CharSet = \"utf-8\" ; format=flowed;; x");
        assert_eq!((field.value.as_str(), field.param("charset"), field.param("format")), ("text/plain", Some("utf-8"), Some("flowed")));
        for (header, filename) in [
            ("attachment; filename=report.pdf", "report.pdf"),
            ("attachment; filename=\"a; b (1).pdf\"", "a; b (1).pdf"),
            ("attachment; filename=my report (1).pdf", "my report (1).pdf"),
            (r#"attachment; filename="a\"b\\c.pdf""#, r#"a"b\c.pdf"#),
            (r#"attachment; filename="C:\temp\x.pdf""#, r"C:\temp\x.pdf"),
            ("attachment; filename=\"=?utf-8?q?Caf=C3=A9.pdf?=\"", "Café.pdf"),
            ("attachment; filename=\"Cafe.pdf\"; filename*=utf-8''Caf%C3%A9.pdf", "Café.pdf"),
            ("attachment; filename*=iso-8859-9'tr'%DEule.pdf", "Şule.pdf"),
            ("attachment; filename*1=lait.pdf; filename*0=\"au \"", "au lait.pdf"),
            ("attachment; filename*0*=utf-8''Caf%C3; filename*1*=%A9; filename*2=\" 100%25.pdf\"", "Café 100%25.pdf"),
            ("attachment; filename=\"a\r\nb\"; filename=c", "a  b"),
            ("attachment ; filename = \" a \" ; x=1", "a"),
        ] {
            assert_eq!(of(header, "filename").as_deref(), Some(filename), "{header}");
        }
        assert_eq!(of("attachment; filename=\"\"", "filename"), None);
        assert_eq!(of("", "filename"), None);
        assert_eq!(of("attachment; filename*x=1; =2", "filename"), None);
    }
}
