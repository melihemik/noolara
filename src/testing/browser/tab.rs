//! A tab of the browser: what happens in it, and how to ask its page something.

use super::chrome::{Answer, Chrome};
use crate::support::lock;
use crate::support::time::Tz;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::{Instant, sleep, timeout, timeout_at};

/// Finds elements, and looks what is wrong with them.
const PAGE: &str = include_str!("page.js");

/// How long to wait before asking again.
const PAUSE: Duration = Duration::from_millis(20);
const PATIENCE_FOR_PAGES: Duration = Duration::from_secs(30);
/// Not everything ends that a page begins.
const PATIENCE_FOR_ACTIONS: Duration = Duration::from_secs(3);

/// These only end when the page has gone away.
const GONE: [&str; 5] = [
    "navigated or closed",
    "Execution context was destroyed",
    "Cannot find context",
    "Cannot find default execution context",
    "Promise was collected",
];

/// How to get from one part of the page to another that is in it.
#[derive(Clone, Serialize)]
pub(super) struct Step {
    pub css: String,
    /// What can be read there.
    pub text: Option<String>,
}

/// Cookies and all that, which other profiles don't have. It's gone with its last tab.
struct Profile {
    chrome: Arc<Chrome>,
    id: String,
    /// The one of its tabs that covers the others.
    shown: Mutex<String>,
}

impl Drop for Profile {
    fn drop(&mut self) {
        self.chrome.send("", "Target.disposeBrowserContext", json!({ "browserContextId": self.id }), None);
    }
}

pub(super) struct Tab {
    chrome: Arc<Chrome>,
    profile: Arc<Profile>,
    id: String,
    /// For the messages of this tab.
    session: String,
    state: Arc<watch::Sender<State>>,
}

/// What has happened in the tab until now.
#[derive(Default)]
struct State {
    frame: String,
    is_loading: bool,
    /// How many pages there were until now, no matter whether they were loaded or made by scripts.
    pages: usize,
    /// The requests of the page that aren't answered yet.
    requests: HashSet<String>,
    dialog: Option<Dialog>,
    /// How to answer the next dialog.
    reply: Option<Reply>,
    /// What the answered dialogs have said.
    asked: Vec<String>,
    /// Whether it has opened another tab, which covers it.
    is_covered: bool,
    /// What nobody has expected to happen.
    surprise: Option<String>,
    script_errors: Vec<String>,
    /// Whether the page has asked for something, or is another one, since somebody has looked.
    has_changed: bool,
    /// How much is going on there that never seems to end.
    unrest: u64,
}

struct Dialog {
    kind: String,
    message: String,
}

#[derive(Debug, Clone)]
pub(super) enum Reply {
    Accept(Option<String>),
    Dismiss,
}

impl State {
    fn note(&mut self, method: &str, params: &Value) {
        let text = |name: &str| text(params, name);
        match method {
            "Page.frameStartedLoading" if text("frameId") == self.frame => self.is_loading = true,
            "Page.frameStoppedLoading" if text("frameId") == self.frame => self.is_loading = false,
            "Page.frameNavigated" if params["frame"]["id"] == *self.frame => {
                self.has_changed = true;
                self.pages += 1;
                // Nobody waits for the requests of the page before.
                self.requests.clear();
            }
            "Page.navigatedWithinDocument" if text("frameId") == self.frame => {
                self.has_changed = true;
                self.pages += 1;
            }
            // Pictures may come later, and some connections are there to stay.
            "Network.requestWillBeSent" if matches!(params["type"].as_str(), Some("Fetch" | "XHR" | "Script" | "Stylesheet")) => {
                self.has_changed = true;
                self.requests.insert(text("requestId"));
            }
            "Network.loadingFinished" | "Network.loadingFailed" => {
                self.requests.remove(&text("requestId"));
            }
            "Page.javascriptDialogOpening" => self.dialog = Some(Dialog { kind: text("type"), message: text("message") }),
            "Page.javascriptDialogClosed" => self.dialog = None,
            "Page.windowOpen" => self.is_covered = true,
            "Runtime.exceptionThrown" => self.script_errors.push(exception(&params["exceptionDetails"])),
            "Inspector.targetCrashed" => self.surprise = Some("the page has crashed".into()),
            _ => {}
        }
    }

    fn is_quiet(&self) -> bool {
        !self.is_loading && self.requests.is_empty()
    }

