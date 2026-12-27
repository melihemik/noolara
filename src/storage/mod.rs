//! Files that belong to records (Active Storage): avatars, photos, invoices.
//!
//! A model says which files it has, and they are saved along with it:
//!
//! ```no_run
//! use noolara::prelude::*;
//!
//! #[derive(Model, Debug, Clone, Default, Serialize)]
//! struct User {
//!     id: Id,
//!     name: String,
//!     #[validates(content_type(in = "image/*"), size(max = "5 MB"))]
//!     avatar: HasOneAttached,
//!     documents: HasManyAttached,
//! }
//! impl Model for User {}
//!
//! async fn update(c: Context) -> noolara::Result<Response> {
//!     let mut user = User::query().includes("avatar").includes("documents").find(c.db()?, c.id()?).await?;
//!     let params = c.params().expect("user", &["name", "avatar", "documents[]"])?;
//!     if user.update(c.db()?, &params).await.is_ok() {
//!         return Ok(c.redirect_to(c.path_for("user", &[&user.id])?));
//!     }
//!     c.render_status(422, "users/edit", context! { user })
//! }
//! ```
//!
//! The files are in tables of the framework, so models need no columns for them.
//!
//! # In templates
//!
//! ```text
//! {% if user.avatar %}{{ image_tag(user.avatar, alt=user.name) }}{% endif %}
//! {% for document in user.documents %}
//!   {{ link_to(document.filename, document) }} ({{ document.byte_size | number_to_human_size }})
//! {% endfor %}
//!
//! {% call(f) form_with(model=user) %}
//!   {{ f.file_field("avatar", accept="image/*") }}
//!   {{ f.file_field("documents", multiple=true) }}
//! {% endcall %}
//! ```
//!
//! As with associations, the files have to be loaded: `User::query().includes("avatar")`.
//!
//! Whoever knows the URL of a file can get it. Nobody can guess one, but people pass them on. If
//! only some may see a file, use an action of your own with
//! [`c.send_blob(&file)`](crate::controller::Context::send_blob).
//!
//! # Smaller images
//!
//! There can be other versions of an image: with another size, only a part of it, or in another
//! format. A model has names for those that it needs:
//!
//! ```
//! # use noolara::prelude::*;
//! #[derive(Model, Debug, Clone, Default, Serialize)]
//! struct User {
//!     id: Id,
//!     #[has_one_attached(
//!         variant(name = "thumb", resize_to_fill = [100, 100], preprocessed),
//!         variant(name = "wide", resize_to_limit = [800, _], format = "webp", quality = 70)
//!     )]
//!     avatar: HasOneAttached,
//! }
//! # impl Model for User {}
//! ```
//!
//! ```text
//! {{ image_tag(user.avatar.variant("thumb"), width=100, height=100) }}
//! {{ image_tag(user.avatar.variant(resize_to_fit=[300, none], grayscale=true)) }}
//! ```
//!
//! [`Variation`] has everything that can be done. A variant is made when a browser asks for it for
//! the first time, or by a job right after the image was attached if it's `preprocessed`, and it's
//! kept as long as the image. Drawings (SVG) and [files that aren't images](#pdfs-and-videos) have
//! no variants. There templates show the file itself, and `user.avatar.is_variable` tells which case
//! it is.
//!
//! This needs the feature `images` of noolara. Code for images is slow unless it's optimized, so
//! this belongs in `Cargo.toml` as well:
//!
//! ```toml
//! [profile.dev.package."*"]
//! opt-level = 2
//! ```
//!
//! # PDFs and videos
//!
//! Other files can have an image that stands for them: the first page of a PDF, or a moment of a
//! video. A page shows it in every size that there can be of an image, and `representation` is
//! right for all files:
//!
//! ```text
//! {% for document in user.documents %}
//!   {{ link_to(image_tag(document.representation(resize_to_limit=[200, 200])), document) }}
//! {% endfor %}
//! {{ video_tag(film.recording, poster=film.recording.preview("wide"), controls=true) }}
//! ```
//!
//! If there can be no image, `representation` is the file itself and `preview` nothing at all.
//! `document.is_representable` tells which case it is.
//!
//! Programs that are installed next to the app draw these images: `pdftoppm` of Poppler or `mutool`
//! of MuPDF for PDFs, `ffmpeg` for videos. For Debian and Ubuntu, that's
//! `apt-get install poppler-utils ffmpeg`. Without them there are no such images, and nothing else
//! is missing. [`StoragePaths`](crate::config::StoragePaths) are for programs in unusual places.
//! With a [`Previewer`], an app has images for more kinds of files.
//!
//! If `ffprobe` is there, which belongs to FFmpeg, a job looks at new videos and sounds, and adds what
//! it finds to their [`metadata`](Blob::metadata): how large a video is, and how [long](Blob::duration)
//! it takes. An [`Analyzer`] of the app can do the same for other files.
//!
//! Files that these programs can't read, or not within 30 seconds, have no image. That's remembered,
//! so nobody has to wait for it twice.
//!
//! # Files before the form
//!
//! The larger the files are, the longer people wait after they have pressed the button, and when
//! something else in the form is wrong, they have to choose all files again. With
//! `f.file_field("documents", multiple=true, direct_upload=true)` the browser sends the files
//! first, without going through the app if the service is S3, and the form only contains their
//! [`signed_id`](Blob::signed_id). The page needs a script for that:
//!
//! ```js
//! import * as ActiveStorage from "@rails/activestorage"
//! ActiveStorage.start()
//! ```
//!
//! If the form comes back with errors, `file_field` still has the files that
//! were sent this way. Those whose form never comes are deleted by [`PurgeUnattachedJob`].
//!
//! # Services
//!
//! Files are in the directory `storage` of the app, unless there is another service for them:
//!
//! ```toml
//! [storage]
//! service = "large_disk"
//!
//! [storage.services.large_disk]
//! type = "disk"
//! root = "/mnt/files"
//!
//! [storage.services.careful]
//! type = "mirror"       # the files are in both
//! primary = "large_disk"
//! mirrors = ["local"]
//! ```
//!
//! A field can have one of its own: `#[has_one_attached(service = "careful")]`. For other places
//! implement [`Service`].
//!
//! # Amazon S3
//!
//! With the feature `s3` of noolara, files can be in a bucket of Amazon S3, or in another place
//! that works the same way, such as Cloudflare R2, DigitalOcean Spaces, or MinIO:
//!
//! ```toml
//! [storage]
//! service = "amazon"
//!
//! [storage.services.amazon]
//! type = "s3"
//! bucket = "my-files"
//! region = "eu-central-1"
//!
//! [storage.services.cloudflare]
//! type = "s3"
//! bucket = "my-files"
//! region = "auto"
//! endpoint = "https://<account>.r2.cloudflarestorage.com"
//! ```
//!
//! [`S3Config`](crate::config::S3Config) has all settings. The keys belong into the credentials:
//!
//! ```toml
//! [storage.services.amazon]
//! access_key_id = "..."
//! secret_access_key = "..."
//! ```
//!
//! If there are none, the app looks where Amazon's own programs do: in `AWS_ACCESS_KEY_ID` and
//! `AWS_SECRET_ACCESS_KEY`, in `~/.aws/credentials`, and for the role of the machine or container
//! that it runs on. They need the permissions `s3:PutObject`, `s3:GetObject`, `s3:DeleteObject`,
//! `s3:ListBucket` and `s3:AbortMultipartUpload`.
//!
//! Browsers get the files from the bucket, with URLs that work for `storage.urls_expire_in`
//! seconds. If there is a content security policy, it has to allow this place for images, and for
//! connections if browsers also [send files](#files-before-the-form) there. Then the bucket has to
//! allow it as well (CORS):
//!
//! ```json
//! [{
//!   "AllowedOrigins": ["https://www.example.com"],
//!   "AllowedMethods": ["PUT"],
//!   "AllowedHeaders": ["Content-Type", "Content-MD5", "Content-Disposition"],
//!   "MaxAgeSeconds": 3600
//! }]
//! ```
//!
//! Files with more than 16 MB are sent in parts. If the app is killed in the middle, the parts
//! that have arrived stay there: let the bucket delete them after some days, with a lifecycle rule
//! for incomplete uploads.
//!
//! # Without models
//!
//! ```no_run
//! # use noolara::prelude::*;
//! # async fn demo(app: App, db: &Db) -> noolara::Result<()> {
//! let storage = app.storage();
//! let blob = storage.upload(db, Attachable::new("report.csv", "name,score\nAda,10\n")).await?;
//! println!("{} is at {}", blob.filename, storage.url(&blob)?);
//! let content = storage.download(&blob).await?;
//! storage.purge(db, &blob).await?;
//! # Ok(()) }
//! ```

