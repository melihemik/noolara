//! Finding, saving and destroying records: the methods every model has.

use super::associations::{ParentLink, Reference, Trail, count_associated, preload_all, update_parents};
use super::boxed;
use super::columns::split;
use super::db::{Db, RecordEvent, Row};
use super::dirty::{self, LOCK_VERSION, overwrite};
use super::encryption::conceal;
use super::errors::Errors;
use super::exceptions;
use super::global_id::GlobalId;
use super::insert::{Conflict, insert, insert_all};
use super::key::{Change, IntoKey, Presence, saved_key};
use super::model::{Model, ModelSchema};
use super::query::Query;
use super::tokens;
use super::validations::UniquenessRule;
use super::value::{FromValue, ToValue, Value};
use crate::app::App;
use crate::error::{Error, Result};
use crate::http::Params;
use crate::monitoring::fault;
use crate::rich_text;
use crate::security::password;
use crate::storage;
use crate::support::time::now;
use crate::support::unblock;
use chrono::{DateTime, Duration, Utc};
use std::future::Future;

/// The methods of every [`Model`] for working with its table.
///
/// ```no_run
/// # use noolara::prelude::*;
/// # #[derive(Model, Clone, Debug, Default)]
/// # struct Post { id: Id, title: String, published: bool }
/// # impl Model for Post {}
/// # async fn demo(db: &Db) -> noolara::Result<()> {
/// let mut post = Post { title: "Hello".into(), ..Default::default() };
/// post.save(db).await?;
///
/// post.title = "Hello, world".into();
/// assert_eq!(post.changes()[0].attribute, "title");
/// post.save(db).await?; // UPDATE posts SET title = ? WHERE id = ?
///
/// let same = Post::find(db, post.id.unwrap()).await?;
/// let drafts = Post::where_eq("published", false).order("title").all(db).await?;
/// same.destroy(db).await?;
/// # Ok(()) }
/// ```
pub trait Record: Model {
    // ----- finding --------------------------------------------------------

    /// All records, as a query to refine. Has the default scope applied.
    fn query() -> Query<Self> {
        Self::default_scope(Query::of_model())
    }

    /// A query without the default scope.
    fn unscoped() -> Query<Self> {
        Query::of_model()
    }

    /// `query().where_eq(column, value)`
    fn where_eq(column: &str, value: impl ToValue) -> Query<Self> {
        Self::query().where_eq(column, value)
    }

    fn all(db: &Db) -> impl Future<Output = Result<Vec<Self>>> + Send {
        async move { Self::query().all(db).await }
    }

    /// Find by primary key; an error, which renders a 404, if there is no such record.
    fn find(db: &Db, id: impl IntoKey<Self::Key>) -> impl Future<Output = Result<Self>> + Send {
        let id = id.into_key();
        async move { Self::query().find(db, id).await }
    }

    /// `find_by(column: value)`
    fn find_by(db: &Db, column: &str, value: impl ToValue) -> impl Future<Output = Result<Option<Self>>> + Send {
        let query = Self::query().where_eq(column, value);
        async move { query.first(db).await }
    }

    fn first(db: &Db) -> impl Future<Output = Result<Option<Self>>> + Send {
        async move { Self::query().first(db).await }
    }

    fn last(db: &Db) -> impl Future<Output = Result<Option<Self>>> + Send {
        async move { Self::query().last(db).await }
    }

    fn count(db: &Db) -> impl Future<Output = Result<i64>> + Send {
        async move { Self::query().count(db).await }
    }

    /// `exists?(id)`
    fn exists(db: &Db, id: impl IntoKey<Self::Key>) -> impl Future<Output = Result<bool>> + Send {
        let query = Self::query().where_eq(Self::primary_key(), id.into_key());
        async move { query.exists(db).await }
    }

    // ----- creating -------------------------------------------------------

    /// A new record with values from request parameters, not saved yet: `Post.new(post_params)`.
    fn new_from(params: &Params) -> Result<Self>
    where
        Self: Default,
    {
        let mut record = Self::default();
        record.assign(params)?;
        Ok(record)
    }

    /// Validate and insert a new record. A key that you set yourself is kept.
    fn create(db: &Db, mut record: Self) -> impl Future<Output = Result<Self>> + Send {
        async move {
            if exceptions::is_saved::<Self>() {
                let validation = Validation { context: Some("create"), ..Default::default() };
                validated(&mut record, db, validation).await?;
                save(&mut record, db, true).await?;
            }
            Ok(record)
        }
    }

    /// The record that has this value, or else a new one: `find_or_create_by(name: "rust")`.
    /// `init` fills in the rest of a new record. See also [`Query::first_or_create`].
    fn find_or_create_by<F>(db: &Db, column: &str, value: impl ToValue, init: F) -> impl Future<Output = Result<Self>> + Send
    where
        Self: Default,
        F: FnOnce(&mut Self) + Send,
    {
        let query = Self::query().where_eq(column, value);
        async move {
            if let Some(found) = query.first(db).await? {
                return Ok(found);
            }
            let mut record = Self::default();
            init(&mut record);
            query.create_or_first(db, record).await
        }
    }

