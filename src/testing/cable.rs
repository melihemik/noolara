//! Pages that are connected to the cable, without a network.

use crate::cable::{Command, Link, open};
use crate::controller::Context;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, oneshot};
use tokio::time::timeout;

/// How long to wait for something that should happen right away.
const PATIENCE: Duration = Duration::from_secs(5);

/// A page that is connected to the cable, see [`TestClient::cable`](super::TestClient::cable).
#[derive(Clone)]
pub struct TestCable(Arc<Mutex<Page>>);

struct Page {
    link: Link,
    /// What has arrived, and wasn't asked for yet.
    frames: VecDeque<Value>,
}

impl Page {
    async fn send(&self, command: &str, identifier: &str, data: Option<Value>) {
        let mut frame = json!({ "command": command, "identifier": identifier });
        if let Some(data) = data {
            frame["data"] = data.to_string().into();
        }
        self.command(Command::Frame(frame.to_string())).await;
    }

    async fn command(&self, command: Command) {
        let is_sent = self.link.commands.send(command).await.is_ok();
        assert!(is_sent, "the connection has ended");
    }

    /// Wait until the server has done everything that it was told.
    async fn settle(&self) {
        let (done, is_done) = oneshot::channel();
        self.command(Command::Wait(done)).await;
        let _ = is_done.await;
    }

    /// Take what has arrived until now.
    fn collect(&mut self) {
        while let Some(frame) = self.link.frames.try_next() {
            self.frames.push_back(serde_json::from_str(&frame).unwrap_or_default());
        }
    }

    fn take(&mut self, is_wanted: impl Fn(&Value) -> bool) -> Option<Value> {
        self.collect();
        let index = self.frames.iter().position(is_wanted)?;
        self.frames.remove(index)
    }

    /// The next frame of this kind, or none if the connection ends first.
    async fn wait_for(&mut self, what: &str, is_wanted: impl Fn(&Value) -> bool) -> Option<Value> {
        loop {
            if let Some(frame) = self.take(&is_wanted) {
                return Some(frame);
            }
            let next = timeout(PATIENCE, self.link.frames.next()).await;
            let next = next.unwrap_or_else(|_| panic!("there is still no {what} after {PATIENCE:?}, only {:?}", self.frames));
            self.frames.push_back(serde_json::from_str(&next?).unwrap_or_default());
        }
    }
}

impl TestCable {
    pub(super) async fn open(c: Context) -> Result<Self, String> {
        let mut page = Page { link: open(c), frames: VecDeque::new() };
        match page.wait_for("welcome", |frame| frame["type"] == "welcome").await {
            Some(_) => Ok(TestCable(Arc::new(Mutex::new(page)))),
            None => Err(page.link.ended().await.reason().into()),
        }
    }

    /// Subscribe to a channel: `cable.subscribe("ChatChannel", json!({ "id": 7 }))`. Fails if the
    /// channel rejects that.
    pub async fn subscribe(&self, channel: &str, params: Value) -> TestSubscription {
        let subscription = self.try_subscribe(channel, params.clone()).await;
        subscription.unwrap_or_else(|| panic!("{channel} has rejected {params}, the log says why"))
    }

    /// The same, or nothing if the channel rejects it.
    pub async fn try_subscribe(&self, channel: &str, params: Value) -> Option<TestSubscription> {
        let mut identifier = json!({ "channel": channel });
        for (name, value) in params.as_object().into_iter().flatten() {
            identifier[name] = value.clone();
        }
        let identifier = identifier.to_string();
        let mut page = self.0.lock().await;
        page.send("subscribe", &identifier, None).await;
        let is_answer = |frame: &Value| frame["identifier"] == identifier && frame["type"].is_string();
        let answer = page.wait_for("answer to the subscription", is_answer).await.expect("the connection has ended");
        drop(page);
        (answer["type"] == "confirm_subscription").then(|| TestSubscription { cable: self.clone(), identifier })
    }

    /// Wait until the server ends the connection, and return why: `"remote"` after
    /// [`disconnect`](crate::cable::Cable::disconnect).
    pub async fn closed(&self) -> String {
        let ended = self.0.lock().await.link.ended();
        let end = timeout(PATIENCE, ended).await.unwrap_or_else(|_| panic!("the connection is still open after {PATIENCE:?}"));
        end.reason().into()
    }

    /// Leave, as when the page is closed, and wait until the channels know about it.
    pub async fn disconnect(self) {
        let mut page = self.0.lock().await;
        page.link.hang_up().await;
    }
}

/// A subscription of a [`TestCable`] to a channel.
#[derive(Clone)]
pub struct TestSubscription {
    cable: TestCable,
    identifier: String,
}

impl TestSubscription {
    /// Call an action of the channel, and wait until it is done:
    /// `chat.perform("speak", json!({ "text": "Hi" }))`.
    pub async fn perform(&self, action: &str, data: Value) {
        let mut data = data;
        assert!(data.is_object() || data.is_null(), "actions take objects, not {data}");
        data["action"] = action.into();
        self.send(data).await;
    }

    /// Send data without an action, which the channel gets as `"receive"`.
    pub async fn send(&self, data: Value) {
        let page = self.cable.0.lock().await;
        page.send("message", &self.identifier, Some(data)).await;
        page.settle().await;
    }

    /// The next message. Fails if there is none within some seconds.
    pub async fn receive(&self) -> Value {
        let mut page = self.cable.0.lock().await;
        let frame = page.wait_for(&format!("message for {}", self.identifier), |frame| self.is_message(frame)).await;
        frame.expect("the connection has ended")["message"].take()
    }

    /// The messages that have arrived until now.
    pub async fn received(&self) -> Vec<Value> {
        let mut page = self.cable.0.lock().await;
        let frames = std::iter::from_fn(|| page.take(|frame| self.is_message(frame)));
        frames.map(|mut frame| frame["message"].take()).collect()
    }

    fn is_message(&self, frame: &Value) -> bool {
        frame["identifier"] == self.identifier && frame.get("message").is_some()
    }

    pub async fn unsubscribe(self) {
        let page = self.cable.0.lock().await;
        page.send("unsubscribe", &self.identifier, None).await;
        page.settle().await;
    }
}
