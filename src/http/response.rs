//! An owned HTTP response with Rails-like constructors.

use super::cookies::SetCookie;
use serde::Serialize;

/// An HTTP response.
#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub cookies: Vec<SetCookie>,
    /// Flash messages to carry over to the next request (`redirect_to ..., notice: "..."`).
    pub flash: Vec<(String, String)>,
}

impl Default for Response {
    fn default() -> Self {
        Response::new(200)
    }
}

impl Response {
    pub fn new(status: u16) -> Self {
        Response { status, headers: Vec::new(), body: Vec::new(), cookies: Vec::new(), flash: Vec::new() }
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
            Err(e) => Response::text(format!("JSON serialization error: {e}")).with_status(500),
        }
    }

    /// `redirect_to location` (302 Found).
    pub fn redirect(location: impl Into<String>) -> Self {
        Response::new(302).with_header("location", location.into())
    }

    /// Redirect with `303 See Other` (what Turbo expects after a non-GET form submission).
    pub fn see_other(location: impl Into<String>) -> Self {
        Response::new(303).with_header("location", location.into())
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
    pub fn send_data(data: impl Into<Vec<u8>>, content_type: &str, filename: Option<&str>, inline: bool) -> Self {
        let mut r = Response::new(200).with_content_type(content_type).with_body(data.into());
        if let Some(name) = filename {
            let disposition = if inline { "inline" } else { "attachment" };
            let safe = name.replace('"', "");
            r = r.with_header("content-disposition", format!("{disposition}; filename=\"{safe}\""));
        }
        r
    }

    pub fn with_status(mut self, status: u16) -> Self {
        self.status = status;
        self
    }

    pub fn with_body(mut self, body: impl Into<Vec<u8>>) -> Self {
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
        let name = name.to_ascii_lowercase();
        self.headers.iter().rev().find(|(k, _)| *k == name).map(|(_, v)| v.as_str())
    }

    pub fn content_type(&self) -> Option<&str> {
        self.header("content-type")
    }

    pub fn location(&self) -> Option<&str> {
        self.header("location")
    }

    pub fn body_string(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn is_redirect(&self) -> bool {
        (300..400).contains(&self.status)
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
    }
}
