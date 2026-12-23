//! Files in a bucket.

mod client;
mod keys;
mod sign;
#[cfg(test)]
mod tests;

use super::{Access, Check, Destination, FileInfo, Service, collect, missing};
use crate::config::S3Config;
use crate::error::{Error, Result};
use crate::http::Body;
use crate::support::{escape_html, unblock};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use bytes::{Bytes, BytesMut};
use chrono::{Duration, Utc};
use client::{PATIENCE, Problem, element, explain};
use futures_util::{StreamExt, stream};
use keys::{KeyRing, Keys};
use md5::{Digest, Md5};
use reqwest::{Client, Method, Response, Url};
use sign::{Call, Headers, Signer, UNSIGNED, encode, encode_path, write_query};
use std::ops::Range;
use std::sync::Arc;

/// The usual size of a part, which is kept in memory until it has arrived.
const PART: u64 = 16 << 20;
/// How many of them a file can have.
const MOST_PARTS: u64 = 10_000;
/// URLs can't be valid for longer.
const LONGEST: Duration = Duration::days(7);

/// A bucket in Amazon S3, or anywhere else where it works the same way
/// (`ActiveStorage::Service::S3Service`).
///
/// Usually there is no need to create one: `[storage.services.<name>]` with `type = "s3"` does it,
/// see [services](crate::storage#services).
#[derive(Clone)]
pub struct S3(Arc<Bucket>);

struct Bucket {
    config: S3Config,
    region: String,
    keys: KeyRing,
    client: Client,
    /// `https://my-files.s3.eu-central-1.amazonaws.com`
    origin: String,
    host: String,
    /// In front of the keys: `/`, or `/my-files/`.
    path: String,
    /// Larger files are sent in parts of this size.
    part: u64,
}

/// Where the services of a region are.
fn domain_of(region: &str) -> &'static str {
    if region.starts_with("cn-") { "amazonaws.com.cn" } else { "amazonaws.com" }
}

/// Signatures don't agree about several spaces in a row, so there are none.
fn tidy(value: &str) -> String {
    value.split_ascii_whitespace().collect::<Vec<_>>().join(" ")
}

fn md5_of(content: &[u8]) -> String {
    BASE64.encode(Md5::digest(content))
}

impl S3 {
    pub fn new(config: S3Config) -> Result<S3> {
        Self::with_env(config, &|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
    }

    fn with_env(mut config: S3Config, env: &dyn Fn(&str) -> Option<String>) -> Result<S3> {
        if config.bucket.is_empty() {
            return Err(Error::Config("the setting `bucket` is missing".into()));
        }
        config.endpoint = config.endpoint.or_else(|| env("AWS_ENDPOINT_URL_S3")).or_else(|| env("AWS_ENDPOINT_URL"));
        let region = config.region.clone().or_else(|| env("AWS_REGION")).or_else(|| env("AWS_DEFAULT_REGION"));
        let region = match (region, &config.endpoint) {
            (Some(region), _) => region,
            (None, Some(_)) => "us-east-1".into(),
            (None, None) => return Err(Error::Config("the setting `region` is missing, for example \"eu-central-1\"".into())),
        };

        let endpoint = config.endpoint.clone().unwrap_or_else(|| format!("https://s3.{region}.{}", domain_of(&region)));
        let url = Url::parse(&endpoint).ok().filter(|url| matches!(url.scheme(), "http" | "https"));
        let Some((url, host)) = url.as_ref().and_then(|url| Some((url, url.host_str()?))) else {
            return Err(Error::Config(format!("the `endpoint` {endpoint:?} is no URL like \"https://s3.example.com\"")));
        };
        let port = url.port().map(|port| format!(":{port}")).unwrap_or_default();
        let start = url.path().trim_end_matches('/');
        // The certificate of Amazon isn't valid for names with more dots.
        let is_in_path = config.force_path_style.unwrap_or(config.endpoint.is_some() || config.bucket.contains('.'));
        let (host, path) = if is_in_path {
            (format!("{host}{port}"), format!("{start}/{}/", encode(&config.bucket)))
        } else {
            (format!("{}.{host}{port}", config.bucket), format!("{start}/"))
        };
        let keys = KeyRing::find(&config, &region, env)?;
        let origin = format!("{}://{host}", url.scheme());
        Ok(S3(Arc::new(Bucket { region, keys, client: client::client()?, origin, host, path, part: PART, config })))
    }
}

impl Bucket {
    async fn keys(&self) -> Result<Keys> {
        match self.keys.ready() {
            Some(keys) => Ok(keys),
            None => {
                let keys = self.keys.clone();
                unblock(move || keys.get()).await?
            }
        }
    }

