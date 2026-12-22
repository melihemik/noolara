//! Cookie parsing and `Set-Cookie` serialization.

use super::freshness::http_date;
use chrono::{DateTime, Duration, Utc};
use percent_encoding::{AsciiSet, CONTROLS, percent_decode_str, utf8_percent_encode};
use serde::{Deserialize, Serialize};

const COOKIE_VALUE: &AsciiSet = &CONTROLS.add(b' ').add(b'"').add(b',').add(b';').add(b'\\').add(b'%');

/// Whether a cookie comes along when another site leads to this one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SameSite {
    /// Never.
    Strict,
    /// When a link is followed, but not with a form or an image.
    #[default]
    Lax,
    /// Always. The cookie must be `secure` for that.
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

impl CookieOptions {
    /// Only for the current domain and path, until the browser is closed.
    pub fn new() -> Self {
        Self::default()
    }

    /// How long the browser keeps the cookie. Signed and encrypted cookies are not valid
    /// afterwards, even if they come again.
    ///
    /// ```
    /// use noolara::prelude::*;
    ///
    /// fn remember(c: &Context, user_id: i64) -> noolara::Result<()> {
    ///     c.set_encrypted_cookie("user_id", &user_id, CookieOptions::new().expires_in(2.weeks()).secure())
    /// }
    /// ```
    pub fn expires_in(mut self, duration: Duration) -> Self {
        self.max_age = Some(duration.num_seconds());
        self
    }

    /// For 20 years (`cookies.permanent`).
    pub fn permanent(self) -> Self {
        self.expires_in(Duration::days(20 * 365))
    }

    pub(crate) fn expires_at(&self) -> Option<DateTime<Utc>> {
        Some(Utc::now() + Duration::try_seconds(self.max_age?)?)
    }

    /// Also for the subdomains of this domain.
    pub fn domain(mut self, domain: &str) -> Self {
        self.domain = Some(domain.to_string());
        self
    }

    /// Only for paths that start with this one.
    pub fn path(mut self, path: &str) -> Self {
        self.path = path.to_string();
        self
    }

    /// Only over HTTPS.
    pub fn secure(mut self) -> Self {
        self.secure = true;
        self
    }

    /// Let JavaScript read the cookie.
    pub fn readable_by_scripts(mut self) -> Self {
        self.http_only = false;
        self
    }

    pub fn same_site(mut self, same_site: SameSite) -> Self {
        self.same_site = Some(same_site);
        self
    }
}

impl Default for CookieOptions {
    fn default() -> Self {
        CookieOptions { path: "/".into(), domain: None, max_age: None, secure: false, http_only: true, same_site: Some(SameSite::Lax) }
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

    /// A cookie that deletes `name` on the client. If it was set for a domain or path, the same
    /// ones are needed: `SetCookie::removal("theme").with_options(...)`.
    pub fn removal(name: impl Into<String>) -> Self {
        SetCookie::new(name, "").with_options(CookieOptions::default())
    }

    /// An empty value stays a removal.
    pub fn with_options(mut self, options: CookieOptions) -> Self {
        self.options = options;
        if self.value.is_empty() {
            self.options.max_age = Some(0);
        }
        self
    }

    pub(crate) fn is_removal(&self) -> bool {
        self.options.max_age.is_some_and(|age| age <= 0)
    }

    /// Serialize into a `Set-Cookie` header value.
    pub fn to_header(&self) -> String {
        let mut s = cookie_pair(&self.name, &self.value);
        s.push_str(&format!("; Path={}", self.options.path));
        if let Some(d) = &self.options.domain {
            s.push_str(&format!("; Domain={d}"));
        }
        if let (Some(age), Some(expires)) = (self.options.max_age, self.options.expires_at()) {
            s.push_str(&format!("; Max-Age={age}; Expires={}", http_date(expires)));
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

/// Parse a `Cookie:` request header into name/value pairs. A name can come more than once, with
/// the cookie of the most specific path first.
pub fn parse_cookie_header(header: &str) -> Vec<(String, String)> {
    header
        .split(';')
        .filter_map(|pair| {
            let (k, v) = pair.trim().split_once('=')?;
            let v = v.trim().trim_matches('"');
            Some((k.trim().to_string(), percent_decode_str(v).decode_utf8_lossy().into_owned()))
        })
        .collect()
}

/// A name and value as they stand in a `Cookie:` header.
pub(crate) fn cookie_pair(name: &str, value: &str) -> String {
    format!("{name}={}", utf8_percent_encode(value, COOKIE_VALUE))
}

/// Parse a `Set-Cookie` header back into (name, value, max_age) – used by the test client.
pub fn parse_set_cookie(header: &str) -> Option<(String, String, Option<i64>)> {
    let mut parts = header.split(';');
    let (name, value) = parts.next()?.trim().split_once('=')?;
    let mut max_age = None;
    for attr in parts {
        if let Some((k, v)) = attr.trim().split_once('=')
            && k.eq_ignore_ascii_case("max-age")
        {
            max_age = v.trim().parse().ok();
        }
    }
    Some((name.to_string(), percent_decode_str(value).decode_utf8_lossy().into_owned(), max_age))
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
        let jar = parse_cookie_header("a=1; theme=dark%20mode%3Bx; şehir=\"İzmir\"");
        assert_eq!(jar[1], ("theme".into(), "dark mode;x".into()));
        assert_eq!(jar[2], ("şehir".into(), "İzmir".into()));
        assert_eq!(cookie_pair("şehir", "İzmir"), "şehir=%C4%B0zmir");
        assert!(SetCookie::removal("a").to_header().contains("Max-Age=0"));
    }
}
