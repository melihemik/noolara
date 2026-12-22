//! Files in a directory.

use super::{Check, FileInfo, Service, missing};
use crate::error::{Error, Result};
use crate::http::Body;
use crate::support::secure_random_hex;
use futures_util::StreamExt;
use std::io::{ErrorKind, SeekFrom};
use std::ops::Range;
use std::path::{Path, PathBuf};
use tokio::fs::{self, File};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};

/// A directory (`ActiveStorage::Service::DiskService`). All processes of the app have to see the
/// same one.
#[derive(Debug, Clone)]
pub struct Disk {
    root: PathBuf,
}

impl Disk {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Disk { root: root.into() }
    }

    /// Where the file with this key is: `ab/cd/abcd...`, because directories with a great many
    /// files are slow. Keys with slashes are paths already.
    pub fn path_for(&self, key: &str) -> PathBuf {
        let mut path = self.root.clone();
        if !key.contains('/') {
            path.extend([key.get(..2), key.get(2..4)].into_iter().flatten().filter(|_| key.len() > 4));
        }
        path.extend(key.split('/').filter(|part| !matches!(*part, "" | "." | "..")));
        path
    }
}

/// A file that is being written. It's gone afterwards, whatever happens, unless it gets its name.
struct Part(PathBuf);

impl Part {
    async fn write(&self, content: Body, file: &FileInfo) -> Result<()> {
        let mut part = File::create(&self.0).await?;
        let mut check = Check::new(file);
        match content.into_parts() {
            Ok(bytes) => {
                for chunk in bytes.chunks(256 * 1024) {
                    check.update(chunk)?;
                    part.write_all(chunk).await?;
                }
            }
            Err((_, mut chunks)) => {
                while let Some(chunk) = chunks.next().await {
                    let chunk = chunk?;
                    check.update(&chunk)?;
                    part.write_all(&chunk).await?;
                }
            }
        }
        part.flush().await?;
        check.finish()
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl Service for Disk {
    async fn upload(&self, file: &FileInfo, content: Body) -> Result<()> {
        let path = self.path_for(&file.key);
        let directory = path.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(directory).await?;
        let part = Part(directory.join(format!(".{}.part", secure_random_hex(8))));
        part.write(content, file).await?;
        Ok(fs::rename(&part.0, &path).await?)
    }

    async fn download(&self, key: &str, range: Option<Range<u64>>) -> Result<Body> {
        let mut file = File::open(self.path_for(key)).await.map_err(|e| match e.kind() {
            ErrorKind::NotFound | ErrorKind::NotADirectory => missing(key),
            _ => Error::Io(e),
        })?;
        let size = file.metadata().await?.len();
        let range = range.unwrap_or(0..size);
        if range.start > 0 {
            file.seek(SeekFrom::Start(range.start)).await?;
        }
        crate::http::file::read(file, range.end.min(size).saturating_sub(range.start)).await
    }

    async fn delete(&self, key: &str) -> Result<()> {
        match fs::remove_file(self.path_for(key)).await {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    async fn exists(&self, key: &str) -> Result<bool> {
        Ok(fs::try_exists(self.path_for(key)).await?)
    }
}
