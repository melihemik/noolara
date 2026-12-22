//! Files on their way into a service.

use super::blob::{Blob, tidy_filename};
use super::identify::{self, HEAD};
use super::service::SharedService;
use crate::error::Result;
use crate::http::file::read;
use crate::http::{Body, UploadedFile, mime_for_path};
use crate::support::{secure_random_base58, unblock};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use bytes::Bytes;
use md5::{Digest, Md5};
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use tokio::io::AsyncReadExt;

/// What can be attached to a record: the file of a form, a [`Blob`], or a file that you make up.
///
/// ```
/// use noolara::storage::Attachable;
///
/// let report = Attachable::new("report.csv", "name,score\nAda,10\n");
/// assert_eq!(report.blob().content_type, "text/csv");
/// ```
#[derive(Debug, Clone)]
pub struct Attachable {
    pub(super) blob: Blob,
    pub(super) source: Source,
}

/// Where the content is.
#[derive(Debug, Clone, Default)]
pub(super) enum Source {
    /// The service has it, and the database has the blob.
    #[default]
    Stored,
    Data(Bytes),
    File(Arc<Path>),
    /// What a form sends instead of a file: the [`Blob::signed_id`].
    SignedId(Arc<str>),
    /// The service has it, but the blob isn't saved yet.
    Uploaded(Arc<Uploaded>),
}

impl Source {
    /// Whether there is something to be uploaded.
    pub fn is_here(&self) -> bool {
        matches!(self, Source::Data(_) | Source::File(_))
    }
}

impl Attachable {
    /// A file with this name and content.
    pub fn new(filename: &str, content: impl Into<Bytes>) -> Self {
        Self::of_data(filename, "", content.into())
    }

    fn of_data(filename: &str, declared: &str, data: Bytes) -> Self {
        Attachable { blob: describe(filename, declared, &data[..data.len().min(HEAD)], data.len() as u64), source: Source::Data(data) }
    }

    /// A file on this computer. It is read when the record is saved, and never as a whole.
    pub async fn from_path(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let file = tokio::fs::File::open(path).await?;
        let size = file.metadata().await?.len();
        let mut head = Vec::new();
        file.take(HEAD as u64).read_to_end(&mut head).await?;
        let filename = path.file_name().unwrap_or_default().to_string_lossy();
        Ok(Attachable { blob: describe(&filename, mime_for_path(&filename), &head, size), source: Source::File(path.into()) })
    }

    /// The file that a form stands for with its [`Blob::signed_id`].
    pub fn from_signed_id(signed_id: impl AsRef<str>) -> Self {
        Attachable { blob: Blob::default(), source: Source::SignedId(signed_id.as_ref().into()) }
    }

    /// What is known about the file so far.
    pub fn blob(&self) -> &Blob {
        &self.blob
    }

    /// Call it something else.
    pub fn with_filename(mut self, filename: &str) -> Self {
        self.blob.filename = tidy_filename(filename);
        self
    }

    /// Say what the file is, for types that can't be told by its content and name. Never pass on
    /// what a visitor says.
    pub fn with_content_type(mut self, content_type: &str) -> Self {
        self.blob.content_type = content_type.into();
        self
    }

    /// Keep something about the file in its [`metadata`](Blob::metadata).
    pub fn with_metadata(mut self, name: &str, value: impl Into<serde_json::Value>) -> Self {
        self.blob.metadata.insert(name.into(), value.into());
        self
    }

    /// Choose what the service calls the file, instead of something that nobody can guess:
    /// `avatars/ada.png`. There must be no other file with this key.
    pub fn with_key(mut self, key: &str) -> Self {
        self.blob.key = key.into();
        self
    }

    /// Keep the file in this service, instead of that of its field or `storage.service`.
    pub fn with_service(mut self, name: &str) -> Self {
        self.blob.service_name = name.into();
        self
    }

    pub(super) fn uploaded(&self) -> Option<Arc<Uploaded>> {
        match &self.source {
            Source::Uploaded(uploaded) => Some(uploaded.clone()),
            _ => None,
        }
    }

    /// Give the content to a service, if it isn't there yet.
    pub(super) async fn upload(&mut self, service: &SharedService) -> Result<()> {
        let source = match &self.source {
            Source::Data(data) => {
                let hashed = data.clone();
                self.blob.checksum = unblock(move || BASE64.encode(Md5::digest(&hashed))).await?;
                Body::from(data.clone())
            }
            Source::File(path) => {
                let hashed = path.clone();
                self.blob.checksum = unblock(move || checksum_of(&hashed)).await??;
                let file = tokio::fs::File::open(path).await?;
                self.blob.byte_size = file.metadata().await?.len() as i64;
                read(file, self.blob.byte_size as u64).await?
            }
            _ => return Ok(()),
        };
        if self.blob.key.is_empty() {
            self.blob.key = new_key();
        }
        service.upload(&self.blob.info(), source).await?;
        let uploaded = Uploaded { service: service.clone(), key: self.blob.key.clone(), is_settled: AtomicBool::new(false) };
        self.source = Source::Uploaded(Arc::new(uploaded));
        Ok(())
    }
}

