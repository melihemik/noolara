//! Integration testing (`ActionDispatch::IntegrationTest`): drive the full stack
//! in-process with a cookie jar, then assert on the response.
//!
//! ```no_run
//! use noolara::prelude::*;
//! use noolara::testing::TestClient;
//!
//! #[tokio::test]
//! async fn home_page() {
//!     let app = Application::with_config(noolara::config::Config::defaults(noolara::config::Environment::Test))
//!         .routes(|r| { r.root(|_c: Context| async { Ok(Response::html("<h1>Hi</h1>")) }); });
//!     let client = TestClient::build(app).await.unwrap();
//!     client.get("/").await.assert_ok().assert_contains("Hi");
//! }
//! ```

mod cable;

pub use cable::{TestCable, TestSubscription};

use crate::app::{App, Application};
use crate::error::Result;
use crate::http::cookies::{cookie_pair, parse_set_cookie};
use crate::http::{Body, Request, Response, UploadedFile, url};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::collections::BTreeMap;
use std::sync::Mutex;

/// An in-process client with a cookie jar.
pub struct TestClient {
    app: App,
    cookies: Mutex<BTreeMap<String, String>>,
    headers: Mutex<Vec<(String, String)>>,
}

impl TestClient {
    pub fn new(app: App) -> Self {
        TestClient { app, cookies: Mutex::new(BTreeMap::new()), headers: Mutex::new(Vec::new()) }
    }

    /// Build the application and run its migrations (when it has a database).
    pub async fn build(application: Application) -> Result<Self> {
        let app = application.build().await?;
        if app.db().is_some() {
            app.migrate().await?;
        }
        Ok(TestClient::new(app))
    }

    pub fn app(&self) -> &App {
        &self.app
    }

    /// Send this header with every request.
    pub fn default_header(&self, name: &str, value: &str) {
        self.headers.lock().unwrap().push((name.to_ascii_lowercase(), value.to_string()));
    }

    pub fn cookie(&self, name: &str) -> Option<String> {
        self.cookies.lock().unwrap().get(name).cloned()
    }

    pub fn clear_cookies(&self) {
        self.cookies.lock().unwrap().clear();
    }

    /// Add what the client sends with every request.
    fn prepare(&self, mut req: Request) -> Request {
        for (k, v) in self.headers.lock().unwrap().iter() {
            if req.header(k).is_none() {
                req = req.with_header(k, v.clone());
            }
        }
        let jar = self.cookies.lock().unwrap().iter().map(|(k, v)| cookie_pair(k, v)).collect::<Vec<_>>().join("; ");
        if !jar.is_empty() && req.header("cookie").is_none() {
            req = req.with_header("cookie", jar);
        }
        req
    }

    /// Send a request through the whole stack.
    pub async fn request(&self, req: Request) -> TestResponse {
        let req = self.prepare(req);
        let base_url = req.base_url();
        let mut res = self.app.handle(req).await;
        let body = std::mem::take(&mut res.body).into_bytes().await;
        res.body = Body::from(body.unwrap_or_else(|e| panic!("the response broke off: {e}")));
        {
            let mut cookies = self.cookies.lock().unwrap();
            for c in &res.cookies {
                if let Some((name, value, max_age)) = parse_set_cookie(&c.to_header()) {
                    if max_age == Some(0) {
                        cookies.remove(&name);
                    } else {
                        cookies.insert(name, value);
                    }
                }
            }
        }
        TestResponse { base_url, ..TestResponse::from(res) }
    }

    pub async fn get(&self, path: &str) -> TestResponse {
        self.request(Request::new("GET", path)).await
    }

    pub async fn get_json(&self, path: &str) -> TestResponse {
        self.request(Request::new("GET", path).with_header("accept", "application/json")).await
    }

    pub async fn head(&self, path: &str) -> TestResponse {
        self.request(Request::new("HEAD", path)).await
    }

    /// Submit a form (`application/x-www-form-urlencoded`).
    pub async fn form(&self, method: &str, path: &str, fields: &[(&str, &str)]) -> TestResponse {
        let body = form_urlencoded::Serializer::new(String::new()).extend_pairs(fields).finish();
        self.request(Request::new(method, path).with_header("content-type", "application/x-www-form-urlencoded").with_body(body)).await
    }

    pub async fn post_form(&self, path: &str, fields: &[(&str, &str)]) -> TestResponse {
        self.form("POST", path, fields).await
    }

