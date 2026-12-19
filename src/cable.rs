//! ActionCable: WebSocket channels speaking the `actioncable-v1-json` protocol, so
//! the official `@rails/actioncable` and Turbo JavaScript clients work unchanged.
//!
//! ```no_run
//! use noolara::prelude::*;
//! use noolara::cable::{Channel, Subscription};
//!
//! pub struct ChatChannel;
//!
//! impl Channel for ChatChannel {
//!     async fn subscribed(sub: &mut Subscription) -> noolara::Result<()> {
//!         let room = sub.param("room").unwrap_or_default();
//!         sub.stream_from(&format!("chat_{room}"));
//!         Ok(())
//!     }
//!
//!     async fn receive(sub: &Subscription, data: serde_json::Value) -> noolara::Result<()> {
//!         let room = sub.param("room").unwrap_or_default();
//!         sub.app().cable().broadcast(&format!("chat_{room}"), &data);
//!         Ok(())
//!     }
//! }
//! ```

use crate::app::App;
use crate::error::{Error, Result};
use crate::routing::BoxFuture;
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc::UnboundedSender;

/// The WebSocket sub-protocol spoken by Rails clients.
pub const PROTOCOL: &str = "actioncable-v1-json";

/// A channel class (`app/channels/*_channel.rb`).
pub trait Channel: Send + Sync + 'static {
    /// Name used by clients (`{ channel: "ChatChannel" }`).
    fn channel_name() -> String {
        let full = std::any::type_name::<Self>();
        full.rsplit("::").next().unwrap_or(full).to_string()
    }

    /// Called on subscribe; return `Err` to reject the subscription.
    fn subscribed(sub: &mut Subscription) -> impl Future<Output = Result<()>> + Send;

    /// Data sent with `subscription.send(data)` / `perform(action, data)`.
    fn receive(_sub: &Subscription, _data: Value) -> impl Future<Output = Result<()>> + Send {
        async { Ok(()) }
    }

    fn unsubscribed(_sub: &Subscription) -> impl Future<Output = ()> + Send {
        async {}
    }
}

type SubscribeFn = Arc<dyn Fn(Subscription) -> BoxFuture<Result<Subscription>> + Send + Sync>;
type ReceiveFn = Arc<dyn Fn(Arc<Subscription>, Value) -> BoxFuture<Result<()>> + Send + Sync>;
type UnsubscribeFn = Arc<dyn Fn(Arc<Subscription>) -> BoxFuture<()> + Send + Sync>;

#[derive(Clone)]
struct ChannelType {
    subscribed: SubscribeFn,
    receive: ReceiveFn,
    unsubscribed: UnsubscribeFn,
}

/// Registered channels, by name.
#[derive(Clone, Default)]
pub struct ChannelRegistry {
    types: HashMap<String, ChannelType>,
}

impl ChannelRegistry {
    pub fn register<C: Channel>(&mut self) {
        let t = ChannelType {
            subscribed: Arc::new(|sub| {
                Box::pin(async move {
                    let mut sub = sub;
                    C::subscribed(&mut sub).await?;
                    Ok(sub)
                })
            }),
            receive: Arc::new(|sub, data| Box::pin(async move { C::receive(&sub, data).await })),
            unsubscribed: Arc::new(|sub| Box::pin(async move { C::unsubscribed(&sub).await })),
        };
        self.types.insert(C::channel_name(), t);
    }
}

/// One subscription of a connection to a channel.
pub struct Subscription {
    app: App,
    connection_id: u64,
    identifier: String,
    params: Map<String, Value>,
    session: Map<String, Value>,
    streams: Vec<String>,
    sender: UnboundedSender<String>,
}

impl Subscription {
    pub fn app(&self) -> &App {
        &self.app
    }

    /// Subscription params (everything in the identifier but `channel`).
    pub fn params(&self) -> &Map<String, Value> {
        &self.params
    }