mod analysis;
mod attachable;
mod attached;
mod blob;
mod identify;
mod jobs;
mod local;
mod migrations;
mod previews;
mod programs;
mod records;
mod service;
mod serving;
#[cfg(feature = "images")]
mod transform;
mod variants;
mod variation;
mod view;

pub use analysis::Analyzer;
pub use attachable::Attachable;
pub use attached::{Attachment, HasManyAttached, HasOneAttached};
pub(crate) use blob::tidy_filename;
pub use blob::{Blob, Metadata};
pub use jobs::{AnalyzeJob, MirrorJob, PurgeJob, PurgeUnattachedJob, TransformJob};
pub use local::LocalFile;
pub use migrations::migrations;
pub use previews::Previewer;
#[cfg(feature = "s3")]
pub use service::S3;
pub use service::{Access, Destination, Disk, FileInfo, Memory, Service};
pub use serving::DirectUpload;
pub use variants::Variant;
pub use variation::{ImageFormat, Variation};

#[doc(hidden)]
pub use attached::AttachedField;
#[doc(hidden)]
pub use records::{AttachmentOptions, Dependent, attached};
#[doc(hidden)]
pub use variants::NamedVariant;

pub(crate) use jobs::register as register_jobs;
pub(crate) use records::{Uploads, destroy, has_changes, home, preload, prepare, reset, save, upload};
pub(crate) use view::{FileValue, image_for};

