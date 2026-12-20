//! ActiveJob: background jobs with `inline`, `async` (in-process), `database`
//! (persistent queue in `noolara_jobs`, worked off by `jobs:work`) and `test` adapters.
//!
//! ```no_run
//! use noolara::prelude::*;
//! use serde::{Deserialize, Serialize};
//!
//! #[derive(Serialize, Deserialize)]
//! struct WelcomeEmailJob { user_id: i64 }
//!
//! impl Job for WelcomeEmailJob {
//!     async fn perform(self, app: App) -> noolara::Result<()> {
//!         log::info!("sending welcome mail to {}", self.user_id);
//!         Ok(())
//!     }
//! }
//!
//! async fn signup(c: Context) -> noolara::Result<Response> {
//!     c.app().jobs().perform_later(WelcomeEmailJob { user_id: 1 }).await?;
//!     Ok(Response::text("ok"))
//! }
//! ```

use crate::app::{App, AppInner};
use crate::config::Config;
use crate::error::{Error, Result};
use crate::record::{Migration, Schema, Value};
use crate::routing::BoxFuture;
use crate::support::time::{format_db_timestamp, now};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

/// A background job. The struct itself is the (serialized) argument list.
pub trait Job: Serialize + DeserializeOwned + Send + Sync + 'static {
    /// Name stored in the queue (defaults to the type name).
    fn job_name() -> String {
        let full = std::any::type_name::<Self>();
        full.rsplit("::").next().unwrap_or(full).to_string()
    }

    /// Queue name (`queue_as`).
    fn queue() -> &'static str {
        "default"
    }

    /// Attempts before the job is marked failed (`retry_on ..., attempts:`).
    fn max_attempts() -> u32 {
        5
    }

    fn perform(self, app: App) -> impl Future<Output = Result<()>> + Send;
}

type Performer = Arc<dyn Fn(App, serde_json::Value) -> BoxFuture<Result<()>> + Send + Sync>;

#[derive(Clone)]
struct JobType {
    perform: Performer,
    max_attempts: u32,
}

/// Known job types, by name.
#[derive(Default, Clone)]
pub struct JobRegistry {
    types: HashMap<String, JobType>,
}

impl JobRegistry {
    pub fn register<J: Job>(&mut self) {
        let perform: Performer = Arc::new(|app, args| {
            Box::pin(async move {
                let job: J = serde_json::from_value(args)?;
                job.perform(app).await
            })
        });
        self.types.insert(J::job_name(), JobType { perform, max_attempts: J::max_attempts() });
    }

    pub fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = self.types.keys().cloned().collect();
        v.sort();
        v
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Adapter {
    Inline,
    Async,
    Database,
    Test,
}

impl Adapter {
    pub fn parse(s: &str) -> Adapter {
        match s {
            "inline" => Adapter::Inline,
            "database" | "db" | "solid_queue" => Adapter::Database,
            "test" => Adapter::Test,
            _ => Adapter::Async,
        }
    }
}

/// A job recorded by the `test` adapter.
#[derive(Debug, Clone)]
pub struct EnqueuedJob {
    pub name: String,
    pub queue: String,
    pub args: serde_json::Value,
    pub run_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// The app's job queue.
pub struct JobSystem {
    adapter: Mutex<Adapter>,
    registry: Mutex<JobRegistry>,
    app: OnceLock<Weak<AppInner>>,
    enqueued: Mutex<Vec<EnqueuedJob>>,
    poll_interval: Duration,
    workers: usize,
}

impl JobSystem {
    pub(crate) fn new(config: &Config, registry: JobRegistry) -> Self {
        JobSystem {
            adapter: Mutex::new(Adapter::parse(&config.jobs.adapter)),
            registry: Mutex::new(registry),
            app: OnceLock::new(),
            enqueued: Mutex::new(Vec::new()),
            poll_interval: Duration::from_millis(config.jobs.poll_interval_ms.max(10)),
            workers: config.jobs.workers.max(1),
        }
    }

