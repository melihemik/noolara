//! The fields of models that hold files.

use super::attachable::{Attachable, Source};
use super::blob::Blob;
use super::records::{self, AttachmentOptions};
use crate::error::{Error, Result};
use crate::http::{Param, UploadedFile};
use crate::record::Db;
use crate::record::key::Place;
use crate::record::validations::Length;
use crate::support::Blank;
use serde::de::IgnoredAny;
use serde::{Deserialize, Deserializer};
use std::collections::HashSet;
use std::fmt::{Debug, Formatter};
use std::ops::Deref;

/// A file that belongs to a record (`ActiveStorage::Attachment`). It knows what its [`Blob`] does:
/// `user.avatar.required()?.filename`.
#[derive(Debug, Clone)]
pub struct Attachment {
    /// `None` until the record is saved.
    pub id: Option<i64>,
    pub(super) file: Attachable,
    /// Those of its field, once it is known which one that is.
    pub(super) options: Option<&'static AttachmentOptions>,
}

impl Attachment {
    pub fn blob(&self) -> &Blob {
        &self.file.blob
    }

    /// Remove the file from its record and delete it, unless others have it as well.
    pub async fn purge(&self, db: &Db) -> Result<()> {
        records::detach(db, self.id.as_slice()).await?;
        self.blob().purge(db).await
    }

    fn is_same(&self, other: &Attachment) -> bool {
        self.blob().id.is_some() && self.blob().id == other.blob().id
    }

    /// Whether a form has named it, and nobody has looked yet what that is.
    pub(super) fn is_unknown(&self) -> bool {
        matches!(self.file.source, Source::SignedId(_))
    }
}

impl Deref for Attachment {
    type Target = Blob;
    fn deref(&self) -> &Blob {
        self.blob()
    }
}
impl PartialEq for Attachment {
    fn eq(&self, other: &Self) -> bool {
        (self.id, self.blob()) == (other.id, other.blob())
    }
}
impl From<Attachable> for Attachment {
    fn from(file: Attachable) -> Self {
        Attachment { id: None, file, options: None }
    }
}
/// The same file for another record.
impl From<&Attachment> for Attachable {
    fn from(attachment: &Attachment) -> Self {
        attachment.file.clone()
    }
}
impl From<Attachment> for Attachable {
    fn from(attachment: Attachment) -> Self {
        attachment.file
    }
}

/// The files of a field, and what the next save has to do.
#[derive(Debug, Clone, Default)]
pub struct State {
    /// Those that are stored, if they are loaded, and those that are to be attached.
    pub(super) items: Vec<Attachment>,
    /// Whether there may be other stored ones.
    pub(super) is_unloaded: bool,
    /// Attachments to remove.
    pub(super) removed: Vec<i64>,
    pub(super) others: Others,
    /// Those that are loaded, but not among the items anymore.
    pub(super) replaced: Vec<Attachment>,
    /// Where the loaded ones are stored.
    pub(super) place: Option<Place>,
}

/// What becomes of stored files that aren't among the `items`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) enum Others {
    #[default]
    Stay,
    Go,
    /// They go if a new item is a stored file, too. A form that names those is about all of them.
    GoIfListed,
}

impl State {
    fn unloaded() -> Self {
        State { is_unloaded: true, ..Default::default() }
    }

    /// Those that the next save attaches, as far as it's clear what they are.
    pub(crate) fn new_files(&self) -> impl Iterator<Item = &Blob> {
        self.items.iter().filter(|item| item.id.is_none() && !item.is_unknown()).map(Attachment::blob)
    }

    /// Whether the items are all that there will be.
    pub(super) fn is_known(&self) -> bool {
        !self.is_unloaded || self.others == Others::Go
    }

    pub(super) fn has_changes(&self) -> bool {
        self.others == Others::Go || !self.removed.is_empty() || self.items.iter().any(|item| item.id.is_none())
    }

