//! What happens to texts when their records are loaded, saved and destroyed.

use super::content::RichText;
use super::embeds;
use super::field::HasRichText;
use crate::error::Result;
use crate::record::key::Place;
use crate::record::{BoxFuture, Db, Id, Model, ModelSchema, Query, Record, dirty};
use crate::storage::{Blob, HasManyAttached, home};
use chrono::{DateTime, Utc};
use noolara_macros::Model;
use std::collections::HashMap;

/// What a model says about a field for a text.
#[doc(hidden)]
#[derive(Debug)]
pub struct RichTextOptions {
    pub name: &'static str,
    pub is_encrypted: bool,
    /// Whether there are validations, which have to know the stored text.
    pub is_validated: bool,
}

/// A row of the table. Files in the text belong to it, so that nobody cleans them up.
trait Stored: Model {
    fn new(change: &Change) -> Self;
    fn take(&mut self, text: &RichText);
}

macro_rules! stored {
    ($name:ident $(, $encrypts:ident)?) => {
        #[derive(Model, Debug, Clone, Default)]
        #[model(table = "action_text_rich_texts", name = "ActionText::RichText")]
        struct $name {
            id: Id,
            name: String,
            $(#[$encrypts])?
            body: Option<String>,
            record_type: String,
            record_id: String,
            created_at: DateTime<Utc>,
            updated_at: DateTime<Utc>,
            embeds: HasManyAttached,
        }

        impl Model for $name {}

        impl Stored for $name {
            fn new(change: &Change) -> Self {
                let Change { options, record_type, record_id, .. } = change;
                $name { name: options.name.into(), record_type: record_type.to_string(), record_id: record_id.clone(), ..Default::default() }
            }

            fn take(&mut self, text: &RichText) {
                self.body = Some(text.source().into());
                self.embeds.set(text.embedded::<Blob>());
            }
        }
    };
}

stored!(Plain);
stored!(Encrypted, encrypts);

/// A text that has to be written.
struct Change {
    options: &'static RichTextOptions,
    record_type: &'static str,
    record_id: String,
    text: RichText,
    /// Whether the record is, so that it can't have a text yet.
    is_new: bool,
}

/// The key of a stored record, as text.
fn key_of<M: ModelSchema>(record: &M) -> String {
    record.id_value().to_string()
}

/// Where the texts of a record are, in the order of its fields. A new one has none yet.
fn places<M: ModelSchema>(record: &M, is_new: bool) -> Vec<Option<Place>> {
    M::rich_text_options().iter().map(|options| (!is_new).then(|| Place::new(record, options.name))).collect()
}

fn of_records<T: Stored>(record_type: &str, options: &RichTextOptions, keys: &[String]) -> Query<T> {
    T::where_eq("record_type", record_type).where_eq("name", options.name).where_in("record_id", keys)
}

/// The texts of some records, with the keys of the records.
async fn find<M: ModelSchema>(db: &Db, options: &RichTextOptions, keys: &[String]) -> Result<HashMap<String, RichText>> {
    let (db, columns) = (&*home(db), "record_id, body");
    let mut texts = HashMap::new();
    // Databases limit the number of parameters of a statement.
    for keys in keys.chunks(5_000) {
        let rows: Vec<(String, Option<String>)> = if options.is_encrypted {
            of_records::<Encrypted>(M::model_name(), options, keys).pluck(db, columns).await?
        } else {
            of_records::<Plain>(M::model_name(), options, keys).pluck(db, columns).await?
        };
        texts.extend(rows.into_iter().map(|(key, body)| (key, RichText::stored(&body.unwrap_or_default()))));
    }
    Ok(texts)
}

async fn find_one<M: ModelSchema>(db: &Db, options: &RichTextOptions, record: &M) -> Result<RichText> {
    let key = key_of(record);
    Ok(find::<M>(db, options, std::slice::from_ref(&key)).await?.remove(&key).unwrap_or_default())
}

/// The text of one field: the one that is loaded, or else the one in the database.
#[doc(hidden)]
pub async fn text_of<M: ModelSchema>(record: &M, db: &Db, field: usize) -> Result<RichText> {
    let mut text = match record.rich_texts()[field].get() {
        Ok(text) => text.clone(),
        Err(_) => find_one(db, &M::rich_text_options()[field], record).await?,
    };
    text.load(db).await?;
    Ok(text)
}

/// `includes("body")`
pub(crate) async fn preload<M: ModelSchema>(db: &Db, records: &mut [M], field: usize) -> Result<()> {
    let options = &M::rich_text_options()[field];
    let keys: Vec<String> = records.iter().filter(|record| record.id().is_some()).map(key_of).collect();
    let mut found = find::<M>(db, options, &keys).await?;
    let unsaved = records.iter_mut().filter_map(|record| record.rich_texts_mut().swap_remove(field).text_mut());
    embeds::load(db, &mut found.values_mut().chain(unsaved).collect::<Vec<_>>()).await?;
    for record in records {
        let place = record.id().is_some().then(|| Place::new(record, options.name));
        let stored = found.get(&key_of(record)).cloned().unwrap_or_default();
        record.rich_texts_mut().swap_remove(field).fill(stored, place);
    }
    Ok(())
}

/// Whether there may be something to write. That's certain only after a look at the database.
pub(crate) fn has_changes<M: ModelSchema>(record: &M) -> bool {
    let is_changed = |(field, place): (&HasRichText, Option<Place>)| field.has_changes_in(place.as_ref());
    !M::rich_text_options().is_empty() && record.rich_texts().into_iter().zip(places(record, dirty::is_new(record))).any(is_changed)
}

/// A copy of a record is a new one, which has no texts.
pub(crate) fn reset<M: ModelSchema>(record: &mut M) {
    record.rich_texts_mut().into_iter().for_each(|field| *field = HasRichText::default());
}

/// Before the validations: look up the files and records in new texts, and load the stored texts
/// that matter.
pub(crate) fn prepare<'a, M: ModelSchema>(record: &'a mut M, db: &'a Db) -> BoxFuture<'a, Result<()>> {
    let is_new = dirty::is_new(record);
    complete(record, db, is_new, |options| options.is_validated)
}

/// The same for what is about to be saved, whether it was validated or not.
pub(crate) fn prepare_changes<'a, M: ModelSchema>(record: &'a mut M, db: &'a Db, is_new: bool) -> BoxFuture<'a, Result<()>> {
    complete(record, db, is_new, |_| false)
}

fn complete<'a, M: ModelSchema>(
    record: &'a mut M,
    db: &'a Db,
    is_new: bool,
    is_needed: fn(&RichTextOptions) -> bool,
) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move {
        let (places, mut stored) = (places(record, is_new), Vec::new());
        record.rich_texts_mut().into_iter().zip(&places).for_each(|(field, place)| field.move_to(place.as_ref()));
        for (index, options) in M::rich_text_options().iter().enumerate() {
            let field = record.rich_texts()[index];
            stored.push(match field.needs_comparison() || field.is_unloaded() && is_needed(options) {
                true if is_new => Some(RichText::default()),
                true => Some(find_one(db, options, record).await?),
                false => None,
            });
        }
        let texts = record.rich_texts_mut().into_iter().filter_map(HasRichText::text_mut);
        embeds::load(db, &mut texts.chain(stored.iter_mut().flatten()).collect::<Vec<_>>()).await?;
        for ((field, stored), place) in record.rich_texts_mut().into_iter().zip(stored).zip(places) {
            if let Some(stored) = stored {
                field.fill(stored, place);
            }
        }
        Ok(())
    })
}