    pub(crate) fn attach(&self, app: &App) {
        let _ = self.app.set(app.downgrade());
    }

    fn app(&self) -> Result<App> {
        self.app.get().and_then(App::upgrade).ok_or_else(|| Error::msg("job system is not attached to a running app"))
    }

    pub fn adapter(&self) -> Adapter {
        *self.adapter.lock().unwrap()
    }

    /// Switch adapters at runtime (e.g. `inline` in a test).
    pub fn set_adapter(&self, adapter: Adapter) {
        *self.adapter.lock().unwrap() = adapter;
    }

    /// Register a job type after the app was built.
    pub fn register<J: Job>(&self) {
        self.registry.lock().unwrap().register::<J>();
    }

    pub fn registered(&self) -> Vec<String> {
        self.registry.lock().unwrap().names()
    }

    /// `perform_later`.
    pub async fn perform_later<J: Job>(&self, job: J) -> Result<()> {
        self.enqueue(job, None).await
    }

    /// `set(wait: 5.minutes).perform_later`.
    pub async fn perform_in<J: Job>(&self, wait: chrono::Duration, job: J) -> Result<()> {
        self.enqueue(job, Some(now() + wait)).await
    }

    /// `set(wait_until: time).perform_later`.
    pub async fn perform_at<J: Job>(&self, at: chrono::DateTime<chrono::Utc>, job: J) -> Result<()> {
        self.enqueue(job, Some(at)).await
    }

    /// `perform_now`.
    pub async fn perform_now<J: Job>(&self, job: J) -> Result<()> {
        job.perform(self.app()?).await
    }

    async fn enqueue<J: Job>(&self, job: J, run_at: Option<chrono::DateTime<chrono::Utc>>) -> Result<()> {
        self.registry.lock().unwrap().register::<J>();
        let name = J::job_name();
        log::info!("Enqueued {name} to {:?}({})", self.adapter(), J::queue());
        match self.adapter() {
            Adapter::Inline => job.perform(self.app()?).await,
            Adapter::Test => {
                let args = serde_json::to_value(&job)?;
                self.enqueued.lock().unwrap().push(EnqueuedJob { name, queue: J::queue().into(), args, run_at });
                Ok(())
            }
            Adapter::Async => {
                let app = self.app()?;
                let args = serde_json::to_value(&job)?;
                let max = J::max_attempts();
                tokio::spawn(async move {
                    if let Some(at) = run_at
                        && let Ok(wait) = (at - now()).to_std()
                    {
                        tokio::time::sleep(wait).await;
                    }
                    let mut attempt = 0;
                    loop {
                        attempt += 1;
                        let job: J = match serde_json::from_value(args.clone()) {
                            Ok(j) => j,
                            Err(e) => return log::error!("{name}: cannot deserialize arguments: {e}"),
                        };
                        match job.perform(app.clone()).await {
                            Ok(()) => return log::info!("Performed {name} (attempt {attempt})"),
                            Err(e) if attempt < max => {
                                log::warn!("{name} failed (attempt {attempt}/{max}): {e}; retrying");
                                tokio::time::sleep(backoff(attempt)).await;
                            }
                            Err(e) => return log::error!("{name} failed permanently after {attempt} attempts: {e}"),
                        }
                    }
                });
                Ok(())
            }
            Adapter::Database => {
                let app = self.app()?;
                let db = app.db().ok_or_else(|| Error::Config("the database job adapter needs a database".into()))?;
                let args = serde_json::to_string(&job)?;
                let at = format_db_timestamp(&run_at.unwrap_or_else(now));
                db.execute(
                    "INSERT INTO noolara_jobs (job_class, queue, arguments, attempts, run_at, created_at) VALUES (?, ?, ?, 0, ?, ?)",
                    &[name.into(), J::queue().into(), args.into(), at.clone().into(), format_db_timestamp(&now()).into()],
                )
                .await?;
                Ok(())
            }
        }
    }