    fn replace(&mut self, items: Vec<Attachment>) {
        let (is_unloaded, place) = (self.is_unloaded, self.place.take());
        let before = std::mem::replace(self, State { items, others: Others::Go, is_unloaded, place, ..Default::default() });
        self.replaced = before.replaced;
        self.replaced.extend(before.items.into_iter().filter(|item| item.id.is_some()));
    }

    /// Whether this is a copy of another field, with the files that were loaded for that one.
    pub(super) fn is_copy(&self, here: Option<&Place>) -> bool {
        self.place.is_some() && self.place.as_ref() != here
    }

    /// The field is this one, or one of a new record. All files of a copy are new here, and they
    /// are the only ones.
    pub(super) fn move_to(&mut self, here: Option<&Place>) {
        if self.is_copy(here) {
            let items = std::mem::take(&mut self.items).into_iter().map(|item| item.file.into()).collect();
            *self = State { items, others: Others::Go, ..Default::default() };
        }
    }

    /// The stored files, now that they are loaded.
    pub(super) fn fill(&mut self, stored: Vec<Attachment>, place: Option<Place>) {
        self.place = place;
        let is_removed = |item: &Attachment| item.id.is_some_and(|id| self.removed.contains(&id));
        let new = std::mem::take(&mut self.items).into_iter().filter(|item| item.id.is_none());
        self.items = stored.into_iter().filter(|item| !is_removed(item)).chain(new).collect();
        self.is_unloaded = false;
    }

    /// Find out whether the new items are a list of all files, if the stored ones are loaded. None of
    /// them can be there twice.
    pub(super) fn settle(&mut self) {
        if self.others == Others::GoIfListed && !self.is_unloaded {
            self.find_listed();
        }
        let mut known = HashSet::new();
        self.items.retain(|item| item.blob().id.is_none_or(|id| known.insert(id)));
    }

    fn find_listed(&mut self) {
        let (stored, mut new): (Vec<_>, Vec<_>) = std::mem::take(&mut self.items).into_iter().partition(|item| item.id.is_some());
        let mut is_listed = false;
        for item in &mut new {
            if let Some(same) = stored.iter().find(|stored| stored.is_same(item)) {
                *item = same.clone();
                is_listed = true;
            }
        }
        self.others = if is_listed { Others::Go } else { Others::Stay };
        self.items = if is_listed { new } else { stored.into_iter().chain(new).collect() };
    }

    fn not_loaded<T>(name: &str) -> Result<T> {
        Err(Error::msg(format!("{name} is not loaded: add `.includes(\"...\")` to the query, or call `record.load(db, \"...\")`")))
    }
}

/// What a form says about a file: a new one, the id of one that is there already, or none.
fn chosen(param: Param<'_>) -> Result<Option<Attachable>> {
    if let Some(file) = param.file() {
        return Ok(Some(file.into()));
    }
    match param.value() {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::String(text) => Ok(Some(text.trim()).filter(|id| !id.is_empty()).map(Attachable::from_signed_id)),
        other => Err(Error::BadRequest(format!("expected a file, not {other}"))),
    }
}

