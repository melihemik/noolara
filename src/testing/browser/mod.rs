//! System tests: people who use the app in a real browser, with its scripts and styles
//! (`ActionDispatch::SystemTestCase`).
//!
//! ```no_run
//! # use noolara::testing::TestClient;
//! # async fn f(client: TestClient) {
//! let page = client.browser().await;
//! page.visit("/posts").await;
//! page.click_on("New post").await;
//! page.fill_in("Title", "Hello").await;
//! page.select("Category", "Rust").await;
//! page.check("Published").await;
//! page.click_on("Create Post").await;
//! page.assert_text("Post was successfully created.").await;
//! # }
//! ```
//!
//! They need Chrome, or a browser that is made of the same parts: Chromium, Edge or Brave. It's found
//! where it is usually installed, or with the environment variable `CHROME_PATH`. With
//! `SHOW_BROWSER=1` one can watch it.
//!
//! # What is meant
//!
//! Links, buttons and fields are called what people call them: by the text on them, their label,
//! placeholder or `alt`, or by their `id` or `name`. A part of it is enough, unless it stands for
//! several. Then [`within`](PagePart::within) says where to look:
//!
//! ```no_run
//! # use noolara::testing::TestClient;
//! # async fn f(client: TestClient) {
//! # let page = client.browser().await;
//! let comment = page.within("#comment_5");
//! comment.assert_text("Nice!").await;
//! page.accept_confirm(comment.click_on("Delete")).await;
//! page.assert_no_selector("#comment_5").await;
//! # }
//! ```
//!
//! # Waiting
//!
//! There is no need to wait for anything. After each action the browser gets the time to load the
//! next page, or to ask the server for something. What isn't there yet, or is hidden, disabled or
//! covered by something else, is looked for again until it's as expected, for
//! [up to 5 seconds](TestBrowser::set_patience).
//!
//! # What goes wrong
//!
//! A test that fails tells what there is instead, and leaves a picture of the page in
//! `tmp/screenshots`. It also fails if the app answers with an error of its own, unless that's what it
//! [is about](TestBrowser::expect_errors).
//!
//! # Without a form
//!
//! A new browser has the cookies and default headers of the client. So a visitor who has to be signed
//! in, but not to test that, can do it with a request:
//!
//! ```no_run
//! # use noolara::testing::TestClient;
//! # async fn f(client: TestClient) {
//! client.post_form("/session", &[("email_address", "ada@example.com"), ("password", "secret")]).await;
//! let ada = client.browser().await;
//! let visitor = client.new_session().browser().await;
//! # }
//! ```
//!
//! The browser sees what the test has written to the database, although it's never committed.

mod chrome;
mod keys;
mod part;
mod site;
mod socket;
mod tab;

pub use part::PagePart;
pub(super) use site::Site;

use super::TestClient;
use super::client::Grounds;
use crate::app::App;
use crate::http::cookies::decoded;
use crate::support::lock;
use crate::support::time::{Tz, find_zone};
use chrome::Chrome;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::fmt::Write;
use std::future::Future;
use std::iter;
use std::ops::Deref;
use std::panic::Location;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use tab::{Reply, Tab};
use tokio::task::spawn_blocking;

const PATIENCE: Duration = Duration::from_secs(5);
/// Large enough for most things to be seen without scrolling.
const SIZE: (u32, u32) = (1400, 1400);

type At = &'static Location<'static>;
/// What was asked for, or why it isn't there.
type Outcome<T> = std::result::Result<T, String>;

impl TestClient {
    /// Open a [real browser](crate::testing::browser) for a visitor who has the cookies and default
    /// headers that this client has now.
    ///
    /// From then on it has its own, so that several visitors can be there at the same time.
    pub async fn browser(&self) -> TestBrowser {
        self.try_browser().await.unwrap_or_else(|problem| panic!("{problem}"))
    }

    async fn try_browser(&self) -> Outcome<TestBrowser> {
        let site = self.grounds.site(self.app()).map_err(|e| e.to_string())?;
        let chrome = spawn_blocking(Chrome::shared).await.map_err(|e| e.to_string())??;
        let tab = Tab::open(chrome, SIZE).await?;
        let cookies = self.cookies();
        let cookies = cookies.iter().filter_map(|cookie| cookie.split_once('='));
        tab.set_cookies(cookies.map(|(name, value)| json!({ "url": site.origin, "name": name, "value": value })).collect()).await?;
        let test = Test {
            site,
            headers: self.default_headers().into_iter().map(|(name, value)| (name, value.into())).collect(),
            time_zone: Mutex::new(self.app().config().time_zone),
            pictures: Pictures::of_test(self.app()),
            _grounds: self.grounds.clone(),
        };
        TestBrowser::new(tab, test.into(), PATIENCE).await
    }
}

