//! ActionCable: pages that stay connected, and hear what happens.
//!
//! # Pages that change by themselves
//!
//! A page that shows `{{ turbo_stream_from(post, "comments") }}` is changed by everything that is
//! sent to this stream, for example by a model:
//!
//! ```no_run
//! use noolara::cable::Broadcastable;
//! use noolara::prelude::*;
//! # #[derive(Model, Clone, Debug, Default, Serialize)]
//! # pub struct Post { id: Id, title: String }
//! # impl Model for Post {}
//!
//! #[derive(Model, Clone, Debug, Default, Serialize)]
//! pub struct Comment {
//!     id: Id,
//!     post_id: i64,
//!     body: String,
//! }
//!
//! impl Model for Comment {
//!     async fn after_commit(&self, _db: &Db) -> noolara::Result<()> {
//!         // A new comment is added to the element with the id "comments", and later replaced or
//!         // removed. It looks like app/views/comments/_comment.html.
//!         self.broadcast_to((Post::dom_id_for(self.post_id), "comments")).changes().await
//!     }
//! }
//! ```
//!
//! [`Broadcast`] has more ways, and [`TurboStream::broadcast_to`](crate::view::TurboStream) sends
//! whatever you like. The scripts for it are part of Turbo.
//!
//! # Channels
//!
//! For everything else there are [channels](Channel), which speak the protocol of
//! `@rails/actioncable`:
//!
//! ```js
//! // app/javascript/channels/chat_channel.js
//! import { createConsumer } from "@rails/actioncable"
//!
//! const chat = createConsumer().subscriptions.create({ channel: "ChatChannel", id: 7 }, {
//!   received(message) { console.log(message.text) }
//! })
//! chat.perform("speak", { text: "Hi" })
//! ```
//!
//! A [`Connection`] tells who is at the other end.
//!
//! # Settings
//!
//! ```toml
//! [cable]
//! adapter = "database"     # "async" (default) only reaches the pages of this process
//! path = "/cable"          # where browsers connect to
//! ```
//!
//! With several processes, such as web servers and a worker for jobs, it takes the `database`: all
//! messages go through the table `noolara_cable_messages`. If you change the `path`, put
//! `{{ action_cable_meta_tag() }}` into the head of the layout, so that the scripts find it.

mod broadcast;
mod channel;
mod connection;
mod database;
mod hub;
mod socket;
mod stream;

pub use broadcast::{Broadcast, Broadcastable, without_broadcasts};
pub use channel::{Channel, Subscription};
pub use connection::Connection;
pub(crate) use connection::{Command, Link, open};
pub(crate) use database::migrations;
pub(crate) use socket::{accept, wants_cable};
pub use stream::Streamable;

use crate::app::{App, AppInner};
use crate::config::Config;
use crate::error::{Error, Result};
use crate::monitoring;
use crate::record::{BoxFuture, Db, boxed};
use crate::support::lock;
use channel::{NewChannel, StreamsChannel, new_channel};
use connection::{Anybody, Connect, connect};
use database::Reader;
use hub::Hub;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

/// How messages get to other processes (`config/cable.yml`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Adapter {
    /// They don't: only the pages that are connected to this process get them.
    #[default]
    Async,
    /// Through the database, where each process looks for them several times a second.
    Database,
    /// Like `async`, and they are kept for [`Cable::broadcasts`].
    Test,
}

/// The channels and the connection that an app has registered.
pub(crate) struct Registry {
    channels: HashMap<String, NewChannel>,
    connect: Connect,
}

impl Registry {
    pub fn new() -> Self {
        let channels = HashMap::from([(StreamsChannel::channel_name(), new_channel::<StreamsChannel> as NewChannel)]);
        Registry { channels, connect: connect::<Anybody> }
    }

    /// The channel of the framework may be replaced.
    pub fn channel<C: Channel>(&mut self) -> Result<()> {
        let name = C::channel_name();
        let known = self.channels.insert(name.clone(), new_channel::<C>);
        match known {
            Some(_) if name != StreamsChannel::channel_name() => {
                Err(Error::Config(format!("there are two channels {name}. Give one another `channel_name`")))
            }
            _ => Ok(()),
        }
    }

    pub fn connection<C: Connection>(&mut self) {
        self.connect = connect::<C>;
    }
}

/// The stream by which connections hear that they have to end.
fn remote_stream(identifier: &str) -> String {
    format!("action_cable/{identifier}")
}

/// Sends messages to connected pages (`ActionCable.server`).
pub struct Cable {
    adapter: Adapter,
    hub: Arc<Hub>,
    reader: Reader,
    channels: HashMap<String, NewChannel>,
    connect: Connect,
    connections: Arc<AtomicUsize>,
    /// The adapter `test` keeps what was sent.
    broadcasts: Mutex<Vec<(String, Value)>>,
    app: Weak<AppInner>,
}

