//! Entries in files.

use super::{CacheStore, Cleaning, Count};
use crate::error::Result;
use crate::security::sha256_hex;
use crate::support::time::now;
use crate::support::{secure_random_hex, unblock};
use chrono::Duration;
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

/// How long it takes until a file that nobody finished is given up.
const ABANDONED: std::time::Duration = std::time::Duration::from_secs(3600);

/// Keeps entries in files, where all processes on a computer find them
/// (`ActiveSupport::Cache::FileStore`).
#[derive(Clone)]
pub struct FileStore {
    dir: Arc<Path>,
    max_bytes: u64,
    cleaning: Arc<Cleaning>,
}

/// A file has a line that says until when it's valid, in milliseconds, or nothing. The value
/// follows.
struct Entry {
    value: String,
    expires: Option<i64>,
}

fn parse_expiry(line: &str) -> Option<Option<i64>> {
    if line.is_empty() { Some(None) } else { line.parse().ok().map(Some) }
}

fn is_over(expires: Option<i64>, now: i64) -> bool {
    expires.is_some_and(|time| time <= now)
}

impl FileStore {
    pub fn new(dir: impl Into<PathBuf>, max_bytes: u64) -> Self {
        let cleaning = Cleaning::new(std::time::Duration::from_secs(600), max_bytes / 8);
        FileStore { dir: dir.into().into(), max_bytes, cleaning: Arc::new(cleaning) }
    }

    /// `ab/cdef...`, because directories with a great many files are slow.
    fn path(&self, key: &str) -> PathBuf {
        let name = sha256_hex(key);
        self.dir.join(&name[..2]).join(&name[2..])
    }

