//! An owned HTTP response with Rails-like constructors.

use super::body::Body;
use super::cookies::SetCookie;
use super::url::{content_disposition, encode};
use crate::error::Result;
use bytes::Bytes;
use futures_util::Stream;
use serde::Serialize;

/// An HTTP response.
#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Body,
    pub cookies: Vec<SetCookie>,
    /// Flash messages to carry over to the next request (`redirect_to ..., notice: "..."`).
    pub flash: Vec<(String, String)>,
    /// A redirect that must not leave the site.
    pub(crate) local_redirect: bool,
}

impl Default for Response {
    fn default() -> Self {
        Response::new(200)
    }
}

impl Response {
    pub fn new(status: u16) -> Self {
        Response { status, headers: Vec::new(), body: Body::empty(), cookies: Vec::new(), flash: Vec::new(), local_redirect: false }
    }

    /// `render html:`
    pub fn html(body: impl Into<String>) -> Self {
        Response::new(200).with_content_type("text/html; charset=utf-8").with_body(body.into())
    }

    /// `render plain:`
    pub fn text(body: impl Into<String>) -> Self {
        Response::new(200).with_content_type("text/plain; charset=utf-8").with_body(body.into())
    }

    /// `render json:`
    pub fn json<T: Serialize + ?Sized>(value: &T) -> Self {
        match serde_json::to_vec(value) {
            Ok(body) => Response::new(200).with_content_type("application/json").with_body(body),
            Err(e) => {
                log::error!("could not write JSON: {e}");
                Response::text("Internal Server Error").with_status(500)
            }
        }
    }

    /// Redirect to any URL, also of another site (302 Found). `Context::redirect_to` is the safer
    /// choice when the location has a part that comes from the request.
    pub fn redirect(location: impl AsRef<str>) -> Self {
        Response::new(302).with_header("location", encode(location.as_ref()))
    }

    /// Redirect with `303 See Other` (what Turbo expects after a non-GET form submission).
    pub fn see_other(location: impl AsRef<str>) -> Self {
        Response::redirect(location).with_status(303)
    }

    /// `head :no_content`
    pub fn no_content() -> Self {
        Response::new(204)
    }

    /// `head status`
    pub fn head(status: u16) -> Self {
        Response::new(status)
    }

    pub fn not_found() -> Self {
        Response::text("Not Found").with_status(404)
    }

    /// `send_data` – send raw bytes as a download or inline.
    pub fn send_data(data: impl Into<Body>, content_type: &str, filename: Option<&str>, inline: bool) -> Self {
        let mut response = Response::new(200).with_content_type(content_type).with_body(data);
        if let Some(name) = filename {
            response.set_header("content-disposition", content_disposition(if inline { "inline" } else { "attachment" }, name));
        }
        response
    }

    /// Have the browser save the response as a file with this name, instead of showing it.
    pub fn download_as(self, filename: &str) -> Self {
        self.with_header("content-disposition", content_disposition("attachment", filename))
    }

    /// Send what a stream yields as soon as it does, e.g. a large export.
    ///
    /// ```
    /// use noolara::prelude::*;
    ///
    /// async fn export(_c: Context) -> noolara::Result<Response> {
    ///     let rows = futures_util::stream::iter(1..=1_000_000).map(|n| Ok(format!("{n}\n").into()));
    ///     Ok(Response::stream("text/csv", rows))
    /// }
    /// # use futures_util::StreamExt;
    /// ```
    pub fn stream(content_type: &str, stream: impl Stream<Item = Result<Bytes>> + Send + 'static) -> Self {
        Response::new(200).with_content_type(content_type).with_body(Body::stream(stream))
    }

    pub fn with_status(mut self, status: u16) -> Self {
        self.status = status;
        self
    }

    pub fn with_body(mut self, body: impl Into<Body>) -> Self {
        self.body = body.into();
        self
    }

    pub fn with_content_type(self, ct: &str) -> Self {
        self.with_header("content-type", ct)
    }

    /// Set (replace) a header.
    pub fn with_header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.set_header(name, value);
        self
    }

    pub fn set_header(&mut self, name: &str, value: impl Into<String>) {
        let name = name.to_ascii_lowercase();
        self.headers.retain(|(k, _)| *k != name);
        self.headers.push((name, value.into()));
    }

    /// Append a header without removing existing ones.
    pub fn append_header(&mut self, name: &str, value: impl Into<String>) {
        self.headers.push((name.to_ascii_lowercase(), value.into()));
    }

    /// Say that the response depends on a request header, so that caches keep apart what isn't
    /// the same.
    pub fn add_vary(&mut self, header: &str) {
        let known: Vec<String> = self.header("vary").unwrap_or_default().split(',').map(|v| v.trim().to_string()).collect();
        if known.iter().any(|v| v == "*" || v.eq_ignore_ascii_case(header)) {
            return;
        }
        let headers = known.iter().map(String::as_str).filter(|v| !v.is_empty()).chain([header]).collect::<Vec<_>>().join(", ");
        self.set_header("vary", headers);
    }

    pub fn with_cookie(mut self, cookie: SetCookie) -> Self {
        self.cookies.push(cookie);
        self
    }

    /// Attach a `notice` flash message (shown on the next request).
    pub fn notice(self, message: impl Into<String>) -> Self {
        self.with_flash("notice", message)
    }

    /// Attach an `alert` flash message (shown on the next request).
    pub fn alert(self, message: impl Into<String>) -> Self {
        self.with_flash("alert", message)
    }

    pub fn with_flash(mut self, key: &str, message: impl Into<String>) -> Self {
        self.flash.push((key.to_string(), message.into()));
        self
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().rev().find(|(known, _)| known.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }

    pub fn content_type(&self) -> Option<&str> {
        self.header("content-type")
    }

    pub fn location(&self) -> Option<&str> {
        self.header("location")
    }

    /// The body as text; empty for a stream.
    pub fn body_string(&self) -> String {
        String::from_utf8_lossy(self.body.as_bytes().unwrap_or_default()).into_owned()
    }

    pub fn is_redirect(&self) -> bool {
        (300..400).contains(&self.status) && self.status != 304
    }

    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builders() {
        let r = Response::redirect("/posts").notice("Saved");
        assert_eq!(r.status, 302);
        assert_eq!(r.location(), Some("/posts"));
        assert_eq!(r.flash, vec![("notice".to_string(), "Saved".to_string())]);
        let r = Response::json(&serde_json::json!({"ok": true})).with_status(201);
        assert_eq!(r.body_string(), r#"{"ok":true}"#);
        assert_eq!(r.content_type(), Some("application/json"));
        let r = Response::send_data(b"abc".to_vec(), "text/csv", Some("r.csv"), false);
        assert_eq!(r.header("Content-Disposition"), Some("attachment; filename=\"r.csv\""));
        assert_eq!(Response::redirect("/yazılar?q=a b").location(), Some("/yaz%C4%B1lar?q=a%20b"));
    }

    #[test]
    fn vary() {
        let mut r = Response::new(200);
        r.add_vary("Accept");
        r.add_vary("Origin");
        r.add_vary("accept");
        assert_eq!(r.header("vary"), Some("Accept, Origin"));
    }
}
