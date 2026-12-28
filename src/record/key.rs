//! Primary keys, and the memory of how a record looked when it was loaded.
//!
//! # Keys of several columns
//!
//! If only several columns together say which record it is, the model names them, and the key is a
//! tuple. The columns are fields like all others, and what they have is the key of the record:
//!
//! ```
//! use noolara::prelude::*;
//!
//! #[derive(Model, Clone, Debug, Default, Serialize)]
//! pub struct Product {
//!     #[model(primary_key = "store_id, sku")]
//!     pub id: Id<(i64, String)>,
//!     pub store_id: i64,
//!     pub sku: String,
//!     pub title: String,
//!     #[has_many(foreign_key = "store_id, product_sku", dependent = "destroy")]
//!     pub reviews: HasMany<Review>,
//! }
//!
//! #[derive(Model, Clone, Debug, Default, Serialize)]
//! pub struct Review {
//!     pub id: Id,
//!     pub store_id: i64,
//!     pub product_sku: String,
//!     pub body: String,
//!     #[belongs_to(foreign_key = "store_id, product_sku")]
//!     pub product: BelongsTo<Product>,
//! }
//!
//! # impl Model for Product {} impl Model for Review {}
//! # struct CreateProducts;
//! # impl Migration for CreateProducts {
//! #     fn version(&self) -> &'static str { "20260101000000" }
//! #     fn name(&self) -> &'static str { "CreateProducts" }
//! // In a migration:
//! fn change(&self, s: &mut Schema) {
//!     s.create_table("products", |t| {
//!         t.primary_key_on(&["store_id", "sku"]);
//!         t.bigint("store_id").not_null();
//!         t.string("sku").not_null();
//!         t.string("title").not_null();
//!     });
//!     s.create_table("reviews", |t| {
//!         t.bigint("store_id").not_null();
//!         t.string("product_sku").not_null();
//!         t.string("body").not_null();
//!         t.foreign_key("products").column("store_id, product_sku").primary_key("store_id, sku");
//!     });
//! }
//! # }
//!
//! # tokio::runtime::Runtime::new().unwrap().block_on(async {
//! # let db = &Db::memory().await?;
//! # let migrations: Vec<Box<dyn Migration>> = vec![Box::new(CreateProducts)];
//! # noolara::record::Migrator::new(db, &migrations).migrate().await?;
//! Product::create(db, Product { store_id: 3, sku: "T-1".into(), title: "Tea".into(), ..Default::default() }).await?;
//! let tea = Product::find(db, (3, "T-1")).await?;
//! tea.reviews().create(db, Review { body: "Nice!".into(), ..Default::default() }).await?;
//!
//! let review = Review::query().includes("product").first_or_err(db).await?;
//! assert_eq!((review.store_id, review.product_sku.as_str()), (3, "T-1"));
//! assert_eq!(review.product.required()?.id, (3, "T-1".to_string()));
//! # Ok::<(), noolara::Error>(()) }).unwrap();
//! ```
//!
//! * An association with such a model has to name the columns of its foreign key, in the order of the
//!   key. If the parent of a record can be of [several models](super::associations#parents-of-several-models),
//!   one column for texts is enough.
//! * A query can compare any columns together, whether they are a key or not:
//!   `Product::query().where_in("store_id, sku", [(3, "T-1"), (4, "T-1")])`. They can also be
//!   what records are ordered or counted by.
//! * In a URL there is a `_` between the parts: `/products/3_T-1`. The controller gets the key with
//!   `c.id_as::<(i64, String)>()?`, or `c.id_of_as("product_id")?` if the parameter has another name.
//!   (`~` stands before a `_` that belongs to a part, so nothing gets mixed up.)
//! * It's the same text in a template: `{{ product.id }}`. One of its parts is `product.id[1]`, and in
//!   JSON it's a list.
//! * If a field changes, `save` gives the row its new key. The foreign keys of other records only follow
//!   if the database has them with `on_update(OnDelete::Cascade)`.
//! * A UUID can be a part, too. It's made up when the record is created, as if it were the whole key.
//!
//! # Numbers of the database as a part of a key
//!
//! In an application for many customers, each table may have an `id` that the database numbers, and
//! still no record should be found without its customer. The tables are as they always are. Only the
//! model wants to know both, and with a foreign key of both columns nobody can refer to something
//! of others:
//!
//! ```
//! use noolara::prelude::*;
//!
//! #[derive(Model, Clone, Debug, Default, Serialize)]
//! pub struct Order {
//!     #[model(primary_key = "customer_id, id")]
//!     pub key: Id<(i64, i64)>,
//!     pub customer_id: i64,
//!     /// `None` until it's saved.
//!     #[model(column = "id")]
//!     pub number: Option<i64>,
//!     pub total: i64,
//! }
//! # impl Model for Order {}
//! # tokio::runtime::Runtime::new().unwrap().block_on(async {
//! # let db = &Db::memory().await?;
//! # db.execute_batch("CREATE TABLE orders (id INTEGER PRIMARY KEY, customer_id INTEGER, total INTEGER)").await?;
//! let order = Order::create(db, Order { customer_id: 5, total: 20, ..Default::default() }).await?;
//! assert_eq!(order.number, Some(1));
//! assert!(Order::exists(db, (5, 1)).await? && !Order::exists(db, (6, 1)).await?);
//! # Ok::<(), noolara::Error>(()) }).unwrap();
//! ```
//!
//! For a foreign key to refer to them, the database wants to be sure that they are unique:
//! `t.index(&["customer_id", "id"], true)`.

