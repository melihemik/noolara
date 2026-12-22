//! Files that are gone when the process ends.

use super::{FileInfo, Service, collect, missing};
use crate::error::Result;
use crate::http::Body;
use bytes::Bytes;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Mutex, MutexGuard};

/// The memory of the process, for tests.
#[derive(Default)]
pub struct Memory(Mutex<HashMap<String, Bytes>>);

impl Memory {
    fn files(&self) -> MutexGuard<'_, HashMap<String, Bytes>> {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn contains(&self, key: &str) -> bool {
        self.files().contains_key(key)
    }

    /// The keys of all files, in no particular order.
    pub fn keys(&self) -> Vec<String> {
        self.files().keys().cloned().collect()
    }
}

impl Service for Memory {
    async fn upload(&self, file: &FileInfo, content: Body) -> Result<()> {
        let content = collect(file, content).await?;
        self.files().insert(file.key.clone(), content);
        Ok(())
    }

    async fn download(&self, key: &str, range: Option<Range<u64>>) -> Result<Body> {
        let content = self.files().get(key).cloned().ok_or_else(|| missing(key))?;
        let size = content.len();
        let range = range.map_or(0..size, |range| (range.start as usize).min(size)..(range.end as usize).min(size));
        Ok(content.slice(range).into())
    }

    async fn delete(&self, key: &str) -> Result<()> {
        self.files().remove(key);
        Ok(())
    }

    async fn exists(&self, key: &str) -> Result<bool> {
        Ok(self.contains(key))
    }
}