/// [`HasOneAttached`] and [`HasManyAttached`], for generated code.
#[doc(hidden)]
pub trait AttachedField: Send + Sync {
    fn unloaded() -> Self
    where
        Self: Sized;
    fn state(&self) -> &State;
    fn state_mut(&mut self) -> &mut State;
    fn assign(&mut self, param: Param<'_>) -> Result<()>;
}

/// A file (`has_one_attached :avatar`).
///
/// ```no_run
/// use noolara::prelude::*;
///
/// #[derive(Model, Debug, Clone, Default, Serialize)]
/// struct User {
///     id: Id,
///     name: String,
///     #[validates(content_type(in = "image/*"), size(max = "5 MB"))]
///     avatar: HasOneAttached,
/// }
/// impl Model for User {}
///
/// # async fn demo(db: &Db, file: UploadedFile) -> noolara::Result<()> {
/// let mut user = User { name: "Ada".into(), avatar: file.clone().into(), ..Default::default() };
/// user.save(db).await?;
///
/// user.avatar.attach(file); // instead of the one there is
/// user.save(db).await?;
///
/// if let Some(avatar) = user.avatar(db).await? {
///     println!("{} has {} bytes", avatar.filename, avatar.byte_size);
/// }
/// # Ok(()) }
/// ```
///
/// Like an association, it has to be loaded before [`get`](Self::get) and templates know what is
/// there: `User::query().includes("avatar")`. See [the module](crate::storage) for more.
#[derive(Clone, Default)]
pub struct HasOneAttached(pub(super) State);

impl HasOneAttached {
    /// The file, `None` if there is none, or an error if it isn't loaded.
    pub fn get(&self) -> Result<Option<&Attachment>> {
        if self.0.is_known() { Ok(self.0.items.first()) } else { State::not_loaded("HasOneAttached") }
    }

    /// The file; an error if there is none or it isn't loaded.
    pub fn required(&self) -> Result<&Attachment> {
        self.get()?.ok_or_else(|| Error::RecordNotFound("the file".into()))
    }

    pub fn is_loaded(&self) -> bool {
        self.0.is_known()
    }

    /// For `#[serde(skip_serializing_if = "...")]`.
    pub fn is_unloaded(&self) -> bool {
        !self.0.is_known()
    }

    /// Attach a file when the record is saved. It takes the place of the one there is.
    pub fn attach(&mut self, file: impl Into<Attachable>) {
        self.0.replace(vec![file.into().into()]);
    }

    /// Remove the file when the record is saved.
    pub fn remove(&mut self) {
        self.0.replace(Vec::new());
    }

    /// Whether the next save attaches or removes a file.
    pub fn has_changes(&self) -> bool {
        self.0.has_changes()
    }
}

impl AttachedField for HasOneAttached {
    fn unloaded() -> Self {
        HasOneAttached(State::unloaded())
    }
    fn state(&self) -> &State {
        &self.0
    }
    fn state_mut(&mut self) -> &mut State {
        &mut self.0
    }

    fn assign(&mut self, param: Param<'_>) -> Result<()> {
        match chosen(param)? {
            Some(file) => self.attach(file),
            None => self.remove(),
        }
        Ok(())
    }
}

/// Any number of files (`has_many_attached :photos`).
///
/// ```no_run
/// # use noolara::prelude::*;
/// # #[derive(Model, Debug, Clone, Default)] struct Album { id: Id, photos: HasManyAttached }
/// # impl Model for Album {}
/// # async fn demo(db: &Db, album: &mut Album, files: Vec<UploadedFile>) -> noolara::Result<()> {
/// album.photos.extend(files);
/// album.save(db).await?;
/// for photo in album.photos(db).await? {
///     println!("{}: {}", photo.filename, photo.content_type);
/// }
/// # Ok(()) }
/// ```
///
/// # In forms
///
/// The files of a field `album[photos][]` are added to those that are there. If a form also names
/// stored files by their [`signed_id`](Blob::signed_id), or has an empty value, then it is about
/// all of them, and those that it doesn't name are removed:
///
/// ```html
/// <input type="hidden" name="album[photos][]" value="">
/// {% for photo in album.photos %}
///   <label>{{ check_box_tag("album[photos][]", photo.signed_id, true) }} {{ photo.filename }}</label>
/// {% endfor %}
/// {{ f.file_field("photos", multiple=true) }}
/// ```
#[derive(Clone, Default)]
pub struct HasManyAttached(pub(super) State);

impl HasManyAttached {
    /// The files, oldest first, or an error if they aren't loaded.
    pub fn get(&self) -> Result<&[Attachment]> {
        if self.0.is_known() { Ok(&self.0.items) } else { State::not_loaded("HasManyAttached") }
    }

    pub fn is_loaded(&self) -> bool {
        self.0.is_known()
    }