    /// Insert many records with as few statements as possible (`insert_all!`). Sets timestamps,
    /// but skips validations and callbacks.
    fn insert_all(db: &Db, records: impl IntoIterator<Item = Self>) -> impl Future<Output = Result<()>> + Send {
        insert_all(db, records.into_iter().collect(), Conflict::Fail)
    }

    /// Like [`Record::insert_all`], leaving out records that a unique index doesn't accept.
    fn insert_all_or_ignore(db: &Db, records: impl IntoIterator<Item = Self>) -> impl Future<Output = Result<()>> + Send {
        insert_all(db, records.into_iter().collect(), Conflict::Ignore)
    }

    /// Like [`Record::insert_all`], but where a row has the same values in the columns
    /// `unique_by`, that row is updated instead. The columns need a unique index; give none to
    /// go by primary key. (MySQL goes by any unique index.)
    fn upsert_all(db: &Db, records: impl IntoIterator<Item = Self>, unique_by: &[&str]) -> impl Future<Output = Result<()>> + Send {
        insert_all(db, records.into_iter().collect(), Conflict::Update(unique_by))
    }

    // ----- validating and saving ------------------------------------------

    /// Whether saving the record is going to insert it.
    fn is_new_record(&self) -> bool {
        dirty::is_new(self)
    }

    /// Whether the record is in the database, as far as it knows.
    fn is_persisted(&self) -> bool {
        !self.is_new_record() && !self.is_destroyed()
    }

    /// Whether [`Record::destroy`] was called for this record or a copy of it. Models whose key is
    /// a plain `Option` instead of an [`Id`](super::Id) don't know.
    fn is_destroyed(&self) -> bool {
        self.history().is_some_and(|history| history.is(Presence::Gone))
    }

    /// Set attributes from request parameters. Unknown and protected ones are ignored.
    ///
    /// Something that doesn't fit, such as `"many"` for a number, leaves the attribute as it is.
    /// The validations report it together with everything else that is wrong ("Seats is not a
    /// number"), and a form shows the visitor what they wrote.
    ///
    /// Nested attributes come last, because the others may tell what they are for. It fails if they
    /// are about a record that doesn't belong to this one.
    fn assign(&mut self, params: &Params) -> Result<()> {
        let (nested, own): (Vec<_>, Vec<_>) = params.iter().partition(|(name, _)| name.ends_with("_attributes"));
        own.into_iter().chain(nested).try_for_each(|(name, param)| dirty::assign_param(self, name, param))
    }

    /// Run all validations and return what they find.
    fn validate_record(&mut self, db: &Db) -> impl Future<Output = Result<Errors>> + Send {
        async move { validate(self, db, Validation::default()).await }
    }

    /// Like [`Record::validate_record`], for a context of your own instead of `create` or
    /// `update`: runs the validations that have no `on` or `on = "publish"` as well.
    fn validate_in(&mut self, db: &Db, context: &str) -> impl Future<Output = Result<Errors>> + Send {
        async move { validate(self, db, Validation { context: Some(context), ..Default::default() }).await }
    }

    /// `valid?`
    fn is_valid(&mut self, db: &Db) -> impl Future<Output = Result<bool>> + Send {
        async move { Ok(self.validate_record(db).await?.is_empty()) }
    }

    /// Validate the record, run its callbacks and insert or update its row, writing only what
    /// changed. Fails with [`Error::RecordInvalid`], which has the validation errors. See
    /// [`Model`] for the order of things.
    ///
    /// When saving fails, the record is what it was before.
    fn save(&mut self, db: &Db) -> impl Future<Output = Result<()>> + Send {
        async move {
            if !exceptions::is_saved::<Self>() {
                return Ok(());
            }
            validated(self, db, Validation::default()).await?;
            save(self, db, dirty::is_new(self)).await
        }
    }

    /// Save with a validation context of your own (`save(context: :publish)`).
    fn save_in(&mut self, db: &Db, context: &str) -> impl Future<Output = Result<()>> + Send {
        async move {
            if !exceptions::is_saved::<Self>() {
                return Ok(());
            }
            validated(self, db, Validation { context: Some(context), ..Default::default() }).await?;
            save(self, db, dirty::is_new(self)).await
        }
    }

    /// `save(validate: false)`; callbacks run as usual.
    fn save_without_validation(&mut self, db: &Db) -> impl Future<Output = Result<()>> + Send {
        async move {
            if !exceptions::is_saved::<Self>() {
                return Ok(());
            }
            hash_passwords(self).await?;
            save(self, db, dirty::is_new(self)).await
        }
    }

    /// While this runs, these records aren't saved, as if there was nothing to do
    /// (`Notification.suppress`). That's for records that others make in their callbacks:
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # #[derive(Model, Clone, Default)] struct Comment { id: Id, post_id: i64 }
    /// # #[derive(Model, Clone, Default)] struct Notification { id: Id }
    /// # impl Model for Comment {} impl Model for Notification {}
    /// # async fn demo(db: &Db, copies: Vec<Comment>) -> Result<()> {
    /// // Nobody hears about comments that are only copied.
    /// Notification::suppress(async {
    ///     for comment in copies {
    ///         Comment::create(db, comment).await?;
    ///     }
    ///     Ok(())
    /// })
    /// .await
    /// # }
    /// ```
    fn suppress<F: Future + Send>(work: F) -> impl Future<Output = F::Output> + Send {
        exceptions::without_saving::<Self, F>(work)
    }

