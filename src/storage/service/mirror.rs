//! Copies of all files in other services.

use super::{Access, AnyService, Destination, FileInfo, Service, SharedService};
use crate::error::Result;
use crate::http::Body;
use chrono::Duration;
use std::ops::Range;
use std::path::PathBuf;

/// Uses one service, and keeps copies in others, for example to move from one to the other
/// (`ActiveStorage::Service::MirrorService`). The copies are made by a job.
pub(in crate::storage) struct Mirror {
    pub primary: SharedService,
    pub mirrors: Vec<SharedService>,
}

impl Service for Mirror {
    async fn upload(&self, file: &FileInfo, content: Body) -> Result<()> {
        self.primary.upload(file, content).await
    }

    async fn download(&self, key: &str, range: Option<Range<u64>>) -> Result<Body> {
        self.primary.download(key, range).await
    }

    async fn delete(&self, key: &str) -> Result<()> {
        for service in self.mirrors.iter().chain([&self.primary]) {
            service.delete(key).await?;
        }
        Ok(())
    }

    async fn exists(&self, key: &str) -> Result<bool> {
        self.primary.exists(key).await
    }

    fn url(&self, file: &FileInfo, access: &Access<'_>) -> Result<Option<String>> {
        self.primary.url(file, access)
    }

    fn destination(&self, file: &FileInfo, expires_in: Duration) -> Result<Option<Destination>> {
        self.primary.destination(file, expires_in)
    }

    fn path(&self, key: &str) -> Option<PathBuf> {
        self.primary.path(key)
    }

    fn has_mirrors(&self) -> bool {
        !self.mirrors.is_empty()
    }

    async fn mirror(&self, file: &FileInfo) -> Result<()> {
        for service in &self.mirrors {
            if !service.exists(&file.key).await? {
                let content = AnyService::download(&*self.primary, &file.key, None).await?;
                service.upload(file, content).await?;
            }
        }
        Ok(())
    }
}
