//! Parents that can be of several models.

use super::Target;
use super::lifecycle::Trail;
use super::loading::{loadable, preload_all};
use super::nested::assign;
use crate::error::{Error, Result};
use crate::http::Param;
use crate::record::BoxFuture;
use crate::record::db::Db;
use crate::record::errors::Errors;
use crate::record::exceptions::is_touched;
use crate::record::key::Presence;
use crate::record::model::Model;
use crate::record::persistence::{self, Record, cache_key, changed_at};
use crate::record::value::{ToValue, Value};
use chrono::{DateTime, Utc};
use std::any::Any;

/// One of several models: what a polymorphic `belongs_to` leads to. `#[derive(Polymorphic)]` makes
/// one of an enum, see [the guide](super#parents-of-several-models).
///
/// ```no_run
/// use noolara::prelude::*;
///
/// # #[derive(Model, Clone, Debug, Default, Serialize)] pub struct Post { id: Id, title: String }
/// # impl Model for Post {}
/// # #[derive(Model, Clone, Debug, Default, Serialize)] pub struct Photo { id: Id, caption: String }
/// # impl Model for Photo {}
/// #[derive(Polymorphic, Clone, Debug, Serialize)]
/// #[serde(untagged)]
/// pub enum Commentable {
///     Post(Post),
///     Photo(Photo),
/// }
///
/// /// `/comments?type=Photo&id=5`: nothing but these models can be found this way.
/// async fn index(c: Context) -> Result<Response> {
///     let (model, id): (String, i64) = (c.params().fetch("type")?, c.params().fetch("id")?);
///     let title = match Commentable::find(c.db()?, &model, id).await? {
///         Commentable::Post(post) => post.title,
///         Commentable::Photo(photo) => photo.caption,
///     };
///     Ok(Response::text(format!("Comments on {title}")))
/// }
/// ```
pub trait Polymorphic: AnyModel {
    /// The names of the models, as the type column has them: `["Post", "Photo"]`.
    fn type_names() -> Vec<&'static str> {
        names::<Self>()
    }

    /// The name of the model that this is a record of: `"Photo"`.
    fn type_name(&self) -> &'static str {
        self.record().model()
    }

    /// The primary key as a value, NULL for a record that isn't saved.
    fn id_value(&self) -> Value {
        self.record().key()
    }

    /// The record of this model with this key. If there is none, or the model isn't one of these,
    /// that is an [`Error::RecordNotFound`], which renders a 404.
    fn find(db: &Db, type_name: &str, id: impl ToValue) -> impl Future<Output = Result<Self>> + Send {
        let id = id.to_value();
        async move {
            let missing = Error::RecordNotFound(format!("{type_name} with the key {id}"));
            find::<Self>(db, type_name, id).await?.ok_or(missing)
        }
    }

    /// See [`Record::save`].
    fn save(&mut self, db: &Db) -> impl Future<Output = Result<()>> + Send {
        async move { self.record_mut().save(db).await }
    }

    /// See [`Record::destroy`].
    fn destroy(&self, db: &Db) -> impl Future<Output = Result<()>> + Send {
        async move { self.record().destroy(db).await }
    }
}

/// A model, or [one of several](Polymorphic).
#[diagnostic::on_unimplemented(
    message = "`{Self}` is neither a model nor one of several",
    note = "a struct becomes a model with #[derive(Model)], an enum of models becomes one of several with #[derive(Polymorphic)]"
)]
pub trait AnyModel: Sized + Send + Sync + Unpin + Clone + 'static {
    #[doc(hidden)]
    const MODELS: &'static [Variant<Self>];
    /// Whether it can't be anything else. A type column may well have other names than the one of a
    /// single model.
    #[doc(hidden)]
    const ARE_ALL: bool;
    #[doc(hidden)]
    fn record(&self) -> &dyn AnyRecord;
    #[doc(hidden)]
    fn record_mut(&mut self) -> &mut dyn AnyRecord;
}

impl<T: Model> AnyModel for T {
    const MODELS: &'static [Variant<T>] = &[Variant::of::<T>()];
    const ARE_ALL: bool = false;