    /// Assign request parameters and save.
    fn update(&mut self, db: &Db, params: &Params) -> impl Future<Output = Result<()>> + Send {
        async move {
            // `comments_attributes` can only change comments that are loaded.
            for (name, _) in params.iter() {
                if let Some(association) = name.strip_suffix("_attributes")
                    && Self::associations().iter().any(|a| a.name == association)
                    && !self.is_association_loaded(association)
                {
                    self.load(db, association).await?;
                }
            }
            self.assign(params)?;
            self.save(db).await
        }
    }

    /// Set one attribute and save, without validations.
    fn update_attribute(&mut self, db: &Db, column: &str, value: impl ToValue) -> impl Future<Output = Result<()>> + Send {
        let value = value.to_value();
        async move {
            if !self.set_attribute(column, value)? {
                return Err(no_column::<Self>(column));
            }
            self.save_without_validation(db).await
        }
    }

    /// Write one column, and nothing else: no validations, no callbacks, no `updated_at`.
    fn update_column(&mut self, db: &Db, column: &str, value: impl ToValue) -> impl Future<Output = Result<()>> + Send {
        let value = value.to_value();
        async move { self.update_columns(db, &[(column, value)]).await }
    }

    /// Like [`Record::update_column`], for several columns.
    fn update_columns(&mut self, db: &Db, changes: &[(&str, Value)]) -> impl Future<Output = Result<()>> + Send {
        async move {
            let row = row_of(self, "update")?;
            if row.update_all(db, changes).await? == 0 && !changes.is_empty() {
                return Err(gone(self));
            }
            changes.iter().try_for_each(|(column, value)| overwrite(self, column, value.clone()))
        }
    }

    /// Add to a number in the database, so that nothing is lost when others do the same, and
    /// read the result. Other changes to the record stay unsaved (`increment!`).
    fn increment(&mut self, db: &Db, column: &str, by: i64) -> impl Future<Output = Result<()>> + Send {
        async move {
            if row_of(self, "increment")?.update_counters(db, &[(column, by)]).await? == 0 {
                return Err(gone(self));
            }
            refresh(self, db, &[column]).await
        }
    }

    /// `decrement!`
    fn decrement(&mut self, db: &Db, column: &str, by: i64) -> impl Future<Output = Result<()>> + Send {
        async move { self.increment(db, column, -by).await }
    }

    /// Turn a boolean around and save, without validations (`toggle!`).
    fn toggle(&mut self, db: &Db, column: &str) -> impl Future<Output = Result<()>> + Send {
        async move {
            let value = self.attribute(column).ok_or_else(|| no_column::<Self>(column))?;
            self.update_attribute(db, column, !value.as_bool().unwrap_or(false)).await
        }
    }

    /// Set `updated_at` to the current time, without validations or saving other changes. The
    /// callbacks for it are `after_touch`, `after_update_commit` and `after_commit`.
    fn touch(&mut self, db: &Db) -> impl Future<Output = Result<()>> + Send {
        async move { touch(self, db, &[], None).await }
    }

    /// Set further columns to the current time along with `updated_at`: `touch(:last_seen_at)`.
    fn touch_columns(&mut self, db: &Db, columns: &[&str]) -> impl Future<Output = Result<()>> + Send {
        async move { touch(self, db, columns, None).await }
    }

    /// While this runs, nobody touches these records, neither directly nor by changing what belongs
    /// to them (`Post.no_touching`). [`record::no_touching`](super::no_touching) is about the
    /// records of all models, and has an example.
    fn no_touching<F: Future + Send>(work: F) -> impl Future<Output = F::Output> + Send {
        exceptions::without_touching::<Self, F>(work)
    }

    /// Write the [encrypted](super::encryption) attributes that the database has again, with the
    /// current key. Changes that aren't saved stay unsaved.
    fn encrypt(&self, db: &Db) -> impl Future<Output = Result<()>> + Send {
        async move {
            let row = row_of(self, "encrypt")?;
            let encrypted = Self::encrypted_columns();
            let columns: Vec<&str> = encrypted.iter().map(|(column, _)| *column).collect();
            if columns.is_empty() {
                return Ok(());
            }
            // Nobody may change them in between.
            let rewrite = |tx| async move {
                let stored = row.clone().lock().select(&columns.join(", ")).rows(&tx).await?.pop();
                let values = stored.ok_or_else(|| gone(self))?.into_values();
                let changes: Vec<(&str, Value)> = columns.iter().zip(values).map(|(c, v)| (*c, conceal(encrypted, c, v))).collect();
                row.update_all(&tx, &changes).await.map(|_| ())
            };
            db.join_transaction(rewrite).await
        }
    }

    /// Load the record again, forgetting unsaved changes and loaded associations.
    fn reload(&mut self, db: &Db) -> impl Future<Output = Result<()>> + Send {
        async move {
            *self = row_of(self, "reload")?.first(db).await?.ok_or_else(|| gone(self))?;
            Ok(())
        }
    }