    /// For `#[serde(skip_serializing_if = "...")]`.
    pub fn is_unloaded(&self) -> bool {
        !self.0.is_known()
    }

    /// Attach another file when the record is saved.
    pub fn attach(&mut self, file: impl Into<Attachable>) {
        self.0.items.push(file.into().into());
    }

    /// Remove the file with this [`Attachment::id`] when the record is saved. Nothing happens if
    /// it isn't one of this record.
    pub fn remove(&mut self, id: i64) {
        self.0.items.retain(|item| item.id != Some(id));
        self.0.removed.push(id);
    }

    /// Remove all files when the record is saved.
    pub fn clear(&mut self) {
        self.0.replace(Vec::new());
    }

    /// Make these the only files when the record is saved. Those that it has already stay.
    pub fn set<T: Into<Attachable>>(&mut self, files: impl IntoIterator<Item = T>) {
        self.0.replace(files.into_iter().map(|file| file.into().into()).collect());
    }

    /// Whether the next save attaches or removes files.
    pub fn has_changes(&self) -> bool {
        self.0.has_changes()
    }
}

impl AttachedField for HasManyAttached {
    fn unloaded() -> Self {
        HasManyAttached(State::unloaded())
    }
    fn state(&self) -> &State {
        &self.0
    }
    fn state_mut(&mut self) -> &mut State {
        &mut self.0
    }

    fn assign(&mut self, param: Param<'_>) -> Result<()> {
        let (mut files, mut has_blank) = (Vec::new(), false);
        for item in param.items() {
            match chosen(item)? {
                Some(file) => files.push(Attachment::from(file)),
                None => has_blank = true,
            }
        }
        if has_blank {
            self.0.replace(files);
            return Ok(());
        }
        // What the form has said before doesn't count anymore.
        self.0.items.retain(|item| item.id.is_some());
        self.0.others = if files.iter().any(Attachment::is_unknown) { Others::GoIfListed } else { Others::Stay };
        self.0.items.extend(files);
        Ok(())
    }
}

macro_rules! attached_field {
    ($name:ident) => {
        impl Debug for $name {
            fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
                match self.get() {
                    Ok(files) => f.debug_tuple(stringify!($name)).field(&files).finish(),
                    Err(_) => f.write_str(concat!(stringify!($name), "(not loaded)")),
                }
            }
        }
        impl PartialEq for $name {
            fn eq(&self, other: &Self) -> bool {
                self.get().ok() == other.get().ok()
            }
        }
        /// Files don't come as JSON, so this is always an empty field.
        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                IgnoredAny::deserialize(deserializer).map(|_| Self::default())
            }
        }
        impl Blank for $name {
            fn is_blank(&self) -> bool {
                self.0.items.is_empty()
            }
        }
        impl From<Attachable> for $name {
            fn from(file: Attachable) -> Self {
                let mut field = Self::default();
                field.attach(file);
                field
            }
        }
        impl From<UploadedFile> for $name {
            fn from(file: UploadedFile) -> Self {
                Attachable::from(file).into()
            }
        }
        impl From<Blob> for $name {
            fn from(blob: Blob) -> Self {
                Attachable::from(blob).into()
            }
        }
    };
}
attached_field!(HasOneAttached);
attached_field!(HasManyAttached);

