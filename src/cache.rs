//! `Rails.cache`: a key/value cache with expiry (`MemoryStore`, `NullStore`) and
//! the `fetch` read-through pattern, plus the in-memory store behind `rate_limit`.

use crate::error::Result;
use crate::support::time::instant;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// A cache backend.
pub trait CacheStore: Send + Sync {
    fn read(&self, key: &str) -> Option<Value>;
    fn write(&self, key: &str, value: Value, ttl: Option<Duration>);
    fn delete(&self, key: &str) -> bool;
    fn clear(&self);
    /// Atomically add `by` to an integer entry (creating it), returning the new value.
    fn increment(&self, key: &str, by: i64, ttl: Option<Duration>) -> i64;
}

struct Entry {
    value: Value,
    expires: Option<Instant>,
    /// When it was last used, in ticks of the store's clock.
    used: u64,
}

#[derive(Default)]
struct Entries {
    map: HashMap<String, Entry>,
    clock: u64,
}

impl Entries {
    /// The entry, unless it has expired.
    fn get(&mut self, key: &str, now: Instant) -> Option<&mut Entry> {
        if self.map.get(key)?.expires.is_some_and(|time| time <= now) {
            self.map.remove(key);
            return None;
        }
        self.clock += 1;
        let entry = self.map.get_mut(key)?;
        entry.used = self.clock;
        Some(entry)
    }

    fn insert(&mut self, key: &str, value: Value, expires: Option<Instant>, max: usize) {
        if self.map.len() >= max && !self.map.contains_key(key) {
            self.make_room(max);
        }
        self.clock += 1;
        self.map.insert(key.to_string(), Entry { value, expires, used: self.clock });
    }

    /// Drop what has expired. If that isn't enough, drop an eighth of the entries, those not used
    /// for the longest time: more than one, so that this isn't needed for every new entry.
    fn make_room(&mut self, max: usize) {
        let now = instant();
        self.map.retain(|_, entry| entry.expires.is_none_or(|time| time > now));
        if self.map.len() < max {
            return;
        }
        let surplus = self.map.len() - max + max.div_ceil(8);
        let mut used: Vec<u64> = self.map.values().map(|entry| entry.used).collect();
        let (_, newest_to_drop, _) = used.select_nth_unstable(surplus - 1);
        let newest_to_drop = *newest_to_drop;
        self.map.retain(|_, entry| entry.used > newest_to_drop);
    }
}

/// In-process store that forgets what wasn't used for the longest time
/// (`ActiveSupport::Cache::MemoryStore`).
pub struct MemoryStore {
    entries: Mutex<Entries>,
    max_entries: usize,
}

impl MemoryStore {
    pub fn new(max_entries: usize) -> Self {
        MemoryStore { entries: Mutex::default(), max_entries: max_entries.max(1) }
    }

    fn lock(&self) -> MutexGuard<'_, Entries> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Like [`CacheStore::increment`], and also how long the entry will stay.
    fn count(&self, key: &str, by: i64, ttl: Option<Duration>) -> (i64, Option<Duration>) {
        let mut entries = self.lock();
        let now = instant();
        if let Some(entry) = entries.get(key, now) {
            let count = entry.value.as_i64().unwrap_or(0).saturating_add(by);
            entry.value = count.into();
            return (count, entry.expires.map(|time| time - now));
        }
        entries.insert(key, by.into(), ttl.map(|ttl| now + ttl), self.max_entries);
        (by, ttl)
    }
}

impl CacheStore for MemoryStore {
    fn read(&self, key: &str) -> Option<Value> {
        self.lock().get(key, instant()).map(|entry| entry.value.clone())
    }

    fn write(&self, key: &str, value: Value, ttl: Option<Duration>) {
        self.lock().insert(key, value, ttl.map(|ttl| instant() + ttl), self.max_entries);
    }

    fn delete(&self, key: &str) -> bool {
        self.lock().map.remove(key).is_some()
    }

    fn clear(&self) {
        self.lock().map.clear();
    }

    fn increment(&self, key: &str, by: i64, ttl: Option<Duration>) -> i64 {
        self.count(key, by, ttl).0
    }
}

/// A store that never keeps anything (`NullStore`, the test default).
pub struct NullStore;

impl CacheStore for NullStore {
    fn read(&self, _key: &str) -> Option<Value> {
        None
    }
    fn write(&self, _key: &str, _value: Value, _ttl: Option<Duration>) {}
    fn delete(&self, _key: &str) -> bool {
        false
    }
    fn clear(&self) {}
    fn increment(&self, _key: &str, by: i64, _ttl: Option<Duration>) -> i64 {
        by
    }
}

/// Typed cache facade.
#[derive(Clone)]
pub struct Cache {
    store: Arc<dyn CacheStore>,
    namespace: Option<String>,
}

impl Cache {
    pub fn new(store: Arc<dyn CacheStore>) -> Self {
        Cache { store, namespace: None }
    }

