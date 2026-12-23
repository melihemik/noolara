//! What a test can ask of a response.

use crate::http::Response;
use serde::de::DeserializeOwned;

/// A response with assertion helpers.
#[derive(Debug, Clone)]
pub struct TestResponse {
    pub status: u16,
    pub body: String,
    pub response: Response,
    /// The site that answered.
    pub(super) base_url: String,
}

impl From<Response> for TestResponse {
    fn from(response: Response) -> Self {
        TestResponse { status: response.status, body: response.body_string(), response, base_url: "http://localhost".into() }
    }
}

impl TestResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.response.header(name)
    }

    pub fn json<T: DeserializeOwned>(&self) -> T {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("response is not valid JSON ({e}):\n{}", self.body))
    }

    /// The authenticity token in the page, if any.
    pub fn csrf_token(&self) -> Option<String> {
        for marker in ["name=\"authenticity_token\" value=\"", "name=\"csrf-token\" content=\""] {
            if let Some(i) = self.body.find(marker) {
                let rest = &self.body[i + marker.len()..];
                return rest.split('"').next().map(|s| s.replace("&#x2F;", "/").replace("&#43;", "+").replace("&amp;", "&"));
            }
        }
        None
    }

    #[track_caller]
    pub fn assert_status(self, status: u16) -> Self {
        assert_eq!(self.status, status, "expected status {status}, got {}\n{}", self.status, self.body);
        self
    }

    #[track_caller]
    pub fn assert_ok(self) -> Self {
        self.assert_status(200)
    }

    #[track_caller]
    pub fn assert_redirect(self) -> Self {
        assert!(self.response.is_redirect(), "expected a redirect, got {}\n{}", self.status, self.body);
        self
    }

    /// `assert_redirected_to "/posts/1"`.
    #[track_caller]
    pub fn assert_redirected_to(self, path: &str) -> Self {
        let location = self.header("location").unwrap_or("").to_string();
        assert!(self.response.is_redirect(), "expected a redirect to {path}, got {}\n{}", self.status, self.body);
        assert!(location == path || location.ends_with(path), "expected redirect to {path}, got {location}");
        self
    }

    #[track_caller]
    pub fn assert_contains(self, text: &str) -> Self {
        assert!(self.body.contains(text), "expected response body to contain {text:?}\n{}", self.body);
        self
    }

    #[track_caller]
    pub fn assert_not_contains(self, text: &str) -> Self {
        assert!(!self.body.contains(text), "expected response body not to contain {text:?}\n{}", self.body);
        self
    }

    #[track_caller]
    pub fn assert_header(self, name: &str, value: &str) -> Self {
        assert_eq!(self.header(name), Some(value), "header {name}");
        self
    }
}
