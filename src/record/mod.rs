//! ActiveRecord for Rust: models, queries, validations, callbacks, associations and
//! migrations over SQLite, PostgreSQL and MySQL.
//!
//! ```no_run
//! use noolara::prelude::*;
//!
//! #[derive(Model, Debug, Clone, Default, Serialize)]
//! pub struct Post {
//!     pub id: Id,
//!     #[validates(presence, length(min = 3, max = 120))]
//!     #[normalizes(squish)]
//!     pub title: String,
//!     pub body: String,
//!     pub published: bool,
//!     pub user_id: Option<i64>,
//!     pub user: BelongsTo<User>,
//!     pub created_at: Option<DateTime<Utc>>,
//!     pub updated_at: Option<DateTime<Utc>>,
//! }
//!
//! #[derive(Model, Debug, Clone, Default, Serialize)]
//! pub struct User {
//!     pub id: Id,
//!     #[validates(presence)]
//!     pub name: String,
//!     #[has_many(dependent = "destroy")]
//!     pub posts: HasMany<Post>,
//! }
//!
//! impl Model for User {}
//! impl Model for Post {
//!     async fn before_save(&mut self, _db: &Db) -> noolara::Result<()> {
//!         if self.published && self.body.is_blank() {
//!             return Err(Error::msg("there is nothing to publish"));
//!         }
//!         Ok(())
//!     }
//! }
//!
//! impl Post {
//!     pub fn published() -> Query<Post> {
//!         Post::where_eq("published", true)
//!     }
//! }
//!
//! # async fn demo(db: &Db) -> noolara::Result<()> {
//! let user = User::create(db, User { name: "Ada".into(), ..Default::default() }).await?;
//! let post = user.posts().create(db, Post { title: "Hello".into(), ..Default::default() }).await?;
//! let recent = Post::published().order_desc("created_at").limit(5).includes("user").all(db).await?;
//! # Ok(()) }
//! ```

pub mod associations;
#[doc(hidden)]
pub mod columns;
pub mod db;
pub(crate) mod dirty;
pub mod encryption;
pub mod errors;
mod exceptions;
mod global_id;
pub(crate) mod insert;
pub mod key;
pub mod migration;
pub mod model;
pub mod persistence;
pub mod query;
mod range;
mod tokens;
pub mod validations;
pub mod value;

pub use associations::{BelongsTo, HasMany, HasOne, Polymorphic};
pub use db::{Db, Dialect, ExecResult, FromRow, Row};
pub use encryption::Encryption;
pub use errors::{ErrorEntry, Errors};
pub use exceptions::no_touching;
pub use global_id::GlobalId;
pub use key::{Change, Id, IntoKey, KeyField, PrimaryKey};
pub use migration::{ColumnDef, ColumnType, Deferrable, IndexDef, Migration, MigrationStatus, Migrator, OnDelete, Schema, TableBuilder};
pub use model::{HasSecurePassword, Model, ModelSchema};
pub use persistence::Record;
#[doc(hidden)]
pub use persistence::{cache_key, changed_at};
pub use query::{Clause, Order, Page, Query};
pub use validations::UniquenessRule;
pub use value::{FromValue, IntoValues, Json, ListItem, ToValue, Value};

/// A future whose type doesn't tell what it does.
pub(crate) type BoxFuture<'a, T> = std::pin::Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Put a future into a box that doesn't say what is in it.
///
/// Callbacks need that: those of two models may save each other's records, and a future can't
/// contain itself. It's also for what applications use everywhere: the compiler gives up on futures
/// that are nested too deeply ("overflow evaluating the requirement"), and only looks as far as the
/// next box.
pub(crate) fn boxed<'a, T>(future: impl Future<Output = T> + Send + 'a) -> BoxFuture<'a, T> {
    Box::pin(future)
}
