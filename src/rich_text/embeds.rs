//! Records that can be part of texts.

use super::attachment::{ATTACHABLE, TAG};
use super::content::RichText;
use crate::app::App;
use crate::error::{Error, Result};
use crate::record::{BoxFuture, Db, GlobalId, Model, ModelSchema, Query, Record};
use crate::storage::{Blob, home};
use crate::support::html::{Element, Node, Sanitizer, write};
use crate::support::pluralize;
use crate::view::to_value;
use minijinja::Value;
use serde::Serialize;
use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// A record that can be part of a [`RichText`], such as a person that somebody mentions
/// (`ActionText::Attachable`). Files are, too.
///
/// ```
/// use noolara::prelude::*;
///
/// #[derive(Model, Debug, Clone, Default, Serialize)]
/// struct User { id: Id, name: String }
/// impl Model for User {}
///
/// impl Embeddable for User {
///     fn plain_text(&self) -> String {
///         format!("@{}", self.name)
///     }
/// }
///
/// fn app(app: Application) -> Application {
///     app.embeds::<User>()
/// }
/// ```
///
/// Pages show the partial of the record, `users/_user.html`, with the variable `user`. It's always
/// the record as it is now, and nothing but "☒" if it's gone.
///
/// # Mentions
///
/// A script puts a record into the editor with its [token](Self::attachable_sgid), and with HTML
/// for the time being:
///
/// ```js
/// const { sgid, content } = await (await fetch("/mentions/ada")).json()
/// document.querySelector("trix-editor").editor.insertAttachment(new Trix.Attachment({ sgid, content }))
/// ```
///
/// Whoever has such a token can show the record in a text, so only give away those of records that
/// a visitor may see.
pub trait Embeddable: Model + Serialize {
    /// What stands for it where there is no formatting: `@ada`
    fn plain_text(&self) -> String;

    /// The partial that shows it: `users/user`, unless there is a special one for texts. Those of
    /// models with a namespace are in a directory of this name: `shop/products/product`.
    fn partial() -> String {
        let name = Self::param_key();
        let partial = format!("{}/{name}", pluralize(&name));
        Self::namespace().map_or(partial.clone(), |namespace| format!("{namespace}/{partial}"))
    }

    /// The query for the records of texts. It can add what the partial needs:
    /// `query.includes("avatar")`.
    fn embedded(query: Query<Self>) -> Query<Self> {
        query
    }

    /// The token that a browser needs to put the record into a text.
    fn attachable_sgid(&self) -> Result<String> {
        let app = App::current()?;
        check::<Self>(&app)?;
        sgid_of(&app, self)
    }

    /// What stands for the record in the HTML of a text:
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # #[derive(Model, Debug, Clone, Default, Serialize)] struct User { id: Id, name: String }
    /// # impl Model for User {}
    /// # impl Embeddable for User { fn plain_text(&self) -> String { self.name.clone() } }
    /// # fn welcome(user: &User) -> Result<RichText> {
    /// Ok(RichText::from(format!("<div>Welcome, {}!</div>", user.attachment_html()?)))
    /// # }
    /// ```
    fn attachment_html(&self) -> Result<String> {
        let mut attachment = Element::new(TAG);
        attachment.set("sgid", &self.attachable_sgid()?);
        Ok(write(&[Node::Element(attachment)]))
    }
}

/// `[photo.jpg]`
impl Embeddable for Blob {
    fn plain_text(&self) -> String {
        format!("[{}]", self.filename)
    }

    fn partial() -> String {
        super::view::FILE.into()
    }
}

/// Names a record in a text, whatever app it was that has written it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Key {
    pub model: String,
    pub id: String,
}

impl Key {
    pub fn of(attachment: &Element) -> Option<Key> {
        let name: GlobalId = attachment.get("gid")?.parse().ok()?;
        Some(Key { model: name.model().into(), id: name.id().into() })
    }
}

/// What is known about something in a text.
#[derive(Clone)]
pub(super) enum Embed {
    File(Arc<Blob>),
    Record(Arc<Embedded>),
    Missing,
}

/// A record of the app.
pub(super) struct Embedded {
    pub record: Box<dyn Any + Send + Sync>,
    pub plain_text: String,
    /// The record as templates know it.
    pub value: Value,
    /// What its partial calls it.
    pub variable: String,
    pub partial: String,
}

impl Embed {
    pub fn of<T: Embeddable>(record: &T) -> Embed {
        if let Some(blob) = (record as &dyn Any).downcast_ref::<Blob>() {
            return Embed::File(Arc::new(blob.clone()));
        }
        Embed::Record(Arc::new(Embedded {
            plain_text: record.plain_text(),
            value: to_value(record),
            variable: T::param_key(),
            partial: T::partial(),
            record: Box::new(record.clone()),
        }))
    }
}

/// How to find the records of a model.
struct Kind {
    /// The database that has them, if it isn't the main one.
    database: Option<String>,
    find: fn(Db, Vec<String>) -> BoxFuture<'static, Result<Vec<(String, Embed)>>>,
}

