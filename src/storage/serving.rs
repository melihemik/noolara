//! How browsers get files, and how they send them without a form around them.

use super::Storage;
use super::attachable::new_key;
use super::blob::{Blob, tidy_filename};
use super::service::{Access, Destination, FileInfo};
use super::variants::{Variant, supported};
use super::variation::Variation;
use crate::config::Serve;
use crate::controller::{Context, Target, settle};
use crate::error::{Error, Result};
use crate::http::file::{Wanted, wanted};
use crate::http::url::{content_disposition, encode_segment};
use crate::http::{Body, Request, Response};
use crate::record::{Db, Record};
use crate::routing::{Handler, handler};
use crate::support::time::now;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use std::collections::BTreeMap;

/// Where [`Storage::url`] leads: `/storage/blobs/<signed id>/<filename>`.
const BLOBS: &str = "/storage/blobs/";
/// Where [`Storage::variant_url`] leads: `/storage/representations/<token>/<filename>`.
const VARIANTS: &str = "/storage/representations/";
/// Where browsers ask how to send a file.
const DIRECT_UPLOADS: &str = "/storage/direct_uploads";
/// Where they send it, if the service can't receive it: `/storage/uploads/<token>`.
const UPLOADS: &str = "/storage/uploads/";

/// How long a page can be open before a file is chosen in it.
const PAGES_LAST: Duration = Duration::days(2);

/// What a browser sends about a file before the file itself.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DirectUpload {
    /// What the form has to send instead of the file.
    pub signed_id: String,
    pub filename: String,
    pub content_type: String,
    pub byte_size: i64,
    pub checksum: String,
    /// Where the file goes.
    #[serde(rename = "direct_upload")]
    pub destination: Destination,
}

impl Storage {
    /// The action for a request that is about files.
    pub(crate) fn find(&self, request: &Request) -> Option<(Target, Handler)> {
        let (action, handler) = match request.method.as_str() {
            "GET" | "HEAD" if request.path.starts_with(BLOBS) => ("show", handler(show)),
            "GET" | "HEAD" if request.path.starts_with(VARIANTS) => ("show_variant", handler(show_variant)),
            "POST" if request.path == DIRECT_UPLOADS => ("announce", settle(handler(announce))),
            _ if self.receives(request) => ("receive", handler(receive)),
            _ => return None,
        };
        Some((Target { controller: "noolara/storage".into(), action: action.into(), ..Default::default() }, handler))
    }

    /// Whether the body of a request is a file for a service, which may be larger than other
    /// requests.
    pub(crate) fn receives(&self, request: &Request) -> bool {
        request.method == "PUT" && request.path.starts_with(UPLOADS)
    }

    /// The URL of a file. Whoever knows it can get the file, for as long as there is one.
    pub fn url(&self, blob: &Blob) -> Result<String> {
        self.url_with(blob, false)
    }

    /// The same, but browsers save the file instead of showing it.
    pub fn download_url(&self, blob: &Blob) -> Result<String> {
        self.url_with(blob, true)
    }

    pub(super) fn url_with(&self, blob: &Blob, is_download: bool) -> Result<String> {
        Ok(self.address(BLOBS, &self.signed_id(blob)?, &blob.filename, is_download))
    }

    fn address(&self, start: &str, token: &str, filename: &str, is_download: bool) -> String {
        let query = if is_download { "?disposition=attachment" } else { "" };
        format!("{}{start}{token}/{}{query}", self.config.host.trim_end_matches('/'), encode_segment(filename))
    }

    /// The URL of a variant of an image, which is made when a browser asks for it. Nobody can make
    /// up others.
    pub fn variant_url(&self, variant: &Variant) -> Result<String> {
        self.variant_url_with(variant, None, false)
    }

    pub(super) fn variant_url_with(&self, variant: &Variant, expires_in: Option<Duration>, is_download: bool) -> Result<String> {
        supported()?;
        self.signed_id(&variant.blob)?;
        let content = (&variant.blob.id, &variant.variation);
        let token = match expires_in {
            Some(duration) => self.verifier()?.for_purpose("expiring variant").generate_expiring(&content, now() + duration)?,
            None => self.verifier()?.for_purpose("variant").generate(&content)?,
        };
        Ok(self.address(VARIANTS, &token, &variant.filename(), is_download))
    }

    /// The variant that a URL is about, and whether the URL will always work.
    async fn find_variant(&self, db: &Db, token: &str) -> Result<Option<(Variant, bool)>> {
        let permanent = self.verifier()?.for_purpose("variant").verify::<(i64, Variation)>(token);
        let is_permanent = permanent.is_some();
        let found = match permanent {
            Some(found) => Some(found),
            None => self.verifier()?.for_purpose("expiring variant").verify_expiring(token),
        };
        let Some((id, variation)) = found else { return Ok(None) };
        Ok(Blob::find_by(db, "id", id).await?.map(|blob| (Variant { blob, variation }, is_permanent)))
    }

