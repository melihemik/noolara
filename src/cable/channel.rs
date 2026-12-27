//! Channels, and what each subscription to one can do.

use super::connection::{Command, Connected, Connection};
use super::hub::{Filter, Hub, Line, Listener};
use super::stream::Streamable;
use crate::app::App;
use crate::controller::Context;
use crate::error::{Error, Result};
use crate::http::Params;
use crate::record::{BoxFuture, Db};
use crate::support::{lock, underscore};
use chrono::Duration;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeSet;
use std::future::Future;
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior, interval_at};

/// Something that pages can subscribe to (`app/channels/chat_channel.rb`). Every subscription has
/// a channel of its own, whose fields keep what it needs to remember.
///
/// ```no_run
/// use noolara::prelude::*;
/// use serde_json::json;
/// # #[derive(Model, Clone, Debug, Default)]
/// # struct Room { id: Id, name: String }
/// # impl Model for Room {}
///
/// #[derive(Default)]
/// pub struct ChatChannel {
///     room: Room,
/// }
///
/// impl Channel for ChatChannel {
///     async fn subscribed(&mut self, sub: &Subscription) -> noolara::Result<()> {
///         self.room = Room::find(sub.db()?, sub.params().id()?).await?;
///         sub.stream_for(&self.room);
///         Ok(())
///     }
///
///     async fn perform(&mut self, sub: &Subscription, action: &str, data: Params) -> noolara::Result<()> {
///         match action {
///             "speak" => {
///                 let text: String = data.fetch("text")?;
///                 ChatChannel::broadcast_to(&self.room, &json!({ "text": text })).await
///             }
///             "whoami" => sub.transmit(&sub.session_get::<i64>("user_id")),
///             _ => Err(Error::ActionNotFound(action.into())),
///         }
///     }
/// }
/// ```
///
/// It has to be registered with [`Application::channel`](crate::app::Application::channel).
pub trait Channel: Default + Send + 'static {
    /// The name that pages use: `ChatChannel`.
    fn channel_name() -> String {
        let name = std::any::type_name::<Self>();
        name.rsplit("::").next().unwrap_or(name).to_string()
    }

    /// Somebody subscribes. An error rejects them, and then they don't get anything that was sent
    /// in the meantime either.
    fn subscribed(&mut self, sub: &Subscription) -> impl Future<Output = Result<()>> + Send;

    /// The page has called `subscription.perform("speak", { text: "Hi" })`. With
    /// `subscription.send({ text: "Hi" })` the action is `"receive"`.
    ///
    /// Messages of one page are handled one after the other. An error only shows in the log.
    fn perform(&mut self, _sub: &Subscription, action: &str, _data: Params) -> impl Future<Output = Result<()>> + Send {
        let error = Error::ActionNotFound(action.to_string());
        async { Err(error) }
    }

    /// The page is gone, or doesn't want to hear more. Not called for those that were rejected.
    fn unsubscribed(&mut self, _sub: &Subscription) -> impl Future<Output = ()> + Send {
        async {}
    }

    /// The stream of this channel for a record: `chat:room_7`. See [`Subscription::stream_for`].
    fn broadcasting_for(record: impl Streamable) -> String {
        let name = Self::channel_name();
        let name = underscore(name.strip_suffix("Channel").unwrap_or(&name));
        (name, record).stream_name()
    }

    /// Send a message to all who have called [`Subscription::stream_for`] for this record.
    fn broadcast_to<T: Serialize + ?Sized>(record: impl Streamable, message: &T) -> impl Future<Output = Result<()>> + Send {
        let (stream, message) = (Self::broadcasting_for(record), serde_json::to_string(message));
        async move { App::current()?.cable().broadcast_json(stream, message?).await }
    }
}

/// A [`Channel`] of any type.
pub(super) trait AnyChannel: Send {
    fn subscribed<'a>(&'a mut self, sub: &'a Subscription) -> BoxFuture<'a, Result<()>>;
    fn perform<'a>(&'a mut self, sub: &'a Subscription, action: &'a str, data: Params) -> BoxFuture<'a, Result<()>>;
    fn unsubscribed<'a>(&'a mut self, sub: &'a Subscription) -> BoxFuture<'a, ()>;
}

