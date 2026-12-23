//! One client, and the protocol `actioncable-v1-json` that it speaks.

use super::channel::{AnyChannel, Subscription};
use super::hub::{Ending, Frames, Line, Listener, Outbox, next_id};
use crate::app::App;
use crate::controller::Context;
use crate::error::{Error, Result, catch_panic};
use crate::http::Params;
use crate::monitoring::{self, fault};
use crate::record::BoxFuture;
use crate::support::current;
use serde_json::{Value, json};
use std::any::Any;
use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{mpsc, oneshot};

/// How many messages of a client may wait. After that nothing more is read from it for a while.
const BACKLOG: usize = 16;

/// Who is at the other end (`ApplicationCable::Connection`), for all channels that a page
/// subscribes to.
///
/// ```no_run
/// use noolara::cable;
/// use noolara::prelude::*;
/// # #[derive(Model, Clone, Debug, Default)]
/// # pub struct User { id: Id, name: String }
/// # impl Model for User {}
///
/// pub struct Connection {
///     pub user: User,
/// }
///
/// impl cable::Connection for Connection {
///     async fn connect(c: &Context) -> noolara::Result<Self> {
///         let id: i64 = c.session_get("user_id").ok_or(Error::Unauthorized)?;
///         Ok(Connection { user: User::find(c.db()?, id).await? })
///     }
///
///     // For `app.cable().disconnect(&user)`.
///     fn identifier(&self) -> String {
///         self.user.dom_id()
///     }
/// }
///
/// # #[derive(Default)]
/// # struct InboxChannel;
/// impl Channel for InboxChannel {
///     async fn subscribed(&mut self, sub: &Subscription) -> noolara::Result<()> {
///         sub.stream_for(&sub.connection::<Connection>()?.user);
///         Ok(())
///     }
/// }
/// # fn f(app: Application) -> Application {
/// app.cable_connection::<Connection>().channel::<InboxChannel>()
/// # }
/// ```
pub trait Connection: Send + Sync + Sized + 'static {
    /// Find out who it is. If it's nobody that you want to talk to, return an error such as
    /// [`Error::Unauthorized`].
    fn connect(c: &Context) -> impl Future<Output = Result<Self>> + Send;

    /// What [`Cable::disconnect`](super::Cable::disconnect) finds the connection by.
    fn identifier(&self) -> String {
        String::new()
    }

    /// Runs before each message of the client and whatever else channels do, for example to set
    /// [`current`](crate::support::current) values. An error skips it.
    fn before_command(&self) -> impl Future<Output = Result<()>> + Send {
        async { Ok(()) }
    }

    fn disconnected(&self) -> impl Future<Output = ()> + Send {
        async {}
    }
}

/// The connection of apps that have none of their own.
pub(super) struct Anybody;

impl Connection for Anybody {
    async fn connect(_c: &Context) -> Result<Self> {
        Ok(Anybody)
    }
}

/// A [`Connection`] of any type.
pub(super) trait Connected: Send + Sync {
    fn as_any(&self) -> &dyn Any;
    fn identifier(&self) -> String;
    fn before_command(&self) -> BoxFuture<'_, Result<()>>;
    fn disconnected(&self) -> BoxFuture<'_, ()>;
}

impl<C: Connection> Connected for C {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn identifier(&self) -> String {
        C::identifier(self)
    }

    fn before_command(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(C::before_command(self))
    }

    fn disconnected(&self) -> BoxFuture<'_, ()> {
        Box::pin(C::disconnected(self))
    }
}

pub(super) type Connect = fn(&Context) -> BoxFuture<'_, Result<Arc<dyn Connected>>>;

pub(super) fn connect<C: Connection>(c: &Context) -> BoxFuture<'_, Result<Arc<dyn Connected>>> {
    Box::pin(async move { Ok(Arc::new(C::connect(c).await?) as Arc<dyn Connected>) })
}

/// Why a connection has to end.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum End {
    /// [`Connection::connect`] doesn't want it.
    Unauthorized,
    /// [`Connection::connect`] couldn't do its work.
    Failed,
    /// [`Cable::disconnect`](super::Cable::disconnect)
    Remote { reconnect: bool },
    /// The server stops, and probably another one starts.
    Restart,
    /// The client doesn't read as fast as it's sent messages.
    TooSlow,
    /// There is nobody at the other end.
    Gone,
}

impl End {
    pub fn reason(self) -> &'static str {
        match self {
            End::Unauthorized => "unauthorized",
            End::Failed => "server_error",
            End::Remote { .. } => "remote",
            End::Restart => "server_restart",
            End::TooSlow => "too_slow",
            End::Gone => "gone",
        }
    }

    /// What to tell the client, if it's still listening.
    pub fn frame(self) -> Option<String> {
        let reconnect = !matches!(self, End::Unauthorized | End::Remote { reconnect: false });
        let frame = json!({ "type": "disconnect", "reason": self.reason(), "reconnect": reconnect });
        (!matches!(self, End::TooSlow | End::Gone)).then(|| frame.to_string())
    }
}