    /// Lock the record's row until the transaction ends, and load its current state (`lock!`):
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # #[derive(Model, Clone, Default)] struct Account { id: Id, balance: i64 }
    /// # impl Model for Account {}
    /// # async fn demo(db: &Db, mut account: Account) -> noolara::Result<()> {
    /// db.transaction(|tx| async move {
    ///     account.lock(&tx).await?;
    ///     account.balance -= 10;
    ///     account.save(&tx).await
    /// }).await?;
    /// # Ok(()) }
    /// ```
    fn lock(&mut self, db: &Db) -> impl Future<Output = Result<()>> + Send {
        async move {
            *self = row_of(self, "lock")?.lock().first(db).await?.ok_or_else(|| gone(self))?;
            Ok(())
        }
    }

    /// Do something with the locked record in a transaction (`with_lock`). What it gets is the
    /// record as it is now, whatever others have changed in the meantime:
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # #[derive(Model, Clone, Default)] struct Account { id: Id, balance: i64 }
    /// # impl Model for Account {}
    /// # async fn demo(db: &Db, account: Account) -> noolara::Result<()> {
    /// let account = account.with_lock(db, |mut account, tx| async move {
    ///     account.balance -= 10;
    ///     account.save(&tx).await?;
    ///     Ok(account)
    /// }).await?;
    /// # Ok(()) }
    /// ```
    fn with_lock<F, Fut, T>(mut self, db: &Db, f: F) -> impl Future<Output = Result<T>> + Send
    where
        F: FnOnce(Self, Db) -> Fut + Send,
        Fut: Future<Output = Result<T>> + Send,
        T: Send,
    {
        db.transaction(|tx| async move {
            self.lock(&tx).await?;
            f(self, tx).await
        })
    }

    /// Load associations of this record, as [`Query::includes`] does for many:
    /// `post.load(db, "user, comments.user")`.
    fn load(&mut self, db: &Db, associations: &str) -> impl Future<Output = Result<()>> + Send {
        let paths: Vec<String> = associations.split(',').map(|path| path.trim().to_string()).filter(|p| !p.is_empty()).collect();
        async move { preload_all(db, std::slice::from_mut(self), &paths).await }
    }

    // ----- destroying -----------------------------------------------------

    /// Destroy the record: `before_destroy`, its dependents, the row itself, `after_destroy`,
    /// all in one transaction.
    fn destroy(&self, db: &Db) -> impl Future<Output = Result<()>> + Send {
        async move { destroy(self, db).await }
    }

    /// Delete the row, without callbacks and dependents.
    fn delete(&self, db: &Db) -> impl Future<Output = Result<()>> + Send {
        async move { row_of(self, "delete")?.delete_all(db).await.map(|_| ()) }
    }

    /// Delete a row by primary key, without loading it. Tells whether there was one.
    fn delete_by_id(db: &Db, id: impl IntoKey<Self::Key>) -> impl Future<Output = Result<bool>> + Send {
        let row = Self::unscoped().where_eq(Self::primary_key(), id.into_key());
        async move { Ok(row.delete_all(db).await? > 0) }
    }

    // ----- changes --------------------------------------------------------

    /// What a save would write: the attributes that differ from the database. All of them for a
    /// new record, and always for a model whose key is a plain `Option` instead of an
    /// [`Id`](super::Id).
    fn changes(&self) -> Vec<Change> {
        dirty::unsaved_changes(self)
    }

    /// Whether there is anything to save (`changed?`).
    fn has_changes(&self) -> bool {
        let is_changed = || self.has_unsaved_associations() || storage::has_changes(self) || rich_text::has_changes(self);
        self.is_new_record() || is_changed() || !self.changes().is_empty()
    }

    /// Whether an attribute differs from the database (`title_changed?`).
    fn changed(&self, attribute: &str) -> bool {
        dirty::unsaved_change(self, attribute).is_some()
    }

    /// The value of an attribute in the database (`title_was`).
    fn attribute_was(&self, attribute: &str) -> Option<Value> {
        match dirty::unsaved_change(self, attribute) {
            Some(change) => Some(change.from),
            None => self.attribute(attribute),
        }
    }

    /// What the last save has written, for `after_save` and the like (`saved_changes`).
    fn saved_changes(&self) -> Vec<Change> {
        dirty::saved_changes(self)
    }

    /// How the last save changed an attribute (`saved_change_to_title`).
    fn saved_change_to(&self, attribute: &str) -> Option<Change> {
        self.saved_changes().into_iter().find(|change| change.attribute == attribute)
    }

    /// Whether the last save created the record (`previously_new_record?`).
    fn was_new_record(&self) -> bool {
        self.history().is_some_and(|history| history.created())
    }

    /// Give up unsaved changes, if there is anything to go back to.
    fn restore_attributes(&mut self) -> Result<()> {
        if dirty::stored(self).is_none() {
            return Ok(());
        }
        if let Some(history) = self.history_mut() {
            history.forget_refused();
        }
        self.changes().into_iter().try_for_each(|change| self.set_attribute(change.attribute, change.from).map(|_| ()))
    }

    /// A new record with the same attributes, but without key, timestamps and associations.
    fn dup(&self) -> Self {
        let mut copy = self.clone();
        copy.reset_key();
        copy.reset_associations();
        storage::reset(&mut copy);
        rich_text::reset(&mut copy);
        copy.timestamps().into_iter().for_each(|(_, field)| field.unset());
        copy
    }