    fn is_at_rest(&mut self, unrest: u64) -> bool {
        self.unrest = self.unrest.min(unrest);
        self.is_quiet() && !self.has_changed && unrest == self.unrest
    }
}

/// The first lines of what a script has failed with.
fn exception(details: &Value) -> String {
    let description = details["exception"]["description"].as_str().or_else(|| details["exception"]["value"].as_str());
    let text = description.or_else(|| details["text"].as_str()).unwrap_or_default();
    text.lines().take(4).collect::<Vec<_>>().join("\n")
}

impl Tab {
    /// Open one in a profile of its own.
    pub async fn open(chrome: Arc<Chrome>, size: (u32, u32)) -> Result<Tab, String> {
        let id = text(&chrome.call("", "Target.createBrowserContext", json!({ "disposeOnDetach": true })).await?, "browserContextId");
        let target = json!({ "url": "about:blank", "browserContextId": id, "width": size.0, "height": size.1 });
        let profile = Arc::new(Profile { chrome: chrome.clone(), id, shown: Mutex::default() });
        let id = text(&chrome.call("", "Target.createTarget", target).await?, "targetId");
        Tab::with(chrome, profile, id, size).await
    }

    async fn with(chrome: Arc<Chrome>, profile: Arc<Profile>, id: String, (width, height): (u32, u32)) -> Result<Tab, String> {
        let session = chrome.call("", "Target.attachToTarget", json!({ "targetId": id, "flatten": true })).await?;
        let state = Arc::new(watch::Sender::new(State::default()));
        let tab = Tab { chrome, profile, id, session: text(&session, "sessionId"), state };
        let frames = tab.call("Page.getFrameTree", json!({})).await?;
        let frame = frames["frameTree"]["frame"]["id"].as_str().unwrap_or_default().to_string();
        tab.update(|state| state.frame = frame);
        let state = tab.state.clone();
        tab.chrome.listen(&tab.session, move |method, params| state.send_modify(|state| state.note(method, params)));
        for domain in ["Page", "Runtime", "Network", "Inspector"] {
            tab.call(&format!("{domain}.enable"), json!({})).await?;
        }
        // Several tabs are in use at the same time, and each has to believe that it's the one.
        tab.call("Emulation.setFocusEmulationEnabled", json!({ "enabled": true })).await?;
        // Pages that care about it don't move, so nobody has to wait for that.
        let still = json!([{ "name": "prefers-reduced-motion", "value": "reduce" }]);
        tab.call("Emulation.setEmulatedMedia", json!({ "features": still })).await?;
        tab.resize(width, height).await?;
        // New ones are on top.
        lock(&tab.profile.shown).clone_from(&tab.id);
        Ok(tab)
    }

    /// Make sure that this one is on top: the others don't draw anything, and have no pictures.
    pub async fn show(&self) -> Result<(), String> {
        let is_covered = self.update(|state| std::mem::take(&mut state.is_covered));
        let before = std::mem::replace(&mut *lock(&self.profile.shown), self.id.clone());
        if is_covered || before != self.id {
            self.call("Page.bringToFront", json!({})).await?;
        }
        Ok(())
    }

    pub async fn resize(&self, width: u32, height: u32) -> Result<(), String> {
        let size = json!({ "width": width, "height": height, "deviceScaleFactor": 1, "mobile": false });
        self.call("Emulation.setDeviceMetricsOverride", size).await.map(|_| ())
    }

    pub async fn set_time_zone(&self, zone: Tz) -> Result<(), String> {
        self.call("Emulation.setTimezoneOverride", json!({ "timezoneId": zone.name() })).await.map(|_| ())
    }

    pub async fn set_cookies(&self, cookies: Vec<Value>) -> Result<(), String> {
        self.call("Network.setCookies", json!({ "cookies": cookies })).await.map(|_| ())
    }

    /// The value of a cookie, as the server has sent it.
    pub async fn cookie(&self, name: &str) -> Result<Option<String>, String> {
        // One that a script has just set may still be on its way. The page gets an answer after it has
        // arrived, or none if it has no address.
        let _ = self.execute("document.cookie").await;
        let cookies = self.call("Network.getCookies", json!({})).await?;
        let cookie = cookies["cookies"].as_array().into_iter().flatten().find(|cookie| cookie["name"] == name);
        Ok(cookie.map(|cookie| text(cookie, "value")))
    }