use super::columns;
use super::db::Row;
use super::model::ModelSchema;
use super::value::{FromValue, ToValue, Value};
use crate::error::{Error, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt::{Debug, Display, Formatter};
use std::hash::{Hash, Hasher};
use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use uuid::Uuid;

/// Types usable as a primary key: integers numbered by the database, UUIDs generated by the
/// application, strings you choose yourself, or tuples for [several columns](self#keys-of-several-columns).
pub trait PrimaryKey:
    IntoKey<Self> + ToValue + FromValue + Clone + Eq + Hash + Debug + Serialize + DeserializeOwned + Send + Sync + Unpin + 'static
{
    /// A new key chosen by the application; `None` leaves it to the database.
    fn generate() -> Option<Self> {
        None
    }

    /// How an [`Id`] prints the key.
    #[doc(hidden)]
    fn show(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.pad(&self.to_value().to_string())
    }
}

/// What can be given for a primary key: `Post::find(db, 5)`, `Country::find(db, "tr")`,
/// `Product::find(db, (3, "XYZ12345"))`.
#[diagnostic::on_unimplemented(message = "`{Self}` can't be used as a key of the type `{K}`", label = "should be a `{K}`")]
pub trait IntoKey<K> {
    fn into_key(self) -> K;
}

macro_rules! simple_key {
    ($($t:ty { $($generate:tt)* })+) => {$(
        impl<T: Into<$t>> IntoKey<$t> for T {
            fn into_key(self) -> $t { self.into() }
        }
        impl PrimaryKey for $t {
            $($generate)*

            fn show(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
                Display::fmt(self, f)
            }
        }
    )+};
}
simple_key! {
    i64 {}
    i32 {}
    String {}
    Uuid {
        /// Version 7, so new rows are added at the end of the index.
        fn generate() -> Option<Self> {
            Some(Uuid::now_v7())
        }
    }
}

macro_rules! tuple_key {
    ($(($($t:ident $from:ident $i:tt),+)),+ $(,)?) => {$(
        impl<$($t, $from: Into<$t>),+> IntoKey<($($t,)+)> for ($($from,)+) {
            fn into_key(self) -> ($($t,)+) { ($(self.$i.into(),)+) }
        }
        impl<$($t: ToValue + FromValue + Clone + Eq + Hash + Debug + Serialize + DeserializeOwned + Send + Sync + Unpin + 'static),+>
            PrimaryKey for ($($t,)+) {}
    )+};
}
tuple_key!((A S 0, B T 1), (A S 0, B T 1, C U 2), (A S 0, B T 1, C U 2, D V 3), (A S 0, B T 1, C U 2, D V 3, E W 4));
tuple_key!((A S 0, B T 1, C U 2, D V 3, E W 4, F X 5));

/// The type of a model's primary key field: [`Id`], or a plain `Option`.
pub trait KeyField: Sized {
    type Key: PrimaryKey;

    fn key(&self) -> Option<Self::Key>;
    fn set_key(&mut self, key: Option<Self::Key>);
    /// Read the key of a loaded row.
    fn load(column: &str, row: &Row) -> Result<Self>;

    fn history(&self) -> Option<&History> {
        None
    }
    fn history_mut(&mut self) -> Option<&mut History> {
        None
    }
}

impl<K: PrimaryKey> KeyField for Option<K> {
    type Key = K;

    fn key(&self) -> Option<K> {
        self.clone()
    }
    fn set_key(&mut self, key: Option<K>) {
        *self = key;
    }
    fn load(column: &str, row: &Row) -> Result<Self> {
        if K::PARTS == 1 {
            return row.get_as(column);
        }
        let key = columns::read(column, |column| row.get(column).cloned()).unwrap_or_default();
        Self::from_value(key).map_err(|e| Error::msg(format!("columns `{column}`: {e}")))
    }
}

/// A model's primary key, `None` until the record is saved.
///
/// It reads like an `Option` and prints like the key itself. It also remembers the record as it
/// is stored in the database, so saving writes only what changed, and `changes()` or
/// `saved_change_to("title")` can tell what that was. (A plain `Option<i64>` works too; then
/// every save writes every column, and a request parameter that doesn't fit its attribute is an
/// error at once instead of one of the validation errors.)
///
/// A record with a new `Id` is a new record. To give a stored record another key, change the one
/// it has: `*country.code = Some("TR".into())`.
///
/// ```
/// use noolara::prelude::*;
/// #[derive(Model, Clone, Debug, Default)]
/// struct Post { id: Id, title: String }
/// #[derive(Model, Clone, Debug, Default)]
/// struct Upload { id: Id<uuid::Uuid>, name: String }
///
/// let post = Post { id: 7.into(), ..Default::default() };
/// assert_eq!(post.id, Some(7));
/// assert_eq!(format!("/posts/{}", post.id), "/posts/7");
/// assert!(Upload::default().id.is_none());
/// ```
#[derive(Clone)]
pub struct Id<K = i64> {
    key: Option<K>,
    history: History,
}

impl<K> Id<K> {
    /// The id of a record that isn't saved yet.
    pub fn new() -> Self {
        Id { key: None, history: History::default() }
    }

    /// The key, if the record has one.
    pub fn get(&self) -> Option<&K> {
        self.key.as_ref()
    }

    /// The key, or an error if the record isn't saved yet: `user_id: user.id.required()?`.
    pub fn required(&self) -> Result<K>
    where
        K: Clone,
    {
        self.key.clone().ok_or_else(|| Error::msg("a record has no id before it's saved"))
    }
}

impl<K: PrimaryKey> KeyField for Id<K> {
    type Key = K;

    fn key(&self) -> Option<K> {
        self.key.clone()
    }
    fn set_key(&mut self, key: Option<K>) {
        self.key = key;
    }
    fn load(column: &str, row: &Row) -> Result<Self> {
        Ok(Id { key: Option::load(column, row)?, history: History::loaded(row.clone()) })
    }
    fn history(&self) -> Option<&History> {
        Some(&self.history)
    }
    fn history_mut(&mut self) -> Option<&mut History> {
        Some(&mut self.history)
    }
}

impl<K> Default for Id<K> {
    fn default() -> Self {
        Self::new()
    }
}
impl<K> Deref for Id<K> {
    type Target = Option<K>;
    fn deref(&self) -> &Option<K> {
        &self.key
    }
}
impl<K> DerefMut for Id<K> {
    fn deref_mut(&mut self) -> &mut Option<K> {
        &mut self.key
    }
}
impl<K> From<K> for Id<K> {
    fn from(key: K) -> Self {
        Id { key: Some(key), history: History::default() }
    }
}
impl<K> From<Option<K>> for Id<K> {
    fn from(key: Option<K>) -> Self {
        Id { key, history: History::default() }
    }
}
impl<K> From<Id<K>> for Option<K> {
    fn from(id: Id<K>) -> Self {
        id.key
    }
}
impl<K: Debug> Debug for Id<K> {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        self.key.fmt(f)
    }
}
/// The key, or nothing for a new record.
impl<K: PrimaryKey> Display for Id<K> {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        self.key.as_ref().map_or(Ok(()), |key| key.show(f))
    }
}
impl<K: PartialEq> PartialEq for Id<K> {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}
impl<K: Eq> Eq for Id<K> {}
impl<K: PartialEq> PartialEq<Option<K>> for Id<K> {
    fn eq(&self, other: &Option<K>) -> bool {
        self.key == *other
    }
}
impl<K: PartialEq> PartialEq<K> for Id<K> {
    fn eq(&self, other: &K) -> bool {
        self.key.as_ref() == Some(other)
    }
}
macro_rules! compare_with_keys {
    ($($t:ty),*) => {$(
        impl PartialEq<Id<$t>> for $t {
            fn eq(&self, other: &Id<$t>) -> bool { other == self }
        }
        impl PartialEq<Id<$t>> for Option<$t> {
            fn eq(&self, other: &Id<$t>) -> bool { other == self }
        }
    )*};
}
compare_with_keys!(i64, i32, String, Uuid);

