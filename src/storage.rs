//! ActiveStorage: file uploads stored on disk, tracked in `active_storage_blobs`
//! and attached to records through `active_storage_attachments`.
//!
//! ```no_run
//! use noolara::prelude::*;
//!
//! async fn update_avatar(c: Context) -> noolara::Result<Response> {
//!     let db = c.db()?;
//!     let user_id = c.id()?;
//!     if let Some(file) = c.file("user[avatar]") {
//!         let storage = c.app().storage();
//!         let blob = storage.upload(db, file).await?;
//!         storage.attach_one(db, "User", user_id, "avatar", &blob).await?;
//!     }
//!     Ok(c.redirect_to(format!("/users/{user_id}")))
//! }
//! ```

use crate::app::App;
use crate::controller::Context;
use crate::error::{Error, Result};
use crate::http::url::{content_disposition, encode_segment};
use crate::http::{Request, Response, UploadedFile, file};
use crate::record::{Db, Migration, ModelSchema, Row, Schema};
use crate::support::time::now;
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::path::{Path, PathBuf};

/// A stored file.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Blob {
    pub id: i64,
    pub key: String,
    pub filename: String,
    pub content_type: String,
    pub byte_size: i64,
    pub checksum: String,
    pub created_at: DateTime<Utc>,
}

impl Blob {
    fn from_row(row: &Row) -> Result<Blob> {
        Ok(Blob {
            id: row.get_as("id")?,
            key: row.get_as("key")?,
            filename: row.get_as("filename")?,
            content_type: row.get_as("content_type")?,
            byte_size: row.get_as("byte_size")?,
            checksum: row.get_as("checksum")?,
            created_at: row.get_as("created_at")?,
        })
    }

    pub fn is_image(&self) -> bool {
        self.content_type.starts_with("image/")
    }

    /// Signed, permanent URL served by the app (`url_for(blob)`).
    pub fn url(&self, app: &App) -> String {
        let signed = app.message_verifier("ActiveStorage").generate(&self.id).unwrap_or_default();
        format!("{BLOBS}{signed}/{}", encode_segment(&self.filename))
    }
}

/// The disk service plus blob/attachment bookkeeping.
pub struct Storage {
    root: PathBuf,
}

/// The blob columns for a SELECT list. Quoted, because `key` is a reserved word in MySQL.
fn blob_columns(db: &Db, table: &str) -> String {
    let columns = ["id", "key", "filename", "content_type", "byte_size", "checksum", "created_at"];
    columns.map(|c| db.dialect().quote(&format!("{table}.{c}"))).join(", ")
}

