//! The tables for files.

use crate::record::{ColumnType, Dialect, Migration, Schema};

pub(super) const BLOBS: &str = "active_storage_blobs";
pub(super) const ATTACHMENTS: &str = "active_storage_attachments";
pub(super) const VARIANTS: &str = "active_storage_variant_records";

struct CreateActiveStorageTables;

impl Migration for CreateActiveStorageTables {
    fn version(&self) -> &'static str {
        "00000000000001"
    }
    fn name(&self) -> &'static str {
        "CreateActiveStorageTables"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table(BLOBS, |t| {
            t.string("key").not_null().unique();
            t.string("filename").not_null();
            t.string("content_type").not_null();
            t.bigint("byte_size").not_null();
            t.string("checksum").not_null();
            t.datetime("created_at").not_null();
        });
        s.create_table(ATTACHMENTS, |t| {
            t.string("name").not_null();
            t.string("record_type").not_null();
            t.bigint("record_id").not_null();
            t.references("blob").not_null().foreign_key(BLOBS);
            t.datetime("created_at").not_null();
            t.index(&["record_type", "record_id", "name"], false);
        });
    }
}

/// Several services, files of records with any kind of key, and variants of images.
struct ExtendActiveStorageTables;

/// A file can't be attached twice to the same record.
const UNIQUE: (&[&str], &str) = (&["record_type", "record_id", "name", "blob_id"], "index_active_storage_attachments_uniqueness");

impl Migration for ExtendActiveStorageTables {
    fn version(&self) -> &'static str {
        "00000000000005"
    }
    fn name(&self) -> &'static str {
        "ExtendActiveStorageTables"
    }
    fn up(&self, s: &mut Schema) {
        s.add_column(BLOBS, "metadata", ColumnType::Json);
        s.add_column(BLOBS, "service_name", ColumnType::String(None)).not_null().default("local");
        s.remove_index(ATTACHMENTS, &["record_type", "record_id", "name"]);
        // As long as MySQL allows with an index on all of these columns.
        s.change_column(ATTACHMENTS, "record_id", ColumnType::String(Some(191))).not_null();
        s.add_index(ATTACHMENTS, UNIQUE.0, true).name(UNIQUE.1);
        s.only(Dialect::Postgres, |s| {
            // Times were texts in version 0.2.
            for table in [BLOBS, ATTACHMENTS] {
                s.change_column(table, "created_at", ColumnType::DateTime);
            }
        });
        s.create_table(VARIANTS, |t| {
            t.references("blob").not_null().foreign_key(BLOBS);
            t.string("variation_digest").not_null();
            t.string("key").not_null().unique();
            t.string("content_type").not_null();
            t.bigint("byte_size").not_null();
            t.string("checksum").not_null();
            t.json("metadata");
            t.datetime("created_at").not_null();
            t.index(&["blob_id", "variation_digest"], true);
        });
    }
    fn down(&self, s: &mut Schema) {
        s.drop_table(VARIANTS);
        s.remove_index(ATTACHMENTS, UNIQUE.0).name(UNIQUE.1);
        s.change_column(ATTACHMENTS, "record_id", ColumnType::BigInt).not_null();
        s.add_index(ATTACHMENTS, &["record_type", "record_id", "name"], false);
        s.remove_column(BLOBS, "service_name");
        s.remove_column(BLOBS, "metadata");
    }
}

/// The framework's migrations for Active Storage.
pub fn migrations() -> &'static [&'static dyn Migration] {
    &[&CreateActiveStorageTables, &ExtendActiveStorageTables]
}