impl<K: Hash> Hash for Id<K> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key.hash(state);
    }
}
impl<K: Serialize> Serialize for Id<K> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let History { param, namespace, refused, .. } = &self.history;
        let is_offered = self.key.as_ref().is_some_and(crate::view::offer_key_of_several::<S, K>);
        crate::view::report_key::<S>(param.as_ref(), *namespace, refused);
        if is_offered { serializer.serialize_unit() } else { self.key.serialize(serializer) }
    }
}
impl<'de, K: Deserialize<'de>> Deserialize<'de> for Id<K> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Option::<K>::deserialize(deserializer).map(Into::into)
    }
}
impl<K: ToValue> ToValue for Id<K> {
    fn to_value(&self) -> Value {
        self.key.to_value()
    }
}
impl<K: FromValue> FromValue for Id<K> {
    fn from_value(value: Value) -> Result<Self> {
        Option::<K>::from_value(value).map(Into::into)
    }

    const PARTS: usize = K::PARTS;

    fn from_values(values: Vec<Value>) -> Result<Self> {
        Option::<K>::from_values(values).map(Into::into)
    }
}
impl<K: ToValue> From<Id<K>> for Value {
    fn from(id: Id<K>) -> Value {
        id.to_value()
    }
}

/// What a record looks like in the database, and looked like before its last save.
#[derive(Clone, Default)]
pub struct History {
    stored: Option<Arc<Row>>,
    before: Option<Arc<Row>>,
    created: bool,
    /// Copies of the record know it as well.
    presence: Arc<AtomicU8>,
    /// How the stored record appears in URLs, if that isn't just its key.
    param: Option<Arc<str>>,
    /// That of the model.
    namespace: Option<&'static str>,
    refused: Vec<Refused>,
}