    pub fn param(&self, key: &str) -> Option<String> {
        self.params.get(key).map(|v| match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        })
    }

    /// A value from the connecting user's session (e.g. `user_id`), like
    /// `cookies.encrypted` in `ApplicationCable::Connection`.
    pub fn session_get<T: serde::de::DeserializeOwned>(&self, key: &str) -> Option<T> {
        self.session.get(key).and_then(|v| serde_json::from_value(v.clone()).ok())
    }

    /// `stream_from "chat_1"`.
    pub fn stream_from(&mut self, stream: &str) {
        if !self.streams.iter().any(|s| s == stream) {
            self.streams.push(stream.to_string());
        }
    }

    pub fn streams(&self) -> &[String] {
        &self.streams
    }

    /// Send data to this subscriber only.
    pub fn transmit<T: Serialize>(&self, message: &T) {
        let frame = json!({ "identifier": self.identifier, "message": message });
        let _ = self.sender.send(frame.to_string());
    }
}

struct Listener {
    connection_id: u64,
    identifier: String,
    sender: UnboundedSender<String>,
}

/// The pub/sub server (`ActionCable.server`).
pub struct Cable {
    registry: Mutex<ChannelRegistry>,
    streams: Mutex<HashMap<String, Vec<Listener>>>,
    next_id: AtomicU64,
}

impl Cable {
    pub(crate) fn new(registry: ChannelRegistry) -> Self {
        Cable { registry: Mutex::new(registry), streams: Mutex::new(HashMap::new()), next_id: AtomicU64::new(1) }
    }

    pub fn register<C: Channel>(&self) {
        self.registry.lock().unwrap().register::<C>();
    }

    /// `ActionCable.server.broadcast(stream, message)`. Returns the number of receivers.
    pub fn broadcast<T: Serialize>(&self, stream: &str, message: &T) -> usize {
        let message = match serde_json::to_value(message) {
            Ok(v) => v,
            Err(e) => {
                log::error!("cable broadcast to {stream}: {e}");
                return 0;
            }
        };
        let mut streams = self.streams.lock().unwrap();
        let Some(listeners) = streams.get_mut(stream) else { return 0 };
        listeners.retain(|l| !l.sender.is_closed());
        for l in listeners.iter() {
            let frame = json!({ "identifier": l.identifier, "message": message });
            let _ = l.sender.send(frame.to_string());
        }
        log::debug!("[ActionCable] Broadcasting to {stream}: {message}");
        listeners.len()
    }

    /// Broadcast Turbo Stream HTML to pages that called `turbo_stream_from(stream)`.
    pub fn broadcast_turbo_stream(&self, stream: &str, html: impl Into<String>) -> usize {
        self.broadcast(stream, &html.into())
    }

    /// Number of live subscribers of a stream.
    pub fn subscriber_count(&self, stream: &str) -> usize {
        self.streams.lock().unwrap().get(stream).map(|l| l.iter().filter(|l| !l.sender.is_closed()).count()).unwrap_or(0)
    }

    fn listen(&self, stream: &str, connection_id: u64, identifier: &str, sender: UnboundedSender<String>) {
        self.streams.lock().unwrap().entry(stream.to_string()).or_default().push(Listener {
            connection_id,
            identifier: identifier.to_string(),
            sender,
        });
    }

    fn unlisten(&self, connection_id: u64, identifier: Option<&str>) {
        let mut streams = self.streams.lock().unwrap();
        for listeners in streams.values_mut() {
            listeners.retain(|l| !(l.connection_id == connection_id && identifier.map(|i| i == l.identifier).unwrap_or(true)));
        }
        streams.retain(|_, l| !l.is_empty());
    }
}

/// One client connection, independent of the WebSocket implementation: feed it
/// incoming text frames and forward what arrives on the sender.
pub struct Connection {
    app: App,
    id: u64,
    session: Map<String, Value>,
    sender: UnboundedSender<String>,
    subscriptions: HashMap<String, Arc<Subscription>>,
}

impl Connection {
    /// Open a connection; sends the `welcome` frame.
    pub fn open(app: App, session: Map<String, Value>, sender: UnboundedSender<String>) -> Connection {
        let id = app.cable().next_id.fetch_add(1, Ordering::Relaxed);
        let _ = sender.send(json!({ "type": "welcome" }).to_string());
        Connection { app, id, session, sender, subscriptions: HashMap::new() }
    }

    /// The `ping` frame sent every 3 seconds.
    pub fn ping_frame() -> String {
        json!({ "type": "ping", "message": chrono::Utc::now().timestamp() }).to_string()
    }

