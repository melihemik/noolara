//! An owned HTTP request.

use super::body::Body;
use super::browser::{Browser, Version, browser_of};
use super::cookies::parse_cookie_header;
use super::format::{Format, accepted};
use super::params::Params;
use super::upload::UploadedFile;
use super::url::without_port;
use crate::error::{Error, Result};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use serde_json::Value;
use std::collections::HashMap;

/// How many parameters a query string or a body can have, as in Rack.
const MAX_PARAMS: usize = 4096;

/// An HTTP request.
#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub query: String,
    /// Header names are stored lowercased.
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
    pub remote_ip: Option<String>,
    pub scheme: String,
    /// With the port, if there is one: `localhost:3000`.
    pub host: String,
    /// A body that is still arriving. Then `body` is empty.
    pub(crate) arriving: Option<Body>,
}

impl Request {
    /// Build a request from a method and a URI such as `/posts?page=2`, or a whole URL.
    pub fn new(method: &str, uri: &str) -> Self {
        let (scheme, host, uri) = match uri.split_once("://") {
            Some((scheme, rest)) if !scheme.contains(['/', '?']) => {
                let end = rest.find(['/', '?']).unwrap_or(rest.len());
                (scheme, &rest[..end], &rest[end..])
            }
            _ => ("http", "localhost", uri),
        };
        let uri = uri.split('#').next().unwrap_or_default();
        let (path, query) = uri.split_once('?').unwrap_or((uri, ""));
        Request {
            method: method.to_ascii_uppercase(),
            path: if path.is_empty() { "/".into() } else { path.to_string() },
            query: query.to_string(),
            headers: Vec::new(),
            body: Bytes::new(),
            remote_ip: Some("127.0.0.1".into()),
            scheme: scheme.to_string(),
            host: host.to_string(),
            arriving: None,
        }
    }

    pub fn with_header(mut self, name: &str, value: impl Into<String>) -> Self {
        let name = name.to_ascii_lowercase();
        let value = value.into();
        if name == "host" {
            self.host = value.clone();
        }
        self.headers.push((name, value));
        self
    }

    pub fn with_body(mut self, body: impl Into<Bytes>) -> Self {
        self.body = body.into();
        self
    }

    /// The body, whether it's there already or not.
    pub(crate) fn content(&self) -> Body {
        self.arriving.clone().unwrap_or_else(|| self.body.clone().into())
    }

    /// First value of a header (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(known, _)| known.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }

