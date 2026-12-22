//! Building and checking URLs, and other values that go into headers.

use percent_encoding::{AsciiSet, CONTROLS, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use std::borrow::Cow;

/// What can't stand in a URL as it is. `%` stays, so that nothing is encoded twice.
const URL: &AsciiSet = &CONTROLS.add(b' ').add(b'"').add(b'<').add(b'>').add(b'\\').add(b'^').add(b'`').add(b'{').add(b'|').add(b'}');
const SEGMENT: &AsciiSet = &URL.add(b'#').add(b'?').add(b'/').add(b'%');

/// Encode spaces, control characters and everything outside of ASCII in a URL.
///
/// ```
/// assert_eq!(noolara::http::url::encode("/arama?q=çay bahçesi"), "/arama?q=%C3%A7ay%20bah%C3%A7esi");
/// assert_eq!(noolara::http::url::encode("/a%20b"), "/a%20b");
/// ```
pub fn encode(url: &str) -> String {
    utf8_percent_encode(url, URL).to_string()
}

/// Encode a value for one segment of a path.
pub fn encode_segment(value: &str) -> String {
    utf8_percent_encode(value, SEGMENT).to_string()
}

/// Undo percent-encoding.
pub fn decode(text: &str) -> Cow<'_, str> {
    percent_decode_str(text).decode_utf8_lossy()
}

/// Append query parameters to a path or URL.
///
/// ```
/// assert_eq!(noolara::http::url::with_query("/posts", &[("page", "2"), ("q", "a b")]), "/posts?page=2&q=a+b");
/// ```
pub fn with_query<K: AsRef<str>, V: AsRef<str>>(url: &str, query: &[(K, V)]) -> String {
    if query.is_empty() {
        return url.to_string();
    }
    let (url, fragment) = url.split_once('#').map_or((url, None), |(url, fragment)| (url, Some(fragment)));
    let query = form_urlencoded::Serializer::new(String::new()).extend_pairs(query).finish();
    let separator = if url.contains('?') { '&' } else { '?' };
    match fragment {
        Some(fragment) => format!("{url}{separator}{query}#{fragment}"),
        None => format!("{url}{separator}{query}"),
    }
}

/// A `Host` header without its port, in lower case and without the brackets of an IPv6 address.
pub fn without_port(host: &str) -> String {
    let host = match host.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or(rest),
        None => match host.rsplit_once(':') {
            Some((name, port)) if !name.contains(':') && port.bytes().all(|b| b.is_ascii_digit()) => name,
            _ => host,
        },
    };
    host.trim_end_matches('.').to_ascii_lowercase()
}

/// The host that a browser would go to, or `None` for a path on the same host.
pub(crate) fn host_of(url: &str) -> Option<String> {
    // Browsers skip line breaks and tabs, and take `\` for `/`.
    let url: String = url.chars().filter(|c| !matches!(c, '\t' | '\r' | '\n')).map(|c| if c == '\\' { '/' } else { c }).collect();
    let url = url.trim_start_matches(|c: char| c <= ' ');
    let is_scheme =
        |s: &str| s.starts_with(|c: char| c.is_ascii_alphabetic()) && s.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c));
    let rest = match url.split_once(':') {
        Some((scheme, rest)) if is_scheme(scheme) => rest.trim_start_matches('/'),
        _ => url.strip_prefix("//")?.trim_start_matches('/'),
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    Some(without_port(authority.rsplit('@').next().unwrap_or_default()))
}

/// Whether following this URL stays on `host`: an absolute path, or a URL of the same host.
///
/// ```
/// use noolara::http::url::is_local;
/// assert!(is_local("/posts/1", "example.com"));
/// assert!(is_local("https://example.com/posts", "example.com:3000"));
/// for url in ["https://evil.com/", "//evil.com", "/\\evil.com", "https://example.com@evil.com", "javascript:alert(1)"] {
///     assert!(!is_local(url, "example.com"), "{url}");
/// }
/// ```
pub fn is_local(url: &str, host: &str) -> bool {
    match host_of(url) {
        Some(other) => other == without_port(host),
        None => url.starts_with('/'),
    }
}

/// A `Content-Disposition` header, with the name in both the old and the UTF-8 form if it needs
/// that.
///
/// ```
/// use noolara::http::url::content_disposition;
/// assert_eq!(content_disposition("attachment", "a.txt"), r#"attachment; filename="a.txt""#);
/// assert_eq!(
///     content_disposition("inline", "Şubat.pdf"),
///     r#"inline; filename="Subat.pdf"; filename*=UTF-8''%C5%9Eubat.pdf"#
/// );
/// ```
pub fn content_disposition(kind: &str, filename: &str) -> String {
    let filename: String = filename.chars().filter(|c| !c.is_control()).collect();
    let ascii: String = crate::support::transliterate(&filename)
        .chars()
        .map(|c| if c.is_ascii() && !matches!(c, '"' | '\\' | '%') { c } else { '_' })
        .collect();
    if ascii == filename {
        return format!("{kind}; filename=\"{filename}\"");
    }
    const NAME: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');
    format!("{kind}; filename=\"{ascii}\"; filename*=UTF-8''{}", utf8_percent_encode(&filename, NAME))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts() {
        assert_eq!(without_port("Example.COM:3000"), "example.com");
        assert_eq!(without_port("[::1]:3000"), "::1");
        assert_eq!(without_port("::1"), "::1");
        assert_eq!(host_of("https:evil.com"), Some("evil.com".into()));
        assert_eq!(host_of("/\t/evil.com"), Some("evil.com".into()));
        assert_eq!(host_of(" https://a.com:80\\@b.com"), Some("a.com".into()));
        assert_eq!(host_of("/posts?to=http://x.com"), None);
        assert!(!is_local("posts/1", "example.com"));
        assert!(!is_local("", "example.com"));
    }

    #[test]
    fn encoding() {
        assert_eq!(encode("/a\r\nSet-Cookie: x"), "/a%0D%0ASet-Cookie:%20x");
        assert_eq!(encode_segment("a/b?c#d%"), "a%2Fb%3Fc%23d%25");
        assert_eq!(decode("%C5%9Fubat"), "şubat");
        assert_eq!(with_query("/a?b=1#c", &[("d", "2")]), "/a?b=1&d=2#c");
        assert_eq!(content_disposition("attachment", "a\"b\r\n.txt"), "attachment; filename=\"a_b.txt\"; filename*=UTF-8''a%22b.txt");
    }
}
