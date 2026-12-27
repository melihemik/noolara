//! What happens to files when their records are loaded, saved and destroyed.

use super::attachable::{Source, Uploaded};
use super::attached::{AttachedField, Attachment, Others, State};
use super::blob::Blob;
use super::jobs::{AnalyzeJob, PurgeJob, TransformJob};
use super::migrations::{ATTACHMENTS, BLOBS};
use super::variants::NamedVariant;
use crate::app::App;
use crate::error::{Error, Result};
use crate::record::key::Place;
use crate::record::{BoxFuture, Db, Errors, Id, Model, ModelSchema, Query, Record, dirty};
use chrono::{DateTime, Utc};
use futures_util::stream::{self, StreamExt};
use noolara_macros::Model;
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

/// What a model says about a field for files.
#[doc(hidden)]
#[derive(Debug)]
pub struct AttachmentOptions {
    pub name: &'static str,
    pub is_many: bool,
    /// Where new files go, if not to `storage.service`.
    pub service: Option<&'static str>,
    pub dependent: Dependent,
    /// Whether there are validations that have to know the stored files.
    pub is_counted: bool,
    pub variants: &'static [NamedVariant],
}

/// What becomes of files that no longer belong to the record.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Dependent {
    PurgeLater,
    Purge,
    Nothing,
}

/// Connects a record and a blob.
#[derive(Model, Debug, Clone, Default)]
#[model(table = "active_storage_attachments")]
struct Link {
    id: Id,
    name: String,
    record_type: String,
    record_id: String,
    blob_id: i64,
    created_at: DateTime<Utc>,
}

impl Model for Link {}

/// The database with the tables for files. That's the main one, also if the record is in another.
pub(crate) fn home(db: &Db) -> Cow<'_, Db> {
    let main = db.app().and_then(|app| app.database().cloned());
    main.filter(|main| !main.is_same(db)).map_or(Cow::Borrowed(db), Cow::Owned)
}

/// The key of a stored record, as text.
fn key_of<M: ModelSchema>(record: &M) -> String {
    record.id_value().to_string()
}

fn links_of<M: ModelSchema>(record: &M) -> Query<Link> {
    Link::where_eq("record_type", M::model_name()).where_eq("record_id", key_of(record))
}

/// The files of some records, oldest first, with the keys of the records.
async fn find<M: ModelSchema>(db: &Db, options: &'static AttachmentOptions, keys: &[String]) -> Result<Vec<(String, Attachment)>> {
    let query = Query::<()>::table(ATTACHMENTS)
        .joins(&format!("INNER JOIN {BLOBS} ON {BLOBS}.id = {ATTACHMENTS}.blob_id"))
        .select(&format!("{BLOBS}.*, {ATTACHMENTS}.id AS attachment_id, {ATTACHMENTS}.record_id AS record_id"))
        .where_eq(&format!("{ATTACHMENTS}.record_type"), M::model_name())
        .where_eq(&format!("{ATTACHMENTS}.name"), options.name)
        .where_in(&format!("{ATTACHMENTS}.record_id"), keys)
        .order(&format!("{ATTACHMENTS}.id"));
    let rows = query.rows(&home(db)).await?.into_iter().map(|row| {
        let (id, key) = (row.get_as("attachment_id")?, row.get_as("record_id")?);
        Ok((key, Attachment { id, file: Blob::from_row(row)?.into(), options: Some(options) }))
    });
    rows.collect()
}

/// The last one, if there can only be one.
fn latest(options: &AttachmentOptions, mut files: Vec<Attachment>) -> Vec<Attachment> {
    if !options.is_many && files.len() > 1 {
        files.drain(..files.len() - 1);
    }
    files
}

async fn stored<M: ModelSchema>(db: &Db, options: &'static AttachmentOptions, key: String) -> Result<Vec<Attachment>> {
    let files = find::<M>(db, options, &[key]).await?;
    Ok(latest(options, files.into_iter().map(|(_, file)| file).collect()))
}

/// The files of one field: those that are loaded, or else those in the database.
#[doc(hidden)]
pub async fn attached<M: ModelSchema>(record: &M, db: &Db, field: usize) -> Result<Vec<Attachment>> {
    let mut state = record.attached()[field].state().clone();
    if !state.is_known() {
        state.fill(stored::<M>(db, &M::attachments()[field], key_of(record)).await?, None);
        state.settle();
    }
    Ok(state.items)
}

/// `includes("avatar")`
pub(crate) async fn preload<M: ModelSchema>(db: &Db, records: &mut [M], field: usize) -> Result<()> {
    let options = &M::attachments()[field];
    let keys: Vec<String> = records.iter().filter(|record| record.id().is_some()).map(key_of).collect();
    let mut found: HashMap<String, Vec<Attachment>> = HashMap::new();
    for keys in keys.chunks(5_000) {
        for (key, file) in find::<M>(db, options, keys).await? {
            found.entry(key).or_default().push(file);
        }
    }
    for record in records {
        let files = found.get(&key_of(record)).cloned().unwrap_or_default();
        let place = record.id().is_some().then(|| Place::new(record, options.name));
        record.attached_mut()[field].state_mut().fill(latest(options, files), place);
    }
    Ok(())
}