/// Write the texts after the record itself has been written.
pub(crate) fn save<'a, M: ModelSchema>(record: &'a mut M, db: &'a Db, is_new: bool) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move {
        // Those that `before_save` has changed.
        prepare_changes(record, db, is_new).await?;
        let (record_id, places, mut changes) = (key_of(record), places(record, false), Vec::new());
        for ((field, options), place) in record.rich_texts_mut().into_iter().zip(M::rich_text_options()).zip(places) {
            if field.has_changes() {
                let text = field.get()?.clone();
                changes.push(Change { options, record_type: M::model_name(), record_id: record_id.clone(), text, is_new });
            }
            place.into_iter().for_each(|place| field.mark_saved(place));
        }
        let home = home(db);
        if home.is_same(db) {
            return write(db, changes).await;
        }
        // The texts are in another database, which can't take part in the transaction.
        let home = home.into_owned();
        db.after_commit(async move |_: Db| write(&home, changes).await).await
    })
}

async fn write(db: &Db, changes: Vec<Change>) -> Result<()> {
    for change in changes {
        if change.options.is_encrypted {
            write_row::<Encrypted>(db, change).await?;
        } else {
            write_row::<Plain>(db, change).await?;
        }
    }
    Ok(())
}

async fn write_row<T: Stored>(db: &Db, change: Change) -> Result<()> {
    let keys = std::slice::from_ref(&change.record_id);
    let row = if change.is_new { None } else { of_records::<T>(change.record_type, change.options, keys).first(db).await? };
    let mut row = match row {
        Some(row) => row,
        None if change.text.source().is_empty() => return Ok(()),
        None => T::new(&change),
    };
    row.take(&change.text);
    row.save(db).await
}

/// Remove the texts of a record that is being destroyed.
pub(crate) fn destroy<'a, M: ModelSchema>(record: &'a M, db: &'a Db) -> BoxFuture<'a, Result<()>> {
    let texts = Plain::where_eq("record_type", M::model_name()).where_eq("record_id", key_of(record));
    let work = async move |db: &Db| {
        for text in texts.all(db).await? {
            text.destroy(db).await?;
        }
        Ok(())
    };
    Box::pin(async move {
        let home = home(db);
        if home.is_same(db) {
            return work(db).await;
        }
        let home = home.into_owned();
        db.after_commit(async move |_: Db| work(&home).await).await
    })
}