    pub async fn set_headers(&self, headers: &Map<String, Value>) -> Result<(), String> {
        self.call("Network.setExtraHTTPHeaders", json!({ "headers": headers })).await.map(|_| ())
    }

    /// The tabs that this one has opened, by their ids.
    pub async fn opened(&self) -> Result<Vec<String>, String> {
        let tabs = self.chrome.call("", "Target.getTargets", json!({})).await?;
        let is_child = |tab: &&Value| tab["openerId"] == *self.id && tab["type"] == "page";
        Ok(tabs["targetInfos"].as_array().into_iter().flatten().filter(is_child).map(|tab| text(tab, "targetId")).collect())
    }

    /// Wait for a tab besides these, and go on there.
    pub async fn go_to_new(&self, known: &[String], size: (u32, u32), patience: Duration) -> Result<Tab, String> {
        let id = self.insist(patience, async || {
            let new = self.opened().await?.into_iter().find(|id| !known.contains(id));
            Ok(new.ok_or_else(|| "the page hasn't opened a new tab".to_string()))
        });
        let tab = Tab::with(self.chrome.clone(), self.profile.clone(), id.await?, size).await?;
        tab.settle().await;
        Ok(tab)
    }

    /// Tell the tab something, and answer the page if it asks something in the meantime: nothing goes
    /// on there before that.
    async fn call(&self, method: &str, params: Value) -> Answer {
        let mut answer = pin!(self.chrome.call(&self.session, method, params));
        loop {
            tokio::select! {
                biased;
                answer = &mut answer => return answer,
                () = self.until(|state| state.dialog.is_some()) => self.answer_dialog().await,
            }
        }
    }

    async fn until(&self, is_so: impl Fn(&State) -> bool) {
        // It ends with an error if the sender has gone, but that's here.
        let _ = self.state.subscribe().wait_for(|state| is_so(state)).await;
    }

    async fn answer_dialog(&self) {
        let reply = self.update(|state| {
            let Dialog { kind, message } = state.dialog.take()?;
            if let Some(reply) = state.reply.take() {
                state.asked.push(message);
                return Some(reply);
            }
            // The tests know that they are leaving the page.
            if kind == "beforeunload" {
                return Some(Reply::Accept(None));
            }
            state.surprise = Some(format!("the page asks {message:?}: answer with `accept_{kind}` or `dismiss_{kind}`"));
            Some(Reply::Dismiss)
        });
        let Some(reply) = reply else { return };
        let mut answer = json!({ "accept": matches!(reply, Reply::Accept(_)) });
        if let Reply::Accept(Some(text)) = reply {
            answer["promptText"] = text.into();
        }
        // There is nothing to do if it has disappeared by itself.
        let _ = self.chrome.call(&self.session, "Page.handleJavaScriptDialog", answer).await;
    }

    /// Answer the next question of the page this way.
    pub fn expect_dialog(&self, reply: Reply) {
        self.update(|state| {
            state.asked.clear();
            state.reply = Some(reply);
        });
    }

    /// What the page has asked.
    pub async fn question(&self, patience: Duration) -> Option<String> {
        let deadline = Instant::now() + patience;
        loop {
            // A page that doesn't do anything can still ask something after a while.
            if self.state.borrow().dialog.is_some() {
                self.answer_dialog().await;
            }
            if let Some(question) = self.state.borrow().asked.first() {
                return Some(question.clone());
            }
            if Instant::now() >= deadline {
                self.update(|state| state.reply = None);
                return None;
            }
            sleep(PAUSE).await;
        }
    }

    /// Something that nobody has expected to happen.
    pub fn take_surprise(&self) -> Option<String> {
        self.update(|state| state.surprise.take())
    }

    pub fn script_errors(&self) -> Vec<String> {
        self.state.borrow().script_errors.clone()
    }

    pub async fn visit(&self, url: &str) -> Result<(), String> {
        let answer = self.call("Page.navigate", json!({ "url": url })).await?;
        // A download isn't a page, so the one before stays.
        match answer["errorText"].as_str().filter(|error| !error.is_empty() && *error != "net::ERR_ABORTED") {
            Some(error) => Err(format!("{url} can't be visited: {error}")),
            None => self.load(0).await,
        }
    }

    pub async fn reload(&self) -> Result<(), String> {
        let pages = self.state.borrow().pages;
        self.call("Page.reload", json!({})).await?;
        self.load(pages + 1).await
    }