    fn record(&self) -> &dyn AnyRecord {
        self
    }

    fn record_mut(&mut self) -> &mut dyn AnyRecord {
        self
    }
}

/// The names of the models that it can be a record of.
pub(crate) fn names<P: AnyModel>() -> Vec<&'static str> {
    P::MODELS.iter().map(Variant::name).collect()
}

pub(super) fn variant<P: AnyModel>(model: &str) -> Option<&'static Variant<P>> {
    P::MODELS.iter().find(|variant| variant.name() == model)
}

/// The record of a model with this name; `None` also if it can't be of this model.
pub(crate) async fn find<P: AnyModel>(db: &Db, model: &str, key: Value) -> Result<Option<P>> {
    match variant::<P>(model) {
        Some(variant) if !key.is_null() => (variant.find)(db, key).await,
        _ => Ok(None),
    }
}

/// A copy of the record, if it's one of these models.
pub fn copy_of<P: AnyModel>(record: &dyn Any) -> Option<P> {
    P::MODELS.iter().find_map(|variant| (variant.copy)(record))
}

pub fn targets_of<P: AnyModel>() -> Vec<Target> {
    P::MODELS.iter().map(|variant| variant.target).collect()
}

/// Models of which there can be a new record without knowing more. (The parameter lets an enum say
/// that it needs this of its models, but only once somebody relies on it.)
pub trait Fresh<D>: Model {
    fn fresh() -> Self;
}

impl<T: Model + Default> Fresh<()> for T {
    fn fresh() -> Self {
        T::default()
    }
}

/// Makes a new record of a model with this name; of the only one if there is no name.
#[diagnostic::on_unimplemented(
    message = "a form can't make a new `{Self}`",
    label = "all of its models need a `Default`",
    note = "nested attributes start with an empty record: add `Default` to the #[derive(…)] of the model, or of each model in the enum"
)]
pub trait Build<D>: AnyModel {
    fn build(model: Option<&str>) -> Option<Self>;
}

impl<T: Model + Default> Build<()> for T {
    fn build(model: Option<&str>) -> Option<Self> {
        model.is_none_or(|model| model == T::model_name()).then(T::default)
    }
}

/// A record whose model isn't known here.
pub trait AnyRecord: Send + Sync {
    /// The name of its model.
    fn model(&self) -> &'static str;
    fn key(&self) -> Value;
    fn is_new(&self) -> bool;
    /// Whether it's being destroyed, or was already.
    fn is_leaving(&self) -> bool;
    fn assign(&mut self, attributes: Param<'_>) -> Result<()>;
    fn cache_key(&self) -> String;
    fn changed_at(&self) -> Option<DateTime<Utc>>;
    fn validate<'a>(&'a mut self, db: &'a Db) -> BoxFuture<'a, Result<Errors>>;
    fn save<'a>(&'a mut self, db: &'a Db) -> BoxFuture<'a, Result<()>>;
    fn destroy<'a>(&'a self, db: &'a Db) -> BoxFuture<'a, Result<()>>;
    fn delete<'a>(&'a self, db: &'a Db) -> BoxFuture<'a, Result<()>>;
}

impl<T: Model> AnyRecord for T {
    fn model(&self) -> &'static str {
        T::model_name()
    }

    fn key(&self) -> Value {
        self.id_value()
    }

    fn is_new(&self) -> bool {
        self.is_new_record()
    }

    fn is_leaving(&self) -> bool {
        self.history().is_some_and(|history| !history.is(Presence::Here))
    }

    fn assign(&mut self, attributes: Param<'_>) -> Result<()> {
        assign(self, attributes)
    }

    fn cache_key(&self) -> String {
        cache_key(self)
    }

    fn changed_at(&self) -> Option<DateTime<Utc>> {
        changed_at(self)
    }

    fn validate<'a>(&'a mut self, db: &'a Db) -> BoxFuture<'a, Result<Errors>> {
        Box::pin(self.validate_record(db))
    }

    fn save<'a>(&'a mut self, db: &'a Db) -> BoxFuture<'a, Result<()>> {
        Box::pin(Record::save(self, db))
    }

