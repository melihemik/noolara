//! Associations between models: `belongs_to`, `has_one` and `has_many`, also through a join
//! model, a plain join table, or a polymorphic type column.
//!
//! An association is a field of the model:
//!
//! ```
//! use noolara::prelude::*;
//!
//! #[derive(Model, Clone, Debug, Default, Serialize)]
//! pub struct Post {
//!     pub id: Id,
//!     pub title: String,
//!     pub user_id: i64,
//!     pub user: BelongsTo<User>,
//!     #[has_many(dependent = "destroy")]
//!     pub comments: HasMany<Comment>,
//! }
//!
//! #[derive(Model, Clone, Debug, Default, Serialize)]
//! pub struct Comment {
//!     pub id: Id,
//!     pub body: String,
//!     pub post_id: i64,
//!     #[belongs_to(counter_cache, touch)]
//!     pub post: BelongsTo<Post>,
//! }
//!
//! #[derive(Model, Clone, Debug, Default, Serialize)]
//! pub struct User {
//!     pub id: Id,
//!     pub name: String,
//!     pub posts: HasMany<Post>,
//!     #[has_many(through = "posts")]
//!     pub comments: HasMany<Comment>,
//! }
//!
//! # impl Model for Post {} impl Model for Comment {} impl Model for User {}
//! # async fn demo(db: &Db) -> noolara::Result<()> {
//! // The method of the same name is a query (or loads the one record).
//! let post = Post::find(db, 1).await?;
//! let recent = post.comments().order_desc("id").limit(5).all(db).await?;
//! let author = post.user(db).await?;
//!
//! // `includes` loads the fields for many records with one query each.
//! let posts = Post::query().includes("user, comments").all(db).await?;
//! for post in &posts {
//!     println!("{} by {}: {}", post.title, post.user.required()?.name, post.comments.get()?.len());
//! }
//! # Ok(()) }
//! ```
//!
//! # Parents of several models
//!
//! If posts and photos can both have comments, a comment needs two columns for its parent: one for
//! the key, and one for the name of the model. In migrations, that is
//! `t.references("commentable").polymorphic()`. An enum says which models these can be:
//!
//! ```
//! use noolara::prelude::*;
//!
//! #[derive(Polymorphic, Clone, Debug, Serialize)]
//! #[serde(untagged)] // For templates, it's the post or the photo itself.
//! pub enum Commentable {
//!     Post(Post),
//!     Photo(Photo),
//! }
//!
//! #[derive(Model, Clone, Debug, Default, Serialize)]
//! pub struct Comment {
//!     pub id: Id,
//!     pub body: String,
//!     pub commentable_type: String,
//!     pub commentable_id: i64,
//!     #[belongs_to(polymorphic)]
//!     pub commentable: BelongsTo<Commentable>,
//! }
//!
//! #[derive(Model, Clone, Debug, Default, Serialize)]
//! pub struct Post {
//!     pub id: Id,
//!     pub title: String,
//!     #[has_many(as = "commentable", dependent = "destroy")]
//!     pub comments: HasMany<Comment>,
//! }
//!
//! #[derive(Model, Clone, Debug, Default, Serialize)]
//! pub struct Photo {
//!     pub id: Id,
//!     pub caption: String,
//!     #[has_many(as = "commentable", dependent = "destroy")]
//!     pub comments: HasMany<Comment>,
//! }
//!
//! # impl Model for Comment {} impl Model for Post {} impl Model for Photo {}
//! # tokio::runtime::Runtime::new().unwrap().block_on(async {
//! # let db = &Db::memory().await?;
//! # db.execute_batch("CREATE TABLE posts (id INTEGER PRIMARY KEY, title TEXT); CREATE TABLE photos (id INTEGER PRIMARY KEY, caption TEXT);
//! #     CREATE TABLE comments (id INTEGER PRIMARY KEY, body TEXT, commentable_type TEXT, commentable_id INTEGER)").await?;
//! # let post = Post::create(db, Post { title: "Hello".into(), ..Default::default() }).await?;
//! # let photo = Photo::create(db, Photo { caption: "The sea".into(), ..Default::default() }).await?;
//! post.comments().create(db, Comment { body: "Hi!".into(), ..Default::default() }).await?;
//! Comment::create(db, Comment { body: "Nice!".into(), commentable: BelongsTo::of(photo), ..Default::default() }).await?;
//!
//! let mut lines = Vec::new();
//! for comment in Comment::query().includes("commentable").all(db).await? {
//!     let subject = match comment.commentable.required()? {
//!         Commentable::Post(post) => &post.title,
//!         Commentable::Photo(photo) => &photo.caption,
//!     };
//!     lines.push(format!("{} ({subject})", comment.body));
//! }
//! assert_eq!(lines, ["Hi! (Hello)", "Nice! (The sea)"]);
//! # Ok::<(), noolara::Error>(()) }).unwrap();
//! ```
//!
//! `noolara generate model Comment body:text commentable:references{post.photo}` writes all of this.
//!
//! Such an association can do what others can, and there is a bit more to know:
//!
//! * `includes("commentable.author, commentable.tags")` also works if only some of the models have
//!   authors or tags.
//! * `Comment::query().where_record("commentable", &photo)` finds the comments on a photo, and
//!   `where_eq("commentable_type", "Photo")` those on all photos.
//! * The database can't make sure that the parent exists, as a foreign key would.
//!   `where_missing("commentable")` finds the comments that have lost theirs.
//! * There is no table that `joins("commentable")` could be about. If a query needs the columns of
//!   the photos, the model can have a second association with the same columns, for one of them:
//!   `#[belongs_to(polymorphic, optional, foreign_key = "commentable_id", foreign_type =
//!   "commentable_type")] pub photo: BelongsTo<Photo>`.
//! * If some of the models have numbers for keys and others have UUIDs, the column for the key has
//!   to be a text: `t.references("commentable").polymorphic().of_type(ColumnType::String(None))`
//!   and `commentable_id: String`.
//!
//! # Delegated types
//!
//! The entries of a journal can be messages or notes. What all entries have, such as an author, is in
//! the table `entries`, so that one query is enough for a list of them. The rest is in a table for
//! each type, and Rails calls this `delegated_type`. It's the same kind of association, but here the
//! parent is a part of the record:
//!
//! ```
//! # use noolara::prelude::*;
//! #[derive(Polymorphic, Clone, Debug, Serialize)]
//! #[serde(untagged)]
//! pub enum Entryable {
//!     Message(Message),
//!     Note(Note),
//! }
//!
//! #[derive(Model, Clone, Debug, Default, Serialize)]
//! pub struct Entry {
//!     pub id: Id,
//!     pub author: String,
//!     pub entryable_type: String,
//!     pub entryable_id: i64,
//!     /// It's destroyed with the entry, and one form is enough for both.
//!     #[belongs_to(polymorphic, dependent = "destroy", nested)]
//!     pub entryable: BelongsTo<Entryable>,
//!     pub updated_at: DateTime<Utc>,
//! }
//!
//! #[derive(Model, Clone, Debug, Default, Serialize)]
//! pub struct Message {
//!     pub id: Id,
//!     #[validates(presence)]
//!     pub subject: String,
//!     /// A change of the message is a change of the entry.
//!     #[has_one(as = "entryable", touch)]
//!     pub entry: HasOne<Entry>,
//! }
//!
//! #[derive(Model, Clone, Debug, Default, Serialize)]
//! pub struct Note {
//!     pub id: Id,
//!     pub text: String,
//!     #[has_one(as = "entryable", touch)]
//!     pub entry: HasOne<Entry>,
//! }
//!
//! # impl Model for Entry {} impl Model for Message {} impl Model for Note {}
//! # tokio::runtime::Runtime::new().unwrap().block_on(async {
//! # let db = &Db::memory().await?;
//! # db.execute_batch("CREATE TABLE messages (id INTEGER PRIMARY KEY, subject TEXT); CREATE TABLE notes (id INTEGER PRIMARY KEY, text TEXT);
//! #     CREATE TABLE entries (id INTEGER PRIMARY KEY, author TEXT, entryable_type TEXT, entryable_id INTEGER, updated_at TEXT)").await?;
//! let message = Message { subject: "Hello".into(), ..Default::default() };
//! let entry = Entry::create(db, Entry { author: "Ada".into(), entryable: BelongsTo::of(message), ..Default::default() }).await?;
//! assert_eq!((entry.entryable_type.as_str(), Message::count(db).await?), ("Message", 1));
//!
//! entry.destroy(db).await?;
//! assert_eq!(Message::count(db).await?, 0);
//! # Ok::<(), noolara::Error>(()) }).unwrap();
//! ```
//!
//! A form for an entry can have the fields of its message or note in it. The hidden field says which
//! of them a new entry is going to be:
//!
//! ```html
//! {% call(f) form_with(model=entry) %}
//!   {{ f.text_field("author") }}
//!   {{ f.hidden_field("entryable_type") }}
//!   {% call(e) f.fields_for("entryable") %}
//!     {% if entry.entryable.text is defined %}{{ e.text_area("text") }}{% else %}{{ e.text_field("subject") }}{% endif %}
//!   {% endcall %}
//! {% endcall %}
//! ```