    fn get(&self, key: &str, now: i64) -> Result<Option<Entry>> {
        let content = match fs::read_to_string(self.path(key)) {
            Ok(content) => content,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let entry = content.split_once('\n').and_then(|(line, value)| Some((parse_expiry(line)?, value)));
        Ok(entry.filter(|(expires, _)| !is_over(*expires, now)).map(|(expires, value)| Entry { value: value.to_string(), expires }))
    }

    /// The file gets its name when it's complete. Others see the old one until then.
    fn put(&self, key: &str, entry: &Entry) -> Result<()> {
        let path = self.path(key);
        let dir = path.parent().unwrap_or(&self.dir);
        let part = dir.join(format!(".{}.part", secure_random_hex(8)));
        let content = format!("{}\n{}", entry.expires.map(|time| time.to_string()).unwrap_or_default(), entry.value);
        let written = fs::write(&part, &content).or_else(|error| {
            if error.kind() != ErrorKind::NotFound {
                return Err(error);
            }
            fs::create_dir_all(dir)?;
            fs::write(&part, &content)
        });
        written.and_then(|_| fs::rename(&part, &path)).map_err(|error| {
            let _ = fs::remove_file(&part);
            error.into()
        })
    }

    fn count(&self, key: &str, by: i64, expires: Option<i64>, now: i64) -> Result<Count> {
        fs::create_dir_all(&self.dir)?;
        let lock = File::options().create(true).append(true).open(self.dir.join("lock"))?;
        lock.lock()?;
        let (old, expires) = match self.get(key, now)? {
            Some(entry) => (entry.value.parse().unwrap_or(0), entry.expires),
            None => (0i64, expires),
        };
        let value = old.saturating_add(by);
        self.put(key, &Entry { value: value.to_string(), expires })?;
        Ok(Count { value, expires_in: expires.map(|time| Duration::milliseconds(time - now)) })
    }

    /// The files of the store. Whoever sets a wrong directory doesn't lose what is in there.
    fn files(&self) -> Result<Vec<PathBuf>> {
        let is_hex = |name: &str, length: usize| name.len() == length && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        let is_ours = |name: &str| {
            let part = name.strip_prefix('.').and_then(|name| name.strip_suffix(".part"));
            is_hex(name, 62) || part.is_some_and(|name| is_hex(name, 16))
        };
        let mut files = Vec::new();
        for name in entries(&self.dir)?.into_iter().filter(|name| is_hex(name, 2)) {
            let dir = self.dir.join(name);
            files.extend(entries(&dir)?.into_iter().filter(|name| is_ours(name)).map(|name| dir.join(name)));
        }
        Ok(files)
    }

    /// Delete what has expired, and the oldest entries if there are too many. The store does this
    /// itself every now and then.
    pub async fn cleanup(&self) -> Result<u64> {
        let (store, now) = (self.clone(), now().timestamp_millis());
        unblock(move || store.clean(now)).await?
    }

    fn clean(&self, now: i64) -> Result<u64> {
        let (mut kept, mut size, mut deleted) = (Vec::new(), 0, 0);
        for path in self.files()? {
            // Others may have deleted it in the meantime.
            let Ok((is_useless, modified, length)) = look_at(&path, now) else { continue };
            if is_useless {
                deleted += remove(&path)?;
            } else {
                size += length;
                kept.push((modified, length, path));
            }
        }
        if size > self.max_bytes {
            // A bit more than necessary, so that it takes a while until there are too many again.
            let enough = self.max_bytes / 8 * 7;
            kept.sort_unstable();
            for (_, length, path) in kept {
                if size <= enough {
                    break;
                }
                deleted += remove(&path)?;
                size -= length;
            }
        }
        Ok(deleted)
    }

    fn written(&self, bytes: usize) {
        if !self.cleaning.is_due(bytes as u64) {
            return;
        }
        let store = self.clone();
        tokio::spawn(async move {
            if let Err(error) = store.cleanup().await {
                log::warn!("[Cache] old files in {} can't be deleted: {error}", store.dir.display());
            }
        });
    }
}

/// The names in a directory. None if there is no directory.
fn entries(dir: &Path) -> Result<Vec<String>> {
    match fs::read_dir(dir) {
        Ok(entries) => Ok(entries.filter_map(|entry| entry.ok()?.file_name().into_string().ok()).collect()),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(Vec::new()),
        Err(error) => Err(error.into()),
    }
}

/// Whether nobody needs a file any more, when it was written, and its size.
fn look_at(path: &Path, now: i64) -> std::io::Result<(bool, SystemTime, u64)> {
    let mut file = File::open(path)?;
    let metadata = file.metadata()?;
    let modified = metadata.modified()?;
    if path.extension().is_some() {
        return Ok((modified.elapsed().is_ok_and(|age| age > ABANDONED), modified, metadata.len()));
    }
    let mut start = Vec::new();
    file.by_ref().take(24).read_to_end(&mut start)?;
    let line = start.split(|byte| *byte == b'\n').next().and_then(|line| std::str::from_utf8(line).ok());
    let expiry = line.and_then(parse_expiry);
    Ok((expiry.is_none_or(|expires| is_over(expires, now)), modified, metadata.len()))
}

/// Returns how many files there were.
fn remove(path: &Path) -> Result<u64> {
    match fs::remove_file(path) {
        Ok(()) => Ok(1),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(0),
        Err(error) => Err(error.into()),
    }
}

impl CacheStore for FileStore {
    async fn read(&self, keys: &[String]) -> Result<Vec<Option<String>>> {
        let (store, keys, now) = (self.clone(), keys.to_vec(), now().timestamp_millis());
        unblock(move || keys.iter().map(|key| Ok(store.get(key, now)?.map(|entry| entry.value))).collect()).await?
    }

    async fn write(&self, entries: Vec<(String, String)>, expires_in: Option<Duration>) -> Result<()> {
        let bytes = entries.iter().map(|(_, value)| value.len()).sum();
        let (store, expires) = (self.clone(), expires_in.map(|time| (now() + time).timestamp_millis()));
        unblock(move || entries.into_iter().try_for_each(|(key, value)| store.put(&key, &Entry { value, expires }))).await??;
        self.written(bytes);
        Ok(())
    }

    async fn delete(&self, keys: &[String]) -> Result<u64> {
        let (store, keys, now) = (self.clone(), keys.to_vec(), now().timestamp_millis());
        let delete = move |key: &String| {
            let path = store.path(key);
            let was_useless = look_at(&path, now).is_ok_and(|(is_useless, ..)| is_useless);
            let deleted = remove(&path)?;
            Ok(if was_useless { 0 } else { deleted })
        };
        unblock(move || keys.iter().map(delete).sum()).await?
    }

    async fn increment(&self, key: &str, by: i64, expires_in: Option<Duration>) -> Result<Count> {
        let (store, key, now) = (self.clone(), key.to_string(), now());
        let expires = expires_in.map(|time| (now + time).timestamp_millis());
        let count = unblock(move || store.count(&key, by, expires, now.timestamp_millis())).await??;
        self.written(0);
        Ok(count)
    }

    async fn clear(&self) -> Result<()> {
        let store = self.clone();
        unblock(move || store.files()?.iter().try_for_each(|path| remove(path).map(|_| ()))).await?
    }
}
