//! Files of services as files of this computer.

use super::Storage;
use super::blob::Blob;
use super::service::{missing, write};
use crate::error::{Error, Result};
use crate::support::secure_random_hex;
use std::env;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use tokio::fs::{self, OpenOptions};

/// The content of a [`Blob`] as a file of this computer, see [`Storage::local_file`]. It can be used
/// like a [`Path`].
///
/// If the service keeps its files on this computer, it's one of those, so nobody may change it.
/// Otherwise it's a copy that is deleted together with this.
#[derive(Debug)]
pub struct LocalFile {
    path: PathBuf,
    is_copy: bool,
}

impl Deref for LocalFile {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for LocalFile {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl Drop for LocalFile {
    fn drop(&mut self) {
        if self.is_copy {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl Storage {
    /// A file as something that other programs can open (`blob.open`). Its name says nothing about
    /// what is in it.
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # async fn demo(app: App, archive: &Blob) -> noolara::Result<()> {
    /// let file = app.storage().local_file(archive).await?;
    /// let list = std::process::Command::new("unzip").arg("-l").arg(&*file).output()?;
    /// # Ok(()) }
    /// ```
    pub async fn local_file(&self, blob: &Blob) -> Result<LocalFile> {
        let service = self.service(&blob.service_name)?;
        if let Some(path) = service.path(&blob.key) {
            let is_there = fs::try_exists(&path).await?;
            return if is_there { Ok(LocalFile { path, is_copy: false }) } else { Err(missing(&blob.key)) };
        }
        let content = service.download(&blob.key, None).await?;
        let path = env::temp_dir().join(format!("noolara-{}", secure_random_hex(16)));
        let mut options = OpenOptions::new();
        // Others who work on this computer have no business with it.
        #[cfg(unix)]
        options.mode(0o600);
        let target = options.write(true).create_new(true).open(&path).await?;
        let file = LocalFile { path, is_copy: true };
        match write(target, content, &blob.info()).await {
            Ok(()) => Ok(file),
            // Nothing is wrong with the file itself, so another attempt may help.
            Err(Error::Status(422, reason)) => Err(Error::msg(format!("the service {} sends something else: {reason}", blob.service_name))),
            Err(error) => Err(error),
        }
    }
}