mod fields;
mod lifecycle;
mod loading;
mod nested;
mod polymorphic;

pub use fields::{BelongsTo, HasMany, HasOne};
#[doc(hidden)]
pub use lifecycle::*;
#[doc(hidden)]
pub use loading::*;
#[doc(hidden)]
pub use nested::*;
pub(crate) use polymorphic::find;
pub use polymorphic::{AnyModel, Polymorphic};
#[doc(hidden)]
pub use polymorphic::{AnyRecord, Build, Fresh, Variant, copy_of, targets_of};

use super::columns::split;
use super::encryption::Encrypted;
use super::model::ModelSchema;
use super::value::{ToValue, Value};
use crate::error::Result;
use crate::record::key::PrimaryKey;
use crate::support::inflector::{pluralize, singularize};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssociationKind {
    BelongsTo,
    HasOne,
    HasMany,
}

/// What happens to associated records when their owner is destroyed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dependent {
    /// Destroy each of them, callbacks included.
    Destroy,
    /// Delete them with a single statement.
    DeleteAll,
    /// Set their foreign key to NULL.
    Nullify,
    /// Refuse to destroy the owner.
    Restrict,
}

/// Describes how a model is related to another one; generated by `#[derive(Model)]`.
#[derive(Debug, Clone)]
pub struct Association {
    pub name: &'static str,
    pub kind: AssociationKind,
    /// The name of the model that has it.
    pub owner: &'static str,
    /// The other model. A polymorphic `belongs_to` can lead to several.
    pub targets: Vec<Target>,
    /// The column holding the other side's key: in the owner's table for `belongs_to`, in the
    /// target's (or the join) table otherwise. For a key of several columns, it's a list of them.
    pub foreign_key: String,
    /// The column next to it with the name of the model that the key is of, if the association is
    /// polymorphic.
    pub type_column: Option<String>,
    pub through: Option<Through>,
}