    /// Count the records of `has_many` associations anew and store the numbers in their counter
    /// cache columns: `Post::reset_counters(db, 1, &["comments"])`.
    fn reset_counters(db: &Db, id: impl IntoKey<Self::Key>, associations: &[&str]) -> impl Future<Output = Result<()>> + Send {
        let id = id.into_key().to_value();
        async move {
            let mut counters = Vec::new();
            for association in associations {
                counters.push(count_associated::<Self>(db, &id, association).await?);
            }
            let changes: Vec<(&str, Value)> = counters.iter().map(|(column, n)| (column.as_str(), Value::Int(*n))).collect();
            Self::unscoped().where_eq(Self::primary_key(), id).update_all(db, &changes).await.map(|_| ())
        }
    }

    // ----- tokens ---------------------------------------------------------

    /// A token that stands for this record, for links in mails and the like. Nobody can guess the
    /// one of another record (`signed_id`, `generates_token_for`).
    ///
    /// ```
    /// use noolara::prelude::*;
    ///
    /// #[derive(Model, Clone, Debug, Default)]
    /// struct Reader { id: Id, email: String, is_subscribed: bool }
    /// impl Model for Reader {}
    ///
    /// /// In a mail: `/unsubscribe?token=...`
    /// fn token(reader: &Reader) -> Result<String> {
    ///     reader.signed_id("unsubscribe", 30.days())
    /// }
    ///
    /// async fn unsubscribe(c: Context) -> Result<Response> {
    ///     let token: String = c.params().fetch("token")?;
    ///     let Some(mut reader) = Reader::find_signed(c.db()?, "unsubscribe", &token).await? else {
    ///         return Ok(c.redirect_to("/").alert("This link is no longer valid."));
    ///     };
    ///     reader.update_attribute(c.db()?, "is_subscribed", false).await?;
    ///     Ok(c.redirect_to("/").notice("You won't get mails anymore."))
    /// }
    /// ```
    ///
    /// It's only good for one purpose, until `expires_in` is over (`None`: forever), and as long as
    /// [`Model::token_state`] stays the same. Needs an app, see [`App::current`](crate::app::App::current).
    fn signed_id(&self, purpose: &str, expires_in: impl Into<Option<Duration>>) -> Result<String> {
        tokens::generate(self, purpose, &self.token_state(purpose), expires_in.into())
    }

    /// The record that a [`signed_id`](Record::signed_id) stands for, if it's (still) valid.
    fn find_signed(db: &Db, purpose: &str, token: &str) -> impl Future<Output = Result<Option<Self>>> + Send {
        async move { tokens::find(db, purpose, token, |record: &Self| record.token_state(purpose)).await }
    }

    /// A name for this record that also says what model it is of: `gid://blog/User/1`. Needs an
    /// app, see [`App::current`](crate::app::App::current).
    fn to_global_id(&self) -> Result<GlobalId> {
        GlobalId::of(&App::current()?, self)
    }

    // ----- names ----------------------------------------------------------

    /// An id for the element that shows the record: `post_1`, or `new_post`.
    fn dom_id(&self) -> String {
        Self::dom_id_for(self.id_value())
    }

    /// The same for a record that isn't loaded: `Post::dom_id_for(comment.post_id)`.
    fn dom_id_for(id: impl ToValue) -> String {
        match id.to_value() {
            Value::Null => format!("new_{}", Self::param_key()),
            id => format!("{}_{id}", Self::param_key()),
        }
    }

    /// Like [`Record::dom_id`], for another element about the same record: `edit_post_1`.
    fn dom_id_with(&self, prefix: &str) -> String {
        match self.id_value() {
            Value::Null => format!("{prefix}_{}", Self::param_key()),
            id => format!("{prefix}_{}_{id}", Self::param_key()),
        }
    }

    /// Changes whenever the record does: `posts/1-20240101120000000000`.
    fn cache_key(&self) -> String {
        cache_key(self)
    }
}

/// [`Record::cache_key`]
#[doc(hidden)]
pub fn cache_key<M: ModelSchema>(record: &M) -> String {
    let table = M::table_name();
    let id = record.id_value();
    if id.is_null() {
        return format!("{table}/new");
    }
    let version = record.attribute("updated_at").unwrap_or_default().to_string();
    let version: String = version.chars().filter(char::is_ascii_digit).collect();
    if version.is_empty() { format!("{table}/{id}") } else { format!("{table}/{id}-{version}") }
}

/// When the record was saved for the last time, if it keeps that.
#[doc(hidden)]
pub fn changed_at<M: ModelSchema>(record: &M) -> Option<DateTime<Utc>> {
    record.attribute("updated_at").and_then(|time| DateTime::from_value(time).ok())
}

impl<T: Model> Record for T {}

/// How to validate a record.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Validation<'a> {
    /// Which validations with `on = "..."` run; `create` or `update` when not given.
    pub context: Option<&'a str>,
    /// The foreign key of the parent that is being saved together with this record.
    pub skip_parent: Option<&'a str>,
}

fn errors_of<M: ModelSchema>(context: &str) -> Errors {
    let name = M::param_key();
    Errors::of_model(M::namespace().map_or(name.clone(), |namespace| format!("{namespace}/{name}")), context)
}

fn no_column<M: ModelSchema>(column: &str) -> Error {
    Error::msg(format!("{} has no column `{column}`", M::model_name()))
}

