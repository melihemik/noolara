//! Conditional requests: does the client already have what it asks for?

use super::Request;
use chrono::{DateTime, NaiveDateTime, SubsecRound, Utc};

const HTTP_DATE: &str = "%a, %d %b %Y %H:%M:%S GMT";

/// `Tue, 22 Dec 2026 10:00:00 GMT`
pub(crate) fn http_date(time: DateTime<Utc>) -> String {
    time.format(HTTP_DATE).to_string()
}

pub(crate) fn parse_http_date(text: &str) -> Option<DateTime<Utc>> {
    NaiveDateTime::parse_from_str(text.trim(), HTTP_DATE).ok().map(|time| time.and_utc())
}

/// Whether the client's copy, which it describes with `If-None-Match` or `If-Modified-Since`, is
/// this version. The tag decides if there is one, and the time otherwise (RFC 9110).
pub(crate) fn is_fresh(request: &Request, etag: Option<&str>, last_modified: Option<DateTime<Utc>>) -> bool {
    if let Some(known) = request.header("if-none-match") {
        return etag.is_some_and(|etag| known.split(',').any(|tag| tag.trim() == "*" || same(tag, etag)));
    }
    let since = request.header("if-modified-since").and_then(parse_http_date);
    matches!((since, last_modified), (Some(since), Some(modified)) if modified.trunc_subsecs(0) <= since)
}

/// Weak comparison: `W/"a"` is `"a"`.
fn same(a: &str, b: &str) -> bool {
    let strong = |tag: &str| tag.trim().trim_start_matches("W/").to_string();
    strong(a) == strong(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        let modified = parse_http_date("Tue, 22 Dec 2026 10:00:00 GMT").unwrap();
        assert_eq!(http_date(modified), "Tue, 22 Dec 2026 10:00:00 GMT");
        let request = |name: &str, value: &str| Request::new("GET", "/").with_header(name, value);
        let by_tag = request("if-none-match", "\"a\", W/\"b\"").with_header("if-modified-since", http_date(modified));
        assert!(is_fresh(&by_tag, Some("\"b\""), None));
        assert!(!is_fresh(&by_tag, Some("\"c\""), Some(modified)), "the tag decides");
        let by_time = request("if-modified-since", &http_date(modified));
        assert!(is_fresh(&by_time, Some("\"c\""), Some(modified + chrono::Duration::milliseconds(900))));
        assert!(!is_fresh(&by_time, None, Some(modified + chrono::Duration::seconds(1))));
        assert!(!is_fresh(&by_time, None, None));
        assert!(!is_fresh(&Request::new("GET", "/"), Some("\"a\""), Some(modified)));
    }
}
