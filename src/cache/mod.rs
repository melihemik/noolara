//! What takes a while to make doesn't have to be made every time (`Rails.cache`).
//!
//! ```no_run
//! use noolara::prelude::*;
//!
//! # #[derive(Serialize, Deserialize)] struct Forecast;
//! # async fn ask_the_weather_service(city: &str) -> Result<Forecast> { Ok(Forecast) }
//! async fn show(c: Context) -> Result<Response> {
//!     let city: String = c.params().fetch("city")?;
//!     let forecast = c.cache().fetch(&format!("forecast/{city}"), 10.minutes(), || ask_the_weather_service(&city)).await?;
//!     c.json(&forecast)
//! }
//! ```
//!
//! Everything that serde can write as JSON and read again can be kept. The key has to say all that
//! makes a difference. For what is made of a record there is `post.cache_key()`, which changes with
//! its `updated_at`: then nobody has to delete anything, what is outdated isn't asked for any more.
//!
//! The cache is never needed. If it doesn't work, the log says so, and everything is made anew.
//!
//! # Stores
//!
//! `store` in the section `[cache]` of the settings says where things are kept:
//!
//! * `memory`, the default: in the server's memory. Nothing is faster, but every process has its
//!   own, which ends with it.
//! * `file`: in the directory `path`, which is `tmp/cache`, for all processes on a computer.
//! * `database`: in the table `noolara_cache_entries`, for all servers. What is written in a
//!   transaction belongs to it, and is gone if it fails.
//! * `null`: nowhere. That's how it is in tests.
//! * the name of another one from [`Application::cache_store`](crate::app::Application::cache_store).
//!
//! When there is more than `max_megabytes`, the oldest entries have to go, or in `memory` those that
//! weren't used for the longest time.
//!
//! Parts of pages, which templates keep with `cache`, are always in the memory of the server,
//! unless the store is `null`.

mod database;
mod file;
mod memory;

pub use database::DatabaseStore;
pub(crate) use database::migrations;
pub use file::FileStore;
pub use memory::MemoryStore;

use crate::config::Config;
use crate::error::{Error, Result};
use crate::monitoring::{self, ErrorReport};
use crate::record::{BoxFuture, Db};
use crate::security::sha256_hex;
use crate::support::time::now;
use chrono::Duration;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use std::collections::HashMap;
use std::fmt::Display;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Keys that are longer are shortened, because not every store takes them.
const MAX_KEY: usize = 250;

/// A number in a store after something was added to it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Count {
    pub value: i64,
    /// How long it will stay there.
    pub expires_in: Option<Duration>,
}

/// Where the entries of a [`Cache`] are (`ActiveSupport::Cache::Store`).
///
/// noolara has [some](self#stores). For another one implement this, and give it a name with
/// [`Application::cache_store`](crate::app::Application::cache_store). Keys have 250 bytes at most.
pub trait CacheStore: Send + Sync + 'static {
    /// The values of these keys, in the same order. `None` for those that aren't there, or not any
    /// more.
    fn read(&self, keys: &[String]) -> impl Future<Output = Result<Vec<Option<String>>>> + Send;

    /// Keep these values for some time. Without a limit they stay as long as there is room.
    fn write(&self, entries: Vec<(String, String)>, expires_in: Option<Duration>) -> impl Future<Output = Result<()>> + Send;

    /// Returns how many there were.
    fn delete(&self, keys: &[String]) -> impl Future<Output = Result<u64>> + Send;

    /// Add to a number, so that nothing gets lost when several do so at the same time. If there is
    /// none, it begins with 0, and stays for `expires_in`.
    fn increment(&self, key: &str, by: i64, expires_in: Option<Duration>) -> impl Future<Output = Result<Count>> + Send;

    /// Delete everything.
    fn clear(&self) -> impl Future<Output = Result<()>> + Send;
}

/// Any store.
trait AnyStore: Send + Sync {
    fn read<'a>(&'a self, keys: &'a [String]) -> BoxFuture<'a, Result<Vec<Option<String>>>>;
    fn write(&self, entries: Vec<(String, String)>, expires_in: Option<Duration>) -> BoxFuture<'_, Result<()>>;
    fn delete<'a>(&'a self, keys: &'a [String]) -> BoxFuture<'a, Result<u64>>;
    fn increment<'a>(&'a self, key: &'a str, by: i64, expires_in: Option<Duration>) -> BoxFuture<'a, Result<Count>>;
    fn clear(&self) -> BoxFuture<'_, Result<()>>;
}

