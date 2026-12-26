//! Text that isn't ASCII, or isn't even text: charsets, encoded words (RFC 2047), Base64 and
//! quoted-printable.
//!
//! Whoever writes to the app decides what is in here. Nothing takes longer than its length, and
//! nothing fails: what makes no sense stays as it is.

use encoding_rs::{Encoding, WINDOWS_1252};

/// Read text in the charset that it claims to have. Characters that no text has, and not every
/// database can store, go.
pub fn decode(charset: Option<&str>, bytes: &[u8]) -> String {
    let mut text = decode_all(charset, bytes);
    text.retain(|c| c != '\0');
    text
}

fn decode_all(charset: Option<&str>, bytes: &[u8]) -> String {
    let encoding = charset.and_then(|name| Encoding::for_label_no_replacement(name.trim().as_bytes()));
    // ASCII says nothing about bytes that aren't ASCII.
    let is_ascii = charset.is_some_and(|name| name.trim().to_ascii_lowercase().ends_with("ascii"));
    match (encoding, std::str::from_utf8(bytes)) {
        (Some(encoding), _) if !is_ascii => encoding.decode(bytes).0.into_owned(),
        (_, Ok(text)) => text.trim_start_matches('\u{feff}').to_string(),
        _ => WINDOWS_1252.decode(bytes).0.into_owned(),
    }
}

/// The text of a header, in a single line.
pub fn decode_text(header: &str) -> String {
    let text = decode_words(header);
    text.replace(char::is_control, " ").trim().to_string()
}

/// `=?utf-8?q?Caf=C3=A9?=` is `Café`.
pub fn decode_words(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    // The last word. The next one may complete its last character.
    let mut last: Option<(&str, Vec<u8>)> = None;
    let mut rest = text;
    while let Some(start) = rest.find("=?") {
        let (before, word) = rest.split_at(start);
        let Some(word) = EncodedWord::at_start(word) else {
            finish(&mut out, last.take());
            out.push_str(before);
            out.push_str("=?");
            rest = &word[2..];
            continue;
        };
        // Space between two words is only there because lines and words have a limited length.
        let is_next = last.is_some() && before.trim().is_empty();
        if !is_next || last.as_ref().is_some_and(|(charset, _)| !charset.eq_ignore_ascii_case(word.charset)) {
            finish(&mut out, last.take());
        }
        if !is_next {
            out.push_str(before);
        }
        last.get_or_insert((word.charset, Vec::new())).1.extend(word.decode());
        rest = &rest[start + word.length..];
    }
    finish(&mut out, last);
    out.push_str(rest);
    out
}

fn finish(out: &mut String, word: Option<(&str, Vec<u8>)>) {
    if let Some((charset, bytes)) = word {
        out.push_str(&decode(Some(charset), &bytes));
    }
}

pub struct EncodedWord<'a> {
    charset: &'a str,
    is_base64: bool,
    data: &'a str,
    /// Of the whole word.
    pub length: usize,
}

impl<'a> EncodedWord<'a> {
    /// The word at the start of a text that begins with `=?`.
    pub fn at_start(text: &'a str) -> Option<Self> {
        let mut fields = text.strip_prefix("=?")?.splitn(4, '?');
        let (charset, encoding, data) = (fields.next()?, fields.next()?, fields.next()?);
        if !fields.next()?.starts_with('=') || charset.is_empty() || charset.contains(char::is_whitespace) {
            return None;
        }
        let is_base64 = encoding.eq_ignore_ascii_case("b");
        let is_known = is_base64 || encoding.eq_ignore_ascii_case("q");
        // It can say which language it is, too: `utf-8*tr`.
        let name = charset.split('*').next().unwrap_or_default();
        is_known.then_some(EncodedWord { charset: name, is_base64, data, length: charset.len() + encoding.len() + data.len() + 6 })
    }

    fn decode(&self) -> Vec<u8> {
        if self.is_base64 {
            return from_base64(self.data.as_bytes());
        }
        let text = self.data.replace('_', " ");
        // Old programs forget to encode some characters. The header has been read as if it were
        // in this charset, so this gives their bytes back.
        let has_bytes = !text.is_ascii() && !self.charset.eq_ignore_ascii_case("utf-8");
        from_hex_after(b'=', &if has_bytes { WINDOWS_1252.encode(&text).0 } else { text.as_bytes().into() })
    }
}

/// Text with bytes like `=C3`, or `%C3`.
pub fn from_hex_after(sign: u8, bytes: &[u8]) -> Vec<u8> {
    let (mut out, mut at) = (Vec::with_capacity(bytes.len()), 0);
    while at < bytes.len() {
        match hex(bytes, at, sign) {
            Some(byte) => {
                out.push(byte);
                at += 3;
            }
            None => {
                out.push(bytes[at]);
                at += 1;
            }
        }
    }
    out
}

fn hex(bytes: &[u8], at: usize, sign: u8) -> Option<u8> {
    let digit = |byte: &u8| (*byte as char).to_digit(16);
    match bytes.get(at..at + 3)? {
        [first, a, b] if *first == sign => Some((digit(a)? * 16 + digit(b)?) as u8),
        _ => None,
    }
}