    /// All values of a header that comes more than once.
    pub fn header_values<'a>(&'a self, name: &'a str) -> impl DoubleEndedIterator<Item = &'a str> {
        self.headers.iter().filter(move |(known, _)| known.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }

    pub fn content_type(&self) -> &str {
        self.header("content-type").unwrap_or("")
    }

    pub fn user_agent(&self) -> &str {
        self.header("user-agent").unwrap_or("")
    }

    /// The browser and its version, as far as the `User-Agent` header can be trusted. `None` for
    /// programs, for search engines and for everything that nobody knows.
    pub fn browser(&self) -> Option<(Browser, Version)> {
        browser_of(self.user_agent())
    }

    /// Where the request came from, if the browser says so.
    pub fn referer(&self) -> Option<&str> {
        self.header("referer").filter(|url| !url.is_empty())
    }

    pub fn cookies(&self) -> HashMap<String, String> {
        // The most specific cookie comes first.
        let mut cookies = HashMap::new();
        for (name, value) in self.header_values("cookie").flat_map(parse_cookie_header) {
            cookies.entry(name).or_insert(value);
        }
        cookies
    }

    /// Full URL path including the query string.
    pub fn fullpath(&self) -> String {
        if self.query.is_empty() { self.path.clone() } else { format!("{}?{}", self.path, self.query) }
    }

    /// `https://example.com`
    pub fn base_url(&self) -> String {
        format!("{}://{}", self.scheme, self.host)
    }

    pub fn url(&self) -> String {
        format!("{}{}", self.base_url(), self.fullpath())
    }

    /// Whether the connection is encrypted (`request.ssl?`).
    pub fn is_ssl(&self) -> bool {
        self.scheme == "https"
    }

    /// The host without its port, in lower case.
    pub fn host_name(&self) -> String {
        without_port(&self.host)
    }

    /// What was registered: `example.com` for `api.example.com`.
    pub fn domain(&self) -> String {
        let host = self.host_name();
        let subdomain = subdomain_of(&host);
        host[subdomain.len()..].trim_start_matches('.').to_string()
    }

    /// What comes before the domain: `api` for `api.example.com`, and nothing for `example.com`.
    pub fn subdomain(&self) -> String {
        subdomain_of(&self.host_name()).to_string()
    }

    /// `request.xhr?`
    pub fn is_xhr(&self) -> bool {
        self.header("x-requested-with").is_some_and(|value| value.eq_ignore_ascii_case("XMLHttpRequest"))
    }

    pub fn is_get(&self) -> bool {
        self.method == "GET" || self.method == "HEAD"
    }

    /// Whether the body comes from an HTML form.
    pub fn is_form(&self) -> bool {
        let content_type = self.content_type().to_ascii_lowercase();
        content_type.starts_with("application/x-www-form-urlencoded") || content_type.starts_with("multipart/form-data")
    }

    pub(crate) fn is_json(&self) -> bool {
        Format::from_mime(self.content_type()) == Some(Format::Json)
    }

    /// The formats that the client accepts, the preferred ones first (`request.formats`).
    pub fn formats(&self) -> Vec<Format> {
        let mut formats = accepted(self.header("accept").unwrap_or_default());
        if formats.first().is_none_or(|first| *first == Format::Any) {
            // It doesn't care, so the format of what it sent is the best guess.
            formats.retain(|format| *format != Format::Any);
            formats.insert(0, if self.is_json() { Format::Json } else { Format::Html });
            formats.push(Format::Any);
        }
        formats
    }

    /// The languages that the client prefers, in order: `["tr-TR", "tr", "en"]`.
    pub fn languages(&self) -> Vec<String> {
        let mut languages: Vec<(&str, f32)> = self
            .header("accept-language")
            .unwrap_or_default()
            .split(',')
            .filter_map(|item| {
                let (language, quality) = item.split_once(';').unwrap_or((item, "q=1"));
                let quality = quality.trim().strip_prefix("q=").and_then(|q| q.parse::<f32>().ok())?;
                let language = language.trim();
                (quality > 0.0 && !language.is_empty() && language != "*").then_some((language, quality))
            })
            .collect();
        languages.sort_by(|(_, a), (_, b)| b.total_cmp(a));
        languages.into_iter().map(|(language, _)| language.to_string()).collect()
    }

    fn credentials(&self, scheme: &str) -> Option<&str> {
        let (given, credentials) = self.header("authorization")?.trim().split_once(' ')?;
        given.eq_ignore_ascii_case(scheme).then(|| credentials.trim())
    }

    /// The token of an `Authorization: Bearer` header (or `Token`, as Rails calls it).
    pub fn bearer_token(&self) -> Option<&str> {
        let token = self.credentials("bearer").or_else(|| self.credentials("token"))?;
        let token = token.strip_prefix("token=").unwrap_or(token);
        Some(token.split(',').next().unwrap_or(token).trim().trim_matches('"')).filter(|token| !token.is_empty())
    }

    /// User name and password of an `Authorization: Basic` header.
    pub fn basic_credentials(&self) -> Option<(String, String)> {
        let decoded = STANDARD.decode(self.credentials("basic")?).ok()?;
        let (user, password) = std::str::from_utf8(&decoded).ok()?.split_once(':')?;
        Some((user.to_string(), password.to_string()))
    }

    /// The parameters of the query string and of the body: a form with or without files, or JSON.
    pub async fn parse_params(&self) -> Result<Params> {
        let mut params = self.query_params()?;
        params.merge(self.parse_body().await?);
        Ok(params)
    }

    /// The parameters of the query string.
    pub fn query_params(&self) -> Result<Params> {
        parse_form(&self.query)
    }

    /// The parameters of the body.
    pub(crate) async fn parse_body(&self) -> Result<Params> {
        if self.body.is_empty() {
            return Ok(Params::new());
        }
        if self.content_type().to_ascii_lowercase().starts_with("multipart/form-data") {
            return self.parse_multipart().await;
        }
        if self.is_form() {
            return parse_form(std::str::from_utf8(&self.body).map_err(bad_request)?);
        }
        if !self.is_json() {
            return Ok(Params::new());
        }
        Ok(match serde_json::from_slice(&self.body).map_err(|e| Error::BadRequest(format!("invalid JSON: {e}")))? {
            Value::Object(map) => Params::from_map(map),
            other => Params::from_map([("_json".to_string(), other)].into_iter().collect()),
        })
    }

    async fn parse_multipart(&self) -> Result<Params> {
        let (mut params, mut files) = (Params::new(), Vec::new());
        let boundary = multer::parse_boundary(self.content_type()).map_err(bad_request)?;
        let body = self.body.clone();
        let mut parts = multer::Multipart::new(futures_util::stream::once(async { Ok::<Bytes, std::io::Error>(body) }), boundary);
        let mut count = 0;
        while let Some(part) = parts.next_field().await.map_err(bad_request)? {
            count += 1;
            if count > MAX_PARAMS {
                return Err(Error::BadRequest(format!("more than {MAX_PARAMS} parameters")));
            }
            let field = part.name().unwrap_or_default().to_string();
            let Some(filename) = part.file_name().map(String::from) else {
                let text = part.text().await.map_err(bad_request)?;
                params.insert_nested(&field, Value::String(text));
                continue;
            };
            let content_type = part.content_type().map_or_else(|| "application/octet-stream".into(), |m| m.to_string());
            let data = part.bytes().await.map_err(bad_request)?;
            if filename.is_empty() && data.is_empty() {
                continue; // empty file input
            }
            let file = UploadedFile { field, filename, content_type, data };
            params.insert_nested(&file.field, file.describe(files.len()));
            files.push(file);
        }
        Ok(params.with_joined_dates().with_files(files))
    }
}

fn bad_request(error: impl std::fmt::Display) -> Error {
    Error::BadRequest(error.to_string())
}

fn parse_form(form: &str) -> Result<Params> {
    if form.bytes().filter(|byte| *byte == b'&').count() >= MAX_PARAMS {
        return Err(Error::BadRequest(format!("more than {MAX_PARAMS} parameters")));
    }
    Ok(Params::parse_query(form))
}

/// Everything before the domain and the dot. Domains can be registered below names like `com.tr`
/// and `co.uk`.
fn subdomain_of(host: &str) -> &str {
    const SHARED: [&str; 14] = ["com", "co", "net", "org", "edu", "gov", "ac", "gen", "web", "bel", "k12", "av", "dr", "info"];
    let labels: Vec<&str> = host.split('.').collect();
    let is_address = host.contains(':') || labels.iter().all(|label| label.bytes().all(|b| b.is_ascii_digit()));
    let domain_labels = match labels[..] {
        _ if is_address => return "",
        [.., "localhost"] => 1,
        [.., second, last] if last.len() == 2 && SHARED.contains(&second) => 3,
        _ => 2,
    };
    if labels.len() <= domain_labels {
        return "";
    }
    let domain: usize = labels[labels.len() - domain_labels..].iter().map(|label| label.len() + 1).sum();
    &host[..host.len() - domain]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn parses_bodies() {
        let req = Request::new("post", "/posts?x=1")
            .with_header("Content-Type", "application/x-www-form-urlencoded")
            .with_body("post%5Btitle%5D=Hello+World");
        let p = req.parse_params().await.unwrap();
        assert_eq!(p.get_str("post[title]").unwrap(), "Hello World");
        assert_eq!(p.get_str("x").unwrap(), "1");

        let req = Request::new("POST", "/api").with_header("content-type", "application/json").with_body(r#"{"a":{"b":2}}"#);
        let p = req.parse_params().await.unwrap();
        assert_eq!(p.nested("a").unwrap().parse::<i64>("b"), Some(2));

        let body = "--XX\r\nContent-Disposition: form-data; name=\"doc[title]\"\r\n\r\nReport\r\n--XX\r\nContent-Disposition: form-data; name=\"doc[file]\"; filename=\"a.txt\"\r\nContent-Type: text/plain\r\n\r\nhello\r\n--XX--\r\n";
        let req = Request::new("POST", "/docs").with_header("content-type", "multipart/form-data; boundary=XX").with_body(body);
        let p = req.parse_params().await.unwrap();
        assert_eq!(p.nested("doc").unwrap().get_str("title").unwrap(), "Report");
        assert_eq!(p.uploads().len(), 1);
        assert_eq!(&p.uploads()[0].data[..], b"hello");
        assert_eq!(p.uploads()[0].field, "doc[file]");
        assert_eq!(p.require("doc").unwrap().file("file"), p.file("doc[file]"));

        let many = Request::new("GET", &format!("/?{}", "a=1&".repeat(5000)));
        assert_eq!(many.parse_params().await.unwrap_err().status(), 400);
        let broken = Request::new("POST", "/").with_header("content-type", "application/json").with_body("{");
        assert_eq!(broken.parse_params().await.unwrap_err().status(), 400);
    }

    #[test]
    fn formats() {
        let formats = |accept: &str| Request::new("GET", "/").with_header("accept", accept).formats();
        assert_eq!(formats("application/json"), [Format::Json]);
        assert_eq!(formats("text/html,application/xhtml+xml"), [Format::Html]);
        assert_eq!(formats("text/vnd.turbo-stream.html, text/html"), [Format::TurboStream, Format::Html]);
        assert_eq!(formats("*/*"), [Format::Html, Format::Any]);
        assert_eq!(Request::new("GET", "/").formats(), [Format::Html, Format::Any]);
        let json = Request::new("POST", "/").with_header("content-type", "application/json").with_header("accept", "*/*");
        assert_eq!(json.formats(), [Format::Json, Format::Any]);
    }

    #[test]
    fn hosts() {
        let parts = |url: &str| {
            let request = Request::new("GET", url);
            (request.subdomain(), request.domain())
        };
        assert_eq!(parts("https://API.example.com:3000/x"), ("api".into(), "example.com".into()));
        assert_eq!(parts("https://a.b.example.com"), ("a.b".into(), "example.com".into()));
        assert_eq!(parts("https://shop.example.com.tr"), ("shop".into(), "example.com.tr".into()));
        assert_eq!(parts("https://example.co.uk"), ("".into(), "example.co.uk".into()));
        assert_eq!(parts("http://api.localhost:3000"), ("api".into(), "localhost".into()));
        assert_eq!(parts("http://127.0.0.1:3000"), ("".into(), "127.0.0.1".into()));
        assert_eq!(parts("http://[::1]:3000"), ("".into(), "::1".into()));
        assert_eq!(parts("/posts"), ("".into(), "localhost".into()));
        let request = Request::new("GET", "https://example.com/posts?q=http://x#top");
        assert_eq!((request.url().as_str(), request.is_ssl()), ("https://example.com/posts?q=http://x", true));
        assert_eq!(Request::new("GET", "/go?to=http://x.com").url(), "http://localhost/go?to=http://x.com");
    }

    #[test]
    fn headers() {
        let authorized = |value: &str| Request::new("GET", "/").with_header("Authorization", value);
        assert_eq!(authorized("Bearer abc").bearer_token(), Some("abc"));
        assert_eq!(authorized("Token token=\"abc\", nonce=\"def\"").bearer_token(), Some("abc"));
        assert_eq!(authorized("Basic YWRhOnMzOmNyZXQ=").basic_credentials(), Some(("ada".into(), "s3:cret".into())));
        assert_eq!((authorized("Bearer ").bearer_token(), authorized("Basic %%%").basic_credentials()), (None, None));
        let request = Request::new("GET", "/").with_header("accept-language", "en;q=0.5, tr-TR, tr;q=0.9, *;q=0.1, de;q=0");
        assert_eq!(request.languages(), ["tr-TR", "tr", "en"]);
        let cookies = Request::new("GET", "/").with_header("cookie", "a=1; b=2; a=3").with_header("cookie", "b=4; c=5").cookies();
        assert_eq!((cookies["a"].as_str(), cookies["b"].as_str(), cookies["c"].as_str()), ("1", "2", "5"));
    }
}