impl<S: CacheStore> AnyStore for S {
    fn read<'a>(&'a self, keys: &'a [String]) -> BoxFuture<'a, Result<Vec<Option<String>>>> {
        Box::pin(CacheStore::read(self, keys))
    }
    fn write(&self, entries: Vec<(String, String)>, expires_in: Option<Duration>) -> BoxFuture<'_, Result<()>> {
        Box::pin(CacheStore::write(self, entries, expires_in))
    }
    fn delete<'a>(&'a self, keys: &'a [String]) -> BoxFuture<'a, Result<u64>> {
        Box::pin(CacheStore::delete(self, keys))
    }
    fn increment<'a>(&'a self, key: &'a str, by: i64, expires_in: Option<Duration>) -> BoxFuture<'a, Result<Count>> {
        Box::pin(CacheStore::increment(self, key, by, expires_in))
    }
    fn clear(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(CacheStore::clear(self))
    }
}

/// Keeps nothing (`ActiveSupport::Cache::NullStore`).
struct Nowhere;

impl CacheStore for Nowhere {
    async fn read(&self, keys: &[String]) -> Result<Vec<Option<String>>> {
        Ok(vec![None; keys.len()])
    }
    async fn write(&self, _: Vec<(String, String)>, _: Option<Duration>) -> Result<()> {
        Ok(())
    }
    async fn delete(&self, _: &[String]) -> Result<u64> {
        Ok(0)
    }
    async fn increment(&self, _: &str, by: i64, expires_in: Option<Duration>) -> Result<Count> {
        Ok(Count { value: by, expires_in })
    }
    async fn clear(&self) -> Result<()> {
        Ok(())
    }
}

/// Tells a store when to clean up: with the first thing that is written, and then after some time
/// or after a lot was written.
struct Cleaning {
    every: std::time::Duration,
    after_bytes: u64,
    last: Mutex<Option<(Instant, u64)>>,
}

impl Cleaning {
    fn new(every: std::time::Duration, after_bytes: u64) -> Self {
        Cleaning { every, after_bytes, last: Mutex::default() }
    }

    fn is_due(&self, written: u64) -> bool {
        let mut last = self.last.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let is_due = last.as_mut().is_none_or(|(time, bytes)| {
            *bytes = bytes.saturating_add(written);
            time.elapsed() >= self.every || *bytes >= self.after_bytes
        });
        if is_due {
            *last = Some((Instant::now(), 0));
        }
        is_due
    }
}

/// How long something stays in the cache: `10.minutes()`, or `None` for as long as there is room.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Expiry {
    fresh: Option<Duration>,
    stale: Option<Duration>,
}

impl Expiry {
    pub fn after(time: Duration) -> Self {
        Expiry { fresh: Some(time), stale: None }
    }

    /// When it has expired, the first one who asks makes a new one, and for this time the others
    /// get the old one instead of doing the same (`race_condition_ttl`):
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// use noolara::cache::Expiry;
    /// # async fn count_everything() -> Result<i64> { Ok(1) }
    /// # async fn f(c: Context) -> Result<()> {
    /// let expiry = Expiry::after(10.minutes()).stale_for(30.seconds());
    /// let statistics = c.cache().fetch("statistics", expiry, count_everything).await?;
    /// # Ok(()) }
    /// ```
    pub fn stale_for(self, time: Duration) -> Self {
        Expiry { stale: Some(time), ..self }
    }

    /// How long a store has to keep it.
    fn total(&self) -> Option<Duration> {
        self.fresh.map(|fresh| fresh + self.stale.unwrap_or_default())
    }
}

impl From<Duration> for Expiry {
    fn from(time: Duration) -> Self {
        Expiry::after(time)
    }
}

impl From<Option<Duration>> for Expiry {
    fn from(time: Option<Duration>) -> Self {
        Expiry { fresh: time, stale: None }
    }
}