    async fn call(&self, method: Method, key: &str, query: &[(&str, &str)], headers: Headers, content: Bytes) -> Result<Response, Problem> {
        let keys = self.keys().await.map_err(|e| Problem::unanswered(e.to_string()))?;
        let path = format!("{}{}", self.path, encode_path(key));
        let mark = if query.is_empty() { "" } else { "?" };
        let url = format!("{}{path}{mark}{}", self.origin, write_query(query.iter().copied()));
        let sign = || {
            let call = Call { method: method.as_str(), host: &self.host, path: &path, query, headers: headers.clone() };
            Signer { keys: &keys, region: &self.region, at: Utc::now() }.headers(call, UNSIGNED)
        };
        client::send(&self.client, &method, &url, content, sign).await
    }

    /// The same, but the answer is a document.
    async fn ask(&self, key: &str, query: &[(&str, &str)], headers: Headers, content: Bytes) -> Result<String, Problem> {
        let response = self.call(Method::POST, key, query, headers, content).await?;
        // Files that consist of many parts take a while.
        let answer = tokio::time::timeout(std::time::Duration::from_secs(600), response.text()).await;
        let answer = answer.map_err(|_| Problem::unanswered("the answer has no end".into()))?;
        let answer = answer.map_err(|e| Problem::unanswered(explain(&e)))?;
        if answer.contains("<Error>") { Err(Problem::read(200, &answer)) } else { Ok(answer) }
    }

    /// A URL with which a browser can do this.
    fn signed_url(&self, method: &str, key: &str, query: &[(&str, &str)], headers: Headers, expires_in: Duration) -> Result<String> {
        if expires_in > LONGEST {
            return Err(Error::msg("URLs of files in S3 can't be valid for longer than 7 days"));
        }
        let (keys, path) = (self.keys.get()?, format!("{}{}", self.path, encode_path(key)));
        let call = Call { method, host: &self.host, path: &path, query, headers };
        let url = Signer { keys: &keys, region: &self.region, at: Utc::now() }.url(call, expires_in.num_seconds().max(1) as u32);
        Ok(format!("{}{url}", self.origin))
    }

    /// If everybody may read the bucket.
    fn public_url(&self, key: &str) -> Option<String> {
        match &self.config.public_url {
            Some(url) => Some(format!("{}/{}", url.trim_end_matches('/'), encode_path(key))),
            None if self.config.public => Some(format!("{}{}{}", self.origin, self.path, encode_path(key))),
            None => None,
        }
    }

    /// What the bucket has to know about a file.
    fn describe(&self, file: &FileInfo) -> Headers {
        let mut headers: Headers = self.config.headers.iter().map(|(name, value)| (name.to_lowercase(), tidy(value))).collect();
        headers.insert("content-type".into(), tidy(file.safe_content_type()));
        headers.insert("content-disposition".into(), tidy(&file.content_disposition(false)));
        headers
    }