    // ----- test adapter helpers --------------------------------------------

    /// Jobs recorded by the `test` adapter (`enqueued_jobs`).
    pub fn enqueued(&self) -> Vec<EnqueuedJob> {
        self.enqueued.lock().unwrap().clone()
    }

    pub fn clear_enqueued(&self) {
        self.enqueued.lock().unwrap().clear();
    }

    /// `perform_enqueued_jobs`: run (and remove) every recorded job.
    pub async fn perform_enqueued(&self) -> Result<usize> {
        let jobs: Vec<EnqueuedJob> = std::mem::take(&mut *self.enqueued.lock().unwrap());
        let app = self.app()?;
        for job in &jobs {
            let t = self.job_type(&job.name)?;
            (t.perform)(app.clone(), job.args.clone()).await?;
        }
        Ok(jobs.len())
    }

    fn job_type(&self, name: &str) -> Result<JobType> {
        self.registry.lock().unwrap().types.get(name).cloned().ok_or_else(|| Error::msg(format!("unknown job class {name}")))
    }

    // ----- database worker ---------------------------------------------------

    /// Claim and run due jobs until none are left. Returns how many ran.
    pub async fn work_off(&self) -> Result<usize> {
        let mut n = 0;
        while self.work_one("work_off").await? {
            n += 1;
        }
        Ok(n)
    }

    /// Run the worker loop (`bin/jobs`, `jobs:work`) until the process stops.
    pub async fn work(&self) -> Result<()> {
        log::info!("noolara jobs worker started ({} workers, polling every {:?})", self.workers, self.poll_interval);
        let mut handles = Vec::new();
        for i in 0..self.workers {
            let app = self.app()?;
            let interval = self.poll_interval;
            handles.push(tokio::spawn(async move {
                let worker = format!("worker-{}-{i}", std::process::id());
                loop {
                    match app.jobs().work_one(&worker).await {
                        Ok(true) => continue,
                        Ok(false) => tokio::time::sleep(interval).await,
                        Err(e) => {
                            log::error!("jobs worker error: {e}");
                            tokio::time::sleep(interval).await;
                        }
                    }
                }
            }));
        }
        for h in handles {
            let _ = h.await;
        }
        Ok(())
    }

    async fn work_one(&self, worker: &str) -> Result<bool> {
        let app = self.app()?;
        let db = app.db().ok_or_else(|| Error::Config("no database configured".into()))?;
        let now_ts = format_db_timestamp(&now());
        let stale = format_db_timestamp(&(now() - chrono::Duration::minutes(15)));
        let Some(row) = db
            .fetch_optional(
                "SELECT id, job_class, arguments, attempts FROM noolara_jobs \
                 WHERE finished_at IS NULL AND failed_at IS NULL AND run_at <= ? AND (locked_at IS NULL OR locked_at < ?) \
                 ORDER BY run_at, id LIMIT 1",
                &[now_ts.clone().into(), stale.clone().into()],
            )
            .await?
        else {
            return Ok(false);
        };
        let id: i64 = row.get_as("id")?;
        let claimed = db
            .execute(
                "UPDATE noolara_jobs SET locked_at = ?, locked_by = ? WHERE id = ? AND (locked_at IS NULL OR locked_at < ?)",
                &[now_ts.into(), worker.into(), id.into(), stale.into()],
            )
            .await?;
        if claimed.rows_affected != 1 {
            return Ok(true); // another worker took it; look again
        }
        let name: String = row.get_as("job_class")?;
        let args: String = row.get_as("arguments")?;
        let attempts: i64 = row.get_as::<i64>("attempts")? + 1;
        let outcome = match self.job_type(&name) {
            Ok(t) => {
                let args: serde_json::Value = serde_json::from_str(&args)?;
                (t.perform)(app.clone(), args).await.map_err(|e| (e.to_string(), t.max_attempts))
            }
            Err(e) => Err((e.to_string(), 1)),
        };
        let ts = format_db_timestamp(&now());
        match outcome {
            Ok(()) => {
                log::info!("Performed {name} (job {id})");
                db.execute(
                    "UPDATE noolara_jobs SET finished_at = ?, attempts = ?, locked_at = NULL, locked_by = NULL WHERE id = ?",
                    &[ts.into(), attempts.into(), id.into()],
                )
                .await?;
            }
            Err((msg, max)) if (attempts as u32) < max => {
                log::warn!("{name} (job {id}) failed, attempt {attempts}/{max}: {msg}");
                let retry_at = now() + chrono::Duration::from_std(backoff(attempts as u32)).unwrap_or_default();
                db.execute(
                    "UPDATE noolara_jobs SET attempts = ?, last_error = ?, run_at = ?, locked_at = NULL, locked_by = NULL WHERE id = ?",
                    &[attempts.into(), msg.into(), format_db_timestamp(&retry_at).into(), id.into()],
                )
                .await?;
            }
            Err((msg, _)) => {
                log::error!("{name} (job {id}) failed permanently: {msg}");
                db.execute(
                    "UPDATE noolara_jobs SET attempts = ?, last_error = ?, failed_at = ?, locked_at = NULL, locked_by = NULL WHERE id = ?",
                    &[attempts.into(), msg.into(), ts.into(), id.into()],
                )
                .await?;
            }
        }
        Ok(true)
    }