/// What the store has for a value: JSON, and before that until when it's fresh, if it may get stale:
/// `~1767225600000~{"a":1}`.
fn write_entry(json: String, expiry: Expiry) -> String {
    match expiry {
        Expiry { fresh: Some(fresh), stale: Some(_) } => format!("~{}~{json}", (now() + fresh).timestamp_millis()),
        _ => json,
    }
}

/// The JSON of a value, and whether it's stale.
fn read_entry(entry: &str) -> (&str, bool) {
    let marked = entry.strip_prefix('~').and_then(|rest| rest.split_once('~'));
    let marked = marked.and_then(|(until, json)| Some((json, until.parse::<i64>().ok()? <= now().timestamp_millis())));
    marked.unwrap_or((entry, false))
}

/// The app does without the cache if it doesn't work.
pub(crate) fn go_on(error: &Error, problem: impl Display) {
    log::warn!("[Cache] {problem}: {error}");
    ErrorReport::new(error).source("cache").tell();
}

/// `c.cache()`, `app.cache()`: see [the module](self).
#[derive(Clone)]
pub struct Cache {
    store: Arc<dyn AnyStore>,
    /// Templates can't wait, so what they keep has to be at hand.
    fragments: Option<Arc<MemoryStore>>,
    namespace: Option<Arc<str>>,
}

impl Cache {
    pub fn new(store: impl CacheStore) -> Self {
        Cache { store: Arc::new(store), fragments: Some(Arc::default()), namespace: None }
    }

    /// In memory, 64 MB at most.
    pub fn memory() -> Self {
        Self::in_memory(MemoryStore::default())
    }

    fn in_memory(store: MemoryStore) -> Self {
        let store = Arc::new(store);
        Cache { store: store.clone(), fragments: Some(store), namespace: None }
    }

    /// One that keeps nothing.
    pub fn null() -> Self {
        Cache { store: Arc::new(Nowhere), fragments: None, namespace: None }
    }

    /// The one that the settings name.
    pub(crate) fn configured(config: &Config, db: Option<&Db>, own: &HashMap<String, Cache>) -> Result<Self> {
        let settings = &config.cache;
        let megabytes = |usual: u64| settings.max_megabytes.unwrap_or(usual).saturating_mul(1024 * 1024);
        if let Some(cache) = own.get(&settings.store) {
            return Ok(cache.clone());
        }
        Ok(match settings.store.as_str() {
            "memory" => Self::in_memory(MemoryStore::new(megabytes(64) as usize)),
            "file" => Self::new(FileStore::new(config.path(&settings.path), megabytes(1024))),
            "database" => {
                let missing = || Error::Config("cache.store = \"database\" needs a database: set database.url".into());
                Self::new(DatabaseStore::new(db.ok_or_else(missing)?, megabytes(256)))
            }
            "null" => Self::null(),
            other => {
                return Err(Error::Config(format!(
                    "cache.store: there is no {other:?}, only \"memory\", \"file\", \"database\" and \"null\", and what \
                     Application::cache_store adds"
                )));
            }
        })
    }

    /// A store for sessions in the database.
    pub(crate) fn sessions(db: &Db) -> Self {
        Cache { store: Arc::new(DatabaseStore::sessions(db)), fragments: None, namespace: None }
    }

    /// For what has to be somewhere: this one, or the memory if this one keeps nothing.
    pub(crate) fn or_memory(&self) -> Self {
        if self.fragments.is_some() { self.clone() } else { Self::memory() }
    }

    /// For parts of pages, unless nothing is kept.
    pub(crate) fn fragments(&self) -> Option<Arc<MemoryStore>> {
        self.fragments.clone()
    }

    /// The same store, but all keys begin with a name, so that they are none of others.
    pub fn with_namespace(&self, name: &str) -> Self {
        let name = self.namespace.as_ref().map_or_else(|| name.to_string(), |outer| format!("{outer}:{name}"));
        Cache { namespace: Some(name.into()), ..self.clone() }
    }

    fn key(&self, key: &str) -> String {
        let key = self.namespace.as_ref().map_or_else(|| key.to_string(), |name| format!("{name}:{key}"));
        if key.len() <= MAX_KEY {
            return key;
        }
        let start: String = key.chars().take(40).collect();
        format!("{start}…{}", sha256_hex(key))
    }