    fn destroy<'a>(&'a self, db: &'a Db) -> BoxFuture<'a, Result<()>> {
        Box::pin(Record::destroy(self, db))
    }

    fn delete<'a>(&'a self, db: &'a Db) -> BoxFuture<'a, Result<()>> {
        Box::pin(Record::delete(self, db))
    }
}

/// One of the models behind an [`AnyModel`], and what can be done without having a record of it.
pub struct Variant<P: 'static> {
    pub(crate) target: Target,
    pub(super) find: for<'a> fn(&'a Db, Value) -> BoxFuture<'a, Result<Option<P>>>,
    /// Records by their keys, with associations of theirs.
    pub(super) find_all: for<'a> fn(&'a Db, &'a [Value], &'a [String]) -> BoxFuture<'a, Result<Vec<P>>>,
    pub(super) exists: for<'a> fn(&'a Db, Value) -> BoxFuture<'a, Result<bool>>,
    pub(super) add_to_counter: for<'a> fn(&'a Db, Value, &'a str, i64) -> BoxFuture<'a, Result<()>>,
    /// Set `updated_at` to the current time, and another column if this isn't empty.
    pub(super) touch: for<'a> fn(&'a Db, Value, &'a str, &'a Trail<'a>) -> BoxFuture<'a, Result<()>>,
    /// Whether records can be loaded with an association, files or a text of this name.
    pub(super) knows: fn(&str) -> bool,
    copy: fn(&dyn Any) -> Option<P>,
}

impl<P: Send + 'static> Variant<P> {
    pub const fn of<T: Model>() -> Self
    where
        P: From<T>,
    {
        Variant {
            target: Target::of::<T>(),
            find: find_one::<P, T>,
            find_all: find_all::<P, T>,
            exists: exists::<T>,
            add_to_counter: add_to_counter::<T>,
            touch: touch::<T>,
            knows: |name| loadable::<T>().contains(&name),
            copy: |record| record.downcast_ref::<T>().cloned().map(P::from),
        }
    }

    pub(crate) fn name(&self) -> &'static str {
        (self.target.model)()
    }
}

fn find_one<'a, P: From<T>, T: Model>(db: &'a Db, key: Value) -> BoxFuture<'a, Result<Option<P>>> {
    Box::pin(async move { Ok(T::where_eq(T::primary_key(), key).first(db).await?.map(P::from)) })
}

fn find_all<'a, P: From<T>, T: Model>(db: &'a Db, keys: &'a [Value], nested: &'a [String]) -> BoxFuture<'a, Result<Vec<P>>> {
    Box::pin(async move {
        let mut records = T::query().where_in(T::primary_key(), keys).all(db).await?;
        preload_all(db, &mut records, nested).await?;
        Ok(records.into_iter().map(P::from).collect())
    })
}

fn exists<'a, T: Model>(db: &'a Db, key: Value) -> BoxFuture<'a, Result<bool>> {
    Box::pin(async move { T::unscoped().where_eq(T::primary_key(), key).exists(db).await })
}

fn add_to_counter<'a, T: Model>(db: &'a Db, key: Value, column: &'a str, by: i64) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move { T::unscoped().where_eq(T::primary_key(), key).update_counters(db, &[(column, by)]).await.map(|_| ()) })
}

fn touch<'a, T: Model>(db: &'a Db, key: Value, column: &'a str, trail: &'a Trail<'a>) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move {
        if trail.has::<T>(&key) || !is_touched::<T>() {
            return Ok(());
        }
        // Loaded, because touching it goes on to its own parents.
        match T::unscoped().where_eq(T::primary_key(), key).first(db).await? {
            Some(mut record) => touch_record(db, &mut record, column, trail).await,
            None => Ok(()),
        }
    })
}

pub(super) async fn touch_record<T: Model>(db: &Db, record: &mut T, column: &str, trail: &Trail<'_>) -> Result<()> {
    let columns = [column];
    persistence::touch(record, db, if column.is_empty() { &[] } else { &columns }, Some(trail)).await
}
