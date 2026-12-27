//! Where files are kept: [`Service`] and those that noolara comes with.

mod disk;
mod memory;
mod mirror;
#[cfg(feature = "s3")]
mod s3;
mod watched;

pub use disk::Disk;
pub use memory::Memory;
pub(super) use mirror::Mirror;
#[cfg(feature = "s3")]
pub use s3::S3;
pub(super) use watched::Watched;

use crate::error::{Error, Result};
use crate::http::Body;
use crate::http::url::content_disposition;
use crate::record::BoxFuture;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use bytes::Bytes;
use chrono::Duration;
use futures_util::StreamExt;
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::future::Future;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::fs::File;
use tokio::io::AsyncWriteExt;

/// What a service has to know about a file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FileInfo {
    /// Where the service keeps it. Nobody can guess it.
    pub key: String,
    /// What visitors call it.
    pub filename: String,
    pub content_type: String,
    pub byte_size: u64,
    /// The MD5 hash of the content in Base64, as in a `Content-MD5` header.
    pub checksum: String,
}

impl FileInfo {
    /// What could run scripts in the name of the site.
    fn is_active(&self) -> bool {
        ["html", "svg", "javascript", "ecmascript", "xml", "xsl"].iter().any(|kind| self.content_type.contains(kind))
    }

    /// What browsers may know about the content. Whatever could run scripts in the name of the site
    /// is only a pile of bytes for them.
    pub fn safe_content_type(&self) -> &str {
        if self.content_type.is_empty() || self.is_active() { "application/octet-stream" } else { &self.content_type }
    }

    /// Whether browsers show or save the file, and its name: `inline; filename="photo.png"`. They
    /// show images, videos, sounds, PDFs and plain text, unless this is a download.
    pub fn content_disposition(&self, is_download: bool) -> String {
        let content_type = self.content_type.as_str();
        let is_shown = ["image/", "video/", "audio/"].iter().any(|kind| content_type.starts_with(kind))
            || ["application/pdf", "text/plain"].contains(&content_type);
        let kind = if is_shown && !self.is_active() && !is_download { "inline" } else { "attachment" };
        content_disposition(kind, &self.filename)
    }
}

/// What a service tells browsers about a file that they get from it.
#[derive(Debug, Clone, Copy)]
pub struct Access<'a> {
    pub content_type: &'a str,
    /// Whether to show or to save it, and its name: `inline; filename="photo.png"`.
    pub content_disposition: &'a str,
    pub expires_in: Duration,
}

/// Where and how a browser sends a file with a `PUT` request.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Destination {
    pub url: String,
    pub headers: BTreeMap<String, String>,
}