use crate::app::{App, AppInner};
use crate::config::{Config, ServiceConfig, StorageConfig};
use crate::error::{Error, Result};
use crate::http::Body;
use crate::record::{BoxFuture, Db, Query, Record, boxed};
use crate::security::MessageVerifier;
use crate::support::time::now;
use analysis::AnyAnalyzer;
use attachable::Source;
use bytes::Bytes;
use chrono::Duration;
use identify::HEAD;
use previews::AnyPreviewer;
use service::{Mirror, SharedService, Watched};
use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::{Arc, Weak};
use variants::Workshop;

/// The services that keep files: `app.storage()`. See [the module](self).
pub struct Storage {
    config: StorageConfig,
    /// Those that can't work say why, once they are used.
    services: BTreeMap<String, Result<SharedService, String>>,
    workshop: Workshop,
    /// The first one that accepts a file is responsible for it.
    previewers: Vec<Box<dyn AnyPreviewer>>,
    analyzers: Vec<Box<dyn AnyAnalyzer>>,
    app: Weak<AppInner>,
}

fn shared(service: impl Service) -> SharedService {
    Arc::new(service)
}

/// What an application adds to what noolara has.
#[derive(Default)]
pub(crate) struct Registered {
    services: BTreeMap<String, SharedService>,
    previewers: Vec<Box<dyn AnyPreviewer>>,
    analyzers: Vec<Box<dyn AnyAnalyzer>>,
}

impl Registered {
    pub fn service(&mut self, name: &str, service: impl Service) {
        self.services.insert(name.into(), shared(service));
    }

    pub fn previewer(&mut self, previewer: impl Previewer) {
        self.previewers.push(Box::new(previewer));
    }

    pub fn analyzer(&mut self, analyzer: impl Analyzer) {
        self.analyzers.push(Box::new(analyzer));
    }
}

struct Setup<'a> {
    config: &'a Config,
    done: BTreeMap<String, Result<SharedService, String>>,
    /// The services that wait for the ones that they consist of.
    open: Vec<String>,
}

impl Setup<'_> {
    fn service(&mut self, name: &str) -> Result<SharedService, String> {
        if let Some(service) = self.done.get(name) {
            return service.clone();
        }
        if self.open.iter().any(|open| open == name) {
            return Err(format!("the storage service {name:?} is a mirror of itself"));
        }
        self.open.push(name.into());
        let service = self.set_up(name);
        self.open.pop();
        self.done.insert(name.into(), service.clone());
        service
    }

    fn set_up(&mut self, name: &str) -> Result<SharedService, String> {
        let disk = |root: &str| shared(Disk::new(self.config.path(root)));
        let service = match self.config.storage.services.get(name) {
            Some(ServiceConfig::Disk { root }) => disk(root),
            Some(ServiceConfig::Memory) => shared(Memory::default()),
            #[cfg(feature = "s3")]
            Some(ServiceConfig::S3(bucket)) => {
                shared(S3::new(bucket.clone()).map_err(|e| format!("the storage service {name:?} can't work: {e}"))?)
            }
            #[cfg(not(feature = "s3"))]
            Some(ServiceConfig::S3(_)) => return Err(format!("the storage service {name:?} needs the feature `s3` of noolara")),
            Some(ServiceConfig::Mirror { primary, mirrors }) => {
                let primary = self.service(primary)?;
                let mirrors = mirrors.iter().map(|name| self.service(name)).collect::<Result<_, _>>()?;
                // It does nothing itself, and one hears about the others.
                return Ok(shared(Mirror { primary, mirrors }));
            }
            None if name == "local" => disk(&self.config.storage.root),
            None => return Err(unknown(name)),
        };
        Ok(watched(name, service))
    }
}

