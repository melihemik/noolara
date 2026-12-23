//! Entries in the memory of the process.

use super::{CacheStore, Count};
use crate::error::Result;
use crate::support::time::instant;
use chrono::Duration;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

/// What an entry takes besides its key and its value, roughly.
const OVERHEAD: usize = 100;

struct Entry {
    value: Arc<str>,
    expires: Option<Instant>,
    /// When it was last used, in ticks of the store's clock.
    used: u64,
}

impl Entry {
    fn has_expired(&self, now: Instant) -> bool {
        self.expires.is_some_and(|time| time <= now)
    }
}

fn size(key: &str, value: &str) -> usize {
    key.len() + value.len() + OVERHEAD
}

#[derive(Default)]
struct Entries {
    map: HashMap<String, Entry>,
    bytes: usize,
    clock: u64,
}

impl Entries {
    fn remove(&mut self, key: &str) -> Option<Entry> {
        let entry = self.map.remove(key)?;
        self.bytes -= size(key, &entry.value);
        Some(entry)
    }

    /// The entry, unless it has expired.
    fn get(&mut self, key: &str, now: Instant) -> Option<&mut Entry> {
        if self.map.get(key)?.has_expired(now) {
            self.remove(key);
            return None;
        }
        self.clock += 1;
        let entry = self.map.get_mut(key)?;
        entry.used = self.clock;
        Some(entry)
    }

    fn insert(&mut self, key: String, value: Arc<str>, expires: Option<Instant>, max: usize) {
        self.remove(&key);
        let size = size(&key, &value);
        if size > max {
            return;
        }
        if self.bytes + size > max {
            self.make_room(size, max);
        }
        self.clock += 1;
        self.bytes += size;
        self.map.insert(key, Entry { value, expires, used: self.clock });
    }

    fn retain(&mut self, keep: impl Fn(&Entry) -> bool) {
        let bytes = &mut self.bytes;
        self.map.retain(|key, entry| {
            let stays = keep(entry);
            if !stays {
                *bytes -= size(key, &entry.value);
            }
            stays
        });
    }

    /// Drop what has expired. If that isn't enough, drop those that weren't used for the longest
    /// time: an eighth of all, so that this isn't needed for every new entry.
    fn make_room(&mut self, needed: usize, max: usize) {
        let now = instant();
        self.retain(|entry| !entry.has_expired(now));
        if self.bytes + needed <= max {
            return;
        }
        let mut surplus = (self.bytes + needed - max).max(max / 8);
        let mut used: Vec<(u64, usize)> = self.map.iter().map(|(key, entry)| (entry.used, size(key, &entry.value))).collect();
        used.sort_unstable();
        let mut newest_to_drop = 0;
        for (time, size) in used {
            newest_to_drop = time;
            if size >= surplus {
                break;
            }
            surplus -= size;
        }
        self.retain(|entry| entry.used > newest_to_drop);
    }
}

/// Keeps entries in memory, and forgets those that weren't used for the longest time when there is
/// no more room (`ActiveSupport::Cache::MemoryStore`).
pub struct MemoryStore {
    entries: Mutex<Entries>,
    max_bytes: usize,
}

impl Default for MemoryStore {
    /// 64 MB
    fn default() -> Self {
        Self::new(64 * 1024 * 1024)
    }
}

/// The time after this one, if there is one: `None` is never.
fn after(now: Instant, time: Option<Duration>) -> Option<Instant> {
    now.checked_add(time?.to_std().unwrap_or_default())
}

impl MemoryStore {
    pub fn new(max_bytes: usize) -> Self {
        MemoryStore { entries: Mutex::default(), max_bytes }
    }

    fn lock(&self) -> MutexGuard<'_, Entries> {
        self.entries.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn get(&self, key: &str) -> Option<Arc<str>> {
        self.lock().get(key, instant()).map(|entry| entry.value.clone())
    }

    pub(crate) fn put(&self, key: String, value: impl Into<Arc<str>>, expires_in: Option<Duration>) {
        self.lock().insert(key, value.into(), after(instant(), expires_in), self.max_bytes);
    }

