//! Sending files, with what browsers expect for them: conditional requests and ranges, so that
//! videos can be sought and downloads continued.

use super::freshness::{http_date, is_fresh, parse_http_date};
use super::{Body, Request, Response, mime_for_path};
use crate::app::Content;
use crate::error::{Error, Result};
use crate::security::sha256_hex;
use crate::support::lock;
use bytes::{Bytes, BytesMut};
use chrono::{DateTime, SubsecRound, Utc};
use futures_util::stream;
use std::collections::BTreeMap;
use std::io::SeekFrom;
use std::ops::Range;
use std::path::Path;
use std::sync::Mutex;
use std::time::UNIX_EPOCH;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

const CHUNK: usize = 64 * 1024;

/// Answer a request with a file, whose name tells the type. The content may be a compressed version.
pub(crate) async fn send(request: &Request, content: &Content, name: &str) -> Result<Response> {
    match content {
        Content::File(path) => send_file(request, path, name).await,
        Content::BuiltIn(content) => Ok(send_built_in(request, content, name)),
    }
}

/// The same with a file at this place. Not found if there is none, or if it is a directory.
pub(crate) async fn send_file(request: &Request, path: &Path, name: &str) -> Result<Response> {
    let missing = || Error::RecordNotFound(format!("the file {}", path.display()));
    let mut file = File::open(path).await.map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => missing(),
        _ => Error::Io(e),
    })?;
    let metadata = file.metadata().await?;
    if !metadata.is_file() {
        return Err(missing());
    }
    let size = metadata.len();
    let modified = metadata.modified().ok();
    let nanos = modified.and_then(|time| time.duration_since(UNIX_EPOCH).ok()).map_or(0, |time| time.as_nanos());
    let etag = format!("\"{size:x}-{nanos:x}\"");
    let (mut response, wanted) = wanted(request, size, &etag, modified.map(DateTime::<Utc>::from));
    let Wanted::Bytes(range) = wanted else { return Ok(response) };
    response.set_header("content-type", mime_for_path(name));
    if range.start > 0 {
        file.seek(SeekFrom::Start(range.start)).await?;
    }
    response.body = read(file, range.end - range.start).await?;
    Ok(response)
}

fn send_built_in(request: &Request, content: &'static [u8], name: &str) -> Response {
    let (mut response, wanted) = wanted(request, content.len() as u64, &format!("\"{}\"", version_of(content)), None);
    if let Wanted::Bytes(range) = wanted {
        response.set_header("content-type", mime_for_path(name));
        response.body = Bytes::from_static(&content[range.start as usize..range.end as usize]).into();
    }
    response
}

/// The version of a file in the program, which stays the same for as long as that runs.
fn version_of(content: &'static [u8]) -> String {
    static KNOWN: Mutex<BTreeMap<(usize, usize), String>> = Mutex::new(BTreeMap::new());
    let place = (content.as_ptr() as usize, content.len());
    lock(&KNOWN).entry(place).or_insert_with(|| sha256_hex(content)[..16].to_string()).clone()
}

/// What a request for a file wants of its content.
pub(crate) enum Wanted {
    Bytes(Range<u64>),
    /// The client has the file already, or asks for a part that there isn't.
    Nothing,
}

/// The beginning of an answer with a file, and which part of the file belongs to it.
pub(crate) fn wanted(request: &Request, size: u64, etag: &str, modified: Option<DateTime<Utc>>) -> (Response, Wanted) {
    let mut response = Response::new(200).with_header("etag", etag).with_header("accept-ranges", "bytes");
    if let Some(modified) = modified {
        response.set_header("last-modified", http_date(modified));
    }
    if is_fresh(request, Some(etag), modified) {
        return (response.with_status(304), Wanted::Nothing);
    }
    match requested_range(request, size, etag, modified) {
        Requested::All => (response, Wanted::Bytes(0..size)),
        Requested::Part(start, end) => {
            let part = response.with_status(206).with_header("content-range", format!("bytes {start}-{end}/{size}"));
            (part, Wanted::Bytes(start..end + 1))
        }
        Requested::Impossible => (Response::new(416).with_header("content-range", format!("bytes */{size}")), Wanted::Nothing),
    }
}

/// The next `length` bytes: small files at once, others piece by piece.
pub(crate) async fn read(file: File, length: u64) -> Result<Body> {
    if length <= CHUNK as u64 {
        let mut content = Vec::with_capacity(length as usize);
        file.take(length).read_to_end(&mut content).await?;
        return Ok(content.into());
    }
    let chunks = stream::try_unfold((file, length), |(mut file, left)| async move {
        if left == 0 {
            return Ok(None);
        }
        let mut chunk = BytesMut::with_capacity(CHUNK.min(left as usize));
        if (&mut file).take(left).read_buf(&mut chunk).await? == 0 {
            return Err(Error::Io(std::io::ErrorKind::UnexpectedEof.into()));
        }
        let left = left - chunk.len() as u64;
        Ok(Some((chunk.freeze(), (file, left))))
    });
    Ok(Body::sized_stream(length, chunks))
}