fn watched(name: &str, service: SharedService) -> SharedService {
    shared(Watched { name: name.into(), service })
}

fn unknown(name: &str) -> String {
    format!("there is no storage service {name:?}. Describe it in [storage.services.{name}], or add it with `Application::storage_service`")
}

impl Storage {
    pub(crate) fn new(config: &Config, registered: Registered) -> Result<Storage> {
        let Registered { services, mut previewers, mut analyzers } = registered;
        let done = services.into_iter().map(|(name, service)| (name.clone(), Ok(watched(&name, service)))).collect();
        let mut setup = Setup { config, done, open: Vec::new() };
        for name in config.storage.services.keys().map(String::as_str).chain(["local"]) {
            let _ = setup.service(name);
        }
        setup.service(&config.storage.service).map_err(Error::Config)?;
        let (services, workshop) = (setup.done, Workshop::new(&config.storage));
        previewers.extend(previews::own(config));
        analyzers.extend(analysis::own(config));
        Ok(Storage { config: config.storage.clone(), services, workshop, previewers, analyzers, app: Weak::new() })
    }

    pub(crate) fn of_app(self, app: Weak<AppInner>) -> Self {
        Storage { app, ..self }
    }

    fn app(&self) -> Result<App> {
        App::upgrade(&self.app).ok_or_else(|| Error::msg("the app has ended"))
    }

    pub(crate) fn service(&self, name: &str) -> Result<&SharedService> {
        let service = self.services.get(name).ok_or_else(|| Error::Config(unknown(name)))?;
        service.as_ref().map_err(|problem| Error::Config(problem.clone()))
    }

    fn verifier(&self) -> Result<MessageVerifier> {
        Ok(self.app()?.message_verifier("ActiveStorage"))
    }

    /// Keep a file that doesn't belong to a record. It's deleted by
    /// [`purge_unattached`](Self::purge_unattached), unless it's attached to one until then.
    pub async fn upload(&self, db: &Db, file: impl Into<Attachable>) -> Result<Blob> {
        let (db, mut file) = (&*home(db), file.into());
        if let Source::SignedId(id) = &file.source {
            return self.find_sent(db, id).await?.ok_or_else(|| Error::RecordNotFound("the file".into()));
        }
        self.store(db, &mut file, None).await?;
        let uploaded = file.uploaded();
        let saved = db.join_transaction(async move |tx| {
            self.keep(&tx, &mut file).await?;
            Ok(file.blob)
        });
        match (saved.await, uploaded) {
            (Err(e), Some(uploaded)) => {
                uploaded.discard().await;
                Err(e)
            }
            (saved, _) => saved,
        }
    }

    /// Give a new file to a service.
    fn store<'a>(&'a self, db: &'a Db, file: &'a mut Attachable, service: Option<&'a str>) -> BoxFuture<'a, Result<()>> {
        boxed(async move {
            if !file.source.is_here() {
                return Ok(());
            }
            if !file.blob.key.is_empty() && Blob::where_eq("key", &file.blob.key).exists(&home(db)).await? {
                return Err(Error::msg(format!("there is a file with the key {} already", file.blob.key)));
            }
            if file.blob.service_name.is_empty() {
                file.blob.service_name = service.unwrap_or(&self.config.service).into();
            }
            file.upload(self.service(&file.blob.service_name)?).await
        })
    }

    /// Remember a file that was uploaded. It stays if the transaction is committed.
    async fn keep(&self, db: &Db, file: &mut Attachable) -> Result<()> {
        let Some(uploaded) = file.uploaded() else { return Ok(()) };
        file.blob.save(db).await?;
        if uploaded.is_mirrored() {
            let job = MirrorJob { service_name: file.blob.service_name.clone(), file: file.blob.info() };
            self.app()?.jobs().perform_later(job).await?;
        }
        file.source = Source::Stored;
        db.after_commit(async move |_| {
            uploaded.keep();
            Ok(())
        })
        .await
    }