/// The error for a row that isn't there any more.
fn gone<M: ModelSchema>(record: &M) -> Error {
    Error::RecordNotFound(format!("{} with '{}'={}", M::model_name(), M::primary_key(), dirty::stored_key(record)))
}

/// The record's row, as a query.
fn row_of<M: ModelSchema>(record: &M, action: &str) -> Result<Query<M>> {
    let key = saved_key(dirty::stored_key(record), M::model_name(), action)?;
    Ok(Query::of_model().where_eq(M::primary_key(), key))
}

/// Read columns that were changed in the database.
pub(crate) async fn refresh<M: Model>(record: &mut M, db: &Db, columns: &[&str]) -> Result<()> {
    let query = Query::<M>::of_model().where_eq(M::primary_key(), record.id_value()).select(&columns.join(", "));
    let row = query.rows(db).await?.pop().ok_or_else(|| gone(record))?;
    columns.iter().zip(row.into_values()).try_for_each(|(column, value)| {
        // A column without a value can't be read into every type, and the field has none already.
        if value.is_null() && record.attribute(column).is_none_or(|v| v.is_null()) { Ok(()) } else { overwrite(record, column, value) }
    })
}

/// Store the digest of a new `password`.
async fn hash_passwords<M: Model>(record: &mut M) -> Result<()> {
    let passwords: Vec<_> = record.passwords().into_iter().map(|(password, column)| (password.to_string(), column)).collect();
    for (password, column) in passwords {
        let current = record.attribute(column).unwrap_or_default().to_string();
        let digest = unblock(move || {
            let is_new = current.is_empty() || !password::verify(&password, &current);
            is_new.then(|| password::hash(&password)).transpose()
        });
        if let Some(digest) = digest.await?? {
            record.set_attribute(column, digest.into())?;
        }
    }
    Ok(())
}

pub(crate) async fn validate<M: Model>(record: &mut M, db: &Db, validation: Validation<'_>) -> Result<Errors> {
    dirty::adopt_key(record)?;
    record.normalize();
    hash_passwords(record).await?;
    record.before_validation();
    let context = validation.context.unwrap_or(if dirty::is_new(record) { "create" } else { "update" });
    let mut errors = errors_of::<M>(context);
    let refused = dirty::refused_params(record);
    refused.iter().for_each(|(attribute, kind)| errors.add_kind(attribute, kind));
    if !M::attachments().is_empty() {
        storage::prepare(record, db, &mut errors).await?;
    }
    if !M::rich_text_options().is_empty() {
        rich_text::prepare(record, db).await?;
    }
    record.run_declared_validations(&mut errors);
    for rule in record.uniqueness_rules(context) {
        if !errors.includes(rule.attribute) && is_taken(record, db, &rule).await? {
            errors.report(rule.attribute, "taken", rule.message, &[]);
        }
    }
    record.validate_associations(db, &mut errors, validation.skip_parent).await?;
    record.validate(&mut errors);
    boxed(record.validate_with_db(db, &mut errors)).await?;
    // The attribute isn't what the visitor wants it to be, so nothing else about it matters.
    refused.iter().for_each(|(attribute, _)| errors.keep_first(attribute));
    record.after_validation(&mut errors);
    Ok(errors)
}

async fn validated<M: Model>(record: &mut M, db: &Db, validation: Validation<'_>) -> Result<()> {
    let errors = validate(record, db, validation).await?;
    if errors.is_empty() { Ok(()) } else { Err(Error::RecordInvalid(errors)) }
}

/// Whether another record has the same values.
async fn is_taken<M: Model>(record: &M, db: &Db, rule: &UniquenessRule) -> Result<bool> {
    let new = dirty::is_new(record);
    let changed = |column: &&str| dirty::unsaved_change(record, column).is_some();
    let value = record.attribute(rule.column).unwrap_or_default();
    if value.is_null() || !(new || changed(&rule.column) || rule.scope.iter().any(changed)) {
        return Ok(false);
    }
    let mut query = M::unscoped();
    query = if rule.case_sensitive {
        query.where_eq(rule.column, value)
    } else {
        query.filter(&format!("LOWER({}) = LOWER(?)", db.dialect().quote(rule.column)), [value])
    };
    for column in rule.scope {
        query = query.where_eq(column, record.attribute(column).unwrap_or_default());
    }
    if !new {
        query = query.where_not(M::primary_key(), dirty::stored_key(record));
    }
    query.exists(db).await
}

/// When two requests save the same value at the same time, both find it available, and the
/// unique index decides. The loser deserves the usual message.
fn taken<M: Model>(record: &M, creating: bool, error: Error) -> Error {
    let Error::RecordNotUnique(message) = &error else { return error };
    // MySQL quotes the value before the name of the index.
    let index = message.rsplit(" for key ").next().unwrap_or(message);
    let context = if creating { "create" } else { "update" };
    let mut errors = errors_of::<M>(context);
    // SQLite names the columns, but the others only say that it was the primary key.
    let is_key = index.contains("_pkey") || index.contains("PRIMARY");
    let is_part = |column: &str| is_key && split(M::primary_key()).contains(&column);
    if index.contains(M::table_name()) {
        for rule in record.uniqueness_rules(context).iter().filter(|rule| index.contains(rule.column) || is_part(rule.column)) {
            errors.report(rule.attribute, "taken", rule.message, &[]);
        }
    }
    if errors.is_empty() { error } else { Error::RecordInvalid(errors) }
}

