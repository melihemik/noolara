//! Versions of images, which are made when somebody asks for them.

use super::Storage;
use super::attachable::Attachable;
use super::attached::Attachment;
use super::blob::{Blob, Metadata};
use super::jobs::MirrorJob;
use super::records::home;
use super::service::FileInfo;
use super::variation::Variation;
use crate::app::App;
use crate::config::StorageConfig;
use crate::error::{Error, Result};
use crate::monitoring;
use crate::record::{Db, Id, Model, Record};
use crate::security::sha256_hex;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use noolara_macros::Model;
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::Instant;
use tokio::sync::Semaphore;

/// The images that there can be variants of.
const VARIABLE: [&str; 7] = ["image/jpeg", "image/png", "image/webp", "image/gif", "image/bmp", "image/tiff", "image/x-icon"];

/// A version of an image: smaller, for example, or in another format (`ActiveStorage::Variant`).
///
/// ```no_run
/// # use noolara::prelude::*;
/// use noolara::storage::Variation;
///
/// # async fn demo(db: &Db, photo: &Blob) -> noolara::Result<()> {
/// let small = photo.variant(Variation::new().resize_to_limit(300, 300))?;
/// println!("{} is at {}", small.filename(), small.url()?);
/// # Ok(()) }
/// ```
///
/// It's made when a browser asks for it for the first time, and kept for as long as the image.
#[derive(Debug, Clone, PartialEq)]
pub struct Variant {
    pub(super) blob: Blob,
    pub(super) variation: Variation,
}

/// A variant that a model names.
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq)]
pub struct NamedVariant {
    pub name: &'static str,
    pub variation: Variation,
    /// Whether it's made as soon as there is an image.
    pub is_preprocessed: bool,
}

/// The one with this name.
pub(super) fn named(variants: &'static [NamedVariant], name: &str) -> Result<&'static NamedVariant> {
    variants.iter().find(|variant| variant.name == name).ok_or_else(|| {
        let known: Vec<&str> = variants.iter().map(|variant| variant.name).collect();
        let known = if known.is_empty() { "none".into() } else { known.join(", ") };
        Error::msg(format!("there is no variant {name:?} of this file, the model has {known}"))
    })
}

impl Blob {
    /// Whether there can be variants of the file: it's an image, and not a drawing (SVG) or one of
    /// the formats AVIF and HEIC.
    pub fn is_variable(&self) -> bool {
        VARIABLE.contains(&self.content_type.as_str())
    }

    /// Another version of an image. That's an error if there can be none, see
    /// [`is_variable`](Self::is_variable).
    pub fn variant(&self, variation: Variation) -> Result<Variant> {
        if !self.is_variable() {
            return Err(Error::msg(format!("there are no variants of {}, because it's {}", self.filename, self.content_type)));
        }
        Ok(Variant { blob: self.clone(), variation })
    }
}

impl Attachment {
    /// The variant that the field of the model has this name for:
    ///
    /// ```no_run
    /// use noolara::prelude::*;
    ///
    /// #[derive(Model, Debug, Clone, Default, Serialize)]
    /// struct User {
    ///     id: Id,
    ///     #[has_one_attached(variant(name = "thumb", resize_to_fill = [100, 100]))]
    ///     avatar: HasOneAttached,
    /// }
    /// impl Model for User {}
    ///
    /// # async fn demo(db: &Db, user: User) -> noolara::Result<()> {
    /// if let Some(avatar) = user.avatar(db).await?.filter(|avatar| avatar.is_variable()) {
    ///     println!("{}", avatar.variant("thumb")?.url()?);
    /// }
    /// # Ok(()) }
    /// ```
    pub fn variant(&self, name: &str) -> Result<Variant> {
        self.blob().variant(named(self.variants(), name)?.variation)
    }

    pub(super) fn variants(&self) -> &'static [NamedVariant] {
        self.options.map_or(&[], |options| options.variants)
    }
}