/// What all tabs of a browser have in common.
struct Test {
    site: Arc<Site>,
    headers: Map<String, Value>,
    time_zone: Mutex<Tz>,
    pictures: Pictures,
    _grounds: Arc<Grounds>,
}

/// A tab, and what is known about its test.
struct Window {
    tab: Tab,
    patience: Mutex<Duration>,
    /// Whether everybody knows by now.
    has_failed: AtomicBool,
    test: Arc<Test>,
}

impl Window {
    fn patience(&self) -> Duration {
        *lock(&self.patience)
    }

    /// End the test unless this has worked, and nothing else has gone wrong.
    async fn expect<T>(&self, at: At, work: impl Future<Output = Outcome<T>>) -> T {
        let outcome = match self.tab.show().await {
            Ok(()) => work.await,
            Err(problem) => Err(problem),
        };
        // These are often the reason for the others.
        let surprise = self.test.site.take_failures().or_else(|| self.tab.take_surprise());
        match (outcome, surprise) {
            (Ok(value), None) => value,
            (_, Some(problem)) | (Err(problem), None) => self.fail(at, problem).await,
        }
    }

    async fn fail(&self, at: At, mut problem: String) -> ! {
        self.has_failed.store(true, Ordering::Relaxed);
        for error in self.tab.script_errors() {
            let _ = write!(problem, "\na script has failed: {error}");
        }
        let ask = async |question: &str| match self.tab.ask(question, &[], json!([]), Duration::ZERO).await {
            Ok(Value::String(answer)) => Some(answer),
            _ => None,
        };
        if let Some(objection) = ask("objection").await {
            let _ = write!(problem, "\n{objection}");
        }
        let _ = write!(problem, "\n  at {at}");
        if let Some(path) = ask("path").await {
            let _ = write!(problem, "\n  on the page {path}");
        }
        if let Ok(picture) = self.tab.picture().await.and_then(|picture| self.test.pictures.save_failure(&picture)) {
            let _ = write!(problem, "\n  which looks like {}", picture.display());
        }
        panic!("{problem}")
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // The test may have failed because of something else, but it's about this page.
        if thread::panicking()
            && !self.has_failed.load(Ordering::Relaxed)
            && let Ok(picture) = self.tab.picture_now(PATIENCE)
            && let Ok(picture) = self.test.pictures.save_failure(&picture)
        {
            eprintln!("The page looks like {}", picture.display());
        }
    }
}

/// Where pictures of a test go.
struct Pictures {
    directory: PathBuf,
    test: String,
}

impl Pictures {
    fn of_test(app: &App) -> Pictures {
        let test = thread::current().name().unwrap_or("test").replace("::", "_").replace(|c: char| !c.is_alphanumeric() && c != '_', "-");
        Pictures { directory: app.config().path("tmp/screenshots"), test }
    }

    /// Several browsers of a test may have something to show.
    fn save_failure(&self, picture: &[u8]) -> Outcome<PathBuf> {
        static TAKEN: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
        let first = format!("failure_{}", self.test);
        let others = (2..).map(|number| format!("{first}_{number}"));
        let name = iter::once(first.clone()).chain(others).find(|name| lock(&TAKEN).insert(name.clone()));
        self.save(&name.unwrap_or(first), picture)
    }

    fn save(&self, name: &str, picture: &[u8]) -> Outcome<PathBuf> {
        let path = self.directory.join(format!("{name}.png"));
        let save = || std::fs::create_dir_all(&self.directory).and_then(|()| std::fs::write(&path, picture));
        save().map_err(|e| format!("{} can't be written: {e}", path.display()))?;
        Ok(path)
    }
}

/// A real browser for one visitor, see [the guide](self). What is on the page is found as in any other
/// [part](PagePart) of it.
#[derive(Clone)]
pub struct TestBrowser(PagePart);

impl Deref for TestBrowser {
    type Target = PagePart;

    fn deref(&self) -> &PagePart {
        &self.0
    }
}

