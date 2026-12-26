//! Characters that have a special meaning in HTML, and how to write them: `&lt;`, `&#39;`.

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
pub(crate) fn decode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    each_reference(text, |plain, reference| {
        out.push_str(plain);
        match character(reference) {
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

/// The longest ones that anybody writes.
const MAX_LENGTH: usize = 32;

/// The character reference at the start of some text (`&amp;`, `&#39;`).
fn reference(text: &str) -> Option<&str> {
    let end = text.bytes().take(MAX_LENGTH + 1).position(|b| b == b';')?;
    let name = &text[1..end];
    let is_name = name.starts_with(|c: char| c.is_ascii_alphabetic()) && name.bytes().all(|b| b.is_ascii_alphanumeric());
    let is_number = |digits: &str| match digits.strip_prefix(['x', 'X']) {
        Some(hex) => !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()),
        None => !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()),
    };
    (is_name || name.strip_prefix('#').is_some_and(is_number)).then(|| &text[..=end])
}

/// The names of the characters from U+00A0 to U+00FF.
const LATIN: &str = "nbsp iexcl cent pound curren yen brvbar sect uml copy ordf laquo not shy reg macr deg plusmn sup2 sup3 acute \
                     micro para middot cedil sup1 ordm raquo frac14 frac12 frac34 iquest Agrave Aacute Acirc Atilde Auml Aring \
                     AElig Ccedil Egrave Eacute Ecirc Euml Igrave Iacute Icirc Iuml ETH Ntilde Ograve Oacute Ocirc Otilde Ouml \
                     times Oslash Ugrave Uacute Ucirc Uuml Yacute THORN szlig agrave aacute acirc atilde auml aring aelig \
                     ccedil egrave eacute ecirc euml igrave iacute icirc iuml eth ntilde ograve oacute ocirc otilde ouml \
                     divide oslash ugrave uacute ucirc uuml yacute thorn yuml";

const OTHERS: [(&str, char); 58] = [
    ("amp", '&'),
    ("AMP", '&'),
    ("lt", '<'),
    ("LT", '<'),
    ("gt", '>'),
    ("GT", '>'),
    ("quot", '"'),
    ("QUOT", '"'),
    ("apos", '\''),
    ("colon", ':'),
    ("sol", '/'),
    ("Tab", '\t'),
    ("NewLine", '\n'),
    ("hellip", '…'),
    ("ndash", '–'),
    ("mdash", '—'),
    ("lsquo", '‘'),
    ("rsquo", '’'),
    ("sbquo", '‚'),
    ("ldquo", '“'),
    ("rdquo", '”'),
    ("bdquo", '„'),
    ("lsaquo", '‹'),
    ("rsaquo", '›'),
    ("bull", '•'),
    ("dagger", '†'),
    ("Dagger", '‡'),
    ("permil", '‰'),
    ("prime", '′'),
    ("Prime", '″'),
    ("euro", '€'),
    ("trade", '™'),
    ("larr", '←'),
    ("uarr", '↑'),
    ("rarr", '→'),
    ("darr", '↓'),
    ("harr", '↔'),
    ("minus", '−'),
    ("infin", '∞'),
    ("asymp", '≈'),
    ("ne", '≠'),
    ("le", '≤'),
    ("ge", '≥'),
    ("OElig", 'Œ'),
    ("oelig", 'œ'),
    ("Scaron", 'Š'),
    ("scaron", 'š'),
    ("Yuml", 'Ÿ'),
    ("Gbreve", 'Ğ'),
    ("gbreve", 'ğ'),
    ("Idot", 'İ'),
    ("imath", 'ı'),
    ("inodot", 'ı'),
    ("Scedil", 'Ş'),
    ("scedil", 'ş'),
    ("ensp", '\u{2002}'),
    ("emsp", '\u{2003}'),
    ("thinsp", '\u{2009}'),
];

/// What a character reference stands for.
fn character(reference: &str) -> Option<char> {
    let name = reference.strip_prefix('&')?.strip_suffix(';')?;
    if let Some(number) = name.strip_prefix('#') {
        let code = match number.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16),
            None => number.parse(),
        };
        return code.ok().and_then(char::from_u32).filter(|c| *c != '\0');
    }
    let other = OTHERS.iter().find(|(known, _)| *known == name).map(|(_, c)| *c);
    other.or_else(|| char::from_u32(0xA0 + LATIN.split_whitespace().position(|known| known == name)? as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_numbers() {
        assert_eq!(decode("&lt;b&gt; &amp;amp; &quot;&apos;&#39; &nbsp;&yuml;&eacute;&Ccedil;"), "<b> &amp; \"'' \u{a0}ÿéÇ");
        assert_eq!(decode("&#x131;&#305;&imath; &Scedil;i&scedil; &euro;5 &frac12;"), "ııı Şiş €5 ½");
        assert_eq!(decode("&unknown; & &; &#; &#x; &#0; &#xD800; &amp"), "&unknown; & &; &#; &#x; &#0; &#xD800; &amp");
        assert_eq!(LATIN.split_whitespace().count(), 96);
    }

    #[test]
    fn nothing_is_escaped_twice() {
        let once = escape_once("a & b &amp; <c> &eacute; &foo; \"d\"");
        assert_eq!(once, "a &amp; b &amp; &lt;c&gt; &eacute; &foo; &quot;d&quot;");
        assert_eq!(escape_once(&once), once);
        for text in ["&amp;lt;", "<a href='x?a=1&b=2'>", "çok güzel &", "&#39;"] {
            assert_eq!(decode(&escape_html(text)), text);
        }
    }
}