/// Where the files of a record are, in the order of its fields. A new one has none yet.
fn places<M: ModelSchema>(record: &M, is_new: bool) -> Vec<Option<Place>> {
    M::attachments().iter().map(|options| (!is_new).then(|| Place::new(record, options.name))).collect()
}

pub(crate) fn has_changes<M: ModelSchema>(record: &M) -> bool {
    let is_changed = |(field, place): (&dyn AttachedField, Option<Place>)| {
        let state = field.state();
        state.has_changes() || state.is_copy(place.as_ref())
    };
    !M::attachments().is_empty() && record.attached().into_iter().zip(places(record, dirty::is_new(record))).any(is_changed)
}

/// A copy of a record is a new one, which has no files.
pub(crate) fn reset<M: ModelSchema>(record: &mut M) {
    record.attached_mut().into_iter().for_each(|field| *field.state_mut() = State::default());
}

/// Look up what a form names by signed ids. Tells whether everything was found.
async fn identify(db: &Db, state: &mut State) -> Result<bool> {
    let mut all_found = true;
    for item in &mut state.items {
        if let Source::SignedId(id) = &item.file.source {
            match App::of(db)?.storage().find_sent(db, id).await? {
                Some(blob) => item.file = blob.into(),
                None => all_found = false,
            }
        }
    }
    Ok(all_found)
}

/// Before the validations: find out which files a form has chosen, and load the stored ones if
/// their number matters.
pub(crate) fn prepare<'a, M: ModelSchema>(record: &'a mut M, db: &'a Db, errors: &'a mut Errors) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move {
        let (key, places) = (key_of(record), places(record, dirty::is_new(record)));
        for ((field, options), place) in record.attached_mut().into_iter().zip(M::attachments()).zip(places) {
            let state = field.state_mut();
            state.move_to(place.as_ref());
            if !identify(db, state).await? {
                errors.add_kind(options.name, "invalid");
            }
            if options.is_counted && !state.is_known() {
                state.fill(stored::<M>(db, options, key.clone()).await?, place);
            }
            state.settle();
        }
        Ok(())
    })
}

/// The files that services have got for a record that is being saved.
#[derive(Default)]
pub(crate) struct Uploads(Vec<Arc<Uploaded>>);

impl Uploads {
    /// The record couldn't be saved, so nobody needs them.
    pub async fn discard(self) {
        for uploaded in self.0 {
            uploaded.discard().await;
        }
    }
}

/// How many files a service gets at the same time.
const PARALLEL_UPLOADS: usize = 8;

/// Give new files to their services, before a transaction would have to wait for that.
pub(crate) fn upload<'a, M: ModelSchema>(
    record: &'a mut M,
    db: &'a Db,
    uploads: &'a mut Uploads,
    is_new: bool,
) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move {
        let places = places(record, is_new);
        for ((field, options), place) in record.attached_mut().into_iter().zip(M::attachments()).zip(places) {
            let state = field.state_mut();
            state.move_to(place.as_ref());
            if !identify(db, state).await? {
                return Err(Error::RecordNotFound(format!("the file for {}", options.name)));
            }
            if state.items.iter().any(|item| item.file.source.is_here()) {
                let app = App::of(db)?;
                let mut work: Vec<BoxFuture<'_, Result<()>>> = Vec::new();
                for item in &mut state.items {
                    work.push(app.storage().store(db, &mut item.file, options.service));
                }
                let stored: Vec<Result<()>> = stream::iter(work).buffer_unordered(PARALLEL_UPLOADS).collect().await;
                uploads.0.extend(state.items.iter().filter_map(|item| item.file.uploaded()));
                stored.into_iter().collect::<Result<()>>()?;
            }
        }
        Ok(())
    })
}

/// Attach and remove files after the record itself has been written.
pub(crate) fn save<'a, M: ModelSchema>(record: &'a mut M, db: &'a Db, is_new: bool) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move {
        // Those that `before_save` has attached.
        upload(record, db, &mut Uploads::default(), is_new).await?;
        let (links, key, places) = (links_of(record), key_of(record), places(record, false));
        for ((field, options), place) in record.attached_mut().into_iter().zip(M::attachments()).zip(places) {
            let state = field.state_mut();
            if state.has_changes() {
                state.settle();
                let links = if is_new { Vec::new() } else { links.clone().where_eq("name", options.name).all(&home(db)).await? };
                let new =
                    Link { name: options.name.into(), record_type: M::model_name().into(), record_id: key.clone(), ..Default::default() };
                write(db, state, options, links, new).await?;
                state.place = place.filter(|_| !state.is_unloaded);
            }
        }
        Ok(())
    })
}