    pub(super) fn empty(&self) {
        let mut entries = self.lock();
        (entries.map, entries.bytes) = (HashMap::new(), 0);
    }

    fn count(&self, key: &str, by: i64, expires_in: Option<Duration>) -> Count {
        let mut entries = self.lock();
        let now = instant();
        let (old, expires) = match entries.get(key, now) {
            Some(entry) => (entry.value.parse().unwrap_or(0), entry.expires),
            None => (0i64, after(now, expires_in)),
        };
        let value = old.saturating_add(by);
        entries.insert(key.to_string(), value.to_string().into(), expires, self.max_bytes);
        Count { value, expires_in: expires.map(|time| Duration::from_std(time - now).unwrap_or(Duration::MAX)) }
    }
}

impl CacheStore for MemoryStore {
    async fn read(&self, keys: &[String]) -> Result<Vec<Option<String>>> {
        Ok(keys.iter().map(|key| self.get(key).map(|value| value.to_string())).collect())
    }

    async fn write(&self, entries: Vec<(String, String)>, expires_in: Option<Duration>) -> Result<()> {
        entries.into_iter().for_each(|(key, value)| self.put(key, value, expires_in));
        Ok(())
    }

    async fn delete(&self, keys: &[String]) -> Result<u64> {
        let (mut entries, now) = (self.lock(), instant());
        Ok(keys.iter().filter_map(|key| entries.remove(key)).filter(|entry| !entry.has_expired(now)).count() as u64)
    }

    async fn increment(&self, key: &str, by: i64, expires_in: Option<Duration>) -> Result<Count> {
        Ok(self.count(key, by, expires_in))
    }

    async fn clear(&self) -> Result<()> {
        self.empty();
        Ok(())
    }
}

/// Both a store and the fragments of a [`Cache`](super::Cache) may be the same.
impl CacheStore for Arc<MemoryStore> {
    async fn read(&self, keys: &[String]) -> Result<Vec<Option<String>>> {
        CacheStore::read(&**self, keys).await
    }
    async fn write(&self, entries: Vec<(String, String)>, expires_in: Option<Duration>) -> Result<()> {
        CacheStore::write(&**self, entries, expires_in).await
    }
    async fn delete(&self, keys: &[String]) -> Result<u64> {
        CacheStore::delete(&**self, keys).await
    }
    async fn increment(&self, key: &str, by: i64, expires_in: Option<Duration>) -> Result<Count> {
        CacheStore::increment(&**self, key, by, expires_in).await
    }
    async fn clear(&self) -> Result<()> {
        CacheStore::clear(&**self).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_not_used_is_forgotten_first() {
        let store = MemoryStore::new(16 * (OVERHEAD + 12));
        let put = |key: &str| store.put(key.to_string(), "0123456789", None);
        (10..26).for_each(|i| put(&i.to_string()));
        assert!(store.get("10").is_some());
        put("26");
        let kept = |key: &str| store.get(key).is_some();
        assert!(kept("10") && !kept("11") && !kept("12") && kept("13") && kept("26"));

        // Something large makes room for itself, unless there will never be enough.
        store.put("large".into(), "x".repeat(4 * OVERHEAD), None);
        assert!(kept("large") && kept("26"));
        store.put("huge".into(), "x".repeat(17 * OVERHEAD), None);
        assert!(!kept("huge") && kept("large"));
        let entries = store.lock();
        assert_eq!(entries.bytes, entries.map.iter().map(|(key, entry)| size(key, &entry.value)).sum::<usize>());
        assert!(entries.bytes <= store.max_bytes);
    }

    #[test]
    fn counters_whose_time_is_over_do_not_pile_up() {
        let store = MemoryStore::new(100 * (OVERHEAD + 20));
        for i in 0..10_000 {
            store.count(&format!("client {i}"), 1, Some(Duration::zero()));
        }
        assert!(store.lock().map.len() <= 110);
        assert_eq!(store.count("client 9999", 1, Some(Duration::seconds(9))).value, 1, "its time was over");
        let count = store.count("client 9999", 1, None);
        assert!(count.value == 2 && count.expires_in.unwrap() > Duration::seconds(8), "{count:?}");
    }
}
