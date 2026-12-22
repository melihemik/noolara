//! Jobs that go on where they were interrupted (`ActiveJob::Continuable`).

use super::queue::Store;
use crate::error::{Error, Result};
use crate::support::current;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::watch;

/// How often progress inside of a step is written to the database, at most.
const SAVE_EVERY: Duration = Duration::from_secs(1);

/// How far a long job has come, so that it goes on from there after a failure, or when a worker
/// had to stop for a new version of the app.
///
/// ```no_run
/// use noolara::jobs::Progress;
/// use noolara::prelude::*;
/// # #[derive(Model, Debug, Clone, Default, Serialize)]
/// # struct Row { id: Id }
/// # impl Model for Row {}
/// # impl Row { async fn import(&self, _: &Db) -> noolara::Result<()> { Ok(()) } }
///
/// #[derive(Serialize, Deserialize)]
/// struct ImportJob;
///
/// impl Job for ImportJob {
///     async fn perform(self, app: App) -> noolara::Result<()> {
///         let db = app.db().unwrap();
///         let progress = Progress::current();
///         if progress.step("prepare").await? {
///             db.execute("DELETE FROM imported", &[]).await?;
///         }
///         if progress.step("import").await? {
///             let last: i64 = progress.cursor().unwrap_or(0);
///             for row in Row::query().where_gt("id", last).order("id").all(db).await? {
///                 row.import(db).await?;
///                 progress.advance(row.id.unwrap()).await?;
///             }
///         }
///         Ok(())
///     }
/// }
/// ```
///
/// What a step did after the last [`advance`](Progress::advance) is done again, so it shouldn't
/// matter if something happens twice.
#[derive(Clone)]
pub struct Progress(Arc<Run>);

/// What is known about a job while it runs.
struct Run {
    attempt: u32,
    steps: Mutex<Steps>,
    /// Who works on which job of which queue. Without, nobody remembers the progress.
    origin: Option<Origin>,
    is_interrupted: AtomicBool,
}

struct Origin {
    store: Store,
    worker: Arc<str>,
    id: i64,
    /// Whether the worker has to stop.
    stop: watch::Receiver<bool>,
    saved_at: Mutex<Instant>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
struct Steps {
    done: Vec<String>,
    step: Option<String>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    cursor: Value,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Progress {
    /// The progress of the job that is running. Elsewhere it's a new one that is forgotten, so
    /// that jobs also work with `perform_now` and in tests.
    pub fn current() -> Progress {
        current::get()
            .unwrap_or_else(|| Progress(Arc::new(Run { attempt: 1, steps: Mutex::default(), origin: None, is_interrupted: false.into() })))
    }

    pub(super) fn new(store: Store, worker: Arc<str>, id: i64, attempt: u32, saved: Option<&str>, stop: watch::Receiver<bool>) -> Progress {
        let steps: Steps = saved.and_then(|saved| serde_json::from_str(saved).ok()).unwrap_or_default();
        let origin = Origin { store, worker, id, stop, saved_at: Instant::now().into() };
        Progress(Arc::new(Run { attempt, steps: steps.into(), origin: Some(origin), is_interrupted: false.into() }))
    }

    /// The how manieth attempt this is. The first one has the number 1.
    pub fn attempt(&self) -> u32 {
        self.0.attempt
    }

    /// Begin a step, which ends the one before. False if it was done by an earlier attempt.
    ///
    /// Like [`Progress::advance`] it fails when the worker has to stop. Pass that on with `?`, and
    /// the job goes on elsewhere.
    pub async fn step(&self, name: &str) -> Result<bool> {
        {
            let mut steps = lock(&self.0.steps);
            if steps.done.iter().any(|done| done == name) {
                return Ok(false);
            }
            if steps.step.as_deref() != Some(name) {
                let last = steps.step.replace(name.to_string());
                steps.done.extend(last);
                steps.cursor = Value::Null;
            }
        }
        self.save(Duration::ZERO).await?;
        Ok(true)
    }

    /// Where the current step has got to, if it has begun already.
    pub fn cursor<T: DeserializeOwned>(&self) -> Option<T> {
        let cursor = lock(&self.0.steps).cursor.clone();
        serde_json::from_value(cursor).ok()
    }

    /// Remember where the current step has got to. This is cheap: the database hears of it at
    /// most once a second, and in the end.
    pub async fn advance(&self, cursor: impl Serialize) -> Result<()> {
        let cursor = serde_json::to_value(cursor)?;
        lock(&self.0.steps).cursor = cursor;
        self.save(SAVE_EVERY).await
    }

    async fn save(&self, after: Duration) -> Result<()> {
        // Nobody else could go on with jobs in memory.
        let Some(Origin { store: Store::Database(database), worker, id, stop, saved_at }) = &self.0.origin else { return Ok(()) };
        if *stop.borrow() {
            self.0.is_interrupted.store(true, Ordering::Relaxed);
            return Err(Error::msg("interrupted, because the worker has to stop"));
        }
        if lock(saved_at).elapsed() >= after {
            database.save_progress(worker, *id, &self.to_json().unwrap_or_default()).await?;
            *lock(saved_at) = Instant::now();
        }
        Ok(())
    }

    pub(super) fn is_interrupted(&self) -> bool {
        self.0.is_interrupted.load(Ordering::Relaxed)
    }

    /// None if the job doesn't use this.
    pub(super) fn to_json(&self) -> Option<String> {
        let steps = lock(&self.0.steps);
        if *steps == Steps::default() { None } else { serde_json::to_string(&*steps).ok() }
    }
}