    /// Go back in the history of the tab, or forward.
    pub async fn go(&self, steps: i64) -> Result<(), String> {
        let history = self.call("Page.getNavigationHistory", json!({})).await?;
        let index = history["currentIndex"].as_i64().unwrap_or(0) + steps;
        let entry =
            usize::try_from(index).ok().and_then(|index| history["entries"].get(index)).filter(|entry| entry["url"] != "about:blank");
        let Some(entry) = entry else {
            return Err(format!("there is no page to go {} to", if steps < 0 { "back" } else { "forward" }));
        };
        let pages = self.state.borrow().pages;
        self.call("Page.navigateToHistoryEntry", json!({ "entryId": entry["id"] })).await?;
        self.load(pages + 1).await
    }

    /// Wait for the page with this number.
    async fn load(&self, number: usize) -> Result<(), String> {
        let is_there = timeout(PATIENCE_FOR_PAGES, self.until(|state| state.pages >= number && !state.is_loading)).await;
        is_there.map_err(|_| "the page is still loading".to_string())?;
        self.settle().await;
        Ok(())
    }

    /// Wait until the page has done what follows from an action: it has loaded the next one, or asked
    /// the server for something. It doesn't matter if it's still busy when the time is over.
    pub async fn settle(&self) {
        let deadline = Instant::now() + PATIENCE_FOR_ACTIONS;
        let mut unrest = 0;
        while Instant::now() < deadline {
            // What comes from the server is only shown with one of the next frames.
            let frames = if self.update(|state| std::mem::take(&mut state.has_changed)) { 2 } else { 0 };
            if let Ok(Some(answer)) = self.evaluate(&expression("unrest", &[], &json!([frames]))).await {
                unrest = answer["value"].as_u64().unwrap_or(0);
                if self.update(|state| state.is_at_rest(unrest)) {
                    return;
                }
            }
            let _ = timeout_at(deadline, self.until(State::is_quiet)).await;
            sleep(PAUSE / 4).await;
        }
        // Waiting any longer won't help next time either.
        self.update(|state| {
            state.requests.clear();
            state.unrest = unrest;
        });
    }