/// Something to do for a connection, one after the other.
pub(crate) enum Command {
    /// What the client has sent.
    Frame(String),
    /// It's time for [`Subscription::periodically`].
    Timer { id: u64, action: String, done: oneshot::Sender<()> },
    /// Tell when everything before this is done.
    Wait(oneshot::Sender<()>),
}

/// What whoever has the socket needs: where to put the messages of the client, and where to get
/// those for it. The connection ends when this is dropped.
pub(crate) struct Link {
    pub commands: mpsc::Sender<Command>,
    pub frames: Frames,
    ending: Ending,
}

impl Link {
    /// Wait until the connection has to end.
    pub fn ended(&self) -> impl Future<Output = End> + Send + use<> {
        let ending = self.ending.clone();
        async move { ending.reached().await }
    }

    /// End the connection, and wait until the channels know about it.
    pub async fn hang_up(&mut self) {
        self.ending.set(End::Gone);
        while self.frames.next().await.is_some() {}
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.ending.set(End::Gone);
    }
}

/// Start to talk to a client that has sent this request.
pub(crate) fn open(c: Context) -> Link {
    let (commands, queue) = mpsc::channel(BACKLOG);
    let (app, ending) = (c.app().clone(), Ending::new());
    let (outbox, frames) = Outbox::new(ending.clone());
    let talk = Talk { id: next_id(), commands: commands.downgrade(), outbox, subscriptions: HashMap::new(), c };
    let (id, region) = (Arc::from(talk.c.request_id()), talk.c.region());
    tokio::spawn(app.scope_for(Some(id), Some(region), talk.run(queue)));
    Link { commands, frames, ending }
}

/// The server's part of the conversation.
struct Talk {
    id: u64,
    c: Context,
    outbox: Outbox,
    commands: mpsc::WeakSender<Command>,
    /// By their identifiers.
    subscriptions: HashMap<String, (Box<dyn AnyChannel>, Subscription)>,
}

impl Talk {
    async fn run(mut self, mut queue: mpsc::Receiver<Command>) {
        let app = self.c.app().clone();
        let cable = app.cable();
        let fault = |what: &str, error: &Error| fault(Some(app.clone()), "cable", format!("[ActionCable] {what}"), error);
        current::add_context("request_id", self.c.request_id().into());
        let connection = match catch_panic((cable.connect)(&self.c)).await {
            Ok(connection) => connection,
            Err(error) if error.status() < 500 => {
                log::info!("[ActionCable] refused a connection: {error}");
                return self.outbox.ending.set(End::Unauthorized);
            }
            Err(error) => {
                fault("a connection could not be opened", &error);
                return self.outbox.ending.set(End::Failed);
            }
        };
        let _counted = cable.count_connection();
        let remote = Some(connection.identifier()).filter(|name| !name.is_empty()).map(|name| super::remote_stream(&name));
        if let Some(stream) = &remote {
            cable.hub.listen(stream, self.id, Listener::Connection(self.outbox.ending.clone()));
            if let Err(error) = cable.listen_to_others().await {
                fault("this connection can't be ended by other processes", &error);
            }
        }
        self.outbox.send(json!({ "type": "welcome" }).to_string());

        let ending = self.outbox.ending.clone();
        loop {
            let command = tokio::select! {
                biased;
                _ = ending.reached() => break,
                command = queue.recv() => command,
            };
            let command = match command {
                Some(Command::Wait(done)) => {
                    let _ = done.send(());
                    continue;
                }
                Some(command) => command,
                None => break,
            };
            // As for requests, each starts without `current` values.
            let (id, region) = (Arc::from(self.c.request_id()), self.c.region());
            let work = async {
                current::add_context("request_id", self.c.request_id().into());
                let work = async {
                    connection.before_command().await?;
                    self.obey(&app, &connection, command).await
                };
                match catch_panic(work).await {
                    Ok(()) => {}
                    Err(error) if error.status() < 500 => log::warn!("[ActionCable] {error}"),
                    Err(error) => fault("a message could not be handled", &error),
                }
            };
            app.scope_for(Some(id), Some(region), work).await;
        }

        if let Some(stream) = &remote {
            cable.hub.stop(stream, self.id);
        }
        for (mut channel, subscription) in std::mem::take(&mut self.subscriptions).into_values() {
            leave(&mut *channel, &subscription).await;
        }
        let farewell = async {
            connection.disconnected().await;
            Ok(())
        };
        if let Err(error) = catch_panic(farewell).await {
            fault("after the end of a connection", &error);
        }
        log::info!("Finished \"{}\" [WebSocket] for {}", self.c.path(), self.c.remote_ip());
    }

