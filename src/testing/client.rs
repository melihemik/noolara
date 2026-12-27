//! A browser for tests.

use super::browser::Site;
use super::database::{self, Place};
use super::{Fixtures, TestCable, TestResponse};
use crate::app::{App, Application};
use crate::error::Result;
use crate::http::cookies::cookie_pair;
use crate::http::{Body, Request, UploadedFile, url};
use crate::mailbox::{InboundEmail, IntoSource};
use crate::record::{Db, Model};
use crate::support::{current, lock};
use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

struct Cookie {
    value: String,
    expires_at: Option<DateTime<Utc>>,
}

/// What all browsers of a test have in common. It ends with the last of them.
#[derive(Default)]
pub(super) struct Grounds {
    /// Where the [real ones](super::browser) go.
    site: Mutex<Option<Arc<Site>>>,
    fixtures: Fixtures,
    /// Other tests get the databases when nobody is there to use them any more.
    _places: Vec<Place>,
}

impl Grounds {
    pub fn site(&self, app: &App) -> Result<Arc<Site>> {
        let mut site = lock(&self.site);
        if let Some(site) = &*site {
            return Ok(site.clone());
        }
        Ok(site.insert(Site::start(app)?.into()).clone())
    }
}

/// A browser for tests: it sends requests to an app in the same process, and keeps the cookies. It
/// doesn't run any scripts. For that there is a [real one](Self::browser).
pub struct TestClient {
    app: App,
    cookies: Mutex<BTreeMap<String, Cookie>>,
    headers: Mutex<Vec<(String, String)>>,
    pub(super) grounds: Arc<Grounds>,
}

impl TestClient {
    /// A browser for this app, which is the [current one](App::current) for the test from now on.
    pub fn new(app: App) -> Self {
        current::set_app_of_test(&app);
        TestClient { app, cookies: Mutex::default(), headers: Mutex::default(), grounds: Arc::default() }
    }

    /// Build the application, run its migrations, and load the [`Fixtures`] in `tests/fixtures`.
    ///
    /// Each test has the [database for itself](super#the-database).
    pub async fn build(application: Application) -> Result<Self> {
        let (app, fixtures, places) = Box::pin(database::prepare(application)).await?;
        let grounds = Grounds { fixtures, _places: places, ..Grounds::default() };
        Ok(TestClient { grounds: grounds.into(), ..TestClient::new(app) })
    }

    /// Another browser on the same app, without the cookies of this one (`open_session`).
    pub fn new_session(&self) -> Self {
        TestClient { grounds: self.grounds.clone(), ..TestClient::new(self.app.clone()) }
    }

    pub fn app(&self) -> &App {
        &self.app
    }

    /// The database of the app.
    #[track_caller]
    pub fn db(&self) -> &Db {
        self.app.db().expect("the app has a database")
    }

    pub fn fixtures(&self) -> &Fixtures {
        &self.grounds.fixtures
    }

    /// A record from the [`Fixtures`], as it's in the database now:
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # use noolara::testing::TestClient;
    /// # #[derive(Model, Clone, Default)] struct Post { id: Id }
    /// # impl Model for Post {}
    /// # async fn f(client: TestClient) {
    /// let post: Post = client.fixture("first").await;
    /// client.delete(&format!("/posts/{}", post.id)).await.assert_redirected_to("/posts");
    /// # }
    /// ```
    pub async fn fixture<M: Model>(&self, label: &str) -> M {
        let find = async || self.fixtures().find(self.app.db_of(self.fixtures().database_of::<M>()?)?, label).await;
        find().await.unwrap_or_else(|e| panic!("{e}"))
    }

    /// Let the app get a mail, and wait until its [mailbox](crate::mailbox) has processed it. The
    /// mail may also be the source of one, such as an `.eml` file:
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # use noolara::testing::TestClient;
    /// # async fn f(client: TestClient) -> Result<()> {
    /// let mail = Mail::new().from("ada@example.com").to("support@example.com").subject("Help!");
    /// assert!(client.receive_mail(mail).await?.is_delivered());
    /// assert!(client.receive_mail("To: nobody@example.com\n\nHello?").await?.is_bounced());
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// If the mailbox fails, that's the error.
    pub async fn receive_mail(&self, mail: impl IntoSource) -> Result<InboundEmail> {
        self.app.mailboxes().receive_now(mail).await
    }

