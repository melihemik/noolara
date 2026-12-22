//! Who listens to which streams in this process, and how messages get to them.

use super::connection::End;
use futures_util::FutureExt;
use serde_json::Value;
use std::cell::LazyCell;
use std::collections::{BTreeMap, HashMap};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::{mpsc, watch};

/// How many bytes may wait for a client before it's too slow to keep up. Many messages at once are
/// normal, for example when a transaction ends that has changed a lot.
const PATIENCE: usize = 4 << 20;

/// What it takes to keep a frame.
fn size_of(frame: &str) -> usize {
    frame.len() + 64
}

/// Changes a message for one subscription, or holds it back.
pub(super) type Filter = Arc<dyn Fn(Value) -> Option<Value> + Send + Sync>;

pub(super) fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Whether a connection has to end, and why.
#[derive(Clone)]
pub(super) struct Ending(watch::Sender<Option<End>>);

impl Ending {
    pub fn new() -> Self {
        Ending(watch::channel(None).0)
    }

    /// The first reason counts.
    pub fn set(&self, reason: End) {
        self.0.send_if_modified(|end| {
            let is_new = end.is_none();
            end.get_or_insert(reason);
            is_new
        });
    }

    /// Wait for it.
    pub async fn reached(&self) -> End {
        let mut end = self.0.subscribe();
        let end = end.wait_for(Option::is_some).await;
        end.ok().and_then(|end| *end).unwrap_or(End::Gone)
    }
}

/// The way out to a client.
#[derive(Clone)]
pub(super) struct Outbox {
    frames: mpsc::UnboundedSender<String>,
    waiting: Arc<AtomicUsize>,
    pub ending: Ending,
}

/// The other end of an [`Outbox`].
pub(crate) struct Frames {
    frames: mpsc::UnboundedReceiver<String>,
    waiting: Arc<AtomicUsize>,
}

impl Outbox {
    pub fn new(ending: Ending) -> (Self, Frames) {
        let (sender, frames) = mpsc::unbounded_channel();
        let waiting = Arc::<AtomicUsize>::default();
        (Outbox { frames: sender, waiting: waiting.clone(), ending }, Frames { frames, waiting })
    }

    pub fn send(&self, frame: String) {
        let size = size_of(&frame);
        if self.waiting.fetch_add(size, Ordering::Relaxed) + size > PATIENCE {
            return self.ending.set(End::TooSlow);
        }
        let _ = self.frames.send(frame);
    }
}

impl Frames {
    /// The next frame, or nothing when the connection has ended.
    pub async fn next(&mut self) -> Option<String> {
        let frame = self.frames.recv().await?;
        self.waiting.fetch_sub(size_of(&frame), Ordering::Relaxed);
        Some(frame)
    }

    /// A frame that is there already.
    pub fn try_next(&mut self) -> Option<String> {
        self.next().now_or_never().flatten()
    }
}

/// The way out to one subscription of a client.
pub(super) struct Line {
    pub id: u64,
    /// As it is in each frame: a string in JSON.
    identifier: String,
    /// What was sent before the subscription was confirmed, which only the confirmed get to see.
    held: Mutex<Option<Vec<String>>>,
    outbox: Outbox,
}

impl Line {
    pub fn new(identifier: &str, outbox: Outbox) -> Self {
        Line { id: next_id(), identifier: Value::from(identifier).to_string(), held: Mutex::new(Some(Vec::new())), outbox }
    }

    /// Send a message, which is JSON.
    pub fn send(&self, message: &str) {
        let frame = format!(r#"{{"identifier":{},"message":{message}}}"#, self.identifier);
        match lock(&self.held).as_mut() {
            Some(held) => {
                held.push(frame);
                if held.iter().map(|frame| size_of(frame)).sum::<usize>() > PATIENCE {
                    self.outbox.ending.set(End::TooSlow);
                }
            }
            None => self.outbox.send(frame),
        }
    }

    pub fn confirm(&self) {
        let mut held = lock(&self.held);
        self.outbox.send(self.about("confirm_subscription"));
        held.take().into_iter().flatten().for_each(|frame| self.outbox.send(frame));
    }

    pub fn reject(&self) {
        self.outbox.send(self.about("reject_subscription"));
    }

    fn about(&self, what: &str) -> String {
        format!(r#"{{"identifier":{},"type":"{what}"}}"#, self.identifier)
    }
}

#[derive(Clone)]
pub(super) enum Listener {
    Subscription(Arc<Line>, Option<Filter>),
    /// A connection that wants to know when it has to end.
    Connection(Ending),
}

/// A number that no other listener has.
pub(super) fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The listeners of each stream, in the order in which they came.
#[derive(Default)]
pub(super) struct Hub(Mutex<HashMap<String, BTreeMap<u64, Listener>>>);

impl Hub {
    pub fn listen(&self, stream: &str, id: u64, listener: Listener) {
        lock(&self.0).entry(stream.to_string()).or_default().insert(id, listener);
    }

    pub fn stop(&self, stream: &str, id: u64) {
        let mut streams = lock(&self.0);
        if let Some(listeners) = streams.get_mut(stream) {
            listeners.remove(&id);
            if listeners.is_empty() {
                streams.remove(stream);
            }
        }
    }

    /// Give a message, which is JSON, to all who listen.
    pub fn deliver(&self, stream: &str, message: &str) {
        // Filters may do as they like, even ask who listens.
        let listeners: Vec<Listener> = lock(&self.0).get(stream).into_iter().flat_map(BTreeMap::values).cloned().collect();
        let value = LazyCell::new(|| serde_json::from_str::<Value>(message).unwrap_or_default());
        for listener in listeners {
            match listener {
                Listener::Subscription(line, None) => line.send(message),
                Listener::Subscription(line, Some(filter)) => {
                    // A mistake in there isn't the problem of whoever has sent the message.
                    let changed = catch_unwind(AssertUnwindSafe(|| filter(value.clone())));
                    changed.ok().flatten().into_iter().for_each(|message| line.send(&message.to_string()));
                }
                Listener::Connection(ending) => ending.set(End::Remote { reconnect: message == "true" }),
            }
        }
    }

    pub fn listeners(&self, stream: &str) -> usize {
        lock(&self.0).get(stream).map_or(0, BTreeMap::len)
    }

    pub fn is_empty(&self) -> bool {
        lock(&self.0).is_empty()
    }
}