    /// A URL that only works for a while. If the service has some of its own, as S3 does, it's one
    /// of those.
    pub fn temporary_url(&self, blob: &Blob, expires_in: Duration) -> Result<String> {
        self.temporary_url_with(blob, expires_in, false)
    }

    pub(super) fn temporary_url_with(&self, blob: &Blob, expires_in: Duration, is_download: bool) -> Result<String> {
        let served = Served::of(blob, is_download);
        let access = Access { content_type: served.content_type(), content_disposition: &served.disposition(), expires_in };
        if let Some(url) = self.service(&blob.service_name)?.url(&blob.key, &access)? {
            return Ok(url);
        }
        self.signed_id(blob)?;
        let signed_id = self.verifier()?.for_purpose("expiring").generate_expiring(&blob.id, now() + expires_in)?;
        Ok(self.address(BLOBS, &signed_id, &blob.filename, is_download))
    }

    /// The file that a URL is about, and whether the URL will always work.
    async fn find_served(&self, db: &Db, signed_id: &str) -> Result<Option<(Blob, bool)>> {
        if let Some(blob) = self.find_signed(db, signed_id).await? {
            return Ok(Some((blob, true)));
        }
        match self.verifier()?.for_purpose("expiring").verify_expiring::<i64>(signed_id) {
            Some(id) => Ok(Blob::find_by(db, "id", id).await?.map(|blob| (blob, false))),
            None => Ok(None),
        }
    }

    /// Answer a request with a file.
    pub(crate) async fn send(&self, request: &Request, blob: &Blob) -> Result<Response> {
        self.serve(request, &Served::of(blob, false)).await
    }

    /// Answer a request with a variant of an image.
    pub(crate) async fn send_variant(&self, db: &Db, request: &Request, variant: &Variant, is_download: bool) -> Result<Response> {
        let made = self.made(db, variant).await?;
        let (info, service_name) = (made.info(variant.filename()), variant.blob.service_name.as_str());
        self.serve(request, &Served { info, service_name, created_at: made.created_at, is_download }).await
    }

    async fn serve(&self, request: &Request, file: &Served<'_>) -> Result<Response> {
        let service = self.service(file.service_name)?;
        if self.config.serve == Serve::Redirect {
            let expires_in = Duration::seconds(self.config.urls_expire_in.into());
            let access = Access { content_type: file.content_type(), content_disposition: &file.disposition(), expires_in };
            if let Some(url) = service.url(&file.info.key, &access)? {
                // Browsers may use it for some time, but not until the very end.
                let expires = format!("private, max-age={}", self.config.urls_expire_in / 2);
                return Ok(Response::redirect(url).with_header("cache-control", expires));
            }
        }
        let etag = format!("\"{}\"", file.info.checksum);
        let (mut response, wanted) = wanted(request, file.info.byte_size, &etag, Some(file.created_at));
        let Wanted::Bytes(range) = wanted else { return Ok(response) };
        response.set_header("content-type", file.content_type());
        response.set_header("content-disposition", file.disposition());
        response.body = if request.method == "HEAD" {
            Body::sized_stream(range.end - range.start, futures_util::stream::empty())
        } else {
            service.download(&file.info.key, Some(range)).await?
        };
        Ok(response)
    }

    /// Where a page sends files before the form is sent, for `data-direct-upload-url`. Only pages
    /// that have this can do so.
    pub fn direct_uploads_url(&self, service: Option<&str>) -> Result<String> {
        self.service(service.unwrap_or(&self.config.service))?;
        let token = self.verifier()?.for_purpose("direct_uploads").generate_expiring(&service, now() + PAGES_LAST)?;
        Ok(format!("{DIRECT_UPLOADS}?token={token}"))
    }

    /// Expect a file that a browser or another program sends to the service itself
    /// (`ActiveStorage::Blob.create_before_direct_upload!`). The `key` doesn't matter.
    pub async fn create_direct_upload(&self, db: &Db, file: &FileInfo, service: Option<&str>) -> Result<DirectUpload> {
        let limit = self.config.max_direct_upload_bytes;
        if file.byte_size > limit {
            let limit = crate::support::number_to_human_size(limit);
            return Err(Error::Status(413, format!("{} is larger than {limit}", file.filename)));
        }
        if BASE64.decode(&file.checksum).ok().is_none_or(|hash| hash.len() != 16) {
            return Err(Error::BadRequest("the checksum has to be a MD5 hash in Base64".into()));
        }
        let service_name = service.unwrap_or(&self.config.service);
        let mut blob = Blob {
            key: new_key(),
            filename: tidy_filename(&file.filename),
            content_type: super::identify::essence(&file.content_type).to_string(),
            byte_size: file.byte_size.try_into().unwrap_or(i64::MAX),
            checksum: file.checksum.clone(),
            service_name: service_name.into(),
            ..Default::default()
        };
        blob.expect_arrival();
        blob.save(db).await?;

        let (info, expires_in) = (blob.info(), Duration::seconds(self.config.urls_expire_in.into()));
        let destination = match self.service(service_name)?.destination(&info, expires_in)? {
            Some(destination) => destination,
            None => {
                let token = self.verifier()?.for_purpose("upload").generate_expiring(&blob.id, now() + expires_in)?;
                let headers = BTreeMap::from([("Content-Type".to_string(), blob.content_type.clone())]);
                Destination { url: format!("{UPLOADS}{token}"), headers }
            }
        };
        let signed_id = self.signed_id(&blob)?;
        let Blob { filename, content_type, byte_size, checksum, .. } = blob;
        Ok(DirectUpload { signed_id, filename, content_type, byte_size, checksum, destination })
    }
}