impl<C: Channel> AnyChannel for C {
    fn subscribed<'a>(&'a mut self, sub: &'a Subscription) -> BoxFuture<'a, Result<()>> {
        Box::pin(C::subscribed(self, sub))
    }

    fn perform<'a>(&'a mut self, sub: &'a Subscription, action: &'a str, data: Params) -> BoxFuture<'a, Result<()>> {
        Box::pin(C::perform(self, sub, action, data))
    }

    fn unsubscribed<'a>(&'a mut self, sub: &'a Subscription) -> BoxFuture<'a, ()> {
        Box::pin(C::unsubscribed(self, sub))
    }
}

/// Makes a channel for a new subscription.
pub(super) type NewChannel = fn() -> Box<dyn AnyChannel>;

pub(super) fn new_channel<C: Channel>() -> Box<dyn AnyChannel> {
    Box::new(C::default())
}

/// The channel behind `turbo_stream_from`, whose pages are changed by
/// [Turbo Streams](crate::view::TurboStream).
#[derive(Default)]
pub(super) struct StreamsChannel;

impl Channel for StreamsChannel {
    fn channel_name() -> String {
        "Turbo::StreamsChannel".into()
    }

    async fn subscribed(&mut self, sub: &Subscription) -> Result<()> {
        sub.stream_from(sub.signed_stream_name()?);
        Ok(())
    }
}

/// One subscription of a page to a channel.
pub struct Subscription {
    pub(super) context: Context,
    pub(super) connection: Arc<dyn Connected>,
    pub(super) channel: String,
    pub(super) params: Params,
    pub(super) hub: Arc<Hub>,
    pub(super) line: Arc<Line>,
    pub(super) commands: mpsc::WeakSender<Command>,
    streams: Mutex<BTreeSet<String>>,
    timers: Mutex<Vec<JoinHandle<()>>>,
}

impl Subscription {
    pub(super) fn new(
        context: Context,
        connection: Arc<dyn Connected>,
        (channel, params): (String, Params),
        hub: Arc<Hub>,
        line: Line,
        commands: mpsc::WeakSender<Command>,
    ) -> Self {
        let line = Arc::new(line);
        Subscription { context, connection, channel, params, hub, line, commands, streams: Mutex::default(), timers: Mutex::default() }
    }

    pub fn app(&self) -> &App {
        self.context.app()
    }

    /// The app's database, or an error if there is none.
    pub fn db(&self) -> Result<&Db> {
        self.context.db()
    }

    /// The request that has opened the WebSocket, with its session and cookies as they were then.
    pub fn context(&self) -> &Context {
        &self.context
    }

    /// What [`Connection::connect`] has returned.
    pub fn connection<C: Connection>(&self) -> Result<&C> {
        self.connection.as_any().downcast_ref::<C>().ok_or_else(|| {
            let name = std::any::type_name::<C>();
            Error::Config(format!("the connection isn't a {name}. Tell the app with `.cable_connection::<{name}>()`"))
        })
    }

    /// What the page has subscribed with, besides the name of the channel:
    /// `consumer.subscriptions.create({ channel: "ChatChannel", id: 7 })`.
    pub fn params(&self) -> &Params {
        &self.params
    }

    pub fn param(&self, key: &str) -> Option<String> {
        self.params.get_str(key)
    }

    /// A value from the session of the visitor.
    pub fn session_get<T: serde::de::DeserializeOwned>(&self, key: &str) -> Option<T> {
        self.context.session_get(key)
    }

    /// Pass on whatever is broadcast to a stream.
    pub fn stream_from(&self, stream: impl Streamable) {
        self.listen(stream.stream_name(), None);
    }