impl<T: Into<Attachable>> From<Option<T>> for HasOneAttached {
    fn from(file: Option<T>) -> Self {
        file.map(|file| file.into().into()).unwrap_or_default()
    }
}
impl<T: Into<Attachable>> Extend<T> for HasManyAttached {
    fn extend<I: IntoIterator<Item = T>>(&mut self, files: I) {
        files.into_iter().for_each(|file| self.attach(file));
    }
}
impl<T: Into<Attachable>> FromIterator<T> for HasManyAttached {
    fn from_iter<I: IntoIterator<Item = T>>(files: I) -> Self {
        let mut field = Self::default();
        field.extend(files);
        field
    }
}
impl<T: Into<Attachable>> From<Vec<T>> for HasManyAttached {
    fn from(files: Vec<T>) -> Self {
        files.into_iter().collect()
    }
}
impl Length for HasManyAttached {
    fn length(&self) -> Option<usize> {
        Some(self.0.items.len())
    }
    fn is_number_of_things(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::Params;
    use serde_json::json;

    fn stored(id: i64) -> Attachment {
        let blob = Blob { id: (id * 10).into(), filename: format!("{id}.txt"), ..Default::default() };
        Attachment { id: Some(id), file: blob.into(), options: None }
    }

    fn names(items: &[Attachment]) -> String {
        items.iter().map(|item| item.filename.trim_end_matches(".txt")).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn one_file() {
        let mut one = HasOneAttached::unloaded();
        assert!(one.get().unwrap_err().to_string().starts_with("HasOneAttached is not loaded"));
        assert_eq!((format!("{one:?}"), serde_json::to_value(&one).unwrap()), ("HasOneAttached(not loaded)".into(), json!(null)));
        assert!(!one.has_changes());
        one.attach(Attachable::new("a.txt", "a"));
        assert_eq!((one.required().unwrap().filename.as_str(), one.has_changes(), one.is_blank()), ("a.txt", true, false));
        one.remove();
        assert_eq!((one.get().unwrap(), one.has_changes(), one.is_blank()), (None, true, true));
        assert_eq!(one.required().unwrap_err().status(), 404);

        // A new record has no file, and that needs no question to the database.
        let new = HasOneAttached::default();
        assert!(new.is_loaded() && !new.has_changes() && new.get().unwrap().is_none());
        assert_eq!(HasOneAttached::from(None::<Blob>), new);
    }

    #[test]
    fn many_files() {
        let mut many = HasManyAttached::unloaded();
        many.extend([Attachable::new("a.txt", "a"), Attachable::new("b.txt", "b")]);
        many.remove(2);
        assert!(many.get().is_err() && many.has_changes());
        many.0.fill(vec![stored(1), stored(2), stored(3)], None);
        assert_eq!(names(many.get().unwrap()), "1 3 a b");
        // Loading once more doesn't add them twice.
        many.0.fill(vec![stored(1), stored(2), stored(3), stored(4)], None);
        assert_eq!(names(many.get().unwrap()), "1 3 4 a b");
        many.clear();
        assert_eq!((many.get().unwrap().len(), many.has_changes()), (0, true));
        many.set([Attachable::new("c.txt", "c")]);
        assert_eq!(names(many.get().unwrap()), "c");
    }

    /// What is left if the form names files by their ids, which are resolved to those blobs.
    fn assign(values: serde_json::Value) -> (String, Others) {
        let mut many = HasManyAttached::unloaded();
        many.0.fill(vec![stored(1), stored(2)], None);
        let mut params = Params::new();
        params.insert("photos", values);
        for _ in 0..2 {
            many.assign(params.iter().next().unwrap().1).unwrap();
        }
        for item in &mut many.0.items {
            if let Source::SignedId(id) = &item.file.source {
                *item = Attachment { id: None, ..stored(id.parse().unwrap()) };
            }
        }
        many.0.settle();
        (names(many.get().unwrap()), many.0.others)
    }

    #[test]
    fn forms_add_files_or_have_a_list_of_them() {
        assert_eq!(assign(json!([])), ("1 2".into(), Others::Stay));
        assert_eq!(assign(json!(["7"])), ("1 2 7".into(), Others::Stay));
        assert_eq!(assign(json!(["2", "7"])), ("2 7".into(), Others::Go));
        assert_eq!(assign(json!(["", "2"])), ("2".into(), Others::Go));
        assert_eq!(assign(json!(["", "7"])), ("7".into(), Others::Go));
        assert_eq!(assign(json!([""])), ("".into(), Others::Go));
        assert_eq!(assign(json!("1")), ("1".into(), Others::Go));
    }
}
