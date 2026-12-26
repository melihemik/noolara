//! The field types of associations: records that may or may not be loaded.

use super::polymorphic::AnyModel;
use crate::error::{Error, Result};
use crate::record::validations::Length;
use crate::record::value::Value;
use crate::support::Blank;
use crate::view::Unsaved;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

fn not_loaded<F>() -> Error {
    let name = std::any::type_name::<F>();
    // `noolara::..::HasMany<blog::models::Comment>` -> `HasMany<Comment>`
    let short = name.split('<').map(|part| part.rsplit("::").next().unwrap_or(part)).collect::<Vec<_>>().join("<");
    Error::msg(format!("{short} is not loaded: add `.includes(\"...\")` to the query, or call `record.load(db, \"...\")`"))
}

macro_rules! single_association {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone)]
        pub struct $name<T> {
            /// `None` when not loaded; `Some(None)` when there is no such record.
            state: Option<Option<Box<T>>>,
            pub(crate) pending: Pending,
        }

        impl<T> $name<T> {
            /// A record that is saved together with its owner. It can be a variant of the enum `T`,
            /// if this is [one of several models](super#parents-of-several-models).
            pub fn of(record: impl Into<T>) -> Self {
                record.into().into()
            }

            /// The record, `None` if there is none, or an error if the association isn't loaded.
            pub fn get(&self) -> Result<Option<&T>> {
                self.state.as_ref().map(Option::as_deref).ok_or_else(not_loaded::<Self>)
            }

            pub fn get_mut(&mut self) -> Result<Option<&mut T>> {
                self.state.as_mut().map(Option::as_deref_mut).ok_or_else(not_loaded::<Self>)
            }

            /// The record; an error if there is none or the association isn't loaded.
            pub fn required(&self) -> Result<&T> {
                self.get()?.ok_or_else(|| {
                    Error::RecordNotFound(std::any::type_name::<T>().rsplit("::").next().unwrap_or_default().to_string())
                })
            }

            pub fn is_loaded(&self) -> bool {
                self.state.is_some()
            }

            /// Useful in `#[serde(skip_serializing_if = "...")]`: leaves an association that isn't
            /// loaded out of the JSON instead of showing it as `null`.
            pub fn is_unloaded(&self) -> bool {
                self.state.is_none()
            }

            /// Forget the loaded record.
            pub fn reset(&mut self) {
                *self = Self::default();
            }

            #[doc(hidden)]
            pub fn from_loaded(record: Option<T>) -> Self {
                $name { state: Some(record.map(Box::new)), pending: Pending::None }
            }

            pub(crate) fn loaded(&self) -> Option<Option<&T>> {
                self.state.as_ref().map(Option::as_deref)
            }

            pub(crate) fn loaded_mut(&mut self) -> Option<&mut T> {
                self.state.as_mut().and_then(Option::as_deref_mut)
            }

            /// Whether saving the owner is going to save or destroy the record.
            pub fn has_changes(&self) -> bool {
                self.pending != Pending::None
            }
        }

        impl<T> Default for $name<T> {
            fn default() -> Self {
                $name { state: None, pending: Pending::None }
            }
        }
        /// A record that is saved together with its owner.
        impl<T> From<T> for $name<T> {
            fn from(record: T) -> Self {
                $name { state: Some(Some(Box::new(record))), pending: Pending::Save }
            }
        }
        impl<T: std::fmt::Debug> std::fmt::Debug for $name<T> {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                match &self.state {
                    None => f.write_str(concat!(stringify!($name), "(not loaded)")),
                    Some(record) => f.debug_tuple(stringify!($name)).field(record).finish(),
                }
            }
        }
        impl<T: PartialEq> PartialEq for $name<T> {
            fn eq(&self, other: &Self) -> bool {
                self.state == other.state
            }
        }
        impl<T: Serialize> $name<T> {
            fn write<S: Serializer>(&self, serializer: S, unsaved: Option<Unsaved>) -> Result<S::Ok, S::Error> {
                let record = self.state.as_ref().and_then(Option::as_ref).serialize(serializer);
                if self.state.is_none() {
                    crate::view::report_unloaded::<S>();
                }
                if let Some(unsaved) = unsaved {
                    crate::view::report_unsaved::<S>(|| unsaved);
                }
                record
            }
        }
        impl<'de, T: Deserialize<'de>> Deserialize<'de> for $name<T> {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                Ok(Option::<T>::deserialize(deserializer)?.map(Self::from).unwrap_or_default())
            }
        }
        impl<T> Blank for $name<T> {
            fn is_blank(&self) -> bool {
                !matches!(self.state, Some(Some(_)))
            }
        }
    };
}