impl TestBrowser {
    async fn new(tab: Tab, test: Arc<Test>, patience: Duration) -> Outcome<TestBrowser> {
        tab.set_headers(&test.headers).await?;
        let time_zone = *lock(&test.time_zone);
        tab.set_time_zone(time_zone).await?;
        let window = Window { tab, patience: patience.into(), has_failed: AtomicBool::new(false), test };
        Ok(TestBrowser(PagePart::whole(window)))
    }

    /// Go to a page of the app: `/posts`. A whole address may lead to other sites.
    #[track_caller]
    pub fn visit(&self, path: &str) -> impl Future<Output = ()> {
        let at = Location::caller();
        let window = self.window();
        let url =
            if path.contains("://") { path.to_string() } else { format!("{}/{}", window.test.site.origin, path.trim_start_matches('/')) };
        window.expect(at, async move { window.tab.visit(&url).await })
    }

    #[track_caller]
    pub fn reload(&self) -> impl Future<Output = ()> {
        let (at, window) = (Location::caller(), self.window());
        window.expect(at, window.tab.reload())
    }

    /// Go to the page before this one.
    #[track_caller]
    pub fn go_back(&self) -> impl Future<Output = ()> {
        let (at, window) = (Location::caller(), self.window());
        window.expect(at, window.tab.go(-1))
    }

    #[track_caller]
    pub fn go_forward(&self) -> impl Future<Output = ()> {
        let (at, window) = (Location::caller(), self.window());
        window.expect(at, window.tab.go(1))
    }

    /// Where the browser is: `/posts?page=2`.
    #[track_caller]
    pub fn path(&self) -> impl Future<Output = String> {
        self.read(Location::caller(), "path", json!([]))
    }

    /// Compare the path with this one, and what follows after `?` if it's there.
    #[track_caller]
    pub fn assert_path(&self, path: &str) -> impl Future<Output = ()> {
        self.insist(Location::caller(), "has_path", json!([path]))
    }

    #[track_caller]
    pub fn title(&self) -> impl Future<Output = String> {
        self.read(Location::caller(), "title", json!([]))
    }

    #[track_caller]
    pub fn assert_title(&self, title: &str) -> impl Future<Output = ()> {
        self.insist(Location::caller(), "has_title", json!([title]))
    }

    /// Press a key, maybe while others are held down: `Enter`, `Escape`, `Control+a`. It's for the
    /// field that has the focus.
    #[track_caller]
    pub fn press(&self, keys: &str) -> impl Future<Output = ()> {
        let (at, window) = (Location::caller(), self.window());
        window.expect(at, async move {
            window.tab.press(keys::shortcut(keys)?).await?;
            window.tab.settle().await;
            Ok(())
        })
    }

    /// Do something that makes the page ask for a confirmation, and agree. This is what it has asked:
    ///
    /// ```no_run
    /// # use noolara::testing::TestClient;
    /// # async fn f(client: TestClient) {
    /// # let page = client.browser().await;
    /// let question = page.accept_confirm(page.click_on("Delete")).await;
    /// assert_eq!(question, "Are you sure?");
    /// # }
    /// ```
    #[track_caller]
    pub fn accept_confirm<T>(&self, action: impl Future<Output = T>) -> impl Future<Output = String> {
        self.answer(Location::caller(), Reply::Accept(None), action)
    }

    /// The same, but say no.
    #[track_caller]
    pub fn dismiss_confirm<T>(&self, action: impl Future<Output = T>) -> impl Future<Output = String> {
        self.answer(Location::caller(), Reply::Dismiss, action)
    }

    /// Do something that makes the page show a message, and close it. This is what it has said.
    #[track_caller]
    pub fn accept_alert<T>(&self, action: impl Future<Output = T>) -> impl Future<Output = String> {
        self.answer(Location::caller(), Reply::Accept(None), action)
    }

    /// Do something that makes the page ask for a text, and give it this one. This is what it has
    /// asked.
    #[track_caller]
    pub fn accept_prompt<T>(&self, answer: &str, action: impl Future<Output = T>) -> impl Future<Output = String> {
        self.answer(Location::caller(), Reply::Accept(Some(answer.to_string())), action)
    }

    #[track_caller]
    pub fn dismiss_prompt<T>(&self, action: impl Future<Output = T>) -> impl Future<Output = String> {
        self.answer(Location::caller(), Reply::Dismiss, action)
    }

    async fn answer<T>(&self, at: At, reply: Reply, action: impl Future<Output = T>) -> String {
        let window = self.window();
        window.tab.expect_dialog(reply);
        action.await;
        let question = window.tab.question(window.patience()).await;
        window.tab.settle().await;
        window.expect(at, async { question.ok_or_else(|| "the page hasn't asked anything".to_string()) }).await
    }

