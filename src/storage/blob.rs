//! What the database knows about a file.

use super::attachable::identify;
use super::migrations::ATTACHMENTS;
use super::service::FileInfo;
use crate::app::App;
use crate::error::Result;
use crate::record::{Db, FromValue, Id, Model, Query, Record, ToValue, Value};
use bytes::Bytes;
use chrono::{DateTime, Utc};
use noolara_macros::Model;
use serde::{Deserialize, Serialize};
use serde_json::Map;
use std::ops::{Deref, DerefMut};

/// A stored file and what is known about it (`ActiveStorage::Blob`).
///
/// Its methods without a `db` belong to [`App::current`], so they work in requests, jobs and
/// `app.scope`. Elsewhere there are those of [`Storage`](super::Storage).
#[derive(Model, Debug, Clone, Default, PartialEq)]
#[model(table = "active_storage_blobs", name = "ActiveStorage::Blob")]
pub struct Blob {
    pub id: Id,
    /// What the service calls it.
    pub key: String,
    /// What visitors call it.
    pub filename: String,
    /// What it is, judging by its content.
    pub content_type: String,
    /// The `width` and `height` of an image, what an [`Analyzer`](super::Analyzer) has found out, and
    /// whatever you add.
    pub metadata: Metadata,
    /// The service that has the file, see [`StorageConfig::services`](crate::config::StorageConfig).
    pub service_name: String,
    pub byte_size: i64,
    /// The MD5 hash of the content in Base64.
    pub checksum: String,
    pub created_at: DateTime<Utc>,
}

impl Model for Blob {}

/// More about a file, as JSON.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Metadata(pub Map<String, serde_json::Value>);

impl Deref for Metadata {
    type Target = Map<String, serde_json::Value>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl DerefMut for Metadata {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}
impl<K: Into<String>, V: Into<serde_json::Value>> FromIterator<(K, V)> for Metadata {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(all: I) -> Self {
        Metadata(all.into_iter().map(|(name, value)| (name.into(), value.into())).collect())
    }
}
impl ToValue for Metadata {
    fn to_value(&self) -> Value {
        if self.is_empty() { Value::Null } else { Value::Json(self.0.clone().into()) }
    }
}
impl FromValue for Metadata {
    fn from_value(value: Value) -> Result<Self> {
        Ok(match serde_json::Value::from_value(value)? {
            serde_json::Value::Object(map) => Metadata(map),
            _ => Metadata::default(),
        })
    }
}

impl Blob {
    /// Files that don't belong to any record, for example because a form was never sent.
    pub fn unattached() -> Query<Blob> {
        Blob::query().where_not_in_query("id", Query::<()>::table(ATTACHMENTS).select("blob_id"))
    }

    pub fn is_image(&self) -> bool {
        self.content_type.starts_with("image/")
    }

    pub fn is_video(&self) -> bool {
        self.content_type.starts_with("video/")
    }

    pub fn is_audio(&self) -> bool {
        self.content_type.starts_with("audio/")
    }

    pub fn is_text(&self) -> bool {
        self.content_type.starts_with("text/")
    }

    /// The width of an image or video in pixels, if it's known.
    pub fn width(&self) -> Option<u32> {
        self.pixels("width")
    }

    pub fn height(&self) -> Option<u32> {
        self.pixels("height")
    }

    /// Whether a browser is about to send the file, or has done so and nobody has looked yet what
    /// it is.
    pub(super) fn is_awaited(&self) -> bool {
        self.metadata.get(AWAITED).is_some()
    }

    pub(super) fn expect_arrival(&mut self) {
        self.metadata.insert(AWAITED.into(), true.into());
    }

    /// The file begins like this.
    pub(super) fn arrived(&mut self, head: &[u8]) {
        self.metadata.remove(AWAITED);
        let declared = std::mem::take(&mut self.content_type);
        identify(self, &declared, head);
    }

    fn pixels(&self, name: &str) -> Option<u32> {
        self.metadata.get(name)?.as_u64()?.try_into().ok()
    }

    pub(super) fn info(&self) -> FileInfo {
        FileInfo {
            key: self.key.clone(),
            filename: self.filename.clone(),
            content_type: self.content_type.clone(),
            byte_size: self.byte_size.max(0) as u64,
            checksum: self.checksum.clone(),
        }
    }

    /// See [`Storage::signed_id`](super::Storage::signed_id).
    pub fn signed_id(&self) -> Result<String> {
        App::current()?.storage().signed_id(self)
    }

    /// See [`Storage::url`](super::Storage::url).
    pub fn url(&self) -> Result<String> {
        App::current()?.storage().url(self)
    }

    /// The content of the file.
    pub async fn download(&self) -> Result<Bytes> {
        App::current()?.storage().download(self).await
    }

    /// See [`Storage::purge`](super::Storage::purge).
    pub async fn purge(&self, db: &Db) -> Result<()> {
        App::of(db)?.storage().purge(db, self).await
    }
}

const AWAITED: &str = "awaited";

/// What a file may be called: no path, nothing invisible, and not longer than its column.
pub(crate) fn tidy_filename(name: &str) -> String {
    const LONGEST: usize = 200;
    let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
    // Among them those that make "gpj.exe" look like "exe.jpg".
    let is_visible =
        |c: &char| !c.is_control() && !matches!(c, '"' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let mut name = name.chars().filter(is_visible).collect::<String>().trim().to_string();
    let length = name.chars().count();
    if length > LONGEST {
        let stem = name.rfind('.').filter(|at| name.len() - at <= 20).unwrap_or(name.len());
        let extension = name.split_off(stem);
        let kept = LONGEST - extension.chars().count();
        name = name.chars().take(kept).chain(extension.chars()).collect();
    }
    if name.is_empty() || name.trim_matches('.').is_empty() { "file".into() } else { name }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filenames() {
        for (name, tidy) in [
            ("photo.jpg", "photo.jpg"),
            ("C:\\Fotoğraflar\\Yaz 2026.jpg", "Yaz 2026.jpg"),
            ("../../etc/passwd", "passwd"),
            ("a\r\nb\".txt", "ab.txt"),
            ("photo\u{202e}gpj.exe", "photogpj.exe"),
            ("..", "file"),
            (" ", "file"),
        ] {
            assert_eq!(tidy_filename(name), tidy);
        }
        let long = tidy_filename(&format!("{}.tar", "ğ".repeat(300)));
        assert_eq!((long.chars().count(), long.ends_with("ğ.tar")), (200, true));
        assert_eq!(tidy_filename(&format!("a.{}", "b".repeat(300))).len(), 200);
    }

    #[test]
    fn metadata() {
        let mut blob = Blob::default();
        assert_eq!((blob.metadata.to_value(), blob.width()), (Value::Null, None));
        blob.metadata.insert("width".into(), 20.into());
        assert_eq!(blob.width(), Some(20));
        assert_eq!(Metadata::from_value(blob.metadata.to_value()).unwrap(), blob.metadata);
        assert_eq!(Metadata::from_value(Value::Null).unwrap(), Metadata::default());
    }
}