/// Whether a record is still there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Presence {
    Here,
    /// It's being destroyed. Everything that depends on it goes first.
    Leaving,
    Gone,
}

/// A request parameter that doesn't fit the type of its attribute.
#[derive(Debug, Clone)]
pub(crate) struct Refused {
    pub attribute: String,
    /// What is wrong with it, as the kind of a validation error.
    pub kind: String,
    /// What was sent. The visitor sees it again in the form.
    pub param: serde_json::Value,
    /// What the attribute has been all the while. If it gets another value, this is over.
    pub kept: Option<Value>,
}

impl History {
    fn loaded(row: Row) -> Self {
        History { stored: Some(Arc::new(row)), ..History::default() }
    }

    /// The row as it is stored now; `None` for a record that isn't saved yet.
    pub(crate) fn stored(&self) -> Option<&Row> {
        self.stored.as_deref()
    }

    /// The row before the last save.
    pub(crate) fn before(&self) -> Option<&Row> {
        self.before.as_deref()
    }

    /// Whether the last save created the record.
    pub(crate) fn created(&self) -> bool {
        self.created
    }

    pub(crate) fn is(&self, presence: Presence) -> bool {
        self.presence.load(Ordering::Relaxed) == presence as u8
    }

    pub(crate) fn set_presence(&self, presence: Presence) {
        self.presence.store(presence as u8, Ordering::Relaxed);
    }