/// Line breaks and everything else that doesn't belong there are skipped.
pub fn from_base64(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() / 4 * 3);
    let (mut bits, mut count) = (0u32, 0);
    for byte in data {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            // Another piece may follow the end.
            b'=' => {
                count = 0;
                continue;
            }
            _ => continue,
        };
        bits = bits << 6 | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    out
}

pub fn from_quoted_printable(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    for line in data.split_inclusive(|byte| *byte == b'\n') {
        let end = line.iter().rposition(|byte| !byte.is_ascii_whitespace()).map_or(0, |last| last + 1);
        let content = &line[..end];
        // A line that ends with this sign goes on in the next one.
        let (content, line_break) = match content.strip_suffix(b"=") {
            Some(content) => (content, &[][..]),
            None => (content, &line[line.iter().rposition(|byte| !b"\r\n".contains(byte)).map_or(0, |last| last + 1)..]),
        };
        let mut at = 0;
        while at < content.len() {
            let byte = hex(content, at, b'=');
            out.push(byte.unwrap_or(content[at]));
            at += if byte.is_some() { 3 } else { 1 };
        }
        out.extend(line_break);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charsets() {
        for (charset, bytes, text) in [
            (Some("utf-8"), &b"Caf\xC3\xA9"[..], "Café"),
            (Some("ISO-8859-9"), b"\xDEi\xFEli \xFDrmak", "Şişli ırmak"),
            (Some("windows-1254"), b"\xD0\xF0", "Ğğ"),
            (Some("koi8-r"), b"\xF0\xD2\xC9\xD7\xC5\xD4", "Привет"),
            (Some("iso-2022-jp"), b"\x1B$B$3$s\x1B(B", "こん"),
            // Many mails that claim to be ASCII aren't.
            (Some("us-ascii"), "Şule".as_bytes(), "Şule"),
            (None, "\u{feff}Şule".as_bytes(), "Şule"),
            (None, b"Caf\xE9", "Café"),
            (Some("x-unknown"), b"Caf\xE9", "Café"),
            (Some("utf-8"), b"Caf\xE9!", "Caf\u{fffd}!"),
        ] {
            assert_eq!(decode(charset, bytes), text, "{charset:?}");
        }
    }

    #[test]
    fn encoded_words() {
        for (header, text) in [
            ("Hello", "Hello"),
            ("=?utf-8?q?Caf=C3=A9_au_lait?=", "Café au lait"),
            ("=?UTF-8?B?xZ51bGU=?= writes", "Şule writes"),
            ("=?iso-8859-9*tr?Q?=DE=FEule?=", "Şşule"),
            // Only the space between two words doesn't count.
            ("a =?utf-8?q?b?= =?utf-8?q?c?=  d =?utf-8?q?e?=", "a bc  d e"),
            ("=?utf-8?q?a?= =?iso-8859-1?q?=E9?=", "aé"),
            // A character that is torn in two.
            ("=?utf-8?b?xQ==?= =?utf-8?b?nnVsZQ==?=", "Şule"),
            ("(=?utf-8?q?a?=)", "(a)"),
            // These aren't any.
            ("=?utf-8?x?a?=", "=?utf-8?x?a?="),
            ("=?utf-8?q?a", "=?utf-8?q?a"),
            ("2 =? 3 ?=", "2 =? 3 ?="),
            ("=?=?utf-8?q?a?=", "=?a"),
            ("=?utf-8?q?100%=ZZ=4?=", "100%=ZZ=4"),
            ("=?utf-8?q?Şu=6Ce?=", "Şule"),
            // The bytes of `Şule` in this charset, read as if they were in another one.
            ("=?iso-8859-9?q?Þule=20_Öz?=", "Şule  Öz"),
        ] {
            assert_eq!(decode_words(header), text);
        }
        // What is encoded can't make up another line.
        assert_eq!(decode_text("=?utf-8?q?Hi=0D=0ABcc:_all@example.com?=\t!"), "Hi  Bcc: all@example.com !");
    }

    #[test]
    fn encodings() {
        for (data, decoded) in [
            (&b"SGVsbG8h"[..], &b"Hello!"[..]),
            (b"SGVs\r\nbG8h\r\n", b"Hello!"),
            (b"SGVsbG8", b"Hello"),
            (b"SGVsbG8=IQ==", b"Hello!"),
            (b"", b""),
        ] {
            assert_eq!(from_base64(data), decoded);
        }
        for (data, decoded) in [
            ("a=20b=3D", "a b="),
            ("one=\r\n two\r\n", "one two\r\n"),
            // Space at the end of a line got there on the way.
            ("one  \r\ntwo= \t\nthree", "one\r\ntwothree"),
            ("\n\nx\n", "\n\nx\n"),
            ("=C5=9Fule = 5 =", "şule = 5 "),
        ] {
            assert_eq!(String::from_utf8(from_quoted_printable(data.as_bytes())).unwrap(), decoded);
        }
    }
}
