//! An owned HTTP request.

use super::cookies::parse_cookie_header;
use super::params::Params;
use crate::error::{Error, Result};
use bytes::Bytes;
use std::collections::HashMap;

/// Response formats understood by `respond_to`-style branching.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Format {
    Html,
    Json,
    TurboStream,
    Xml,
    Text,
    Csv,
    Other(String),
}

impl Format {
    pub fn from_extension(ext: &str) -> Format {
        match ext.to_ascii_lowercase().as_str() {
            "html" | "htm" => Format::Html,
            "json" => Format::Json,
            "turbo_stream" => Format::TurboStream,
            "xml" => Format::Xml,
            "txt" | "text" => Format::Text,
            "csv" => Format::Csv,
            other => Format::Other(other.to_string()),
        }
    }

    pub fn extension(&self) -> &str {
        match self {
            Format::Html => "html",
            Format::Json => "json",
            Format::TurboStream => "turbo_stream",
            Format::Xml => "xml",
            Format::Text => "txt",
            Format::Csv => "csv",
            Format::Other(s) => s,
        }
    }

    pub fn mime(&self) -> &'static str {
        match self {
            Format::Html => "text/html; charset=utf-8",
            Format::Json => "application/json",
            Format::TurboStream => "text/vnd.turbo-stream.html; charset=utf-8",
            Format::Xml => "application/xml",
            Format::Text => "text/plain; charset=utf-8",
            Format::Csv => "text/csv",
            Format::Other(_) => "application/octet-stream",
        }
    }
}

/// A file uploaded through a `multipart/form-data` form.
#[derive(Debug, Clone)]
pub struct UploadedFile {
    /// Form field name, e.g. `post[cover]`.
    pub field: String,
    pub filename: String,
    pub content_type: String,
    pub data: Bytes,
}

impl UploadedFile {
    pub fn size(&self) -> usize {
        self.data.len()
    }
}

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
    pub host: String,
}

impl Request {
    /// Build a request from a method and a URI such as `/posts?page=2`.
    pub fn new(method: &str, uri: &str) -> Self {
        let (path, query) = match uri.split_once('?') {
            Some((p, q)) => (p.to_string(), q.to_string()),
            None => (uri.to_string(), String::new()),
        };
        Request {
            method: method.to_ascii_uppercase(),
            path: if path.is_empty() { "/".into() } else { path },
            query,
            headers: Vec::new(),
            body: Bytes::new(),
            remote_ip: Some("127.0.0.1".into()),
            scheme: "http".into(),
            host: "localhost".into(),
        }
    }