    pub(crate) fn save(&mut self, row: Row) {
        self.created = self.stored.is_none();
        self.before = self.stored.replace(Arc::new(row));
        self.refused.clear();
    }

    /// The transaction that is over now has created the record, and then saved it again.
    pub(crate) fn set_created(&mut self) {
        self.created = true;
    }

    /// Only what was done by [`overwrite`](Self::overwrite) since the row looked like this counts
    /// as the last save.
    pub(crate) fn touched(&mut self, before: Option<Row>) {
        self.created = false;
        self.before = before.map(Arc::new);
    }

    /// The stored row now has this value, without a save having taken place.
    pub(crate) fn overwrite(&mut self, column: &str, value: Value) {
        let Some(stored) = &mut self.stored else { return };
        // It's nothing that the last save has changed.
        if let Some(before) = self.before.as_mut().filter(|before| before.get(column) == stored.get(column)) {
            Arc::make_mut(before).set(column, value.clone());
        }
        Arc::make_mut(stored).set(column, value);
    }

    pub(crate) fn set_param(&mut self, param: Option<String>, namespace: Option<&'static str>) {
        self.param = param.map(Arc::from);
        self.namespace = namespace;
    }

    pub(crate) fn refused(&self) -> &[Refused] {
        &self.refused
    }

    /// Remember whether the last parameter for an attribute was refused.
    pub(crate) fn set_refused(&mut self, attribute: &str, refused: Option<Refused>) {
        self.refused.retain(|earlier| earlier.attribute != attribute);
        self.refused.extend(refused);
    }

    pub(crate) fn forget_refused(&mut self) {
        self.refused.clear();
    }

    pub(crate) fn clear(&mut self) {
        *self = History::default();
    }
}

/// A changed attribute.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub attribute: &'static str,
    pub from: Value,
    pub to: Value,
}

/// A key in a form that can be looked up. Databases without a type for it return UUIDs as text,
/// and a column with the keys of several models may have numbers as text, too.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum LookupKey {
    Int(i64),
    Text(String),
}

impl LookupKey {
    pub fn of(value: &Value) -> Option<LookupKey> {
        let text = match value {
            value if value.is_incomplete() => return None,
            Value::Int(i) => return Some(LookupKey::Int(*i)),
            Value::Text(s) => s.clone(),
            other => other.to_string(),
        };
        let number = text.parse::<i64>().ok().filter(|number| number.to_string() == text);
        Some(number.map_or(LookupKey::Text(text), LookupKey::Int))
    }
}

/// A field of a stored record. What is in it remembers that, because it could be copied to another
/// one: `copy.body = post.body.clone()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Place {
    model: &'static str,
    key: Arc<str>,
    field: &'static str,
}