/// A place for files (`ActiveStorage::Service`).
///
/// noolara has [some](crate::storage#services). For another one implement this, and give it a name
/// with [`Application::storage_service`](crate::app::Application::storage_service):
///
/// ```no_run
/// use noolara::http::Body;
/// use noolara::prelude::*;
/// use noolara::storage::{Disk, FileInfo, Service};
/// use std::ops::Range;
///
/// /// Tells the log what happens to the files in a directory.
/// struct Watched(Disk);
///
/// impl Service for Watched {
///     async fn upload(&self, file: &FileInfo, content: Body) -> Result<()> {
///         log::info!("{} arrives", file.filename);
///         self.0.upload(file, content).await
///     }
///     async fn download(&self, key: &str, range: Option<Range<u64>>) -> Result<Body> {
///         self.0.download(key, range).await
///     }
///     async fn delete(&self, key: &str) -> Result<()> {
///         log::info!("{key} goes");
///         self.0.delete(key).await
///     }
///     async fn exists(&self, key: &str) -> Result<bool> {
///         self.0.exists(key).await
///     }
/// }
///
/// # fn f(app: Application) -> Application {
/// app.storage_service("watched", Watched(Disk::new("files"))).configure(|config| config.storage.service = "watched".into())
/// # }
/// ```
pub trait Service: Send + Sync + 'static {
    /// Store a file. If only a part of it arrives, or something else than the checksum says, this
    /// fails and leaves nothing behind.
    fn upload(&self, file: &FileInfo, content: Body) -> impl Future<Output = Result<()>> + Send;

    /// The content of a file, or these bytes of it. [`Error::RecordNotFound`] if there is none.
    fn download(&self, key: &str, range: Option<Range<u64>>) -> impl Future<Output = Result<Body>> + Send;

    /// Delete a file, unless it's gone already.
    fn delete(&self, key: &str) -> impl Future<Output = Result<()>> + Send;

    fn exists(&self, key: &str) -> impl Future<Output = Result<bool>> + Send;

    /// Where browsers get the file from. `None` if the app has to send it.
    fn url(&self, _file: &FileInfo, _access: &Access<'_>) -> Result<Option<String>> {
        Ok(None)
    }

    /// Where browsers can send the file to. `None` if the app has to receive it.
    fn destination(&self, _file: &FileInfo, _expires_in: Duration) -> Result<Option<Destination>> {
        Ok(None)
    }

    /// Where the file is, if it's one of this computer. Programs that [look into
    /// files](crate::storage#pdfs-and-videos) don't need a copy of it then.
    fn path(&self, _key: &str) -> Option<PathBuf> {
        None
    }

    /// Whether there are copies of the files elsewhere.
    #[doc(hidden)]
    fn has_mirrors(&self) -> bool {
        false
    }

    #[doc(hidden)]
    fn mirror(&self, _file: &FileInfo) -> impl Future<Output = Result<()>> + Send {
        async { Ok(()) }
    }
}

/// So that a test, for example, can keep the service as well: `let files = Arc::new(Memory::default())`.
impl<S: Service> Service for Arc<S> {
    fn upload(&self, file: &FileInfo, content: Body) -> impl Future<Output = Result<()>> + Send {
        S::upload(self, file, content)
    }
    fn download(&self, key: &str, range: Option<Range<u64>>) -> impl Future<Output = Result<Body>> + Send {
        S::download(self, key, range)
    }
    fn delete(&self, key: &str) -> impl Future<Output = Result<()>> + Send {
        S::delete(self, key)
    }
    fn exists(&self, key: &str) -> impl Future<Output = Result<bool>> + Send {
        S::exists(self, key)
    }
    fn url(&self, file: &FileInfo, access: &Access<'_>) -> Result<Option<String>> {
        S::url(self, file, access)
    }
    fn destination(&self, file: &FileInfo, expires_in: Duration) -> Result<Option<Destination>> {
        S::destination(self, file, expires_in)
    }
    fn path(&self, key: &str) -> Option<PathBuf> {
        S::path(self, key)
    }
    fn has_mirrors(&self) -> bool {
        S::has_mirrors(self)
    }
    fn mirror(&self, file: &FileInfo) -> impl Future<Output = Result<()>> + Send {
        S::mirror(self, file)
    }
}

/// Any [`Service`], whatever its type.
pub(crate) trait AnyService: Send + Sync {
    fn upload<'a>(&'a self, file: &'a FileInfo, content: Body) -> BoxFuture<'a, Result<()>>;
    fn download<'a>(&'a self, key: &'a str, range: Option<Range<u64>>) -> BoxFuture<'a, Result<Body>>;
    fn delete<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<()>>;
    fn exists<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<bool>>;
    fn url(&self, file: &FileInfo, access: &Access<'_>) -> Result<Option<String>>;
    fn destination(&self, file: &FileInfo, expires_in: Duration) -> Result<Option<Destination>>;
    fn path(&self, key: &str) -> Option<PathBuf>;
    fn has_mirrors(&self) -> bool;
    fn mirror<'a>(&'a self, file: &'a FileInfo) -> BoxFuture<'a, Result<()>>;
}

pub(crate) type SharedService = Arc<dyn AnyService>;

impl<S: Service> AnyService for S {
    fn upload<'a>(&'a self, file: &'a FileInfo, content: Body) -> BoxFuture<'a, Result<()>> {
        Box::pin(Service::upload(self, file, content))
    }
    fn download<'a>(&'a self, key: &'a str, range: Option<Range<u64>>) -> BoxFuture<'a, Result<Body>> {
        Box::pin(Service::download(self, key, range))
    }
    fn delete<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(Service::delete(self, key))
    }
    fn exists<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<bool>> {
        Box::pin(Service::exists(self, key))
    }
    fn url(&self, file: &FileInfo, access: &Access<'_>) -> Result<Option<String>> {
        Service::url(self, file, access)
    }
    fn destination(&self, file: &FileInfo, expires_in: Duration) -> Result<Option<Destination>> {
        Service::destination(self, file, expires_in)
    }
    fn path(&self, key: &str) -> Option<PathBuf> {
        Service::path(self, key)
    }
    fn has_mirrors(&self) -> bool {
        Service::has_mirrors(self)
    }
    fn mirror<'a>(&'a self, file: &'a FileInfo) -> BoxFuture<'a, Result<()>> {
        Box::pin(Service::mirror(self, file))
    }
}

