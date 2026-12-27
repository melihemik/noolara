//! What a test can ask of a response.

use super::html::{Expected, HtmlPart};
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

    /// The HTML of the response, whose parts can be found with CSS selectors.
    pub fn page(&self) -> HtmlPart {
        HtmlPart::new(&self.body)
    }

    /// The elements that match a CSS selector (`css_select`).
    #[track_caller]
    pub fn select(&self, css: &str) -> Vec<HtmlPart> {
        self.page().select(css)
    }

    /// Fail unless the elements for a CSS selector are as [expected](Expected) (`assert_select`).
    ///
    /// ```no_run
    /// # async fn example(client: &noolara::testing::TestClient) {
    /// let page = client.get("/posts").await.assert_ok();
    /// page.assert_select("title", "Posts")
    ///     .assert_select("#posts li", 3)
    ///     .assert_select("#posts h2", ["The newest one", "Another one", "The first one"])
    ///     .assert_select("form[action='/posts'] input[name='post[title]'][required]", true);
    /// // What Turbo gets is HTML, too.
    /// client.default_header("accept", "text/vnd.turbo-stream.html");
    /// let answer = client.post_form("/posts", &[("post[title]", "Hi")]).await;
    /// answer.assert_select("turbo-stream[action=prepend][target=posts] h2", "Hi");
    /// # }
    /// ```
    #[track_caller]
    pub fn assert_select(self, css: &str, expected: impl Into<Expected>) -> Self {
        self.page().assert_select(css, expected);
        self
    }

    /// The authenticity token in the page, if any.
    pub fn csrf_token(&self) -> Option<String> {
        let page = self.page();
        let value = |css: &str, attribute: &str| page.select(css).first()?.attribute(attribute);
        value("input[name=authenticity_token]", "value").or_else(|| value("meta[name=csrf-token]", "content"))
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
