//! What a response sends: bytes that are ready, or a stream.

use crate::error::Result;
use bytes::{Bytes, BytesMut};
use futures_util::{Stream, StreamExt};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

pub(crate) type ByteStream = Pin<Box<dyn Stream<Item = Result<Bytes>> + Send>>;

/// A response body. Strings and bytes convert into one.
#[derive(Clone)]
pub struct Body(Content);

#[derive(Clone)]
enum Content {
    Bytes(Bytes),
    /// Can be read once; clones share it.
    Stream {
        size: Option<u64>,
        stream: Arc<Mutex<Option<ByteStream>>>,
    },
}

impl Body {
    pub fn empty() -> Self {
        Body(Content::Bytes(Bytes::new()))
    }

    /// Send what the stream yields as soon as it does.
    pub fn stream(stream: impl Stream<Item = Result<Bytes>> + Send + 'static) -> Self {
        Self::of_stream(None, Box::pin(stream))
    }

    /// A stream whose size in bytes is known, so that the client can show its progress.
    pub fn sized_stream(size: u64, stream: impl Stream<Item = Result<Bytes>> + Send + 'static) -> Self {
        Self::of_stream(Some(size), Box::pin(stream))
    }

    fn of_stream(size: Option<u64>, stream: ByteStream) -> Self {
        Body(Content::Stream { size, stream: Arc::new(Mutex::new(Some(stream))) })
    }

    /// The bytes, unless this is a stream.
    pub fn as_bytes(&self) -> Option<&[u8]> {
        match &self.0 {
            Content::Bytes(bytes) => Some(bytes),
            Content::Stream { .. } => None,
        }
    }

    /// The size in bytes, as far as it is known.
    pub fn size(&self) -> Option<u64> {
        match &self.0 {
            Content::Bytes(bytes) => Some(bytes.len() as u64),
            Content::Stream { size, .. } => *size,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.size() == Some(0)
    }

    pub fn is_stream(&self) -> bool {
        matches!(self.0, Content::Stream { .. })
    }

    /// All of the body: a stream is read to its end.
    pub async fn into_bytes(self) -> Result<Bytes> {
        match self.into_parts() {
            Ok(bytes) => Ok(bytes),
            Err((_, mut stream)) => {
                let mut all = BytesMut::new();
                while let Some(chunk) = stream.next().await {
                    all.extend_from_slice(&chunk?);
                }
                Ok(all.freeze())
            }
        }
    }

    /// The bytes, or the size and stream.
    pub(crate) fn into_parts(self) -> std::result::Result<Bytes, (Option<u64>, ByteStream)> {
        match self.0 {
            Content::Bytes(bytes) => Ok(bytes),
            Content::Stream { size, stream } => {
                let stream = stream.lock().unwrap_or_else(|e| e.into_inner()).take();
                stream.map_or(Ok(Bytes::new()), |stream| Err((size, stream)))
            }
        }
    }
}

impl Default for Body {
    fn default() -> Self {
        Body::empty()
    }
}

impl std::fmt::Debug for Body {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            Content::Bytes(bytes) => write!(f, "{:?}", String::from_utf8_lossy(bytes)),
            Content::Stream { size: Some(size), .. } => write!(f, "<stream of {size} bytes>"),
            Content::Stream { size: None, .. } => f.write_str("<stream>"),
        }
    }
}

macro_rules! body_from {
    ($($type:ty),*) => {$(
        impl From<$type> for Body {
            fn from(content: $type) -> Self {
                Body(Content::Bytes(Bytes::from(content)))
            }
        }
    )*};
}
body_from!(Bytes, BytesMut, Vec<u8>, String, &'static str, &'static [u8]);

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn streams_are_read_once() {
        let chunks = ["a", "bc"].map(|s| Ok(Bytes::from(s)));
        let body = Body::sized_stream(3, futures_util::stream::iter(chunks));
        assert_eq!((body.size(), body.as_bytes(), body.is_empty()), (Some(3), None, false));
        assert_eq!(body.clone().into_bytes().await.unwrap(), "abc");
        assert_eq!(body.into_bytes().await.unwrap(), "");
        assert!(Body::empty().is_empty());
        assert_eq!(Body::from("x").as_bytes(), Some(&b"x"[..]));
    }
}
