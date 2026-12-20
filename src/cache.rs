//! `Rails.cache`: a key/value cache with expiry (`MemoryStore`, `NullStore`) and
//! the `fetch` read-through pattern, plus the in-memory store behind `rate_limit`.

use crate::error::Result;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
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
}

/// In-process LRU-ish store (`ActiveSupport::Cache::MemoryStore`).
pub struct MemoryStore {
    map: Mutex<HashMap<String, Entry>>,
    max_entries: usize,
}

impl MemoryStore {
    pub fn new(max_entries: usize) -> Self {
        MemoryStore { map: Mutex::new(HashMap::new()), max_entries: max_entries.max(1) }
    }

    fn prune(map: &mut HashMap<String, Entry>, max: usize) {
        let now = Instant::now();
        map.retain(|_, e| e.expires.map(|t| t > now).unwrap_or(true));
        if map.len() >= max {
            // Evict the entries closest to expiry (or arbitrary ones) until we have room.
            let mut keys: Vec<(String, Option<Instant>)> = map.iter().map(|(k, e)| (k.clone(), e.expires)).collect();
            keys.sort_by_key(|(_, e)| e.unwrap_or(now + Duration::from_secs(u32::MAX as u64)));
            for (k, _) in keys.into_iter().take(map.len() + 1 - max) {
                map.remove(&k);
            }
        }
    }
}

impl CacheStore for MemoryStore {
    fn read(&self, key: &str) -> Option<Value> {
        let mut map = self.map.lock().unwrap();
        match map.get(key) {
            Some(e) if e.expires.map(|t| t <= Instant::now()).unwrap_or(false) => {
                map.remove(key);
                None
            }
            Some(e) => Some(e.value.clone()),
            None => None,
        }
    }

    fn write(&self, key: &str, value: Value, ttl: Option<Duration>) {
        let mut map = self.map.lock().unwrap();
        if !map.contains_key(key) && map.len() >= self.max_entries {
            Self::prune(&mut map, self.max_entries);
        }
        map.insert(key.to_string(), Entry { value, expires: ttl.map(|d| Instant::now() + d) });
    }

    fn delete(&self, key: &str) -> bool {
        self.map.lock().unwrap().remove(key).is_some()
    }

    fn clear(&self) {
        self.map.lock().unwrap().clear();
    }

    fn increment(&self, key: &str, by: i64, ttl: Option<Duration>) -> i64 {
        let mut map = self.map.lock().unwrap();
        let now = Instant::now();
        let entry = map.entry(key.to_string()).or_insert(Entry { value: Value::from(0), expires: ttl.map(|d| now + d) });
        if entry.expires.map(|t| t <= now).unwrap_or(false) {
            *entry = Entry { value: Value::from(0), expires: ttl.map(|d| now + d) };
        }
        let n = entry.value.as_i64().unwrap_or(0) + by;
        entry.value = Value::from(n);
        n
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
        self.store.increment(key, 1, window.to_std().ok()).max(0) as u64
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
}
