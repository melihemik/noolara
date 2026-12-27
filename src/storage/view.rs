//! Files in templates and in JSON.

use super::attached::{Attachment, HasManyAttached, HasOneAttached, Others, State};
use super::blob::Blob;
use super::variants::{NamedVariant, Variant, named};
use super::variation::{ImageFormat, Variation};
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

/// A file in a template: `user.avatar.filename`, `user.avatar.url(disposition="attachment")`. Or a
/// variant or preview of one: `user.avatar.variant("thumb")`.
#[derive(Debug)]
pub(crate) struct FileValue {
    /// The one of the attachment, or else of the blob.
    id: Option<i64>,
    blob: Blob,
    /// Those that the model has names for.
    variants: &'static [NamedVariant],
    variation: Option<Variation>,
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
    "duration",
    "is_image",
    "is_video",
    "is_audio",
    "is_text",
    "is_variable",
    "is_previewable",
    "is_representable",
    "signed_id",
    "url",
];

/// What is known about a variant.
const FIELDS_OF_VARIANTS: &[&str] = &["filename", "content_type", "width", "height", "is_image", "url"];

impl FileValue {
    pub fn of(value: &Value) -> Option<Arc<FileValue>> {
        value.downcast_object::<FileValue>()
    }

    fn of_blob(id: Option<i64>, blob: &Blob, variants: &'static [NamedVariant]) -> Value {
        Value::from_object(FileValue { id, blob: blob.clone(), variants, variation: None })
    }

    fn as_variant(&self) -> Option<Variant> {
        self.variation.map(|variation| Variant { blob: self.blob.clone(), variation })
    }

    pub fn url(&self) -> crate::Result<String> {
        match self.as_variant() {
            Some(variant) => variant.url(),
            None => self.blob.url(),
        }
    }

    pub fn signed_id(&self) -> crate::Result<String> {
        self.blob.signed_id()
    }

    /// Its content type, or the one of a file with the name that the value is.
    pub fn content_type_of(value: &Value) -> String {
        match FileValue::of(value) {
            Some(file) => file.as_variant().map_or(file.blob.content_type.clone(), |variant| variant.content_type().into()),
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

/// `variant("thumb")`, `variant(resize_to_limit=[300, none], format="webp")`, or both.
fn read_variation(variants: &'static [NamedVariant], args: &[Value]) -> Result<Variation, Error> {
    let (name, kwargs): (Option<&str>, Kwargs) = from_args(args)?;
    let mut variation = match name {
        Some(name) => named(variants, name).map_err(failed)?.variation,
        None => Variation::new(),
    };
    let wrong = |name: &str, expected: &str| Error::new(ErrorKind::InvalidOperation, format!("`{name}` of a variant is {expected}"));
    let numbers = |name: &str, count: usize, expected: &str| -> Result<Option<Vec<u32>>, Error> {
        let Some(list) = kwargs.get::<Option<Vec<Value>>>(name).map_err(|_| wrong(name, expected))? else { return Ok(None) };
        let number = |value: &Value| if value.is_none() { Some(u32::MAX) } else { u32::try_from(value.clone()).ok() };
        let numbers: Option<Vec<u32>> = list.iter().map(number).collect();
        numbers.filter(|numbers| numbers.len() == count).map(Some).ok_or_else(|| wrong(name, expected))
    };
    if let Some(part) = numbers("crop", 4, "[x, y, width, height]")? {
        variation = variation.crop(part[0], part[1], part[2], part[3]);
    }
    if let Some(degrees) = kwargs.get::<Option<u32>>("rotate")? {
        if !degrees.is_multiple_of(90) {
            return Err(wrong("rotate", "90, 180 or 270"));
        }
        variation = variation.rotate(degrees);
    }
    let resize: [(&str, fn(Variation, u32, u32) -> Variation); 4] = [
        ("resize_to_limit", Variation::resize_to_limit),
        ("resize_to_fit", Variation::resize_to_fit),
        ("resize_to_fill", Variation::resize_to_fill),
        ("resize_and_pad", Variation::resize_and_pad),
    ];
    for (name, resize) in resize {
        if let Some(size) = numbers(name, 2, "[width, height]")? {
            variation = resize(variation, size[0], size[1]);
        }
    }
    if let Some(colour) = kwargs.get::<Option<&str>>("background")? {
        variation = variation.background(parse_colour(colour).ok_or_else(|| wrong("background", "a colour like \"#ffcc00\""))?);
    }
    if kwargs.get::<Option<bool>>("grayscale")? == Some(true) {
        variation = variation.grayscale();
    }
    if let Some(format) = kwargs.get::<Option<&str>>("format")? {
        variation = variation.format(ImageFormat::parse(format).ok_or_else(|| wrong("format", "\"jpeg\", \"png\" or \"webp\""))?);
    }
    if let Some(quality) = kwargs.get::<Option<u8>>("quality")? {
        variation = variation.quality(quality);
    }
    kwargs.assert_all_used()?;
    Ok(variation)
}

/// `#ffcc00` or `#fc0`
fn parse_colour(text: &str) -> Option<[u8; 3]> {
    let digits: Vec<u8> =
        text.strip_prefix('#')?.chars().map(|digit| digit.to_digit(16).map(|digit| digit as u8)).collect::<Option<_>>()?;
    match digits[..] {
        [red, green, blue] => Some([red * 17, green * 17, blue * 17]),
        [a, b, c, d, e, f] => Some([a * 16 + b, c * 16 + d, e * 16 + f]),
        _ => None,
    }
}

impl Object for FileValue {
    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        if let Some(variant) = self.as_variant() {
            return Some(match key.as_str()? {
                "filename" => variant.filename().into(),
                "content_type" => variant.content_type().into(),
                "width" => variant.width().into(),
                "height" => variant.height().into(),
                "is_image" => true.into(),
                "url" => variant.url().map_or_else(|e| failed(e).into(), Value::from),
                _ => return None,
            });
        }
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
            "duration" => blob.metadata.get("duration").and_then(|seconds| seconds.as_f64()).into(),
            "is_image" => blob.is_image().into(),
            "is_video" => blob.is_video().into(),
            "is_audio" => blob.is_audio().into(),
            "is_text" => blob.is_text().into(),
            "is_variable" => blob.is_variable().into(),
            "is_previewable" => blob.is_previewable().into(),
            "is_representable" => blob.is_representable().into(),
            "signed_id" => blob.signed_id().map_or_else(|e| failed(e).into(), Value::from),
            "url" => blob.url().map_or_else(|e| failed(e).into(), Value::from),
            _ => return None,
        })
    }