/// One connection, for as long as it's there.
struct Counted(Arc<AtomicUsize>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Cable {
    pub(crate) fn new(config: &Config, registry: Registry, app: Weak<AppInner>) -> Self {
        let hub = Arc::<Hub>::default();
        let every = Duration::from_millis(config.cable.poll_interval_ms);
        Cable {
            adapter: config.cable.adapter,
            reader: Reader::new(hub.clone(), every),
            hub,
            channels: registry.channels,
            connect: registry.connect,
            connections: Arc::default(),
            broadcasts: Mutex::default(),
            app,
        }
    }

    fn app(&self) -> Result<App> {
        App::upgrade(&self.app).ok_or_else(|| Error::msg("the app of this cable has ended"))
    }

    /// Send a message to all subscriptions that [stream from](Subscription::stream_from) this.
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # async fn f(app: App) -> noolara::Result<()> {
    /// app.cable().broadcast("chat_7", &serde_json::json!({ "text": "Hi" })).await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// In a transaction the message waits until everybody can see what it's about: it is sent when
    /// the transaction is committed, and never if it's rolled back.
    pub async fn broadcast<T: Serialize + ?Sized>(&self, stream: impl Streamable, message: &T) -> Result<()> {
        self.broadcast_json(stream.stream_name(), serde_json::to_string(message)?).await
    }

    pub(crate) fn broadcast_json(&self, stream: String, message: String) -> BoxFuture<'_, Result<()>> {
        boxed(async move {
            let app = self.app()?;
            match app.database().cloned() {
                Some(db) => db.after_commit(move |_| async move { app.cable().publish(&stream, &message).await }).await,
                None => self.publish(&stream, &message).await,
            }
        })
    }

    /// The database for the messages.
    fn database(&self) -> Result<Db> {
        let app = self.app()?;
        app.databases().get(app.config().cable.database.as_deref()).cloned()
    }

    async fn publish(&self, stream: &str, message: &str) -> Result<()> {
        let start: String = message.chars().take(300).collect();
        log::debug!("[ActionCable] Broadcasting to {stream}: {start}{}", if start.len() < message.len() { "..." } else { "" });
        if let Ok(app) = self.app() {
            let about = || json!({ "stream": stream, "bytes": message.len() });
            monitoring::publish_in(&app, "broadcast.cable", Instant::now(), None, about);
        }
        match self.adapter {
            Adapter::Database => return self.reader.publish(&self.database()?, stream, message).await,
            Adapter::Test => lock(&self.broadcasts).push((stream.to_string(), serde_json::from_str(message)?)),
            Adapter::Async => {}
        }
        self.hub.deliver(stream, message);
        Ok(())
    }

    /// End all connections of this [identifier](Connection::identifier), for example when a user
    /// signs out (`remote_connections.where(...).disconnect`). Pages try to connect again, and then
    /// [`Connection::connect`] decides.
    pub async fn disconnect(&self, identifier: impl Streamable) -> Result<()> {
        self.broadcast_json(remote_stream(&identifier.stream_name()), "true".into()).await
    }

    /// Like [`Cable::disconnect`], but tell pages not to come back.
    pub async fn disconnect_for_good(&self, identifier: impl Streamable) -> Result<()> {
        self.broadcast_json(remote_stream(&identifier.stream_name()), "false".into()).await
    }

    /// How many pages are connected to this process.
    pub fn connection_count(&self) -> usize {
        self.connections.load(Ordering::Relaxed)
    }

    /// How many subscriptions in this process stream from this.
    pub fn subscriber_count(&self, stream: impl Streamable) -> usize {
        self.hub.listeners(&stream.stream_name())
    }

    /// What was sent to a stream, if `cable.adapter` is `test`.
    pub fn broadcasts(&self, stream: impl Streamable) -> Vec<Value> {
        let stream = stream.stream_name();
        lock(&self.broadcasts).iter().filter(|(name, _)| *name == stream).map(|(_, message)| message.clone()).collect()
    }

    pub fn clear_broadcasts(&self) {
        lock(&self.broadcasts).clear();
    }

    pub fn adapter(&self) -> Adapter {
        self.adapter
    }

    fn count_connection(&self) -> Counted {
        self.connections.fetch_add(1, Ordering::Relaxed);
        Counted(self.connections.clone())
    }

    /// Make sure that the listeners of this process get what other processes send.
    async fn listen_to_others(&self) -> Result<()> {
        if self.adapter == Adapter::Database { self.reader.start(&self.database()?).await } else { Ok(()) }
    }

    /// Do the reading in the current runtime.
    pub(crate) fn start_in_server(&self) {
        self.reader.stay_here();
    }
}
