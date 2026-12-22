//! Files in templates and in JSON.

use super::attached::{Attachment, HasManyAttached, HasOneAttached, Others, State};
use super::blob::Blob;
use crate::app::App;
use crate::http::mime_for_path;
use crate::view::{Unsaved, offer, report_unloaded, report_unsaved, to_value};
use chrono::Duration;
use minijinja::value::{Enumerator, Kwargs, Object, Value, from_args};
use minijinja::{Error, ErrorKind};
use serde::ser::SerializeStruct;
use serde::{Serialize, Serializer};
use std::fmt::Formatter;
use std::sync::Arc;

/// A file in a template: `user.avatar.filename`, `user.avatar.url(disposition="attachment")`.
#[derive(Debug)]
pub(crate) struct FileValue {
    /// The one of the attachment, or else of the blob.
    id: Option<i64>,
    blob: Blob,
}

const FIELDS: &[&str] = &[
    "id",
    "filename",
    "content_type",
    "byte_size",
    "checksum",
    "metadata",
    "created_at",
    "width",
    "height",
    "is_image",
    "is_video",
    "is_audio",
    "is_text",
    "signed_id",
    "url",
];

impl FileValue {
    pub fn of(value: &Value) -> Option<Arc<FileValue>> {
        value.downcast_object::<FileValue>()
    }

    pub fn url(&self) -> crate::Result<String> {
        self.blob.url()
    }

    pub fn signed_id(&self) -> crate::Result<String> {
        self.blob.signed_id()
    }

    /// Its content type, or the one of a file with the name that the value is.
    pub fn content_type_of(value: &Value) -> String {
        match FileValue::of(value) {
            Some(file) => file.blob.content_type.clone(),
            None => {
                let name = value.to_string();
                mime_for_path(name.split(['?', '#']).next().unwrap_or_default()).to_string()
            }
        }
    }
}

fn failed(error: crate::Error) -> Error {
    Error::new(ErrorKind::InvalidOperation, error.to_string())
}

impl Object for FileValue {
    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        let blob = &self.blob;
        Some(match key.as_str()? {
            "id" => self.id.into(),
            "filename" => blob.filename.as_str().into(),
            "content_type" => blob.content_type.as_str().into(),
            "byte_size" => blob.byte_size.into(),
            "checksum" => blob.checksum.as_str().into(),
            "metadata" => to_value(&blob.metadata),
            "created_at" => to_value(&blob.created_at),
            "width" => blob.width().into(),
            "height" => blob.height().into(),
            "is_image" => blob.is_image().into(),
            "is_video" => blob.is_video().into(),
            "is_audio" => blob.is_audio().into(),
            "is_text" => blob.is_text().into(),
            "signed_id" => blob.signed_id().map_or_else(|e| failed(e).into(), Value::from),
            "url" => blob.url().map_or_else(|e| failed(e).into(), Value::from),
            _ => return None,
        })
    }

    fn enumerate(self: &Arc<Self>) -> Enumerator {
        Enumerator::Str(FIELDS)
    }

    /// The URL, so that `<img src="{{ user.avatar }}">` works as well.
    fn render(self: &Arc<Self>, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.url().unwrap_or_else(|_| self.blob.filename.clone()))
    }

    fn call_method(self: &Arc<Self>, _: &minijinja::State<'_, '_>, method: &str, args: &[Value]) -> Result<Value, Error> {
        if method != "url" {
            return Err(ErrorKind::UnknownMethod.into());
        }
        let (kwargs,): (Kwargs,) = from_args(args)?;
        let is_download = kwargs.get::<Option<String>>("disposition")?.as_deref() == Some("attachment");
        let expires_in: Option<i64> = kwargs.get("expires_in")?;
        kwargs.assert_all_used()?;
        let app = App::current().map_err(failed)?;
        let url = match expires_in {
            Some(seconds) => app.storage().temporary_url_with(&self.blob, Duration::seconds(seconds), is_download),
            None => app.storage().url_with(&self.blob, is_download),
        };
        url.map(Value::from).map_err(failed)
    }
}

/// `signed_id` and `url` need the app, so they are null where there is none.
fn serialize_file<S: Serializer>(id: Option<i64>, blob: &Blob, serializer: S) -> Result<S::Ok, S::Error> {
    if offer::<S>(|| Value::from_object(FileValue { id, blob: blob.clone() })) {
        return serializer.serialize_unit();
    }
    let mut fields = serializer.serialize_struct("Blob", 7)?;
    fields.serialize_field("filename", &blob.filename)?;
    fields.serialize_field("content_type", &blob.content_type)?;
    fields.serialize_field("byte_size", &blob.byte_size)?;
    fields.serialize_field("metadata", &blob.metadata)?;
    fields.serialize_field("created_at", &blob.created_at)?;
    fields.serialize_field("signed_id", &blob.signed_id().ok())?;
    fields.serialize_field("url", &blob.url().ok())?;
    fields.end()
}

impl Serialize for Blob {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serialize_file(*self.id, self, serializer)
    }
}

impl Serialize for Attachment {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serialize_file(self.id, self.blob(), serializer)
    }
}

/// A form that is shown again can still have the files that are in a service already, but not
/// attached yet. All others have to be chosen again.
fn report_uploads<S: Serializer>(state: &State) {
    let waiting = |item: &&Attachment| item.id.is_none() && item.blob().id.is_some();
    if state.has_changes() {
        let shown = |item: &Attachment| Value::from_object(FileValue { id: None, blob: item.blob().clone() });
        report_unsaved::<S>(|| Unsaved { uploads: state.items.iter().filter(waiting).map(shown).collect(), ..Default::default() });
    }
}

/// The stored file. One that isn't saved yet has no address, so it can't be shown.
impl Serialize for HasOneAttached {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let state = &self.0;
        let stored = state.items.iter().find(|item| item.id.is_some());
        let file = stored.or_else(|| state.replaced.last().filter(|_| !state.items.is_empty()));
        let shown = file.serialize(serializer);
        // Something is going to take its place, but what is it?
        if file.is_none() && state.is_unloaded && (state.others != Others::Go || !state.items.is_empty()) {
            report_unloaded::<S>();
        }
        report_uploads::<S>(state);
        shown
    }
}

/// The stored files, without those that are about to be removed or aren't saved yet.
impl Serialize for HasManyAttached {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let state = &self.0;
        if !state.is_known() {
            report_unloaded::<S>();
            return serializer.serialize_none();
        }
        let shown = serializer.collect_seq(state.items.iter().filter(|item| item.id.is_some()));
        report_uploads::<S>(state);
        shown
    }
}