    async fn obey(&mut self, app: &App, connection: &Arc<dyn Connected>, command: Command) -> Result<()> {
        let text = match command {
            Command::Timer { id, action, done: _done } => {
                let found = self.subscriptions.values_mut().find(|(_, subscription)| subscription.line.id == id);
                let Some((channel, subscription)) = found else { return Ok(()) };
                return channel.perform(subscription, &action, Params::new()).await;
            }
            Command::Frame(text) => text,
            Command::Wait(_) => return Ok(()),
        };
        let frame: Value = serde_json::from_str(&text).map_err(|e| Error::BadRequest(format!("a message isn't JSON: {e}")))?;
        let identifier = frame["identifier"].as_str().unwrap_or_default();
        match frame["command"].as_str().unwrap_or_default() {
            "subscribe" => self.subscribe(app, connection, identifier).await,
            "unsubscribe" => {
                if let Some((mut channel, subscription)) = self.subscriptions.remove(identifier) {
                    leave(&mut *channel, &subscription).await;
                }
                Ok(())
            }
            "message" => {
                let (channel, subscription) = self
                    .subscriptions
                    .get_mut(identifier)
                    .ok_or_else(|| Error::BadRequest(format!("there is no subscription {identifier}")))?;
                let data = match &frame["data"] {
                    Value::String(json) => serde_json::from_str(json)?,
                    data => data.clone(),
                };
                let Value::Object(mut data) = data else {
                    return Err(Error::BadRequest(format!("{}: only objects can be sent", subscription.channel)));
                };
                let action = data.remove("action").and_then(|action| action.as_str().map(String::from));
                let (action, data) = (action.unwrap_or_else(|| "receive".into()), Params::from_map(data));
                let (params, started) = (data.filtered(&app.config().security.filter_parameters), Instant::now());
                log::info!("[ActionCable] {}#{action} {params}", subscription.channel);
                current::add_context("channel", subscription.channel.as_str().into());
                current::add_context("action", action.as_str().into());
                let done = channel.perform(subscription, &action, data).await;
                monitoring::publish(
                    "perform_action.cable",
                    started,
                    done.as_ref().err(),
                    || json!({ "channel": subscription.channel, "action": action, "params": params }),
                );
                done
            }
            other => Err(Error::BadRequest(format!("there is no command {other:?}"))),
        }
    }

    async fn subscribe(&mut self, app: &App, connection: &Arc<dyn Connected>, identifier: &str) -> Result<()> {
        let line = Line::new(identifier, self.outbox.clone());
        if self.subscriptions.contains_key(identifier) {
            // The page has done it twice, and would ask again and again without an answer.
            line.confirm();
            return Ok(());
        }
        let refused = |line: &Line, error: Error| {
            line.reject();
            Err(error)
        };
        let Ok(Value::Object(mut params)) = serde_json::from_str(identifier) else {
            return refused(&line, Error::BadRequest(format!("{identifier:?} doesn't name a channel")));
        };
        let name = params.remove("channel").and_then(|name| name.as_str().map(String::from)).unwrap_or_default();
        let cable = app.cable();
        let Some(new_channel) = cable.channels.get(&name) else {
            return refused(&line, Error::BadRequest(format!("there is no channel {name:?}, or the app doesn't know it")));
        };
        let mut channel = new_channel();
        let about = (name, Params::from_map(params));
        let subscription = Subscription::new(self.c.clone(), connection.clone(), about, cable.hub.clone(), line, self.commands.clone());
        current::add_context("channel", subscription.channel.as_str().into());
        let (params, started) = (subscription.params.filtered(&app.config().security.filter_parameters), Instant::now());
        let work = async {
            channel.subscribed(&subscription).await?;
            cable.listen_to_others().await
        };
        let done = catch_panic(work).await;
        monitoring::publish(
            "subscribe.cable",
            started,
            done.as_ref().err(),
            || json!({ "channel": subscription.channel, "params": params }),
        );
        if let Err(error) = done {
            subscription.end();
            return refused(&subscription.line, error);
        }
        log::info!("[ActionCable] {} is subscribed {params}", subscription.channel);
        subscription.line.confirm();
        self.subscriptions.insert(identifier.to_string(), (channel, subscription));
        Ok(())
    }
}

async fn leave(channel: &mut dyn AnyChannel, subscription: &Subscription) {
    subscription.end();
    let farewell = async {
        channel.unsubscribed(subscription).await;
        Ok(())
    };
    if let Err(error) = catch_panic(farewell).await {
        fault(Some(subscription.app().clone()), "cable", format!("[ActionCable] {}", subscription.channel), &error);
    }
}