async fn find<T: Embeddable>(db: Db, ids: Vec<String>) -> Result<Vec<(String, Embed)>> {
    let ids: Vec<String> = ids.into_iter().filter(|id| T::cast(T::primary_key(), id.as_str().into(), true).is_ok()).collect();
    let records = T::embedded(T::query().where_in(T::primary_key(), &ids)).all(&db).await?;
    Ok(records.iter().map(|record| (record.id_value().to_string(), Embed::of(record))).collect())
}

/// What an app has decided about texts.
pub(crate) struct Settings {
    kinds: BTreeMap<&'static str, Kind>,
    /// What pages show of a text.
    pub sanitizer: Sanitizer,
}

impl Default for Settings {
    fn default() -> Self {
        let mut sanitizer = Sanitizer::default();
        sanitizer.tags.extend(["figure", "figcaption"].map(String::from));
        // The programming language of a `pre`.
        sanitizer.attributes.push("language".into());
        Settings { kinds: BTreeMap::new(), sanitizer }
    }
}

impl Settings {
    pub fn embed<T: Embeddable>(&mut self, database: Option<&str>) {
        let find = |db, ids| -> BoxFuture<'static, _> { Box::pin(find::<T>(db, ids)) };
        self.kinds.insert(T::model_name(), Kind { database: database.map(String::from), find });
    }

    /// The names of the databases with records for texts.
    pub fn databases(&self) -> impl Iterator<Item = &String> {
        self.kinds.values().filter_map(|kind| kind.database.as_ref())
    }
}

/// The token of a record, for a place in a text.
pub(crate) fn sgid_of<M: Model>(app: &App, record: &M) -> Result<String> {
    GlobalId::of(app, record)?.sign_with(app, ATTACHABLE, None)
}

/// Whether records of this model can be found again when somebody reads the text.
pub(super) fn check<T: Embeddable>(app: &App) -> Result<()> {
    let name = T::model_name();
    if name == Blob::model_name() || app.rich_text().kinds.contains_key(name) {
        return Ok(());
    }
    Err(Error::msg(format!("texts can't have a {name}, as long as the application isn't told: `.embeds::<{name}>()`")))
}

tokio::task_local! {
    /// How many texts there are around those that are being loaded: a record in a text may have
    /// texts itself.
    static DEPTH: usize;
}

/// Somebody may mention themselves in the text about them. What is deeper than this is missing.
const MAX_DEPTH: usize = 3;

/// Look up everything in these texts that isn't known yet.
pub(super) fn load<'a, 'b: 'a>(db: &'a Db, texts: &'a mut [&'b mut RichText]) -> BoxFuture<'a, Result<()>> {
    if !texts.iter().any(|text| text.is_open()) {
        return Box::pin(async { Ok(()) });
    }
    let depth = DEPTH.try_with(|depth| *depth).unwrap_or_default();
    if depth < MAX_DEPTH {
        return Box::pin(DEPTH.scope(depth + 1, look_up(db, texts)));
    }
    for text in texts {
        for key in text.attachments().iter().filter_map(Key::of) {
            text.embeds.entry(key).or_insert(Embed::Missing);
        }
    }
    Box::pin(async { Ok(()) })
}

async fn look_up(db: &Db, texts: &mut [&mut RichText]) -> Result<()> {
    let app = App::of(db)?;
    let mut wanted: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for text in texts.iter_mut() {
        text.verify(&app);
        for key in text.attachments().iter().filter_map(Key::of).filter(|key| !text.embeds.contains_key(key)) {
            wanted.entry(key.model).or_default().insert(key.id);
        }
    }
    let mut found: BTreeMap<Key, Embed> = BTreeMap::new();
    for (model, ids) in wanted {
        let ids: Vec<String> = ids.into_iter().collect();
        // Databases limit the number of parameters of a statement.
        for ids in ids.chunks(5_000) {
            for (id, embed) in find_all(&app, db, &model, ids).await? {
                found.insert(Key { model: model.clone(), id }, embed);
            }
            for id in ids {
                found.entry(Key { model: model.clone(), id: id.clone() }).or_insert(Embed::Missing);
            }
        }
    }
    for text in texts.iter_mut() {
        for key in text.attachments().iter().filter_map(Key::of) {
            if let Some(embed) = found.get(&key) {
                text.embeds.entry(key).or_insert_with(|| embed.clone());
            }
        }
        text.settle(&app);
    }
    Ok(())
}

async fn find_all(app: &App, db: &Db, model: &str, ids: &[String]) -> Result<Vec<(String, Embed)>> {
    if model == Blob::model_name() {
        let ids: Vec<i64> = ids.iter().filter_map(|id| id.parse().ok()).collect();
        let blobs = app.storage().find_all(db, &ids).await?;
        return Ok(blobs.into_iter().map(|blob| (blob.id_value().to_string(), Embed::File(Arc::new(blob)))).collect());
    }
    let Some(kind) = app.rich_text().kinds.get(model) else {
        log::warn!("a text has a {model} in it, but the application has no `.embeds::<{model}>()`");
        return Ok(Vec::new());
    };
    let db = match &kind.database {
        Some(name) => app.db_of(name)?.clone(),
        None => home(db).into_owned(),
    };
    (kind.find)(db, ids.to_vec()).await
}
