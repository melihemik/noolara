//! Uploaded files.

use super::mime_for_path;
use crate::error::Result;
use bytes::Bytes;
use serde_json::{Value, json};
use std::path::Path;

/// A file that came with a `multipart/form-data` form.
#[derive(Debug, Clone, PartialEq)]
pub struct UploadedFile {
    /// The name of the form field: `post[cover]`.
    pub field: String,
    /// What the visitor calls it.
    pub filename: String,
    /// What the browser takes it for, which doesn't have to be true.
    pub content_type: String,
    pub data: Bytes,
}

impl UploadedFile {
    pub fn new(filename: impl Into<String>, content_type: impl Into<String>, data: impl Into<Bytes>) -> Self {
        UploadedFile { field: String::new(), filename: filename.into(), content_type: content_type.into(), data: data.into() }
    }

    /// Read a file, for tests (`fixture_file_upload`).
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # use noolara::testing::TestClient;
    /// # async fn f(client: TestClient) -> noolara::Result<()> {
    /// let photo = UploadedFile::from_path("tests/files/photo.jpg")?;
    /// client.post_multipart("/users", &[("user[name]", "Ada")], &[("user[avatar]", photo)]).await.assert_redirect();
    /// # Ok(()) }
    /// ```
    pub fn from_path(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let filename = path.file_name().unwrap_or_default().to_string_lossy();
        Ok(UploadedFile::new(filename.clone(), mime_for_path(&filename), std::fs::read(path)?))
    }

    pub fn size(&self) -> usize {
        self.data.len()
    }

    /// What the parameters have in its place. Its position in their list of files is a number,
    /// which the text of a form field never is.
    pub(super) fn describe(&self, position: usize) -> Value {
        json!({ "filename": self.filename, "content_type": self.content_type, "size": self.size(), POSITION: position })
    }

    /// The file that a parameter stands for.
    pub(super) fn find<'a>(value: &Value, files: &'a [UploadedFile]) -> Option<&'a UploadedFile> {
        files.get(usize::try_from(value.get(POSITION)?.as_u64()?).ok()?)
    }

    /// Make room for other files at the beginning of the list.
    pub(super) fn shift(value: &mut Value, by: usize) {
        match value {
            Value::Array(items) => items.iter_mut().for_each(|item| Self::shift(item, by)),
            Value::Object(map) => match map.get_mut(POSITION) {
                Some(position) if position.is_u64() => *position = (position.as_u64().unwrap_or(0) + by as u64).into(),
                _ => map.values_mut().for_each(|value| Self::shift(value, by)),
            },
            _ => {}
        }
    }
}

const POSITION: &str = "upload";