#[derive(Debug, PartialEq)]
enum Requested {
    All,
    /// The first and the last byte.
    Part(u64, u64),
    Impossible,
}

/// The `Range` header. Several ranges at once are answered with the whole file, as is a range of
/// another version (`If-Range`).
fn requested_range(request: &Request, size: u64, etag: &str, modified: Option<DateTime<Utc>>) -> Requested {
    let Some(range) = request.header("range").and_then(|r| r.trim().strip_prefix("bytes=")) else { return Requested::All };
    if let Some(version) = request.header("if-range") {
        let same = version == etag || parse_http_date(version).is_some_and(|time| Some(time) == modified.map(|m| m.trunc_subsecs(0)));
        if !same {
            return Requested::All;
        }
    }
    let Some((start, end)) = range.split_once('-') else { return Requested::All };
    let (start, end) = match (start.trim().parse::<u64>(), end.trim()) {
        (Ok(start), "") => (start, u64::MAX),
        (Ok(start), end) => match end.parse::<u64>() {
            Ok(end) if end >= start => (start, end),
            _ => return Requested::All,
        },
        (Err(_), last) if start.trim().is_empty() => match last.parse::<u64>() {
            Ok(0) => return Requested::Impossible,
            Ok(last) => (size.saturating_sub(last), u64::MAX),
            Err(_) => return Requested::All,
        },
        _ => return Requested::All,
    };
    if start >= size { Requested::Impossible } else { Requested::Part(start, end.min(size - 1)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        let range = |header: &str| requested_range(&Request::new("GET", "/").with_header("range", header), 100, "\"a\"", None);
        assert_eq!(range("bytes=0-9"), Requested::Part(0, 9));
        assert_eq!(range("bytes=90-"), Requested::Part(90, 99));
        assert_eq!(range("bytes=-5"), Requested::Part(95, 99));
        assert_eq!(range("bytes=-500"), Requested::Part(0, 99));
        assert_eq!(range("bytes=50-500"), Requested::Part(50, 99));
        assert_eq!(range("bytes=100-"), Requested::Impossible);
        assert_eq!(range("bytes=-0"), Requested::Impossible);
        for whole in ["bytes=0-1,5-6", "bytes=9-1", "items=0-1", "bytes=x-y", "bytes="] {
            assert_eq!(range(whole), Requested::All, "{whole}");
        }
        let other_version = Request::new("GET", "/").with_header("range", "bytes=0-9").with_header("if-range", "\"b\"");
        assert_eq!(requested_range(&other_version, 100, "\"a\"", None), Requested::All);
    }

    #[tokio::test]
    async fn files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("video.mp4");
        let content: Vec<u8> = (0..200_000u32).map(|i| i as u8).collect();
        std::fs::write(&path, &content).unwrap();
        let request = Request::new("GET", "/");

        let all = send(&request, &Content::File(path.clone()), "video.mp4").await.unwrap();
        assert_eq!((all.status, all.content_type(), all.body.size()), (200, Some("video/mp4"), Some(200_000)));
        let etag = all.header("etag").unwrap().to_string();
        assert!(all.body.is_stream());
        assert_eq!(all.body.into_bytes().await.unwrap(), content);

        let part = send_file(&request.clone().with_header("range", "bytes=100000-199998"), &path, "video.mp4").await.unwrap();
        assert_eq!((part.status, part.header("content-range")), (206, Some("bytes 100000-199998/200000")));
        assert_eq!(part.body.into_bytes().await.unwrap(), content[100_000..199_999]);

        let known = send_file(&request.clone().with_header("if-none-match", etag), &path, "video.mp4").await.unwrap();
        assert_eq!((known.status, known.body.is_empty()), (304, true));
        assert_eq!(send_file(&request, dir.path(), "").await.unwrap_err().status(), 404);
        assert_eq!(send_file(&request, &dir.path().join("none"), "none").await.unwrap_err().status(), 404);
    }

    #[test]
    fn files_in_the_program() {
        let send = |request: &Request| send_built_in(request, b"0123456789", "logo.svg");
        // Its address may say nothing about the type.
        let request = Request::new("GET", "/logo");
        let all = send(&request);
        assert_eq!((all.status, all.content_type()), (200, Some("image/svg+xml")));
        assert_eq!(all.body.as_bytes(), Some(&b"0123456789"[..]));
        let part = send(&request.clone().with_header("range", "bytes=2-4"));
        assert_eq!((part.status, part.body.as_bytes()), (206, Some(&b"234"[..])));
        let version = all.header("etag").unwrap();
        let known = send(&request.clone().with_header("if-none-match", version));
        assert_eq!((known.status, known.body.is_empty()), (304, true));
        assert_ne!(send_built_in(&request, b"another", "logo.svg").header("etag"), Some(version));
    }
}