    pub fn memory(max_entries: usize) -> Self {
        Self::new(Arc::new(MemoryStore::new(max_entries)))
    }

    pub fn null() -> Self {
        Self::new(Arc::new(NullStore))
    }

    /// Prefix every key (`namespace:`).
    pub fn with_namespace(mut self, ns: &str) -> Self {
        self.namespace = Some(ns.to_string());
        self
    }

    fn key(&self, key: &str) -> String {
        match &self.namespace {
            Some(ns) => format!("{ns}:{key}"),
            None => key.to_string(),
        }
    }

    pub fn read<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        self.store.read(&self.key(key)).and_then(|v| serde_json::from_value(v).ok())
    }

    pub fn write<T: Serialize>(&self, key: &str, value: &T, ttl: Option<Duration>) {
        if let Ok(v) = serde_json::to_value(value) {
            self.store.write(&self.key(key), v, ttl);
        }
    }

    pub fn exists(&self, key: &str) -> bool {
        self.store.read(&self.key(key)).is_some()
    }

    pub fn delete(&self, key: &str) -> bool {
        self.store.delete(&self.key(key))
    }

    pub fn clear(&self) {
        self.store.clear();
    }

    pub fn increment(&self, key: &str, by: i64, ttl: Option<Duration>) -> i64 {
        self.store.increment(&self.key(key), by, ttl)
    }

    /// `Rails.cache.fetch(key, expires_in:) { ... }` – return the cached value or
    /// compute, store and return it.
    pub async fn fetch<T, F, Fut>(&self, key: &str, ttl: Option<Duration>, compute: F) -> Result<T>
    where
        T: Serialize + DeserializeOwned,
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        if let Some(v) = self.read::<T>(key) {
            return Ok(v);
        }
        let v = compute().await?;
        self.write(key, &v, ttl);
        Ok(v)
    }
}

/// Fixed-window counter used by `Context::rate_limit` (always in memory, even when the
/// app cache is a `NullStore`).
pub struct RateLimiter {
    store: MemoryStore,
}

impl Default for RateLimiter {
    fn default() -> Self {
        RateLimiter { store: MemoryStore::new(100_000) }
    }
}

impl RateLimiter {
    /// Count a hit and return the number of hits in the current window.
    pub fn hit(&self, key: &str, window: chrono::Duration) -> u64 {
        self.hit_with_reset(key, window).0
    }

    /// The same, together with the time until the window ends.
    pub fn hit_with_reset(&self, key: &str, window: chrono::Duration) -> (u64, Duration) {
        let window = window.to_std().unwrap_or_default();
        let (count, left) = self.store.count(key, 1, Some(window));
        (count.max(0) as u64, left.unwrap_or(window))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn memory_store() {
        let c = Cache::memory(3).with_namespace("app");
        c.write("a", &1, None);
        assert_eq!(c.read::<i32>("a"), Some(1));
        c.write("b", &"x", Some(Duration::from_millis(20)));
        assert!(c.exists("b"));
        std::thread::sleep(Duration::from_millis(30));
        assert!(!c.exists("b"));
        let mut calls = 0;
        let v: i32 = c
            .fetch("f", None, || {
                calls += 1;
                async { Ok(41 + 1) }
            })
            .await
            .unwrap();
        assert_eq!(v, 42);
        let v: i32 = c.fetch("f", None, || async { Ok(0) }).await.unwrap();
        assert_eq!((v, calls), (42, 1));
        assert_eq!(c.increment("n", 2, None), 2);
        assert_eq!(c.increment("n", 3, None), 5);
        for i in 0..10 {
            c.write(&format!("k{i}"), &i, None);
        }
        assert!(c.read::<i32>("k9").is_some());
        let r = RateLimiter::default();
        assert_eq!(r.hit("x", chrono::Duration::seconds(10)), 1);
        assert_eq!(r.hit("x", chrono::Duration::seconds(10)), 2);
        assert!(Cache::null().read::<i32>("a").is_none());
    }

    #[test]
    fn what_is_not_used_is_forgotten_first() {
        let store = MemoryStore::new(16);
        for i in 0..16 {
            store.write(&i.to_string(), i.into(), None);
        }
        assert!(store.read("0").is_some());
        store.increment("counter", 1, None);
        let kept = |key: &str| store.read(key).is_some();
        assert!(kept("0") && !kept("1") && !kept("2") && kept("3") && kept("counter"));

        // Counters whose window is over must not pile up.
        let store = MemoryStore::new(100);
        for i in 0..10_000 {
            store.increment(&format!("client {i}"), 1, Some(Duration::ZERO));
        }
        assert!(store.lock().map.len() <= 100);
        assert_eq!(store.increment("client 9999", 1, Some(Duration::from_secs(9))), 1, "its window was over");
        assert_eq!(store.count("client 9999", 1, None).0, 2);
        assert!(store.count("client 9999", 0, None).1.unwrap() > Duration::from_secs(8));
    }
}