    /// Change what is known about the page. Nobody waits for that.
    fn update<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        let mut result = None;
        self.state.send_if_modified(|state| {
            result = Some(change(state));
            false
        });
        result.expect("it has been called")
    }

    /// The value of an expression, or of its promise. None if the page has gone away meanwhile.
    pub async fn evaluate(&self, expression: &str) -> Result<Option<Value>, String> {
        Ok(self.run(expression, true).await?.map(|mut result| result["value"].take()))
    }

    /// The same if it doesn't matter what comes of it, which could be anything.
    pub async fn execute(&self, script: &str) -> Result<(), String> {
        self.run(script, false).await.map(|_| ())
    }

    async fn run(&self, expression: &str, by_value: bool) -> Result<Option<Value>, String> {
        let question = json!({ "expression": expression, "awaitPromise": true, "returnByValue": by_value, "userGesture": true });
        match self.call("Runtime.evaluate", question).await {
            Ok(answer) if answer["exceptionDetails"].is_object() => Err(exception(&answer["exceptionDetails"])),
            Ok(mut answer) => Ok(Some(answer["result"].take())),
            Err(problem) if GONE.iter().any(|gone| problem.contains(gone)) => Ok(None),
            Err(problem) => Err(problem),
        }
    }

    /// Ask the page until it has an answer. The path leads to the part of the page that this is about.
    pub async fn ask(&self, question: &str, path: &[Step], details: Value, patience: Duration) -> Result<Value, String> {
        let question = expression(question, path, &details);
        self.insist(patience, async || {
            let Some(mut answer) = self.evaluate(&question).await? else { return Ok(Err("the page doesn't stay long enough".into())) };
            match answer["problem"].take() {
                Value::String(problem) if answer["is_final"] == true => Err(problem),
                Value::String(problem) => Ok(Err(problem)),
                _ => Ok(Ok(answer["value"].take())),
            }
        })
        .await
    }

    /// Try something until it works, or the problem is one that stays, or the time is over.
    async fn insist<T>(&self, patience: Duration, attempt: impl AsyncFn() -> Result<Result<T, String>, String>) -> Result<T, String> {
        let deadline = Instant::now() + patience;
        loop {
            match attempt().await? {
                Ok(value) => return Ok(value),
                Err(problem) if Instant::now() >= deadline => return Err(problem),
                Err(_) => sleep(PAUSE).await,
            }
        }
    }

    /// Put files into the field with this name.
    pub async fn attach(&self, name: &str, path: &[Step], files: &[String], patience: Duration) -> Result<(), String> {
        let question = expression("file", path, &json!([name]));
        let field = self.insist(patience, async || {
            let field = self.run(&question, false).await?.unwrap_or_default();
            Ok(field["objectId"].as_str().map(String::from).ok_or_else(|| field["value"].as_str().unwrap_or_default().to_string()))
        });
        self.call("DOM.setFileInputFiles", json!({ "objectId": field.await?, "files": files })).await.map(|_| ())
    }

    pub async fn move_mouse(&self, point: &Value) -> Result<(), String> {
        self.mouse("mouseMoved", point, 0, 0).await
    }

    /// Hold something and move it to another place. Browsers and scripts only take it for that if the
    /// mouse is on its way for a while.
    pub async fn drag(&self, from: &Value, to: &Value) -> Result<(), String> {
        self.move_mouse(from).await?;
        self.mouse("mousePressed", from, 1, 1).await?;
        let between = |part: f64| {
            let at = |axis: &str| from[axis].as_f64().unwrap_or(0.0) * (1.0 - part) + to[axis].as_f64().unwrap_or(0.0) * part;
            json!({ "x": at("x"), "y": at("y") })
        };
        for part in [0.05, 0.1, 0.5, 0.9, 1.0, 1.0] {
            self.mouse("mouseMoved", &between(part), 1, 0).await?;
        }
        self.mouse("mouseReleased", to, 0, 1).await
    }

    pub async fn click(&self, point: &Value, count: u8) -> Result<(), String> {
        self.move_mouse(point).await?;
        for count in 1..=count {
            self.mouse("mousePressed", point, 1, count).await?;
            self.mouse("mouseReleased", point, 0, count).await?;
        }
        Ok(())
    }

    async fn mouse(&self, kind: &str, point: &Value, buttons: u8, count: u8) -> Result<(), String> {
        let button = if count == 0 && buttons == 0 { "none" } else { "left" };
        let event = json!({ "type": kind, "x": point["x"], "y": point["y"], "button": button, "buttons": buttons, "clickCount": count });
        self.call("Input.dispatchMouseEvent", event).await.map(|_| ())
    }

    /// Send these to the page in one go: the last one is answered when all have arrived.
    pub async fn press(&self, events: Vec<(&'static str, Value)>) -> Result<(), String> {
        let mut events = events.into_iter().peekable();
        while let Some((method, params)) = events.next() {
            if events.peek().is_none() {
                self.call(method, params).await?;
            } else {
                self.chrome.send(&self.session, method, params, None);
            }
        }
        Ok(())
    }

    /// A picture of the whole page (PNG).
    pub async fn picture(&self) -> Result<Vec<u8>, String> {
        self.show().await?;
        let (method, options) = Self::picture_question();
        decode(&self.chrome.call(&self.session, method, options).await?)
    }

    /// The same where nothing can be awaited.
    pub fn picture_now(&self, patience: Duration) -> Result<Vec<u8>, String> {
        self.chrome.send(&self.session, "Page.bringToFront", json!({}), None);
        let (method, options) = Self::picture_question();
        decode(&self.chrome.call_blocking(&self.session, method, options, patience)?)
    }

    fn picture_question() -> (&'static str, Value) {
        ("Page.captureScreenshot", json!({ "format": "png", "captureBeyondViewport": true }))
    }
}

fn decode(picture: &Value) -> Result<Vec<u8>, String> {
    BASE64.decode(picture["data"].as_str().unwrap_or_default()).map_err(|e| e.to_string())
}

impl Drop for Tab {
    fn drop(&mut self) {
        self.chrome.forget(&self.session);
        self.chrome.send("", "Target.closeTarget", json!({ "targetId": self.id }), None);
    }
}

fn text(answer: &Value, name: &str) -> String {
    answer[name].as_str().unwrap_or_default().to_string()
}

fn expression(question: &str, path: &[Step], details: &Value) -> String {
    format!("{}({}, {}, ...{details})", PAGE.trim_end(), json!(question), json!(path))
}