impl Storage {
    pub fn new(root: PathBuf) -> Self {
        Storage { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Path of a blob's bytes on disk (`ab/cd/abcd...`).
    pub fn path_for(&self, key: &str) -> PathBuf {
        let safe: String = key.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
        let a = safe.get(0..2).unwrap_or("xx");
        let b = safe.get(2..4).unwrap_or("xx");
        self.root.join(a).join(b).join(&safe)
    }

    /// Store an uploaded file and create its blob.
    pub async fn upload(&self, db: &Db, file: &UploadedFile) -> Result<Blob> {
        self.create_blob(db, &file.data, &file.filename, &file.content_type).await
    }

    /// `ActiveStorage::Blob.create_and_upload!`.
    pub async fn create_blob(&self, db: &Db, data: &[u8], filename: &str, content_type: &str) -> Result<Blob> {
        let key = crate::support::secure_random_hex(14);
        let path = self.path_for(&key);
        if let Some(dir) = path.parent() {
            tokio::fs::create_dir_all(dir).await?;
        }
        tokio::fs::write(&path, data).await?;
        let filename = sanitize_filename(filename);
        let checksum = crate::security::sha256_hex(data);
        let created = now();
        let key_column = db.dialect().quote("key");
        let res = db
            .execute(
                &format!(
                    "INSERT INTO active_storage_blobs ({key_column}, filename, content_type, byte_size, checksum, created_at) \
                     VALUES (?, ?, ?, ?, ?, ?)"
                ),
                &[
                    key.clone().into(),
                    filename.clone().into(),
                    content_type.into(),
                    (data.len() as i64).into(),
                    checksum.clone().into(),
                    created.into(),
                ],
            )
            .await;
        let res = match res {
            Ok(r) => r,
            Err(e) => {
                let _ = tokio::fs::remove_file(&path).await;
                return Err(e);
            }
        };
        let id = match res.last_insert_id {
            Some(id) => id,
            None => db.scalar(&format!("SELECT id FROM active_storage_blobs WHERE {key_column} = ?"), &[key.clone().into()]).await?,
        };
        Ok(Blob { id, key, filename, content_type: content_type.into(), byte_size: data.len() as i64, checksum, created_at: created })
    }

    pub async fn find_blob(&self, db: &Db, id: i64) -> Result<Blob> {
        let row = db
            .fetch_optional(
                &format!("SELECT {} FROM active_storage_blobs WHERE id = ?", blob_columns(db, "active_storage_blobs")),
                &[id.into()],
            )
            .await?
            .ok_or_else(|| Error::RecordNotFound(format!("ActiveStorage::Blob with 'id'={id}")))?;
        Blob::from_row(&row)
    }

    /// Read a blob's bytes.
    pub async fn download(&self, blob: &Blob) -> Result<Vec<u8>> {
        Ok(tokio::fs::read(self.path_for(&blob.key)).await?)
    }

    /// Attach a blob to a record (`has_many_attached`).
    pub async fn attach(&self, db: &Db, record_type: &str, record_id: i64, name: &str, blob: &Blob) -> Result<()> {
        db.execute(
            "INSERT INTO active_storage_attachments (name, record_type, record_id, blob_id, created_at) VALUES (?, ?, ?, ?, ?)",
            &[name.into(), record_type.into(), record_id.into(), blob.id.into(), now().into()],
        )
        .await?;
        Ok(())
    }

    /// Replace the attachment (`has_one_attached`); the previous blob is purged.
    pub async fn attach_one(&self, db: &Db, record_type: &str, record_id: i64, name: &str, blob: &Blob) -> Result<()> {
        for old in self.attached(db, record_type, record_id, name).await? {
            if old.id != blob.id {
                self.purge(db, &old).await?;
            }
        }
        self.attach(db, record_type, record_id, name, blob).await
    }

    /// Blobs attached under `name`, oldest first.
    pub async fn attached(&self, db: &Db, record_type: &str, record_id: i64, name: &str) -> Result<Vec<Blob>> {
        let rows = db
            .fetch_all(
                &format!(
                    "SELECT {} FROM active_storage_blobs b JOIN active_storage_attachments a ON a.blob_id = b.id \
                     WHERE a.record_type = ? AND a.record_id = ? AND a.name = ? ORDER BY a.id",
                    blob_columns(db, "b")
                ),
                &[record_type.into(), record_id.into(), name.into()],
            )
            .await?;
        rows.iter().map(Blob::from_row).collect()
    }

    pub async fn attached_one(&self, db: &Db, record_type: &str, record_id: i64, name: &str) -> Result<Option<Blob>> {
        Ok(self.attached(db, record_type, record_id, name).await?.into_iter().last())
    }

    /// Typed helpers taking a model.
    pub async fn attach_to<M: ModelSchema>(&self, db: &Db, record: &M, name: &str, blob: &Blob) -> Result<()> {
        let id = record.id_value().as_i64().ok_or_else(|| Error::msg("cannot attach to an unsaved record"))?;
        self.attach_one(db, M::model_name(), id, name, blob).await
    }

    pub async fn attachment_of<M: ModelSchema>(&self, db: &Db, record: &M, name: &str) -> Result<Option<Blob>> {
        match record.id_value().as_i64() {
            Some(id) => self.attached_one(db, M::model_name(), id, name).await,
            None => Ok(None),
        }
    }

    /// Delete a blob, its attachments and its file.
    pub async fn purge(&self, db: &Db, blob: &Blob) -> Result<()> {
        db.execute("DELETE FROM active_storage_attachments WHERE blob_id = ?", &[blob.id.into()]).await?;
        db.execute("DELETE FROM active_storage_blobs WHERE id = ?", &[blob.id.into()]).await?;
        let _ = tokio::fs::remove_file(self.path_for(&blob.key)).await;
        Ok(())
    }

    /// Remove every attachment of a record (call from `destroy_dependents`).
    pub async fn purge_all_for(&self, db: &Db, record_type: &str, record_id: i64) -> Result<()> {
        let rows = db
            .fetch_all(
                "SELECT blob_id FROM active_storage_attachments WHERE record_type = ? AND record_id = ?",
                &[record_type.into(), record_id.into()],
            )
            .await?;
        for row in rows {
            let id: i64 = row.get_as("blob_id")?;
            if let Ok(blob) = self.find_blob(db, id).await {
                self.purge(db, &blob).await?;
            }
        }
        Ok(())
    }

    /// Whether a request is for the URL of a blob.
    pub(crate) fn serves(&self, request: &Request) -> bool {
        request.is_get() && request.path.starts_with(BLOBS)
    }
}

/// Where [`Blob::url`] leads: `/storage/blobs/<signed id>/<filename>`.
const BLOBS: &str = "/storage/blobs/";

pub(crate) async fn show(c: Context) -> Result<Response> {
    let signed = c.path().strip_prefix(BLOBS).and_then(|rest| rest.split('/').next()).unwrap_or_default();
    let id: Option<i64> = c.app().message_verifier("ActiveStorage").verify(signed);
    let id = id.ok_or_else(|| Error::RecordNotFound("ActiveStorage::Blob with this signature".into()))?;
    let storage = c.app().storage();
    let blob = storage.find_blob(c.db()?, id).await?;
    let response = file::send(c.request(), &storage.path_for(&blob.key)).await?.with_header("cache-control", "private, max-age=31536000");
    if !response.is_success() {
        return Ok(response);
    }
    // Never serve active content from our origin.
    let is_active = ["html", "svg", "javascript", "xml"].iter().any(|kind| blob.content_type.contains(kind));
    let is_shown = !is_active && (blob.is_image() || blob.content_type == "application/pdf" || blob.content_type.starts_with("video/"));
    let kind = if is_shown { "inline" } else { "attachment" };
    Ok(response
        .with_content_type(if is_active { "application/octet-stream" } else { &blob.content_type })
        .with_header("content-disposition", content_disposition(kind, &blob.filename)))
}

fn sanitize_filename(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let cleaned: String = base.chars().filter(|c| !c.is_control() && *c != '"').collect();
    if cleaned.trim().is_empty() { "file".into() } else { cleaned }
}

struct CreateActiveStorageTables;

impl Migration for CreateActiveStorageTables {
    fn version(&self) -> &'static str {
        "00000000000001"
    }
    fn name(&self) -> &'static str {
        "CreateActiveStorageTables"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table("active_storage_blobs", |t| {
            t.string("key").not_null().unique();
            t.string("filename").not_null();
            t.string("content_type").not_null();
            t.bigint("byte_size").not_null();
            t.string("checksum").not_null();
            t.datetime("created_at").not_null();
        });
        s.create_table("active_storage_attachments", |t| {
            t.string("name").not_null();
            t.string("record_type").not_null();
            t.bigint("record_id").not_null();
            t.references("blob").not_null().foreign_key("active_storage_blobs");
            t.datetime("created_at").not_null();
            t.index(&["record_type", "record_id", "name"], false);
        });
    }
}

static CREATE_STORAGE: CreateActiveStorageTables = CreateActiveStorageTables;

/// The framework's migration for Active Storage.
pub fn migrations() -> &'static [&'static dyn Migration] {
    static LIST: [&'static dyn Migration; 1] = [&CREATE_STORAGE];
    &LIST
}
