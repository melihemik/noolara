//! ActiveRecord for Rust: models, queries, validations, callbacks, associations and
//! migrations over SQLite, PostgreSQL and MySQL.
//!
//! ```no_run
//! use noolara::prelude::*;
//!
//! #[derive(Model, Debug, Clone, Default, serde::Serialize)]
//! pub struct Post {
//!     pub id: Option<i64>,
//!     #[validates(presence, length(min = 3, max = 120))]
//!     pub title: String,
//!     pub body: String,
//!     pub published: bool,
//!     pub user_id: Option<i64>,
//!     pub created_at: Option<chrono::DateTime<chrono::Utc>>,
//!     pub updated_at: Option<chrono::DateTime<chrono::Utc>>,
//! }
//!
//! impl Model for Post {
//!     fn before_save(&mut self) -> noolara::Result<()> {
//!         self.title = self.title.trim().to_string();
//!         Ok(())
//!     }
//! }
//!
//! impl Post {
//!     pub fn published() -> Query<Post> {
//!         Post::query().where_eq("published", true)
//!     }
//! }
//!
//! # async fn demo(db: &Db) -> noolara::Result<()> {
//! let mut post = Post { title: "Hello".into(), ..Default::default() };
//! post.save(db).await?;
//! let recent = Post::published().order_desc("created_at").limit(5).all(db).await?;
//! # Ok(()) }
//! ```

pub mod db;
pub mod errors;
pub mod migration;
pub mod model;
pub mod query;
pub mod validations;
pub mod value;

pub use db::{Db, Dialect, ExecResult, FromRow, Row};
pub use errors::{ErrorEntry, Errors};
pub use migration::{ColumnDef, ColumnType, Migration, MigrationStatus, Migrator, OnDelete, Schema, TableBuilder};
pub use model::{DigestField, HasSecurePassword, Model, ModelSchema, Record, TimestampField, cast_param};
pub use query::{Page, Query};
pub use validations::UniquenessRule;
pub use value::{FromValue, IntoValues, Json, ToValue, Value};