pub(super) fn missing(key: &str) -> Error {
    Error::RecordNotFound(format!("the file {key}"))
}

/// Write what arrives into a file of this computer. It's an error if that isn't what was announced.
pub(super) async fn write(mut target: File, content: Body, file: &FileInfo) -> Result<()> {
    let mut check = Check::new(file);
    match content.into_parts() {
        Ok(bytes) => {
            for chunk in bytes.chunks(256 * 1024) {
                check.update(chunk)?;
                target.write_all(chunk).await?;
            }
        }
        Err((_, mut chunks)) => {
            while let Some(chunk) = chunks.next().await {
                let chunk = chunk?;
                check.update(&chunk)?;
                target.write_all(&chunk).await?;
            }
        }
    }
    target.flush().await?;
    check.finish()
}

/// Compares what arrives with what was announced.
pub(super) struct Check<'a> {
    file: &'a FileInfo,
    hash: Md5,
    size: u64,
}

impl<'a> Check<'a> {
    pub fn new(file: &'a FileInfo) -> Self {
        Check { file, hash: Md5::new(), size: 0 }
    }

    /// Fails as soon as there is too much.
    pub fn update(&mut self, chunk: &[u8]) -> Result<()> {
        self.size += chunk.len() as u64;
        self.hash.update(chunk);
        if self.size > self.file.byte_size { self.fail("is larger than announced") } else { Ok(()) }
    }

    /// Whether all of it has arrived (`ActiveStorage::IntegrityError`).
    pub fn finish(mut self) -> Result<()> {
        if self.size < self.file.byte_size {
            return self.fail("hasn't arrived completely");
        }
        // Files of earlier versions have another kind of checksum.
        let is_md5 = self.file.checksum.len() == 24;
        if is_md5 && BASE64.encode(std::mem::take(&mut self.hash).finalize()) != self.file.checksum {
            return self.fail("isn't what its checksum says");
        }
        Ok(())
    }

    fn fail(&self, reason: &str) -> Result<()> {
        Err(Error::Status(422, format!("{} {reason}", self.file.filename)))
    }
}