/// The other model of an association.
#[derive(Debug, Clone, Copy)]
pub struct Target {
    pub model: fn() -> &'static str,
    pub table: fn() -> &'static str,
    pub primary_key: fn() -> &'static str,
    pub columns: fn() -> &'static [&'static str],
    pub associations: fn() -> &'static [Association],
    pub parent_links: fn() -> &'static [ParentLink],
    /// Convert a value that a column is compared with, or set to, to the type of its field.
    pub(crate) cast: fn(&str, Value) -> Result<Value>,
    pub(crate) encrypted: fn() -> Encrypted,
    /// A key for a new row, if the application chooses it.
    pub(crate) new_key: fn() -> Option<Value>,
}

impl Target {
    pub const fn of<M: ModelSchema>() -> Target {
        Target {
            model: M::model_name,
            table: M::table_name,
            primary_key: M::primary_key,
            columns: M::column_names,
            associations: M::associations,
            parent_links: M::parent_links,
            cast: |column, value| {
                // The texts of a query are as people write them. A list isn't: only in one that a
                // form has sent, a blank entry means nothing.
                let is_param = !matches!(value, Value::Json(_));
                M::cast(column, M::normalize_value(column, value)?, is_param)
            },
            encrypted: M::encrypted_columns,
            new_key: || M::Key::generate().map(|k| k.to_value()),
        }
    }

    /// Whether the column holds texts.
    pub(crate) fn is_text(self, column: &str) -> bool {
        matches!((self.cast)(column, Value::Int(1)), Ok(Value::Text(_)))
    }

