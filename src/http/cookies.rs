//! Cookie parsing and `Set-Cookie` serialization.

use percent_encoding::{AsciiSet, CONTROLS, percent_decode_str, utf8_percent_encode};
use std::collections::HashMap;

const COOKIE_VALUE: &AsciiSet = &CONTROLS.add(b' ').add(b'"').add(b',').add(b';').add(b'\\').add(b'%');

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SameSite {
    Strict,
    Lax,
    None,
}

/// Options for a cookie being set.
#[derive(Debug, Clone)]
pub struct CookieOptions {
    pub path: String,
    pub domain: Option<String>,
    /// Lifetime in seconds. `None` = session cookie.
    pub max_age: Option<i64>,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: Option<SameSite>,
}

impl Default for CookieOptions {
    fn default() -> Self {
        CookieOptions {
            path: "/".into(),
            domain: None,
            max_age: None,
            secure: false,
            http_only: true,
            same_site: Some(SameSite::Lax),
        }
    }
}

/// A cookie to send to the client.
#[derive(Debug, Clone)]
pub struct SetCookie {
    pub name: String,
    pub value: String,
    pub options: CookieOptions,
}

impl SetCookie {
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Self {
        SetCookie { name: name.into(), value: value.into(), options: CookieOptions::default() }
    }

    /// A cookie that deletes `name` on the client.
    pub fn removal(name: impl Into<String>) -> Self {
        let mut c = SetCookie::new(name, "");
        c.options.max_age = Some(0);
        c
    }

    /// Serialize into a `Set-Cookie` header value.
    pub fn to_header(&self) -> String {
        let mut s = format!("{}={}", self.name, utf8_percent_encode(&self.value, COOKIE_VALUE));
        s.push_str(&format!("; Path={}", self.options.path));
        if let Some(d) = &self.options.domain {
            s.push_str(&format!("; Domain={d}"));
        }
        if let Some(age) = self.options.max_age {
            s.push_str(&format!("; Max-Age={age}"));
            let expires = chrono::Utc::now() + chrono::Duration::seconds(age);
            s.push_str(&format!("; Expires={}", expires.format("%a, %d %b %Y %H:%M:%S GMT")));
        }
        if self.options.secure {
            s.push_str("; Secure");
        }
        if self.options.http_only {
            s.push_str("; HttpOnly");
        }
        match self.options.same_site {
            Some(SameSite::Strict) => s.push_str("; SameSite=Strict"),
            Some(SameSite::Lax) => s.push_str("; SameSite=Lax"),
            Some(SameSite::None) => s.push_str("; SameSite=None"),
            None => {}
        }
        s
    }
}

/// Parse a `Cookie:` request header into name/value pairs.
pub fn parse_cookie_header(header: &str) -> HashMap<String, String> {
    header
        .split(';')
        .filter_map(|pair| {
            let (k, v) = pair.trim().split_once('=')?;
            let v = v.trim().trim_matches('"');
            Some((k.trim().to_string(), percent_decode_str(v).decode_utf8_lossy().into_owned()))
        })
        .collect()
}

/// Parse a `Set-Cookie` header back into (name, value, max_age) – used by the test client.
pub fn parse_set_cookie(header: &str) -> Option<(String, String, Option<i64>)> {
    let mut parts = header.split(';');
    let (name, value) = parts.next()?.trim().split_once('=')?;
    let mut max_age = None;
    for attr in parts {
        if let Some((k, v)) = attr.trim().split_once('=') {
            if k.eq_ignore_ascii_case("max-age") {
                max_age = v.trim().parse().ok();
            }
        }
    }
    Some((
        name.to_string(),
        percent_decode_str(value).decode_utf8_lossy().into_owned(),
        max_age,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let c = SetCookie::new("theme", "dark mode;x");
        let header = c.to_header();
        assert!(header.starts_with("theme=dark%20mode%3Bx; Path=/"));
        assert!(header.contains("HttpOnly"));
        let (n, v, _) = parse_set_cookie(&header).unwrap();
        assert_eq!((n.as_str(), v.as_str()), ("theme", "dark mode;x"));
        let jar = parse_cookie_header("a=1; theme=dark%20mode%3Bx");
        assert_eq!(jar["theme"], "dark mode;x");
        assert!(SetCookie::removal("a").to_header().contains("Max-Age=0"));
    }
}