async fn save<M: Model>(record: &mut M, db: &Db, creating: bool) -> Result<()> {
    if !creating && record.is_destroyed() {
        return Err(gone(record));
    }
    let before = record.clone();
    dirty::adopt_key(record)?;
    let (target, mut uploads, mut is_written) = (&mut *record, storage::Uploads::default(), false);
    let is_written_now = &mut is_written;
    let work = async {
        // Before the transaction, which would have to wait for it.
        if storage::has_changes(target) {
            storage::upload(target, db, &mut uploads, creating).await?;
        }
        if rich_text::has_changes(target) {
            rich_text::prepare_changes(target, db, creating).await?;
        }
        db.join_transaction(|tx| async move { write(target, &tx, creating, is_written_now).await }).await
    };
    let result = work.await;
    match result {
        Ok(()) | Err(Error::AfterCommit(_)) => {
            let own = committed(record, db, if creating { RecordEvent::Create } else { RecordEvent::Update }).await;
            result.and(own)
        }
        Err(error) => {
            uploads.discard().await;
            let after = std::mem::replace(record, before);
            if is_written {
                undone(after, db).await;
            }
            Err(taken(record, creating, error))
        }
    }
}

/// The part of saving that happens in a transaction.
async fn write<M: Model>(record: &mut M, db: &Db, creating: bool, is_written: &mut bool) -> Result<()> {
    record.save_parents(db).await?;
    boxed(record.before_save(db)).await?;
    let (parents, written);
    if creating {
        boxed(record.before_create(db)).await?;
        parents = vec![Reference::default(); M::parent_links().len()];
        insert(record, db).await?;
        written = true;
    } else {
        boxed(record.before_update(db)).await?;
        parents = stored_parents(record, db).await?.ok_or_else(|| gone(record))?;
        written = update(record, db).await?;
    }
    dirty::mark_saved(record, creating)?;
    *is_written = true;
    let trail = Trail::new(record, None);
    update_parents::<M>(db, &parents, &current_parents(record), written, &trail).await?;
    if record.has_unsaved_associations() {
        record.save_children(db).await?;
        // The children may have added to this record's counters.
        if !M::readonly_columns().is_empty() {
            refresh(record, db, M::readonly_columns()).await?;
        }
    }
    if written && !creating {
        record.touch_children(db, &trail).await?;
    }
    if storage::has_changes(record) {
        storage::save(record, db, creating).await?;
    }
    if rich_text::has_changes(record) {
        rich_text::save(record, db, creating).await?;
    }
    if creating {
        boxed(record.after_create(db)).await?;
    } else {
        boxed(record.after_update(db)).await?;
    }
    boxed(record.after_save(db)).await
}

/// Update the columns that changed; `false` if there are none. New files and texts change the
/// record, too.
async fn update<M: Model>(record: &mut M, db: &Db) -> Result<bool> {
    let writable = |change: &Change| !M::readonly_columns().contains(&change.attribute);
    let mut changes: Vec<Change> = dirty::unsaved_changes(record).into_iter().filter(writable).collect();
    if changes.is_empty() && !storage::has_changes(record) && !rich_text::has_changes(record) {
        return Ok(false);
    }
    let remembers = record.history().is_some();
    let now = now();
    for (column, field) in record.timestamps() {
        // Unless it was set on purpose.
        let set = remembers && changes.iter().any(|change| change.attribute == column);
        if column.starts_with("updated") && !set {
            field.set_timestamp(now);
        }
    }
    let mut row = row_of(record, "update")?;
    let version = record.attribute(LOCK_VERSION);
    if let Some(version) = &version {
        row = row.where_eq(LOCK_VERSION, version);
        record.set_attribute(LOCK_VERSION, Value::Int(version.as_i64().unwrap_or(0) + 1))?;
    }
    changes = dirty::unsaved_changes(record).into_iter().filter(writable).collect();
    let values: Vec<(&str, Value)> = changes.into_iter().map(|change| (change.attribute, change.to)).collect();
    if values.is_empty() {
        return if row.exists(db).await? { Ok(true) } else { Err(gone(record)) };
    }
    match row.update_all(db, &values).await? {
        0 if version.is_some() => Err(Error::StaleObject("update", M::model_name().to_string())),
        0 => Err(gone(record)),
        _ => Ok(true),
    }
}

/// The parents that this record is counted by, or touches.
fn current_parents<M: ModelSchema>(record: &M) -> Vec<Reference> {
    M::parent_links().iter().map(|link| link.reference(|column| record.attribute(column))).collect()
}

/// The same as it is in the database; `None` if the row is gone.
async fn stored_parents<M: Model>(record: &M, db: &Db) -> Result<Option<Vec<Reference>>> {
    let columns: Vec<&str> = M::parent_links().iter().flat_map(ParentLink::columns).collect();
    let parents = |row: &Row| M::parent_links().iter().map(|link| link.reference(|column| row.get(column).cloned())).collect();
    match dirty::stored(record) {
        _ if columns.is_empty() => Ok(Some(Vec::new())),
        Some(row) if columns.iter().all(|column| row.get(column).is_some()) => Ok(Some(parents(row))),
        _ => Ok(row_of(record, "update")?.select(&columns.join(", ")).rows(db).await?.first().map(parents)),
    }
}