impl Place {
    pub fn new<M: ModelSchema>(record: &M, field: &'static str) -> Place {
        Place { model: M::model_name(), key: record.id_value().to_string().into(), field }
    }
}

/// The key of a record that has to be saved already.
pub(crate) fn saved_key(value: Value, model: &str, action: &str) -> Result<Value> {
    if value.is_null() { Err(Error::msg(format!("can't {action} a {model} that isn't saved yet"))) } else { Ok(value) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_behave_like_options() {
        let id = Id::from(5i64);
        assert_eq!(id, 5);
        assert_eq!(5, id);
        assert_eq!(id, Some(5));
        assert_eq!(Some(5), id);
        assert_eq!(id.unwrap(), 5);
        assert_eq!(id.to_string(), "5");
        assert_eq!(format!("{id:?}"), "Some(5)");
        assert_eq!(serde_json::to_string(&id).unwrap(), "5");
        assert_eq!(serde_json::from_str::<Id>("null").unwrap(), Id::new());
        assert_eq!(Id::<i64>::new().to_string(), "");
        assert_eq!(format!("{id:03} {:>4}|", Id::from("tr".to_string())), "005   tr|");
        assert_eq!(Id::<String>::from_value(Value::from("tr")).unwrap().to_value(), Value::from("tr"));
    }

    #[test]
    fn keys_of_several_columns() {
        fn key<K: PrimaryKey>(key: impl IntoKey<K>) -> Id<K> {
            key.into_key().into()
        }
        let id = key::<(i64, String)>((3, "XYZ"));
        assert_eq!(id, (3, "XYZ".to_string()));
        assert_eq!((id.to_string(), format!("{id:>8}|")), ("3_XYZ".into(), "   3_XYZ|".into()));
        assert_eq!(serde_json::to_string(&id).unwrap(), r#"[3,"XYZ"]"#);
        assert_eq!(serde_json::from_str::<Id<(i64, String)>>(r#"[3,"XYZ"]"#).unwrap(), id);
        assert_eq!(LookupKey::of(&id.to_value()), LookupKey::of(&"3_XYZ".into()));
        assert_eq!(LookupKey::of(&(3, None::<i64>).to_value()), None);

        let row = |values: Vec<Value>| Row::new(["sku", "store_id"].map(String::from).into(), values);
        let load = |columns: &str, values| Id::<(i64, String)>::load(columns, &row(values));
        assert_eq!(load("store_id, sku", crate::values!["XYZ", 3]).unwrap(), id);
        assert_eq!(load("store_id, sku", crate::values![None::<String>, 3]).unwrap(), Id::new());
        assert_eq!(load("store_id, name", crate::values!["XYZ", 3]).unwrap(), Id::new());
        assert!(load("store_id, sku", crate::values!["XYZ", "a"]).unwrap_err().to_string().starts_with("columns `store_id, sku`"));
    }

    #[test]
    fn keys_are_the_same_in_a_column_of_texts() {
        let key = |value: Value| LookupKey::of(&value);
        assert_eq!(key(5.into()), key("5".into()));
        assert_eq!(key((-5).into()), key("-5".into()));
        assert_eq!(key(i64::MAX.into()), key(i64::MAX.to_string().into()));
        for other in ["05", "+5", " 5", "5.0", "five", ""] {
            assert_ne!(key(5.into()), key(other.into()), "{other:?}");
        }
        assert_eq!(key(Value::Null), None);
    }

    #[test]
    fn uuids_are_generated_in_order() {
        let (a, b) = (Uuid::generate().unwrap(), Uuid::generate().unwrap());
        assert!(a < b);
        assert_eq!(LookupKey::of(&Value::Uuid(a)), LookupKey::of(&Value::Text(a.to_string())));
        assert_eq!(i64::generate(), None);
    }
}
