//! Services that others hear about.

use super::{Access, AnyService, Destination, FileInfo, Service, SharedService};
use crate::error::{Error, Result};
use crate::http::Body;
use crate::monitoring;
use chrono::Duration;
use serde_json::json;
use std::ops::Range;
use std::path::PathBuf;
use std::time::Instant;

/// Tells what a service does with files, see [events](crate::monitoring#events).
pub(in crate::storage) struct Watched {
    pub name: String,
    pub service: SharedService,
}

impl Watched {
    fn publish(&self, event: &'static str, started: Instant, key: &str, error: Option<&Error>) {
        monitoring::publish(event, started, error, || json!({ "service": self.name, "key": key }));
    }
}

impl Service for Watched {
    async fn upload(&self, file: &FileInfo, content: Body) -> Result<()> {
        let started = Instant::now();
        let done = self.service.upload(file, content).await;
        self.publish("upload.storage", started, &file.key, done.as_ref().err());
        done
    }

    async fn download(&self, key: &str, range: Option<Range<u64>>) -> Result<Body> {
        let started = Instant::now();
        let content = AnyService::download(&*self.service, key, range).await;
        self.publish("download.storage", started, key, content.as_ref().err());
        content
    }

    async fn delete(&self, key: &str) -> Result<()> {
        let started = Instant::now();
        let done = self.service.delete(key).await;
        self.publish("delete.storage", started, key, done.as_ref().err());
        done
    }

    async fn exists(&self, key: &str) -> Result<bool> {
        self.service.exists(key).await
    }

    fn url(&self, file: &FileInfo, access: &Access<'_>) -> Result<Option<String>> {
        self.service.url(file, access)
    }

    fn destination(&self, file: &FileInfo, expires_in: Duration) -> Result<Option<Destination>> {
        self.service.destination(file, expires_in)
    }

    fn path(&self, key: &str) -> Option<PathBuf> {
        self.service.path(key)
    }

    fn has_mirrors(&self) -> bool {
        self.service.has_mirrors()
    }

    async fn mirror(&self, file: &FileInfo) -> Result<()> {
        self.service.mirror(file).await
    }
}