    /// Counts of pending, finished and failed jobs in the database queue.
    pub async fn stats(&self) -> Result<(i64, i64, i64)> {
        let app = self.app()?;
        let db = app.db().ok_or_else(|| Error::Config("no database configured".into()))?;
        let pending = db.scalar("SELECT COUNT(*) FROM noolara_jobs WHERE finished_at IS NULL AND failed_at IS NULL", &[]).await?;
        let finished = db.scalar("SELECT COUNT(*) FROM noolara_jobs WHERE finished_at IS NOT NULL", &[]).await?;
        let failed = db.scalar("SELECT COUNT(*) FROM noolara_jobs WHERE failed_at IS NOT NULL", &[]).await?;
        Ok((pending, finished, failed))
    }

    /// Re-queue failed jobs.
    pub async fn retry_failed(&self) -> Result<u64> {
        let app = self.app()?;
        let db = app.db().ok_or_else(|| Error::Config("no database configured".into()))?;
        let r = db
            .execute(
                "UPDATE noolara_jobs SET failed_at = NULL, attempts = 0, run_at = ? WHERE failed_at IS NOT NULL",
                &[Value::from(format_db_timestamp(&now()))],
            )
            .await?;
        Ok(r.rows_affected)
    }
}

/// Polynomial backoff like ActiveJob's `:polynomially_longer` (capped).
fn backoff(attempt: u32) -> Duration {
    let secs = (attempt as u64).pow(4) + 2;
    Duration::from_secs(secs.min(3600))
}

struct CreateNoolaraJobs;

impl Migration for CreateNoolaraJobs {
    fn version(&self) -> &'static str {
        "00000000000002"
    }
    fn name(&self) -> &'static str {
        "CreateNoolaraJobs"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table("noolara_jobs", |t| {
            t.string("job_class").not_null();
            t.string("queue").not_null().default("default");
            t.text("arguments").not_null();
            t.integer("attempts").not_null().default(0);
            t.text("last_error");
            t.datetime("run_at").not_null();
            t.datetime("locked_at");
            t.string("locked_by");
            t.datetime("finished_at");
            t.datetime("failed_at");
            t.datetime("created_at").not_null();
            t.index(&["run_at"], false);
        });
    }
}

static CREATE_JOBS: CreateNoolaraJobs = CreateNoolaraJobs;

/// The framework's migration for the database queue.
pub fn migrations() -> &'static [&'static dyn Migration] {
    static LIST: [&'static dyn Migration; 1] = [&CREATE_JOBS];
    &LIST
}