    /// The model behind a table that associations lead to from here. In queries, a table may also
    /// go by the name of the association.
    pub(crate) fn find(self, table: &str) -> Option<Target> {
        let mut found: Vec<(&str, Target)> = vec![("", self)];
        let mut next = 0;
        while let Some((_, model)) = found.get(next).copied() {
            for association in (model.associations)() {
                for target in &association.targets {
                    if (target.table)() == table {
                        return Some(*target);
                    }
                    if !found.iter().any(|(name, known)| *name == association.name && (known.table)() == (target.table)()) {
                        found.push((association.name, *target));
                    }
                }
            }
            next += 1;
        }
        found.into_iter().find_map(|(name, target)| (name == table).then_some(target))
    }
}

/// What lies between the two models of an indirect association.
#[derive(Debug, Clone)]
pub enum Through {
    /// Another association of the owner, and the name of the one leading on to the target.
    Association { name: &'static str, source: Option<&'static str> },
    /// A join table without a model.
    Table { table: String, target_key: String },
}

/// The join row that connects a record to the owner of a `through` collection.
#[derive(Debug, Clone)]
pub(crate) struct Link {
    pub table: String,
    pub owner_column: String,
    pub owner_key: Value,
    pub target_column: String,
    /// Further values of the row (a polymorphic type).
    pub values: Vec<(String, Value)>,
    /// The join model's columns and key, if it has a model.
    pub target: Option<Target>,
}

impl Association {
    /// The other model, if there is only one.
    pub(crate) fn target(&self) -> Result<Target, String> {
        match self.targets[..] {
            [target] => Ok(target),
            _ => {
                let names: Vec<&str> = self.targets.iter().map(|target| (target.model)()).collect();
                Err(format!(
                    "`{}` of {} can be of several models, so there is no table to join: {}",
                    self.name,
                    self.owner,
                    names.join(", ")
                ))
            }
        }
    }

    /// Whether the foreign key can hold the keys of the parent. They need as many columns, or one
    /// for texts, such as that of a polymorphic association.
    fn check_key(&self, child: Target, parent: Target) -> Result<(), String> {
        let (own, key) = (split(&self.foreign_key), split((parent.primary_key)()));
        if own.len() == key.len() || (own.len() == 1 && child.is_text(own[0])) {
            return Ok(());
        }
        Err(self.key_mismatch((child.table)(), parent))
    }

    fn key_mismatch(&self, table: &str, parent: Target) -> String {
        format!(
            "`{}` of {} goes by `{}` of {table}, but the key of a {} is `{}`: name as many columns with `foreign_key`",
            self.name,
            self.owner,
            self.foreign_key,
            (parent.model)(),
            (parent.primary_key)()
        )
    }

    /// The one of the other models with this name.
    pub(crate) fn target_like(&self, model: &str) -> Result<Target, String> {
        let target = self.targets.iter().find(|target| (target.model)() == model);
        target.copied().ok_or_else(|| format!("`{}` of {} is never a {model}", self.name, self.owner))
    }

    /// The two associations a `through` association is made of.
    pub(crate) fn through_parts<'a>(&self, siblings: &'a [Association]) -> Result<(&'a Association, &'static Association), String> {
        let Some(Through::Association { name, source }) = &self.through else {
            return Err(format!("`{}` doesn't go through another association", self.name));
        };
        let via = siblings
            .iter()
            .find(|a| a.name == *name)
            .ok_or_else(|| format!("`{}` goes through `{name}`, but there is no such association", self.name))?;
        let candidates = match source {
            Some(source) => vec![source.to_string()],
            None => vec![singularize(self.name), pluralize(self.name)],
        };
        let hop = via.target()?;
        let source = (hop.associations)().iter().find(|a| candidates.iter().any(|c| c == a.name)).ok_or_else(|| {
            format!(
                "`{}` goes through `{name}`, but {} has no association named {}",
                self.name,
                (hop.model)(),
                candidates.iter().map(|c| format!("`{c}`")).collect::<Vec<_>>().join(" or ")
            )
        })?;
        if via.through.is_some() || source.through.is_some() {
            return Err(format!("`{}` goes through an association that is itself indirect, which is not supported", self.name));
        }
        if source.kind == AssociationKind::BelongsTo && source.type_column.is_some() {
            source.target_like((self.target()?.model)())?;
        }
        Ok((via, source))
    }
}