    /// Like [`Subscription::stream_from`], but the function may change each message for this
    /// subscription, or hold it back with `None`.
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # fn f(sub: &Subscription, me: i64) {
    /// // Everybody but the author.
    /// sub.stream_from_with("chat", move |message| (message["author"] != me).then_some(message));
    /// # }
    /// ```
    pub fn stream_from_with(&self, stream: impl Streamable, f: impl Fn(Value) -> Option<Value> + Send + Sync + 'static) {
        self.listen(stream.stream_name(), Some(Arc::new(f)));
    }

    /// Pass on what is broadcast to a record in this channel, see [`Channel::broadcast_to`].
    pub fn stream_for(&self, record: impl Streamable) {
        self.stream_from(self.stream_of(record));
    }

    fn stream_of(&self, record: impl Streamable) -> String {
        let name = underscore(self.channel.strip_suffix("Channel").unwrap_or(&self.channel));
        (name, record).stream_name()
    }

    fn listen(&self, stream: String, filter: Option<Filter>) {
        log::debug!("[ActionCable] {} is streaming from {stream}", self.channel);
        self.hub.listen(&stream, self.line.id, Listener::Subscription(self.line.clone(), filter));
        lock(&self.streams).insert(stream);
    }

    pub fn stop_stream_from(&self, stream: impl Streamable) {
        let stream = stream.stream_name();
        self.hub.stop(&stream, self.line.id);
        lock(&self.streams).remove(&stream);
    }

    pub fn stop_stream_for(&self, record: impl Streamable) {
        self.stop_stream_from(self.stream_of(record));
    }

    pub fn stop_all_streams(&self) {
        let streams = std::mem::take(&mut *lock(&self.streams));
        streams.iter().for_each(|stream| self.hub.stop(stream, self.line.id));
    }

    /// The names of the streams that this subscription gets its messages from.
    pub fn streams(&self) -> Vec<String> {
        lock(&self.streams).iter().cloned().collect()
    }

    /// The stream that a page was given by `turbo_stream_from(..., channel="PostChannel")`. An
    /// error if it was made up.
    pub fn signed_stream_name(&self) -> Result<String> {
        let signed = self.param("signed_stream_name").unwrap_or_default();
        let name = self.app().message_verifier("turbo-stream").verify(&signed);
        name.ok_or_else(|| Error::BadRequest("signed_stream_name isn't valid".into()))
    }

    /// Send a message to this subscription only.
    pub fn transmit<T: Serialize + ?Sized>(&self, message: &T) -> Result<()> {
        self.line.send(&serde_json::to_string(message)?);
        Ok(())
    }

    /// Call [`Channel::perform`] with this action again and again, until the page is gone.
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// #[derive(Default)]
    /// struct ClockChannel;
    ///
    /// impl Channel for ClockChannel {
    ///     async fn subscribed(&mut self, sub: &Subscription) -> noolara::Result<()> {
    ///         sub.periodically(1.seconds(), "tick");
    ///         Ok(())
    ///     }
    ///
    ///     async fn perform(&mut self, sub: &Subscription, _action: &str, _data: Params) -> noolara::Result<()> {
    ///         sub.transmit(&now())
    ///     }
    /// }
    /// ```
    pub fn periodically(&self, every: Duration, action: &str) {
        let (id, action, commands) = (self.line.id, action.to_string(), self.commands.clone());
        let every = every.to_std().unwrap_or_default().max(std::time::Duration::from_millis(1));
        let mut ticks = interval_at(Instant::now() + every, every);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let timer = tokio::spawn(async move {
            loop {
                ticks.tick().await;
                let (done, is_done) = oneshot::channel();
                let Some(commands) = commands.upgrade() else { return };
                if commands.send(Command::Timer { id, action: action.clone(), done }).await.is_err() {
                    return;
                }
                drop(commands);
                // It may take longer than the time until the next one.
                let _ = is_done.await;
            }
        });
        lock(&self.timers).push(timer);
    }

    /// Hear nothing more.
    pub(super) fn end(&self) {
        self.stop_all_streams();
        lock(&self.timers).drain(..).for_each(|timer| timer.abort());
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.end();
    }
}