impl Variant {
    /// The image that it's made of.
    pub fn blob(&self) -> &Blob {
        &self.blob
    }

    /// The name of the image, with the extension of the new format.
    pub fn filename(&self) -> String {
        let name = &self.blob.filename;
        let format = self.variation.format_of(&self.blob.content_type);
        if crate::http::mime_for_path(name) == format.content_type() {
            return name.clone();
        }
        let stem = name.rsplit_once('.').map_or(name.as_str(), |(stem, _)| stem);
        format!("{stem}.{}", format.extension())
    }

    pub fn content_type(&self) -> &'static str {
        self.variation.format_of(&self.blob.content_type).content_type()
    }

    /// Its width in pixels, if that of the image is known.
    pub fn width(&self) -> Option<u32> {
        self.size().map(|(width, _)| width)
    }

    pub fn height(&self) -> Option<u32> {
        self.size().map(|(_, height)| height)
    }

    fn size(&self) -> Option<(u32, u32)> {
        Some(self.variation.plan(self.blob.width()?, self.blob.height()?).canvas)
    }

    /// See [`Storage::variant_url`]. It belongs to [`App::current`].
    pub fn url(&self) -> Result<String> {
        App::current()?.storage().variant_url(self)
    }

    /// Make it now, unless it's there already.
    pub async fn process(&self, db: &Db) -> Result<()> {
        App::of(db)?.storage().made(db, self).await.map(|_| ())
    }

    /// Its content.
    pub async fn download(&self, db: &Db) -> Result<Bytes> {
        App::of(db)?.storage().download_variant(db, self).await
    }
}

/// A variant that is in a service.
#[derive(Model, Debug, Clone, Default)]
#[model(table = "active_storage_variant_records")]
pub(super) struct VariantRecord {
    pub id: Id,
    pub blob_id: i64,
    /// Which one it is of those of the image.
    pub variation_digest: String,
    pub key: String,
    pub content_type: String,
    pub byte_size: i64,
    pub checksum: String,
    pub metadata: Metadata,
    pub created_at: DateTime<Utc>,
}

impl Model for VariantRecord {}

impl VariantRecord {
    pub fn info(&self, filename: String) -> FileInfo {
        FileInfo {
            key: self.key.clone(),
            filename,
            content_type: self.content_type.clone(),
            byte_size: self.byte_size.max(0) as u64,
            checksum: self.checksum.clone(),
        }
    }
}

/// Where variants are made, only a few at the same time, and none of them twice.
pub(super) struct Workshop {
    seats: Semaphore,
    /// Those that are being made.
    open: Mutex<HashMap<(i64, String), Weak<tokio::sync::Mutex<()>>>>,
}

impl Workshop {
    pub fn new(config: &StorageConfig) -> Self {
        let threads = match config.image_threads {
            0 => std::thread::available_parallelism().map_or(1, |cpus| cpus.get().div_ceil(2)),
            threads => threads,
        };
        Workshop { seats: Semaphore::new(threads), open: Mutex::default() }
    }

    fn turn(&self, blob_id: i64, digest: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        open.retain(|_, turn| turn.strong_count() > 0);
        let turn = open.entry((blob_id, digest.into())).or_default();
        turn.upgrade().unwrap_or_else(|| {
            let new = Arc::default();
            *turn = Arc::downgrade(&new);
            new
        })
    }
}

impl Storage {
    /// The content of a variant.
    pub async fn download_variant(&self, db: &Db, variant: &Variant) -> Result<Bytes> {
        let made = self.made(db, variant).await?;
        self.service(&variant.blob.service_name)?.download(&made.key, None).await?.into_bytes().await
    }