/// A key as Active Storage makes them. The disks of some systems don't tell `a` from `A`.
pub(super) fn new_key() -> String {
    secure_random_base58(28).to_lowercase()
}

/// A new blob for a file that begins like this.
pub(super) fn describe(filename: &str, declared: &str, head: &[u8], size: u64) -> Blob {
    let mut blob = Blob { filename: tidy_filename(filename), byte_size: size as i64, ..Default::default() };
    identify(&mut blob, declared, head);
    blob
}

/// Find out what a file is.
pub(super) fn identify(blob: &mut Blob, declared: &str, head: &[u8]) {
    blob.content_type = identify::content_type(head, &blob.filename, declared);
    if let Some((width, height)) = identify::dimensions(head) {
        blob.metadata.insert("width".into(), width.into());
        blob.metadata.insert("height".into(), height.into());
    }
}

fn checksum_of(path: &Path) -> Result<String> {
    let mut file = std::fs::File::open(path)?;
    let (mut hash, mut buffer) = (Md5::new(), vec![0; 256 * 1024]);
    loop {
        match file.read(&mut buffer)? {
            0 => return Ok(BASE64.encode(hash.finalize())),
            length => hash.update(&buffer[..length]),
        }
    }
}

/// A file that a service has just got. It's deleted again if its blob isn't saved after all,
/// because the transaction is rolled back, for example.
pub(super) struct Uploaded {
    service: SharedService,
    key: String,
    is_settled: AtomicBool,
}

impl Uploaded {
    pub fn keep(&self) {
        self.is_settled.store(true, Relaxed);
    }

    pub fn is_mirrored(&self) -> bool {
        self.service.has_mirrors()
    }

    /// Delete the file and wait for it, so that another one can have its key.
    pub async fn discard(&self) {
        if !self.is_settled.swap(true, Relaxed) {
            delete(&self.service, &self.key).await;
        }
    }
}

async fn delete(service: &SharedService, key: &str) {
    if let Err(e) = service.delete(key).await {
        log::warn!("the file {key} isn't needed, but can't be deleted: {e}");
    }
}

impl Drop for Uploaded {
    fn drop(&mut self) {
        if !*self.is_settled.get_mut()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let (service, key) = (self.service.clone(), std::mem::take(&mut self.key));
            runtime.spawn(async move { delete(&service, &key).await });
        }
    }
}

impl std::fmt::Debug for Uploaded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Uploaded({})", self.key)
    }
}

impl From<UploadedFile> for Attachable {
    fn from(file: UploadedFile) -> Self {
        Self::of_data(&file.filename, &file.content_type, file.data)
    }
}
impl From<&UploadedFile> for Attachable {
    fn from(file: &UploadedFile) -> Self {
        file.clone().into()
    }
}
impl From<Blob> for Attachable {
    fn from(blob: Blob) -> Self {
        Attachable { blob, source: Source::Stored }
    }
}
impl From<&Blob> for Attachable {
    fn from(blob: &Blob) -> Self {
        blob.clone().into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn descriptions() {
        let png = [&b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"[..], &[0, 0, 0, 3, 0, 0, 0, 2]].concat();
        let photo = Attachable::from(UploadedFile::new("a/b.txt", "text/plain", png.clone())).with_metadata("alt", "Two by three");
        let blob = photo.blob();
        assert_eq!((blob.filename.as_str(), blob.content_type.as_str(), blob.byte_size), ("b.txt", "image/png", png.len() as i64));
        assert_eq!((blob.width(), blob.height(), blob.metadata["alt"].as_str()), (Some(3), Some(2), Some("Two by three")));

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.csv"), "a,b").unwrap();
        let file = Attachable::from_path(dir.path().join("a.csv")).await.unwrap().with_filename("b.csv").with_content_type("text/x");
        assert_eq!((file.blob.filename.as_str(), file.blob.content_type.as_str(), file.blob.byte_size), ("b.csv", "text/x", 3));
        assert!(Attachable::from_path(dir.path().join("b.csv")).await.is_err());
        assert_eq!(checksum_of(&dir.path().join("a.csv")).unwrap(), BASE64.encode(Md5::digest("a,b")));
        assert_eq!(new_key().len(), 28);
    }
}