async fn destroy<M: Model>(record: &M, db: &Db) -> Result<()> {
    let row = row_of(record, "destroy")?;
    set_presence(record, Presence::Leaving);
    let mut is_deleted = false;
    let is_deleted_now = &mut is_deleted;
    let result = db
        .join_transaction(|tx| async move {
            boxed(record.before_destroy(&tx)).await.map_err(|error| match error {
                Error::Message(reason) => Error::RecordNotDestroyed(reason),
                other => other,
            })?;
            record.destroy_dependents(&tx).await?;
            if !M::attachments().is_empty() {
                storage::destroy(record, &tx).await?;
            }
            if !M::rich_text_options().is_empty() {
                rich_text::destroy(record, &tx).await?;
            }
            let version = record.attribute(LOCK_VERSION);
            let row = match &version {
                Some(version) => row.where_eq(LOCK_VERSION, version),
                None => row,
            };
            let parents = stored_parents(record, &tx).await?;
            // Somebody else may have deleted it already, and then has taken care of the others.
            let deleted = row.delete_all(&tx).await? > 0;
            *is_deleted_now = deleted;
            set_presence(record, Presence::Gone);
            if version.is_some() && !deleted {
                return Err(Error::StaleObject("destroy", M::model_name().to_string()));
            }
            if let Some(parents) = parents.filter(|_| deleted) {
                let (nobody, trail) = (vec![Reference::default(); parents.len()], Trail::new(record, None));
                update_parents::<M>(&tx, &parents, &nobody, true, &trail).await?;
                record.touch_children(&tx, &trail).await?;
                record.destroy_parents(&tx).await?;
            }
            boxed(record.after_destroy(&tx)).await
        })
        .await;
    match result {
        Ok(()) | Err(Error::AfterCommit(_)) => result.and(committed(record, db, RecordEvent::Destroy).await),
        failed => {
            set_presence(record, Presence::Here);
            if is_deleted {
                undone(record.clone(), db).await;
            }
            failed
        }
    }
}

fn set_presence<M: ModelSchema>(record: &M, presence: Presence) {
    if let Some(history) = record.history() {
        history.set_presence(presence);
    }
}

/// The trail are those whose change has led to this one.
pub(crate) async fn touch<M: Model>(record: &mut M, db: &Db, columns: &[&str], trail: Option<&Trail<'_>>) -> Result<()> {
    if !exceptions::is_touched::<M>() {
        return Ok(());
    }
    let row = row_of(record, "touch")?;
    if let Some(unknown) = columns.iter().find(|column| !M::column_names().contains(column)) {
        return Err(no_column::<M>(unknown));
    }
    let own = M::column_names().iter().filter(|column| ["updated_at", "updated_on"].contains(column));
    let now = now().to_value();
    let changes = own.chain(columns).map(|column| Ok((*column, M::cast(column, now.clone(), false)?)));
    let changes = changes.collect::<Result<Vec<(&str, Value)>>>()?;
    let target = &mut *record;
    let result = db
        .join_transaction(|tx| async move {
            row.update_all(&tx, &changes).await?;
            let before = dirty::stored(target).cloned();
            for (column, value) in changes {
                overwrite(target, column, value)?;
            }
            if let Some(history) = target.history_mut() {
                history.touched(before);
            }
            boxed(target.after_touch(&tx)).await?;
            let (parents, trail) = (current_parents(target), Trail::new(target, trail));
            update_parents::<M>(&tx, &parents, &parents, true, &trail).await?;
            target.touch_children(&tx, &trail).await
        })
        .await;
    match result {
        Ok(()) | Err(Error::AfterCommit(_)) => result.and(committed(record, db, RecordEvent::Update).await),
        failed => failed,
    }
}

/// Run the callbacks for a change that is committed, now or when the surrounding transaction is.
async fn committed<M: Model>(record: &M, db: &Db, event: RecordEvent) -> Result<()> {
    if !db.in_transaction() {
        return after_commit(record, db, event).await.map_err(|error| Error::AfterCommit(Box::new(error)));
    }
    db.after_change(record, event, async move |mut record: M, db, event| {
        let Some(event) = event else { return boxed(record.after_rollback(&db)).await };
        if let (RecordEvent::Create, Some(history)) = (event, record.history_mut()) {
            history.set_created();
        }
        after_commit(&record, &db, event).await
    })
    .await
}

async fn after_commit<M: Model>(record: &M, db: &Db, event: RecordEvent) -> Result<()> {
    match event {
        RecordEvent::Create => boxed(record.after_create_commit(db)).await?,
        RecordEvent::Update => boxed(record.after_update_commit(db)).await?,
        RecordEvent::Destroy => boxed(record.after_destroy_commit(db)).await?,
    }
    boxed(record.after_commit(db)).await
}

/// The same for a change that was undone, because something else has failed after it.
async fn undone<M: Model>(record: M, db: &Db) {
    if db.in_transaction() {
        db.after_rollback(async move |db| boxed(record.after_rollback(&db)).await);
    } else if let Err(e) = boxed(record.after_rollback(db)).await {
        fault(App::of(db).ok(), "record", format!("after_rollback of a {} failed", M::model_name()), &e);
    }
}