    /// What is known about a variant. It's made now if nobody has needed it before.
    pub(super) async fn made(&self, db: &Db, variant: &Variant) -> Result<VariantRecord> {
        supported()?;
        let db = &*home(db);
        let blob_id = variant.blob.id.ok_or_else(|| Error::msg(format!("{} has no variants before it's saved", variant.blob.filename)))?;
        let digest = sha256_hex(serde_json::to_string(&variant.variation)?);
        let known = VariantRecord::where_eq("blob_id", blob_id).where_eq("variation_digest", &digest);
        if let Some(made) = known.first(db).await? {
            return Ok(made);
        }
        let turn = self.workshop.turn(blob_id, &digest);
        let _turn = turn.lock().await;
        if let Some(made) = known.first(db).await? {
            return Ok(made);
        }
        match self.make(db, variant, blob_id, digest).await {
            // Another process was faster.
            Err(Error::RecordNotUnique(_)) => known.first_or_err(db).await,
            made => made,
        }
    }

    async fn make(&self, db: &Db, variant: &Variant, blob_id: i64, digest: String) -> Result<VariantRecord> {
        let blob = &variant.blob;
        // It needs memory for all of the image, so the next one has to wait before that.
        let seat = self.workshop.seats.acquire().await.map_err(|_| Error::msg("the app has ended"))?;
        let image = self.download(blob).await?;
        let (started, max_pixels) = (Instant::now(), u64::from(self.config.max_megapixels) * 1_000_000);
        let made = transform(image, &blob.content_type, variant.variation, max_pixels).await;
        monitoring::publish(
            "transform.storage",
            started,
            made.as_ref().err(),
            || json!({ "key": blob.key, "variation": variant.variation }),
        );
        let made = made?;
        drop(seat);

        let mut file = Attachable::new(&variant.filename(), made.content);
        let service = self.service(&blob.service_name)?;
        file.upload(service).await?;
        let uploaded = file.uploaded();
        let mut record = VariantRecord {
            blob_id,
            variation_digest: digest,
            key: file.blob.key,
            content_type: made.format.content_type().into(),
            byte_size: file.blob.byte_size,
            checksum: file.blob.checksum,
            ..Default::default()
        };
        record.metadata.insert("width".into(), made.width.into());
        record.metadata.insert("height".into(), made.height.into());
        let mirror =
            service.has_mirrors().then(|| MirrorJob { service_name: blob.service_name.clone(), file: record.info(variant.filename()) });
        let jobs = self.app()?;
        let saved = db.transaction(async move |tx| {
            record.save(&tx).await?;
            if let Some(mirror) = mirror {
                jobs.jobs().perform_later(mirror).await?;
            }
            Ok(record)
        });
        match (saved.await, uploaded) {
            (Ok(record), Some(uploaded)) => {
                let keep = async move |_: Db| {
                    uploaded.keep();
                    Ok(())
                };
                db.after_commit(keep).await?;
                Ok(record)
            }
            (Err(e), Some(uploaded)) => {
                uploaded.discard().await;
                Err(e)
            }
            (saved, None) => saved,
        }
    }
}

#[cfg(feature = "images")]
pub(super) fn supported() -> Result<()> {
    Ok(())
}

#[cfg(feature = "images")]
async fn transform(image: Bytes, content_type: &str, variation: Variation, max_pixels: u64) -> Result<super::transform::Made> {
    let content_type = content_type.to_string();
    crate::support::unblock(move || super::transform::transform(&image, &content_type, &variation, max_pixels)).await?
}

#[cfg(not(feature = "images"))]
mod without_images {
    use super::*;

    pub(in crate::storage) fn supported() -> Result<()> {
        Err(Error::Config("variants of images need the feature `images`: noolara = { features = [\"images\"], ... } in Cargo.toml".into()))
    }

    pub(super) struct Made {
        pub content: Vec<u8>,
        pub format: super::super::ImageFormat,
        pub width: u32,
        pub height: u32,
    }

    pub(super) async fn transform(_: Bytes, _: &str, _: Variation, _: u64) -> Result<Made> {
        supported().map(|_| unreachable!("nothing is supported"))
    }
}
#[cfg(not(feature = "images"))]
pub(super) use without_images::supported;
#[cfg(not(feature = "images"))]
use without_images::transform;