    /// The value of a key, or why it can't be read.
    pub(crate) async fn try_read<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        let entry = self.store.read(&[self.key(key)]).await?.pop().flatten();
        Ok(entry.and_then(|entry| serde_json::from_str(read_entry(&entry).0).ok()))
    }

    pub(crate) async fn try_write<T: Serialize>(&self, key: &str, value: &T, expires_in: Duration) -> Result<()> {
        self.store.write(vec![(self.key(key), serde_json::to_string(value)?)], Some(expires_in)).await
    }

    pub(crate) async fn try_delete(&self, key: &str) -> Result<()> {
        self.store.delete(&[self.key(key)]).await.map(|_| ())
    }

    async fn entries(&self, keys: &[String]) -> Vec<Option<String>> {
        let started = Instant::now();
        let entries = self.store.read(keys).await;
        monitoring::publish("read.cache", started, entries.as_ref().err(), || {
            let hits = entries.iter().flatten().filter(|entry| entry.is_some()).count();
            json!({ "keys": keys, "hits": hits })
        });
        let entries = entries.unwrap_or_else(|error| {
            go_on(&error, format!("{} can't be read", keys.join(", ")));
            Vec::new()
        });
        let missing = keys.len().saturating_sub(entries.len());
        entries.into_iter().chain(std::iter::repeat_n(None, missing)).collect()
    }

    async fn put(&self, entries: Vec<(String, String)>, expires_in: Option<Duration>) {
        if entries.is_empty() {
            return;
        }
        let (started, keys) = (Instant::now(), entries.iter().map(|(key, _)| key.clone()).collect::<Vec<String>>());
        let written = self.store.write(entries, expires_in).await;
        monitoring::publish("write.cache", started, written.as_ref().err(), || json!({ "keys": keys }));
        if let Err(error) = written {
            go_on(&error, format!("{} can't be written", keys.join(", ")));
        }
    }

    /// `None` if there is nothing, or something else than a `T`: maybe an older version of the
    /// program has written it.
    pub async fn read<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        self.read_multi(&[key]).await.pop().flatten()
    }

    /// The values of several keys, in the same order.
    pub async fn read_multi<T: DeserializeOwned>(&self, keys: &[impl AsRef<str>]) -> Vec<Option<T>> {
        let keys: Vec<String> = keys.iter().map(|key| self.key(key.as_ref())).collect();
        self.entries(&keys).await.iter().map(|entry| serde_json::from_str(read_entry(entry.as_deref()?).0).ok()).collect()
    }

    /// Whether there is something.
    pub async fn exists(&self, key: &str) -> bool {
        self.entries(&[self.key(key)]).await.iter().any(Option::is_some)
    }

    pub async fn write<T: Serialize + ?Sized>(&self, key: &str, value: &T, expiry: impl Into<Expiry>) {
        self.write_multi([(key, value)], expiry).await;
    }

    pub async fn write_multi<'a, K, T>(&self, values: impl IntoIterator<Item = (K, &'a T)>, expiry: impl Into<Expiry>)
    where
        K: AsRef<str>,
        T: Serialize + ?Sized + 'a,
    {
        let expiry = expiry.into();
        let entry = |(key, value): (K, &T)| match serde_json::to_string(value) {
            Ok(json) => Some((self.key(key.as_ref()), write_entry(json, expiry))),
            Err(error) => {
                go_on(&error.into(), format!("{} can't be written", key.as_ref()));
                None
            }
        };
        let entries = values.into_iter().filter_map(entry).collect();
        self.put(entries, expiry.total()).await;
    }

    /// Returns whether there was something.
    pub async fn delete(&self, key: &str) -> bool {
        self.delete_multi(&[key]).await > 0
    }

    /// Returns how many there were.
    pub async fn delete_multi(&self, keys: &[impl AsRef<str>]) -> u64 {
        let (started, keys) = (Instant::now(), keys.iter().map(|key| self.key(key.as_ref())).collect::<Vec<String>>());
        let deleted = self.store.delete(&keys).await;
        monitoring::publish("delete.cache", started, deleted.as_ref().err(), || json!({ "keys": keys }));
        deleted.unwrap_or_else(|error| {
            go_on(&error, format!("{} can't be deleted", keys.join(", ")));
            0
        })
    }

    /// Delete everything, whoever it belongs to. Of the parts of pages, those that other processes
    /// keep stay.
    pub async fn clear(&self) -> Result<()> {
        if let Some(fragments) = &self.fragments {
            fragments.empty();
        }
        self.store.clear().await
    }

    /// Add to a number and get the result. If there is none, it begins with 0, and stays for the
    /// time given: `cache.increment("visits", 1, 1.days())`.
    pub async fn increment(&self, key: &str, by: i64, expires_in: impl Into<Option<Duration>>) -> Result<i64> {
        let started = Instant::now();
        let count = self.count(key, by, expires_in.into()).await;
        monitoring::publish("increment.cache", started, count.as_ref().err(), || json!({ "key": self.key(key), "by": by }));
        Ok(count?.value)
    }

    pub async fn decrement(&self, key: &str, by: i64, expires_in: impl Into<Option<Duration>>) -> Result<i64> {
        self.increment(key, -by, expires_in).await
    }

    pub(crate) async fn count(&self, key: &str, by: i64, expires_in: Option<Duration>) -> Result<Count> {
        self.store.increment(&self.key(key), by, expires_in).await
    }

    /// What is in the cache, or else what the function makes, which is in the cache from then on.
    /// Errors aren't kept.
    pub async fn fetch<T, F, Fut>(&self, key: &str, expiry: impl Into<Expiry>, make: F) -> Result<T>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        let mut make = Some(make);
        let value = self.fetch_multi([key], |key| key.to_string(), expiry, |_| make.take().expect("one key, one value")()).await?.pop();
        Ok(value.expect("one key, one value"))
    }

    /// The same for many things at once, without asking the store for each of them:
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # #[derive(Model, Debug, Clone, Default)] struct Post { id: Id, body: String }
    /// # impl Model for Post {}
    /// # async fn summary(post: &Post) -> Result<String> { Ok(post.body.clone()) }
    /// # async fn f(c: Context) -> Result<()> {
    /// let posts = Post::all(c.db()?).await?;
    /// let summaries = c.cache().fetch_multi(&posts, |post| format!("{}/summary", post.cache_key()), 1.days(), summary).await?;
    /// # Ok(()) }
    /// ```
    pub async fn fetch_multi<K, T, F, Fut>(
        &self,
        items: impl IntoIterator<Item = K>,
        key: impl Fn(&K) -> String,
        expiry: impl Into<Expiry>,
        mut make: F,
    ) -> Result<Vec<T>>
    where
        T: Serialize + DeserializeOwned,
        F: FnMut(K) -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        let expiry = expiry.into();
        let items: Vec<K> = items.into_iter().collect();
        let keys: Vec<String> = items.iter().map(|item| self.key(&key(item))).collect();
        let (mut values, mut stale) = (Vec::with_capacity(items.len()), Vec::new());
        for (key, entry) in keys.iter().zip(self.entries(&keys).await) {
            let Some((json, is_stale)) = entry.as_deref().map(read_entry) else {
                values.push(None);
                continue;
            };
            let value: Option<T> = serde_json::from_str(json).ok();
            if is_stale && value.is_some() {
                stale.push((key.clone(), json.to_string()));
            }
            values.push(value.filter(|_| !is_stale));
        }
        // The others get the old ones until the new ones are there.
        self.put(stale, expiry.stale).await;

        let mut made = Vec::with_capacity(items.len());
        let mut new = Vec::new();
        for ((item, key), value) in items.into_iter().zip(keys).zip(values) {
            made.push(match value {
                Some(value) => value,
                None => {
                    let started = Instant::now();
                    let value = make(item).await;
                    monitoring::publish("generate.cache", started, value.as_ref().err(), || json!({ "key": key }));
                    let value = value?;
                    match serde_json::to_string(&value) {
                        Ok(json) => new.push((key, write_entry(json, expiry))),
                        Err(error) => go_on(&error.into(), format!("{key} can't be written")),
                    }
                    value
                }
            });
        }
        self.put(new, expiry.total()).await;
        Ok(made)
    }
}