/// All of a file, checked.
async fn collect(file: &FileInfo, content: Body) -> Result<Bytes> {
    let mut check = Check::new(file);
    let content = match content.into_parts() {
        Ok(bytes) => {
            check.update(&bytes)?;
            bytes
        }
        Err((_, mut chunks)) => {
            let mut all = bytes::BytesMut::new();
            while let Some(chunk) = chunks.next().await {
                let chunk = chunk?;
                check.update(&chunk)?;
                all.extend_from_slice(&chunk);
            }
            all.freeze()
        }
    };
    check.finish()?;
    Ok(content)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use futures_util::stream;

    /// What all services have in common.
    pub async fn try_out(service: &dyn AnyService) {
        let content: Vec<u8> = (0..300_000u32).map(|i| (i / 7) as u8).collect();
        let checksum = BASE64.encode(Md5::digest(&content));
        let file = FileInfo { key: "abcdefgh".into(), filename: "a.bin".into(), byte_size: 300_000, checksum, ..Default::default() };
        let chunks = |content: &[u8]| {
            let chunks: Vec<Result<Bytes>> = content.chunks(70_000).map(|chunk| Ok(Bytes::copy_from_slice(chunk))).collect();
            Body::stream(stream::iter(chunks))
        };
        let mut other = content.clone();
        other[5] += 1;
        let broken = Body::stream(stream::iter([Ok(Bytes::copy_from_slice(&content[..9])), Err(Error::msg("the line is dead"))]));
        for (content, problem) in [
            (chunks(&content[..299_999]), "a.bin hasn't arrived completely"),
            (chunks(&[&content[..], b"x"].concat()), "a.bin is larger than announced"),
            (other.into(), "a.bin isn't what its checksum says"),
            (broken, "the line is dead"),
        ] {
            assert_eq!(service.upload(&file, content).await.unwrap_err().to_string(), problem);
            assert!(!service.exists("abcdefgh").await.unwrap(), "{problem}");
        }
        assert_eq!(service.download("abcdefgh", None).await.unwrap_err().status(), 404);

        service.upload(&file, chunks(&content)).await.unwrap();
        assert!(service.exists("abcdefgh").await.unwrap());
        for range in [0..300_000, 0..5, 299_990..300_000, 100_000..250_000, 299_999..400_000, 7..7] {
            let part = service.download("abcdefgh", Some(range.clone())).await.unwrap();
            let expected = &content[range.start as usize..content.len().min(range.end as usize)];
            assert_eq!(part.size(), Some(expected.len() as u64));
            assert!(part.into_bytes().await.unwrap() == expected, "{range:?}");
        }
        assert!(service.download("abcdefgh", None).await.unwrap().into_bytes().await.unwrap() == content);

        let empty = FileInfo { key: "folder/empty".into(), checksum: BASE64.encode(Md5::digest("")), ..Default::default() };
        service.upload(&empty, Body::empty()).await.unwrap();
        assert_eq!(service.download("folder/empty", None).await.unwrap().size(), Some(0));
        for key in ["abcdefgh", "folder/empty", "folder/empty"] {
            service.delete(key).await.unwrap();
            assert!(!service.exists(key).await.unwrap());
        }
    }

    #[tokio::test]
    async fn on_a_disk() {
        let dir = tempfile::tempdir().unwrap();
        let disk = Disk::new(dir.path());
        try_out(&disk).await;
        let path = |key: &str| disk.path_for(key).strip_prefix(dir.path()).unwrap().display().to_string();
        assert_eq!(path("abcdefgh"), "ab/cd/abcdefgh");
        assert_eq!(path("avatars/ada.png"), "avatars/ada.png");
        assert_eq!(path("../../etc//./passwd"), "etc/passwd");
        assert_eq!((path("çay"), path("ab")), ("çay".into(), "ab".into()));
        // Parts of files that didn't arrive are gone as well.
        assert_eq!(std::fs::read_dir(dir.path().join("ab/cd")).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn in_memory() {
        try_out(&Memory::default()).await;
    }

    #[tokio::test]
    async fn with_mirrors() {
        let services: Vec<Arc<Memory>> = (0..3).map(|_| Arc::default()).collect();
        let mirror = Mirror { primary: services[0].clone(), mirrors: vec![services[1].clone(), services[2].clone()] };
        try_out(&mirror).await;

        let file = FileInfo { key: "a".into(), byte_size: 2, checksum: BASE64.encode(Md5::digest("hi")), ..Default::default() };
        AnyService::upload(&mirror, &file, "hi".into()).await.unwrap();
        assert!(!services[1].contains("a"));
        for _ in 0..2 {
            AnyService::mirror(&mirror, &file).await.unwrap();
            assert!(services[1].contains("a") && services[2].contains("a"));
        }
        AnyService::delete(&mirror, "a").await.unwrap();
        assert!(services.iter().all(|service| !service.contains("a")));
        assert_eq!(AnyService::mirror(&mirror, &file).await.unwrap_err().status(), 404);
    }
}