    pub fn with_header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.to_ascii_lowercase(), value.into()));
        self
    }

    pub fn with_body(mut self, body: impl Into<Bytes>) -> Self {
        self.body = body.into();
        self
    }

    /// First value of a header (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.headers.iter().find(|(k, _)| *k == name).map(|(_, v)| v.as_str())
    }

    pub fn content_type(&self) -> &str {
        self.header("content-type").unwrap_or("")
    }

    pub fn cookies(&self) -> HashMap<String, String> {
        self.headers
            .iter()
            .filter(|(k, _)| k == "cookie")
            .flat_map(|(_, v)| parse_cookie_header(v))
            .collect()
    }

    /// Full URL path including the query string.
    pub fn fullpath(&self) -> String {
        if self.query.is_empty() { self.path.clone() } else { format!("{}?{}", self.path, self.query) }
    }

    pub fn url(&self) -> String {
        format!("{}://{}{}", self.scheme, self.host, self.fullpath())
    }

    /// `request.xhr?`
    pub fn is_xhr(&self) -> bool {
        self.header("x-requested-with").map(|v| v.eq_ignore_ascii_case("XMLHttpRequest")).unwrap_or(false)
    }

    pub fn is_get(&self) -> bool {
        self.method == "GET" || self.method == "HEAD"
    }

    /// Format requested through the `Accept` header.
    pub fn accepted_format(&self) -> Format {
        let accept = self.header("accept").unwrap_or("");
        if accept.contains("text/vnd.turbo-stream.html") {
            Format::TurboStream
        } else if accept.starts_with("application/json") || (accept.contains("application/json") && !accept.contains("text/html")) {
            Format::Json
        } else if accept.contains("application/xml") && !accept.contains("text/html") {
            Format::Xml
        } else if self.content_type().starts_with("application/json") && !accept.contains("text/html") {
            Format::Json
        } else {
            Format::Html
        }
    }

    /// Parse the query string and body (form, JSON or multipart) into params and files.
    pub async fn parse_params(&self) -> Result<(Params, Vec<UploadedFile>)> {
        let mut params = Params::parse_query(&self.query);
        let mut files = Vec::new();
        if self.body.is_empty() {
            return Ok((params, files));
        }
        let ct = self.content_type().to_ascii_lowercase();
        if ct.starts_with("application/x-www-form-urlencoded") {
            let body = std::str::from_utf8(&self.body).map_err(|e| Error::BadRequest(e.to_string()))?;
            params.merge(Params::parse_query(body));
        } else if ct.starts_with("application/json") || ct.ends_with("+json") {
            let v: serde_json::Value =
                serde_json::from_slice(&self.body).map_err(|e| Error::BadRequest(format!("invalid JSON: {e}")))?;
            match v {
                serde_json::Value::Object(_) => params.merge(Params::from_value(v)),
                other => params.insert("_json", other),
            }
        } else if ct.starts_with("multipart/form-data") {
            let boundary = multer::parse_boundary(self.content_type()).map_err(|e| Error::BadRequest(e.to_string()))?;
            let body = self.body.clone();
            let stream = futures_util::stream::once(async move { Ok::<Bytes, std::io::Error>(body) });
            let mut mp = multer::Multipart::new(stream, boundary);
            while let Some(field) = mp.next_field().await.map_err(|e| Error::BadRequest(e.to_string()))? {
                let name = field.name().unwrap_or("").to_string();
                match field.file_name().map(|s| s.to_string()) {
                    Some(filename) => {
                        let content_type = field
                            .content_type()
                            .map(|m| m.to_string())
                            .unwrap_or_else(|| "application/octet-stream".into());
                        let data = field.bytes().await.map_err(|e| Error::BadRequest(e.to_string()))?;
                        if filename.is_empty() && data.is_empty() {
                            continue; // empty file input
                        }
                        params.insert_nested(
                            &name,
                            serde_json::json!({
                                "filename": filename,
                                "content_type": content_type,
                                "size": data.len(),
                            }),
                        );
                        files.push(UploadedFile { field: name, filename, content_type, data });
                    }
                    None => {
                        let text = field.text().await.map_err(|e| Error::BadRequest(e.to_string()))?;
                        params.insert_nested(&name, serde_json::Value::String(text));
                    }
                }
            }
        }
        Ok((params, files))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn parses_bodies() {
        let req = Request::new("post", "/posts?x=1")
            .with_header("Content-Type", "application/x-www-form-urlencoded")
            .with_body("post%5Btitle%5D=Hello+World");
        let (p, _) = req.parse_params().await.unwrap();
        assert_eq!(p.nested("post").unwrap().get_str("title").unwrap(), "Hello World");
        assert_eq!(p.get_str("x").unwrap(), "1");

        let req = Request::new("POST", "/api")
            .with_header("content-type", "application/json")
            .with_body(r#"{"a":{"b":2}}"#);
        let (p, _) = req.parse_params().await.unwrap();
        assert_eq!(p.nested("a").unwrap().parse::<i64>("b"), Some(2));

        let body = "--XX\r\nContent-Disposition: form-data; name=\"doc[title]\"\r\n\r\nReport\r\n--XX\r\nContent-Disposition: form-data; name=\"doc[file]\"; filename=\"a.txt\"\r\nContent-Type: text/plain\r\n\r\nhello\r\n--XX--\r\n";
        let req = Request::new("POST", "/docs")
            .with_header("content-type", "multipart/form-data; boundary=XX")
            .with_body(body);
        let (p, files) = req.parse_params().await.unwrap();
        assert_eq!(p.nested("doc").unwrap().get_str("title").unwrap(), "Report");
        assert_eq!(files.len(), 1);
        assert_eq!(&files[0].data[..], b"hello");
        assert_eq!(files[0].field, "doc[file]");
    }

    #[test]
    fn formats() {
        let r = Request::new("GET", "/").with_header("accept", "application/json");
        assert_eq!(r.accepted_format(), Format::Json);
        let r = Request::new("GET", "/").with_header("accept", "text/html,application/xhtml+xml");
        assert_eq!(r.accepted_format(), Format::Html);
        let r = Request::new("GET", "/").with_header("accept", "text/vnd.turbo-stream.html, text/html");
        assert_eq!(r.accepted_format(), Format::TurboStream);
    }
}