    /// The problem, and where it is.
    fn explain(&self, problem: Problem) -> Error {
        // Answers to HEAD have no body that could tell more.
        let is_unclear = problem.status == 403 && problem.code.is_empty();
        let hint = if is_unclear { ". Without the permission s3:ListBucket this can also mean that there is no such file" } else { "" };
        Error::msg(format!("the bucket {}: {problem}{hint}", self.config.bucket))
    }
}

/// A file that arrives in parts. What has arrived is thrown away if the rest doesn't.
struct Parts {
    bucket: Arc<Bucket>,
    key: String,
    id: String,
    /// What the bucket calls the parts.
    etags: Vec<String>,
    is_settled: bool,
}

impl Parts {
    async fn begin(bucket: &Arc<Bucket>, file: &FileInfo) -> Result<Parts, Problem> {
        let answer = bucket.ask(&file.key, &[("uploads", "")], bucket.describe(file), Bytes::new()).await?;
        let id = element(&answer, "UploadId").ok_or_else(|| Problem::unanswered("the answer has no UploadId".into()))?;
        Ok(Parts { bucket: bucket.clone(), key: file.key.clone(), id, etags: Vec::new(), is_settled: false })
    }

    async fn send(&mut self, content: Bytes) -> Result<()> {
        let (number, hashed) = ((self.etags.len() + 1).to_string(), content.clone());
        let headers = Headers::from([("content-md5".to_string(), unblock(move || md5_of(&hashed)).await?)]);
        let query = [("partNumber", number.as_str()), ("uploadId", self.id.as_str())];
        let response = self.bucket.call(Method::PUT, &self.key, &query, headers, content).await;
        let response = response.map_err(|problem| self.bucket.explain(problem))?;
        let etag = response.headers().get("etag").and_then(|etag| etag.to_str().ok());
        self.etags.push(etag.ok_or_else(|| Error::msg("the bucket doesn't name the parts of a file"))?.to_string());
        Ok(())
    }

    async fn send_all(&mut self, file: &FileInfo, content: Body) -> Result<()> {
        let size = file.byte_size.div_ceil(MOST_PARTS).max(self.bucket.part) as usize;
        let mut check = Check::new(file);
        match content.into_parts() {
            Ok(content) => {
                check.update(&content)?;
                for start in (0..content.len()).step_by(size) {
                    self.send(content.slice(start..content.len().min(start + size))).await?;
                }
            }
            Err((_, mut chunks)) => {
                let mut waiting = BytesMut::new();
                while let Some(chunk) = chunks.next().await {
                    let chunk = chunk?;
                    check.update(&chunk)?;
                    waiting.extend_from_slice(&chunk);
                    while waiting.len() >= size {
                        self.send(waiting.split_to(size).freeze()).await?;
                    }
                }
                if !waiting.is_empty() {
                    self.send(waiting.freeze()).await?;
                }
            }
        }
        check.finish()
    }

    async fn finish(&mut self) -> Result<(), Problem> {
        let parts = self.etags.iter().zip(1..).map(|(etag, number)| {
            let etag = escape_html(etag);
            format!("<Part><PartNumber>{number}</PartNumber><ETag>{etag}</ETag></Part>")
        });
        let content = format!("<CompleteMultipartUpload>{}</CompleteMultipartUpload>", parts.collect::<String>());
        let headers = Headers::from([("content-type".to_string(), "application/xml".to_string())]);
        self.bucket.ask(&self.key, &[("uploadId", &self.id)], headers, content.into()).await?;
        self.is_settled = true;
        Ok(())
    }

    async fn abort(&mut self) {
        self.is_settled = true;
        abort(&self.bucket, &self.key, &self.id).await;
    }
}

async fn abort(bucket: &Bucket, key: &str, id: &str) {
    if let Err(problem) = bucket.call(Method::DELETE, key, &[("uploadId", id)], Headers::new(), Bytes::new()).await {
        log::warn!("parts of {key} stay in the bucket {}: {problem}", bucket.config.bucket);
    }
}

impl Drop for Parts {
    fn drop(&mut self) {
        if !self.is_settled
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let (bucket, key, id) = (self.bucket.clone(), std::mem::take(&mut self.key), std::mem::take(&mut self.id));
            runtime.spawn(async move { abort(&bucket, &key, &id).await });
        }
    }
}