    /// Do something that opens another tab, and go on there (`window_opened_by`):
    ///
    /// ```no_run
    /// # use noolara::testing::TestClient;
    /// # async fn f(client: TestClient) {
    /// # let page = client.browser().await;
    /// let invoice = page.opened_by(page.click_on("Print")).await;
    /// invoice.assert_text("Invoice").await;
    /// # }
    /// ```
    ///
    /// The tab is closed when nobody needs it any more.
    #[track_caller]
    pub fn opened_by<T>(&self, action: impl Future<Output = T>) -> impl Future<Output = TestBrowser> {
        let (at, window) = (Location::caller(), self.window());
        window.expect(at, async move {
            let known = window.tab.opened().await?;
            action.await;
            let tab = window.tab.go_to_new(&known, SIZE, window.patience()).await?;
            TestBrowser::new(tab, window.test.clone(), window.patience()).await
        })
    }

    /// The value of a cookie of this browser. Those that are encrypted or signed are only good for the
    /// app.
    #[track_caller]
    pub fn cookie(&self, name: &str) -> impl Future<Output = Option<String>> {
        let (at, window) = (Location::caller(), self.window());
        window.expect(at, async move { Ok(window.tab.cookie(name).await?.map(|value| decoded(&value))) })
    }

    /// Run a script in the page. If it ends with a promise, wait for it.
    #[track_caller]
    pub fn execute(&self, script: &str) -> impl Future<Output = ()> {
        let (at, window) = (Location::caller(), self.window());
        window.expect(at, async move {
            window.tab.execute(script).await?;
            window.tab.settle().await;
            Ok(())
        })
    }

    /// The value of an expression of JavaScript, or of the promise that it is:
    ///
    /// ```no_run
    /// # use noolara::testing::TestClient;
    /// # async fn f(client: TestClient) {
    /// # let page = client.browser().await;
    /// let language: String = page.evaluate("document.documentElement.lang").await;
    /// # }
    /// ```
    #[track_caller]
    pub fn evaluate<T: DeserializeOwned>(&self, expression: &str) -> impl Future<Output = T> {
        let (at, window) = (Location::caller(), self.window());
        window.expect(at, async move {
            let value = window.tab.evaluate(expression).await?.unwrap_or_default();
            serde_json::from_value(value).map_err(|e| format!("{expression:?} has another value: {e}"))
        })
    }

    /// Make the page as large as on another device: `resize(390, 844)`.
    #[track_caller]
    pub fn resize(&self, width: u32, height: u32) -> impl Future<Output = ()> {
        let (at, window) = (Location::caller(), self.window());
        window.expect(at, window.tab.resize(width, height))
    }

    /// Let the clocks of the browser show the time in this zone: `America/New_York`. At first it's the
    /// zone of the [settings](crate::config::Config::time_zone).
    #[track_caller]
    pub fn set_time_zone(&self, zone: &str) -> impl Future<Output = ()> {
        let (at, window) = (Location::caller(), self.window());
        window.expect(at, async move {
            let zone = find_zone(zone).map_err(|e| e.to_string())?;
            *lock(&window.test.time_zone) = zone;
            window.tab.set_time_zone(zone).await
        })
    }

    /// Save a picture of the page as `tmp/screenshots/NAME.png` (`take_screenshot`).
    #[track_caller]
    pub fn save_screenshot(&self, name: &str) -> impl Future<Output = PathBuf> {
        let (at, window) = (Location::caller(), self.window());
        window.expect(at, async move { window.test.pictures.save(name, &window.tab.picture().await?) })
    }

    /// How long to look for something that isn't there: 5 seconds, unless this says something else.
    pub fn set_patience(&self, patience: Duration) {
        *lock(&self.window().patience) = patience;
    }

    /// What scripts have failed with so far. That alone isn't a reason for the test to fail:
    ///
    /// ```no_run
    /// # use noolara::testing::TestClient;
    /// # async fn f(client: TestClient) {
    /// # let page = client.browser().await;
    /// page.visit("/editor").await;
    /// assert_eq!(page.script_errors(), [""; 0]);
    /// # }
    /// ```
    pub fn script_errors(&self) -> Vec<String> {
        self.window().tab.script_errors()
    }

    /// Let the test go on when the app has failed, to look at what visitors get to see then. This is
    /// for all browsers of the test.
    pub fn expect_errors(&self) {
        self.window().test.site.expect_failures();
    }
}