    pub async fn patch_form(&self, path: &str, fields: &[(&str, &str)]) -> TestResponse {
        self.form("PATCH", path, fields).await
    }

    /// Submit a form with files (`multipart/form-data`).
    pub async fn multipart(&self, method: &str, path: &str, fields: &[(&str, &str)], files: &[(&str, UploadedFile)]) -> TestResponse {
        let boundary = crate::support::secure_random_hex(16);
        let escape = |text: &str| text.replace('"', "%22").replace('\r', "%0D").replace('\n', "%0A");
        let mut body = Vec::new();
        for (name, value) in fields {
            let head = format!("--{boundary}\r\ncontent-disposition: form-data; name=\"{}\"\r\n\r\n", escape(name));
            body.extend([head.as_bytes(), value.as_bytes(), b"\r\n"].concat());
        }
        for (name, file) in files {
            let names = format!("name=\"{}\"; filename=\"{}\"", escape(name), escape(&file.filename));
            let head = format!("--{boundary}\r\ncontent-disposition: form-data; {names}\r\ncontent-type: {}\r\n\r\n", file.content_type);
            body.extend([head.as_bytes(), &file.data, b"\r\n"].concat());
        }
        body.extend(format!("--{boundary}--\r\n").into_bytes());
        let content_type = format!("multipart/form-data; boundary={boundary}");
        self.request(Request::new(method, path).with_header("content-type", content_type).with_body(body)).await
    }

    /// The same with `POST`: `client.post_multipart("/users", &[("user[name]", "Ada")],
    /// &[("user[avatar]", UploadedFile::from_path("tests/files/ada.png")?)])`.
    pub async fn post_multipart(&self, path: &str, fields: &[(&str, &str)], files: &[(&str, UploadedFile)]) -> TestResponse {
        self.multipart("POST", path, fields, files).await
    }

    pub async fn json<T: Serialize>(&self, method: &str, path: &str, body: &T) -> TestResponse {
        let body = serde_json::to_vec(body).unwrap_or_default();
        self.request(
            Request::new(method, path)
                .with_header("content-type", "application/json")
                .with_header("accept", "application/json")
                .with_body(body),
        )
        .await
    }

    pub async fn post_json<T: Serialize>(&self, path: &str, body: &T) -> TestResponse {
        self.json("POST", path, body).await
    }

    pub async fn patch_json<T: Serialize>(&self, path: &str, body: &T) -> TestResponse {
        self.json("PATCH", path, body).await
    }

    pub async fn put_json<T: Serialize>(&self, path: &str, body: &T) -> TestResponse {
        self.json("PUT", path, body).await
    }

    pub async fn delete(&self, path: &str) -> TestResponse {
        self.request(Request::new("DELETE", path)).await
    }

    /// `follow_redirect!`
    pub async fn follow_redirect(&self, res: &TestResponse) -> TestResponse {
        let location = res.header("location").unwrap_or("/");
        assert!(url::is_local(location, &Request::new("GET", &res.base_url).host), "the redirect leads to another site: {location}");
        let is_whole = location.contains("://");
        self.get(&if is_whole { location.to_string() } else { format!("{}{location}", res.base_url) }).await
    }

    /// Connect to the [cable](crate::cable), as a page of this client does.
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # use noolara::testing::TestClient;
    /// # use serde_json::json;
    /// # async fn f(client: TestClient) {
    /// let chat = client.cable().await.subscribe("ChatChannel", json!({ "id": 7 })).await;
    /// chat.perform("speak", json!({ "text": "Hi" })).await;
    /// assert_eq!(chat.receive().await, json!({ "text": "Hi" }));
    /// # }
    /// ```
    pub async fn cable(&self) -> TestCable {
        self.try_cable().await.unwrap_or_else(|reason| panic!("the connection was refused: {reason}"))
    }

    /// The same, or why the connection was refused: `"unauthorized"`.
    pub async fn try_cable(&self) -> std::result::Result<TestCable, String> {
        let request = Request::new("GET", &self.app.config().cable.path);
        TestCable::open(self.app.context_for_cable(self.prepare(request))).await
    }

    /// GET a page and return the CSRF token from its form or `csrf_meta_tags`.
    pub async fn csrf_token(&self, path: &str) -> Option<String> {
        self.get(path).await.csrf_token()
    }
}

/// A response with assertion helpers.
#[derive(Debug, Clone)]
pub struct TestResponse {
    pub status: u16,
    pub body: String,
    pub response: Response,
    /// The site that answered.
    base_url: String,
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