impl Service for S3 {
    async fn upload(&self, file: &FileInfo, content: Body) -> Result<()> {
        let bucket = &self.0;
        if file.byte_size <= bucket.part {
            let content = collect(file, content).await?;
            let mut headers = bucket.describe(file);
            headers.insert("content-md5".into(), md5_of(&content));
            let sent = bucket.call(Method::PUT, &file.key, &[], headers, content).await;
            return sent.map(drop).map_err(|problem| bucket.explain(problem));
        }
        let mut parts = Parts::begin(bucket, file).await.map_err(|problem| bucket.explain(problem))?;
        let sent = match parts.send_all(file, content).await {
            Ok(()) => parts.finish().await.map_err(|problem| bucket.explain(problem)),
            Err(e) => Err(e),
        };
        if sent.is_err() {
            parts.abort().await;
        }
        sent
    }

    async fn download(&self, key: &str, range: Option<Range<u64>>) -> Result<Body> {
        let mut headers = Headers::new();
        if let Some(range) = range {
            // Nobody can ask for nothing.
            if range.is_empty() {
                return if self.exists(key).await? { Ok(Body::empty()) } else { Err(missing(key)) };
            }
            headers.insert("range".into(), format!("bytes={}-{}", range.start, range.end - 1));
        }
        let response = match self.0.call(Method::GET, key, &[], headers, Bytes::new()).await {
            Ok(response) => response,
            Err(problem) if problem.status == 416 => return Ok(Body::empty()),
            Err(problem) if problem.is_missing() => return Err(missing(key)),
            Err(problem) => return Err(self.0.explain(problem)),
        };
        let size = response.content_length();
        let chunks = stream::try_unfold(response, async |mut response| {
            let chunk = tokio::time::timeout(PATIENCE, response.chunk()).await;
            let chunk = chunk.map_err(|_| Error::msg("the bucket doesn't send the rest of the file"))?;
            Ok(chunk.map_err(|e| Error::msg(explain(&e.without_url())))?.map(|chunk| (chunk, response)))
        });
        Ok(match size {
            Some(size) => Body::sized_stream(size, chunks),
            None => Body::stream(chunks),
        })
    }

    async fn delete(&self, key: &str) -> Result<()> {
        match self.0.call(Method::DELETE, key, &[], Headers::new(), Bytes::new()).await {
            Err(problem) if !problem.is_missing() => Err(self.0.explain(problem)),
            _ => Ok(()),
        }
    }

    async fn exists(&self, key: &str) -> Result<bool> {
        match self.0.call(Method::HEAD, key, &[], Headers::new(), Bytes::new()).await {
            Ok(_) => Ok(true),
            Err(problem) if problem.is_missing() => Ok(false),
            Err(problem) => Err(self.0.explain(problem)),
        }
    }

    fn url(&self, file: &FileInfo, access: &Access<'_>) -> Result<Option<String>> {
        // Only a signature can ask for another disposition than the usual one.
        let is_usual = access.content_disposition == file.content_disposition(false);
        if let Some(url) = self.0.public_url(&file.key).filter(|_| is_usual) {
            return Ok(Some(url));
        }
        let query = [("response-content-type", access.content_type), ("response-content-disposition", access.content_disposition)];
        self.0.signed_url("GET", &file.key, &query, Headers::new(), access.expires_in).map(Some)
    }

    fn destination(&self, file: &FileInfo, expires_in: Duration) -> Result<Option<Destination>> {
        let mut headers = self.0.describe(file);
        headers.insert("content-md5".into(), file.checksum.clone());
        let mut signed = headers.clone();
        // Browsers send this one themselves.
        signed.insert("content-length".into(), file.byte_size.to_string());
        let url = self.0.signed_url("PUT", &file.key, &[], signed, expires_in)?;
        Ok(Some(Destination { url, headers }))
    }
}