/// Make the database agree with the state, given the links there are and one for new files.
async fn write(db: &Db, state: &mut State, options: &'static AttachmentOptions, links: Vec<Link>, new: Link) -> Result<()> {
    let link_to = |blob: &Blob| links.iter().find(|link| *blob.id == Some(link.blob_id));
    let is_listed = || state.items.iter().any(|item| item.id.is_none() && link_to(item.blob()).is_some());
    let others_go = state.others == Others::Go || state.others == Others::GoIfListed && is_listed();
    let stays = |link: &Link| match *link.id {
        Some(id) if state.removed.contains(&id) => false,
        id => !others_go || state.items.iter().any(|item| item.id == id || *item.blob().id == Some(link.blob_id)),
    };
    let gone: Vec<&Link> = links.iter().filter(|link| !stays(link)).collect();
    remove(db, options.dependent, &gone).await?;

    let home = home(db);
    for item in state.items.iter_mut().filter(|item| item.id.is_none()) {
        item.options = Some(options);
        item.id = match link_to(item.blob()).filter(|link| stays_linked(&gone, link)) {
            Some(link) => *link.id,
            None => {
                let app = App::of(db)?;
                let storage = app.storage();
                storage.keep(&home, &mut item.file).await?;
                let (blob, blob_id) = (item.blob(), item.blob().id.unwrap_or_default());
                if storage.needs_analysis(blob) {
                    app.jobs().perform_later(AnalyzeJob { blob_id }).await?;
                }
                if cfg!(feature = "images") && (blob.is_variable() || storage.is_previewable(blob)) {
                    let early = options.variants.iter().filter(|variant| variant.is_preprocessed);
                    app.jobs().perform_all_later(early.map(|variant| TransformJob { blob_id, variation: variant.variation })).await?;
                }
                let link = Link::create(&home, Link { blob_id, ..new.clone() }).await?;
                if !home.is_same(db) {
                    let (id, home) = (link.id.required()?, home.clone().into_owned());
                    db.after_rollback(async move |_| detach(&home, &[id]).await);
                }
                *link.id
            }
        };
    }
    if others_go {
        state.is_unloaded = false;
    }
    if state.is_unloaded {
        state.items.clear();
    }
    state.removed.clear();
    state.replaced.clear();
    state.others = Others::Stay;
    Ok(())
}

fn stays_linked(gone: &[&Link], link: &Link) -> bool {
    !gone.iter().any(|other| other.id == link.id)
}

/// Remove files from their records, but don't delete them.
pub(super) async fn detach(db: &Db, ids: &[i64]) -> Result<()> {
    if !ids.is_empty() {
        Link::unscoped().where_in("id", ids).delete_all(&home(db)).await?;
    }
    Ok(())
}

/// Remove files from a record that is being saved or destroyed.
async fn remove(db: &Db, dependent: Dependent, links: &[&Link]) -> Result<()> {
    let ids: Vec<i64> = links.iter().filter_map(|link| *link.id).collect();
    let blobs = links.iter().map(|link| link.blob_id).collect();
    if home(db).is_same(db) {
        detach(db, &ids).await?;
        return purge(db, dependent, blobs).await;
    }
    // The links are in another database, which can't take part in the transaction.
    let work = async move |db: Db| {
        detach(&db, &ids).await?;
        purge(&db, dependent, blobs).await
    };
    db.after_commit(work).await
}

/// Delete files that no longer belong to a record, unless another one has them.
async fn purge(db: &Db, dependent: Dependent, blobs: Vec<i64>) -> Result<()> {
    if blobs.is_empty() || dependent == Dependent::Nothing {
        return Ok(());
    }
    let Ok(app) = App::of(db) else {
        log::warn!("{} files don't belong to a record anymore, but there is no app that could delete them", blobs.len());
        return Ok(());
    };
    let jobs = blobs.into_iter().map(|blob_id| PurgeJob { blob_id });
    if dependent == Dependent::PurgeLater {
        return app.jobs().perform_all_later(jobs).await;
    }
    let jobs: Vec<PurgeJob> = jobs.collect();
    let work = async move |_: Db| {
        for job in jobs {
            app.jobs().perform_now(job).await?;
        }
        Ok(())
    };
    db.after_commit(work).await
}

/// Remove the files of a record that is being destroyed.
pub(crate) fn destroy<'a, M: ModelSchema>(record: &'a M, db: &'a Db) -> BoxFuture<'a, Result<()>> {
    Box::pin(async move {
        for options in M::attachments() {
            let links = links_of(record).where_eq("name", options.name).all(&home(db)).await?;
            remove(db, options.dependent, &links.iter().collect::<Vec<_>>()).await?;
        }
        Ok(())
    })
}

/// Whether any record has a file. The database is the one for files.
pub(super) async fn is_attached(db: &Db, blob_id: i64) -> Result<bool> {
    Link::where_eq("blob_id", blob_id).exists(db).await
}