/// What saving the owner has to do with an associated record.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) enum Pending {
    #[default]
    None,
    /// It was put there. A parent is only saved if it's new.
    Save,
    /// It was there already and has changed.
    Update,
    Destroy,
}

single_association! {
    /// The parent a record refers to with a foreign key (`belongs_to :user`).
    ///
    /// The model needs the foreign key as well: `pub user_id: i64` for a parent that must exist,
    /// or `Option<i64>` for an optional one.
    BelongsTo
}
single_association! {
    /// The one record that refers to this one (`has_one :profile`).
    HasOne
}

impl<T: Serialize + AnyModel> Serialize for BelongsTo<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let parent = self.loaded().flatten().filter(|_| self.has_changes());
        self.write(serializer, parent.map(|parent| Unsaved { model: Some(parent.record().model()), ..Default::default() }))
    }
}

impl<T: Serialize> Serialize for HasOne<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let is_leaving = self.pending == Pending::Destroy;
        self.write(serializer, is_leaving.then(|| Unsaved { destroyed: Some(Vec::new()), ..Default::default() }))
    }
}

impl<T> HasOne<T> {
    /// The record if the next save has this to do with it.
    pub(crate) fn loaded_mut_if(&mut self, pending: Pending) -> Option<&mut T> {
        if self.pending == pending { self.loaded_mut() } else { None }
    }
}

/// The records that refer to this one (`has_many :comments`).
///
/// Records that are added with [`HasMany::push`] are saved together with their owner:
///
/// ```no_run
/// # use noolara::prelude::*;
/// # #[derive(Model, Clone, Debug, Default)] struct Comment { id: Id, body: String, post_id: i64 }
/// # #[derive(Model, Clone, Debug, Default)] struct Post { id: Id, title: String, comments: HasMany<Comment> }
/// # impl Model for Comment {} impl Model for Post {}
/// # async fn demo(db: &Db) -> noolara::Result<()> {
/// let mut post = Post { title: "Hello".into(), ..Default::default() };
/// post.comments.push(Comment { body: "First!".into(), ..Default::default() });
/// post.save(db).await?;
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct HasMany<T> {
    records: Option<Vec<T>>,
    /// Rarely needed, so it only takes up a pointer.
    changes: Option<Box<Changes>>,
}

/// Work for the next save of the owner.
#[derive(Debug, Clone, Default)]
pub(crate) struct Changes {
    /// Positions of the records to save.
    pub save: Vec<usize>,
    /// Keys of the records to destroy.
    pub destroy: Vec<Value>,
    /// The complete new set of records, by key.
    pub ids: Option<Vec<Value>>,
}

impl<T> HasMany<T> {
    /// The records, or an error if the association isn't loaded.
    pub fn get(&self) -> Result<&[T]> {
        self.records.as_deref().ok_or_else(not_loaded::<Self>)
    }

    pub fn get_mut(&mut self) -> Result<&mut [T]> {
        self.records.as_deref_mut().ok_or_else(not_loaded::<Self>)
    }

    pub fn is_loaded(&self) -> bool {
        self.records.is_some()
    }

    /// Useful in `#[serde(skip_serializing_if = "...")]`: leaves an association that isn't loaded
    /// out of the JSON instead of showing it as `null`.
    pub fn is_unloaded(&self) -> bool {
        self.records.is_none()
    }

    /// Add a record, to be saved when the owner is saved.
    pub fn push(&mut self, record: T) {
        let records = self.records.get_or_insert_default();
        records.push(record);
        let position = records.len() - 1;
        self.changes.get_or_insert_default().save.push(position);
    }