    /// The content of a file.
    pub async fn download(&self, blob: &Blob) -> Result<Bytes> {
        self.open(blob, None).await?.into_bytes().await
    }

    /// The content of a file, or some bytes of it, without having all of it in memory at once.
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # async fn demo(app: App, blob: &Blob) -> noolara::Result<()> {
    /// let beginning = app.storage().open(blob, Some(0..1024)).await?.into_bytes().await?;
    /// # Ok(()) }
    /// ```
    pub async fn open(&self, blob: &Blob, range: Option<Range<u64>>) -> Result<Body> {
        self.service(&blob.service_name)?.download(&blob.key, range).await
    }

    /// What stands for a file in forms and URLs, instead of its id, which anyone could guess.
    pub fn signed_id(&self, blob: &Blob) -> Result<String> {
        let id = blob.id.ok_or_else(|| Error::msg(format!("{} has no address yet, because it isn't saved", blob.filename)))?;
        self.verifier()?.generate(&id)
    }

    /// The file with a [`signed_id`](Self::signed_id), if there is one.
    pub async fn find_signed(&self, db: &Db, signed_id: &str) -> Result<Option<Blob>> {
        match self.verifier()?.verify::<i64>(signed_id) {
            Some(id) => Blob::find_by(&home(db), "id", id).await,
            None => Ok(None),
        }
    }

    /// The file that a form names. If the browser has sent it to the service itself, it's looked
    /// at now, since nobody has done that yet.
    async fn find_sent(&self, db: &Db, signed_id: &str) -> Result<Option<Blob>> {
        let Some(blob) = self.find_signed(db, signed_id).await? else { return Ok(None) };
        self.receive(db, blob).await
    }

    /// The files with these ids, without those that a browser has announced but not sent.
    pub(crate) async fn find_all(&self, db: &Db, ids: &[i64]) -> Result<Vec<Blob>> {
        let mut found = Vec::new();
        for blob in Blob::query().where_in("id", ids).all(&home(db)).await? {
            found.extend(self.receive(db, blob).await?);
        }
        Ok(found)
    }

    /// Look at a file that a browser has sent, if nobody has done that yet.
    async fn receive(&self, db: &Db, mut blob: Blob) -> Result<Option<Blob>> {
        if blob.is_awaited() {
            let head = match self.open(&blob, Some(0..HEAD as u64)).await {
                Ok(head) => head.into_bytes().await?,
                Err(Error::RecordNotFound(_)) => return Ok(None),
                Err(e) => return Err(e),
            };
            blob.arrived(&head);
            blob.save(&home(db)).await?;
        }
        Ok(Some(blob))
    }

    /// Delete a file, unless it's attached to a record.
    pub async fn purge(&self, db: &Db, blob: &Blob) -> Result<()> {
        let db = &*home(db);
        let Some(id) = *blob.id else { return Ok(()) };
        let variants = Query::<()>::table(migrations::VARIANTS).where_eq("blob_id", id);
        let work = async move |tx: Db| {
            if records::is_attached(&tx, id).await? {
                return Ok(None);
            }
            let mut keys: Vec<String> = variants.clone().pluck(&tx, "key").await?;
            variants.delete_all(&tx).await?;
            Blob::where_eq("id", id).delete_all(&tx).await?;
            keys.push(blob.key.clone());
            Ok(Some(keys))
        };
        let keys = match db.transaction(work).await {
            Ok(Some(keys)) => keys,
            // Somebody has just attached it.
            Ok(None) | Err(Error::InvalidForeignKey(_)) => return Ok(()),
            Err(e) => return Err(e),
        };
        let service = self.service(&blob.service_name)?.clone();
        db.after_commit(async move |_| {
            for key in keys {
                service.delete(&key).await?;
            }
            Ok(())
        })
        .await
    }

    /// Delete the files that are older than this and don't belong to a record. Tells how many
    /// there were. [`PurgeUnattachedJob`] does it regularly.
    pub async fn purge_unattached(&self, db: &Db, older_than: Duration) -> Result<u64> {
        let old = Blob::unattached().filter("created_at < ?", [now() - older_than]).order("id").limit(100);
        let (mut purged, mut last) = (0, 0);
        loop {
            let blobs = old.clone().filter("id > ?", [last]).all(&home(db)).await?;
            let Some(id) = blobs.last().and_then(|blob| *blob.id) else { return Ok(purged) };
            last = id;
            for blob in &blobs {
                self.purge(db, blob).await?;
                purged += 1;
            }
        }
    }
}