/// A file as browsers get it.
struct Served<'a> {
    info: FileInfo,
    service_name: &'a str,
    created_at: DateTime<Utc>,
    is_download: bool,
}

impl<'a> Served<'a> {
    fn of(blob: &'a Blob, is_download: bool) -> Self {
        Served { info: blob.info(), service_name: &blob.service_name, created_at: blob.created_at, is_download }
    }

    /// What could run scripts in the name of this site is only a pile of bytes for browsers.
    fn is_active(&self) -> bool {
        ["html", "svg", "javascript", "ecmascript", "xml", "xsl"].iter().any(|kind| self.info.content_type.contains(kind))
    }

    fn content_type(&self) -> &str {
        match self.info.content_type.as_str() {
            "" => "application/octet-stream",
            _ if self.is_active() => "application/octet-stream",
            content_type => content_type,
        }
    }

    fn disposition(&self) -> String {
        let content_type = self.info.content_type.as_str();
        let is_shown = ["image/", "video/", "audio/"].iter().any(|kind| content_type.starts_with(kind))
            || ["application/pdf", "text/plain"].contains(&content_type);
        let kind = if is_shown && !self.is_active() && !self.is_download { "inline" } else { "attachment" };
        content_disposition(kind, &self.info.filename)
    }
}

fn missing() -> Error {
    Error::RecordNotFound("a file with this address".into())
}

/// What the address says about the file, and whether browsers are to save it.
fn asked_for<'c>(c: &'c Context, start: &str) -> (&'c str, bool) {
    let token = c.path().strip_prefix(start).and_then(|rest| rest.split('/').next()).unwrap_or_default();
    (token, c.param("disposition").as_deref() == Some("attachment"))
}

/// What is behind an address never changes.
fn keep(c: &Context, mut response: Response, is_permanent: bool) -> Response {
    if response.header("cache-control").is_none() {
        let duration = match (is_permanent, c.app().config().storage.serve) {
            (false, _) => "private, max-age=300",
            (true, Serve::Redirect) => "private, max-age=31536000, immutable",
            (true, Serve::Proxy) => "public, max-age=31536000, immutable",
        };
        response.set_header("cache-control", duration);
    }
    response
}

async fn show(c: Context) -> Result<Response> {
    let (app, (signed_id, is_download)) = (c.app(), asked_for(&c, BLOBS));
    let (blob, is_permanent) = app.storage().find_served(c.db()?, signed_id).await?.ok_or_else(missing)?;
    let response = app.storage().serve(c.request(), &Served::of(&blob, is_download)).await?;
    Ok(keep(&c, response, is_permanent))
}

async fn show_variant(c: Context) -> Result<Response> {
    let (app, (token, is_download)) = (c.app(), asked_for(&c, VARIANTS));
    let (variant, is_permanent) = app.storage().find_variant(c.db()?, token).await?.ok_or_else(missing)?;
    let response = app.storage().send_variant(c.db()?, c.request(), &variant, is_download).await?;
    Ok(keep(&c, response, is_permanent))
}

/// A page is about to send a file.
async fn announce(c: Context) -> Result<Response> {
    let app = c.app();
    let token = c.param("token").unwrap_or_default();
    let service: Option<Option<String>> = app.storage().verifier()?.for_purpose("direct_uploads").verify_expiring(&token);
    let service = service.ok_or_else(|| Error::Status(403, "this page can't send files anymore, reload it".into()))?;
    let params = c.params().expect("blob", &["filename", "content_type", "byte_size", "checksum"])?;
    let file = FileInfo {
        key: String::new(),
        filename: params.fetch("filename")?,
        content_type: params.get_str("content_type").unwrap_or_default(),
        byte_size: params.fetch("byte_size")?,
        checksum: params.fetch("checksum")?,
    };
    c.json(&app.storage().create_direct_upload(c.db()?, &file, service.as_deref()).await?)
}

/// The file itself arrives, for a service that can't receive it.
async fn receive(c: Context) -> Result<Response> {
    let app = c.app();
    let token = c.path().strip_prefix(UPLOADS).unwrap_or_default();
    let id: Option<i64> = app.storage().verifier()?.for_purpose("upload").verify_expiring(token);
    let blob = match id {
        Some(id) => Blob::find_by(c.db()?, "id", id).await?.filter(Blob::is_awaited),
        None => None,
    };
    let blob = blob.ok_or_else(missing)?;
    app.storage().service(&blob.service_name)?.upload(&blob.info(), c.request().content()).await?;
    Ok(Response::no_content())
}