    /// Send this header with every request.
    pub fn default_header(&self, name: &str, value: &str) {
        lock(&self.headers).push((name.to_ascii_lowercase(), value.to_string()));
    }

    pub(super) fn default_headers(&self) -> Vec<(String, String)> {
        lock(&self.headers).clone()
    }

    /// Name and value of each, as they are sent.
    pub(super) fn cookies(&self) -> Vec<String> {
        self.valid_cookies().iter().map(|(name, cookie)| cookie_pair(name, &cookie.value)).collect()
    }

    pub fn cookie(&self, name: &str) -> Option<String> {
        self.valid_cookies().get(name).map(|cookie| cookie.value.clone())
    }

    /// Give the browser a cookie that a script would set. Encrypted and signed ones need the app.
    pub fn set_cookie(&self, name: &str, value: &str) {
        lock(&self.cookies).insert(name.into(), Cookie { value: value.into(), expires_at: None });
    }

    pub fn clear_cookies(&self) {
        lock(&self.cookies).clear();
    }

    /// Browsers forget cookies when their time has come.
    fn valid_cookies(&self) -> MutexGuard<'_, BTreeMap<String, Cookie>> {
        let now = self.app.clock().now();
        let mut cookies = lock(&self.cookies);
        cookies.retain(|_, cookie| cookie.expires_at.is_none_or(|time| time > now));
        cookies
    }

    /// Let time pass without waiting for it:
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # use noolara::testing::TestClient;
    /// # #[derive(Model, Clone, Default)] struct Post { id: Id, publish_at: DateTime<Utc> }
    /// # impl Model for Post {}
    /// # async fn f(client: TestClient) -> Result<()> {
    /// let post = Post::create(client.db(), Post { publish_at: 3.days().from_now(), ..Post::default() }).await?;
    /// client.get(&format!("/posts/{}", post.id)).await.assert_status(404);
    /// client.travel(3.days());
    /// client.get(&format!("/posts/{}", post.id)).await.assert_ok();
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// The clock of the app then stands still, until it's set again. It's the one of [`now`],
    /// [`today`] and `3.days().ago()`, and what timestamps, jobs, sessions, tokens, rate limits
    /// and the cache go by. `Utc::now()` knows nothing of it.
    ///
    /// [`now`]: crate::support::time::now
    /// [`today`]: crate::support::time::today
    pub fn travel(&self, time: Duration) {
        self.app.clock().advance(time);
    }

    /// Go to a time, also one in the past.
    pub fn travel_to(&self, time: DateTime<Utc>) {
        self.app.clock().set(time);
    }

    /// Stop the clock, for times that have to be the same.
    pub fn freeze_time(&self) {
        self.travel(Duration::zero());
    }

    /// Return to the present, where time passes.
    pub fn travel_back(&self) {
        self.app.clock().reset();
    }

    /// Add what the client sends with every request.
    fn prepare(&self, mut req: Request) -> Request {
        for (k, v) in lock(&self.headers).iter() {
            if req.header(k).is_none() {
                req = req.with_header(k, v.clone());
            }
        }
        let jar = self.cookies().join("; ");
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
        let now = self.app.clock().now();
        let new = res.cookies.iter().map(|cookie| {
            let expires_at = cookie.options.max_age.map(|age| now + Duration::seconds(age));
            (cookie.name.clone(), Cookie { value: cookie.value.clone(), expires_at })
        });
        lock(&self.cookies).extend(new);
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
        let c = self.app.context_for_cable(self.prepare(request)).await.map_err(|error| error.to_string())?;
        TestCable::open(c).await
    }

    /// GET a page and return the CSRF token from its form or `csrf_meta_tags`.
    pub async fn csrf_token(&self, path: &str) -> Option<String> {
        self.get(path).await.csrf_token()
    }
}