    /// Handle one incoming text frame.
    pub async fn receive(&mut self, text: &str) {
        if let Err(e) = self.dispatch(text).await {
            log::warn!("[ActionCable] {e}");
        }
    }

    async fn dispatch(&mut self, text: &str) -> Result<()> {
        let frame: Value = serde_json::from_str(text)?;
        let command = frame.get("command").and_then(|v| v.as_str()).unwrap_or("");
        let identifier = frame.get("identifier").and_then(|v| v.as_str()).unwrap_or("").to_string();
        match command {
            "subscribe" => self.subscribe(identifier).await,
            "unsubscribe" => {
                if let Some(sub) = self.subscriptions.remove(&identifier) {
                    self.app.cable().unlisten(self.id, Some(&identifier));
                    if let Some(t) = self.channel_type(&identifier) {
                        (t.unsubscribed)(sub).await;
                    }
                }
                Ok(())
            }
            "message" => {
                let sub = self.subscriptions.get(&identifier).cloned().ok_or_else(|| Error::msg("message for unknown subscription"))?;
                let data: Value = match frame.get("data") {
                    Some(Value::String(s)) => serde_json::from_str(s)?,
                    Some(v) => v.clone(),
                    None => Value::Null,
                };
                let t = self.channel_type(&identifier).ok_or_else(|| Error::msg("unknown channel"))?;
                (t.receive)(sub, data).await
            }
            other => Err(Error::msg(format!("unknown command {other:?}"))),
        }
    }

    fn channel_type(&self, identifier: &str) -> Option<ChannelType> {
        let id: Value = serde_json::from_str(identifier).ok()?;
        let name = id.get("channel")?.as_str()?;
        self.app.cable().registry.lock().unwrap().types.get(name).cloned()
    }

    async fn subscribe(&mut self, identifier: String) -> Result<()> {
        if self.subscriptions.contains_key(&identifier) {
            return Ok(());
        }
        let id: Value = serde_json::from_str(&identifier)?;
        let mut params = id.as_object().cloned().unwrap_or_default();
        let name = params.remove("channel").and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
        let reject = |s: &Self| {
            let _ = s.sender.send(json!({ "identifier": identifier, "type": "reject_subscription" }).to_string());
        };

        let mut sub = Subscription {
            app: self.app.clone(),
            connection_id: self.id,
            identifier: identifier.clone(),
            params,
            session: self.session.clone(),
            streams: Vec::new(),
            sender: self.sender.clone(),
        };
        let result = if name == "Turbo::StreamsChannel" {
            turbo_streams_subscribe(&mut sub).map(|_| sub)
        } else {
            match self.channel_type(&identifier) {
                Some(t) => (t.subscribed)(sub).await,
                None => Err(Error::msg(format!("subscription class not found: {name:?}"))),
            }
        };
        match result {
            Ok(sub) => {
                for stream in &sub.streams {
                    self.app.cable().listen(stream, sub.connection_id, &identifier, self.sender.clone());
                }
                let _ = self.sender.send(json!({ "identifier": identifier, "type": "confirm_subscription" }).to_string());
                self.subscriptions.insert(identifier, Arc::new(sub));
                Ok(())
            }
            Err(e) => {
                reject(self);
                Err(e)
            }
        }
    }

    /// Clean up all subscriptions (socket closed).
    pub async fn close(&mut self) {
        self.app.cable().unlisten(self.id, None);
        for (identifier, sub) in std::mem::take(&mut self.subscriptions) {
            if let Some(t) = self.channel_type(&identifier) {
                (t.unsubscribed)(sub).await;
            }
        }
    }
}

/// Built-in `Turbo::StreamsChannel`: streams from the signed stream name rendered by
/// the `turbo_stream_from` view helper.
fn turbo_streams_subscribe(sub: &mut Subscription) -> Result<()> {
    let signed = sub.param("signed_stream_name").ok_or_else(|| Error::msg("missing signed_stream_name"))?;
    let stream: String =
        sub.app.message_verifier("turbo-stream").verify(&signed).ok_or_else(|| Error::msg("invalid signed stream name"))?;
    sub.stream_from(&stream);
    Ok(())
}