    fn enumerate(self: &Arc<Self>) -> Enumerator {
        Enumerator::Str(if self.variation.is_some() { FIELDS_OF_VARIANTS } else { FIELDS })
    }

    /// The URL, so that `<img src="{{ user.avatar }}">` works as well.
    fn render(self: &Arc<Self>, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.url().unwrap_or_else(|_| self.blob.filename.clone()))
    }

    fn call_method(self: &Arc<Self>, _: &minijinja::State<'_, '_>, method: &str, args: &[Value]) -> Result<Value, Error> {
        if self.variation.is_none() && ["variant", "preview", "representation"].contains(&method) {
            let variation = read_variation(self.variants, args)?;
            let is_there = match method {
                "variant" => self.blob.is_variable(),
                "preview" if !self.blob.is_previewable() => return Ok(().into()),
                _ => self.blob.is_representable(),
            };
            // Visitors choose the files, so a page has to work with those that have no variants.
            let variation = is_there.then_some(variation);
            return Ok(Value::from_object(FileValue { id: self.id, blob: self.blob.clone(), variants: self.variants, variation }));
        }
        if method != "url" {
            return Err(ErrorKind::UnknownMethod.into());
        }
        let (kwargs,): (Kwargs,) = from_args(args)?;
        let is_download = kwargs.get::<Option<String>>("disposition")?.as_deref() == Some("attachment");
        let expires_in: Option<i64> = kwargs.get("expires_in")?;
        kwargs.assert_all_used()?;
        let app = App::current().map_err(failed)?;
        let expires_in = expires_in.map(Duration::seconds);
        let url = match (self.as_variant(), expires_in) {
            (Some(variant), _) => app.storage().variant_url_with(&variant, expires_in, is_download),
            (None, Some(expires_in)) => app.storage().temporary_url_with(&self.blob, expires_in, is_download),
            (None, None) => app.storage().url_with(&self.blob, is_download),
        };
        url.map(Value::from).map_err(failed)
    }
}

/// What a page can show of a file, not larger than this. Nothing if there is no image that browsers
/// know what to do with.
pub(crate) fn image_for(blob: &Blob, width: u32, height: u32) -> Option<Value> {
    const FOR_BROWSERS: [&str; 5] = ["image/png", "image/jpeg", "image/gif", "image/webp", "image/avif"];
    // Animations stay as they are: a variant would only be the first picture.
    let is_variable = cfg!(feature = "images") && blob.is_representable() && blob.content_type != "image/gif";
    if !is_variable && !FOR_BROWSERS.contains(&blob.content_type.as_str()) {
        return None;
    }
    let variation = is_variable.then(|| Variation::new().resize_to_limit(width, height));
    Some(Value::from_object(FileValue { id: *blob.id, blob: blob.clone(), variants: &[], variation }))
}

/// `signed_id` and `url` need the app, so they are null where there is none.
fn serialize_file<S: Serializer>(
    id: Option<i64>,
    blob: &Blob,
    variants: &'static [NamedVariant],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    if offer::<S>(|| FileValue::of_blob(id, blob, variants)) {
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
        serialize_file(*self.id, self, &[], serializer)
    }
}

impl Serialize for Attachment {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serialize_file(self.id, self.blob(), self.variants(), serializer)
    }
}

/// A form that is shown again can still have the files that are in a service already, but not
/// attached yet. All others have to be chosen again.
fn report_uploads<S: Serializer>(state: &State) {
    let waiting = |item: &&Attachment| item.id.is_none() && item.blob().id.is_some();
    if state.has_changes() {
        let shown = |item: &Attachment| FileValue::of_blob(None, item.blob(), &[]);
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