    /// Make these the only associated records when the owner is saved (`post.tag_ids = [1, 2]`).
    pub fn set_ids<K: crate::record::ToValue>(&mut self, ids: impl IntoIterator<Item = K>) {
        self.records = None;
        self.changes.get_or_insert_default().ids = Some(ids.into_iter().map(|k| k.to_value()).collect());
    }

    /// Forget the loaded records and anything still to be saved.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    #[doc(hidden)]
    pub fn from_loaded(records: Vec<T>) -> Self {
        HasMany { records: Some(records), changes: None }
    }

    /// Whether saving the owner is going to save, connect or destroy any records.
    pub fn has_changes(&self) -> bool {
        self.changes.is_some()
    }

    pub(crate) fn changes(&self) -> Option<&Changes> {
        self.changes.as_deref()
    }

    pub(crate) fn changes_mut(&mut self) -> &mut Changes {
        self.changes.get_or_insert_default()
    }

    pub(crate) fn take_changes(&mut self) -> Changes {
        self.changes.take().map(|c| *c).unwrap_or_default()
    }

    pub(crate) fn records_mut(&mut self) -> &mut Vec<T> {
        self.records.get_or_insert_default()
    }
}

impl<T> Default for HasMany<T> {
    fn default() -> Self {
        HasMany { records: None, changes: None }
    }
}
/// Records that are saved together with their owner.
impl<T> From<Vec<T>> for HasMany<T> {
    fn from(records: Vec<T>) -> Self {
        let changes = Changes { save: (0..records.len()).collect(), ..Default::default() };
        HasMany { records: Some(records), changes: Some(Box::new(changes)) }
    }
}
impl<T> FromIterator<T> for HasMany<T> {
    fn from_iter<I: IntoIterator<Item = T>>(records: I) -> Self {
        records.into_iter().collect::<Vec<T>>().into()
    }
}
impl<T: std::fmt::Debug> std::fmt::Debug for HasMany<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.records {
            None => f.write_str("HasMany(not loaded)"),
            Some(records) => f.debug_tuple("HasMany").field(records).finish(),
        }
    }
}
impl<T: PartialEq> PartialEq for HasMany<T> {
    fn eq(&self, other: &Self) -> bool {
        self.records == other.records
    }
}
impl<T: Serialize> Serialize for HasMany<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let records = self.records.serialize(serializer);
        if self.records.is_none() {
            crate::view::report_unloaded::<S>();
        }
        if let Some(changes) = &self.changes {
            let id = |key: &Value| match key {
                Value::Int(id) => (*id).into(),
                key => key.to_string().into(),
            };
            crate::view::report_unsaved::<S>(|| Unsaved {
                ids: changes.ids.as_ref().map(|ids| ids.iter().map(id).collect()),
                destroyed: Some(changes.destroy.iter().map(Value::to_string).collect()),
                ..Default::default()
            });
        }
        records
    }
}
impl<'de, T: Deserialize<'de>> Deserialize<'de> for HasMany<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Option::<Vec<T>>::deserialize(deserializer)?.map(Self::from).unwrap_or_default())
    }
}
impl<T> Blank for HasMany<T> {
    fn is_blank(&self) -> bool {
        self.records.as_ref().is_none_or(Vec::is_empty)
    }
}
impl<T> Length for HasMany<T> {
    fn length(&self) -> Option<usize> {
        self.records.as_ref().map(Vec::len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unloaded_associations_say_so() {
        let mut many: HasMany<String> = HasMany::default();
        assert!(many.get().unwrap_err().to_string().starts_with("HasMany<String> is not loaded"), "{}", many.get().unwrap_err());
        assert_eq!(serde_json::to_string(&many).unwrap(), "null");
        many.push("a".into());
        assert_eq!(many.get().unwrap(), ["a"]);
        assert_eq!(many.changes().unwrap().save, [0]);

        let parent: BelongsTo<i32> = BelongsTo::default();
        assert!(parent.get().is_err());
        assert!(BelongsTo::<i32>::from_loaded(None).get().unwrap().is_none());
        assert!(matches!(BelongsTo::<i32>::from_loaded(None).required(), Err(Error::RecordNotFound(_))));
        assert_eq!(BelongsTo::from(5).required().unwrap(), &5);
        assert_eq!(format!("{parent:?}"), "BelongsTo(not loaded)");
    }
}
