//! What waits in a queue, wherever that is.

use super::database::Database;
use super::memory::Memory;
use crate::error::{Error, Result};
use crate::support::current::Region;
use chrono::{DateTime, Utc};
use serde::de::DeserializeOwned;
use std::fmt::{self, Display};
use std::sync::Arc;

/// A job on its way into a queue.
#[derive(Debug, Clone)]
pub(crate) struct NewJob {
    pub name: String,
    pub queue: String,
    pub priority: i32,
    /// The job as JSON.
    pub arguments: String,
    pub run_at: DateTime<Utc>,
    /// The language and time zone of whoever has enqueued it.
    pub region: Option<Region>,
    /// Other values that were the current ones there, as JSON.
    pub values: Option<String>,
    /// A key, and how many jobs that have it may run at the same time.
    pub limit: Option<(String, u32)>,
    /// Which time of a recurring job this is, so that several processes don't enqueue it twice.
    pub occasion: Option<String>,
}

/// A job that a worker is about to do.
#[derive(Debug, Clone)]
pub(super) struct Claimed {
    pub id: i64,
    pub name: String,
    pub queue: String,
    pub arguments: String,
    pub region: Option<Region>,
    pub values: Option<String>,
    /// Counts this one.
    pub attempt: u32,
    pub progress: Option<String>,
    /// Whether another process had it before and vanished.
    pub was_lost: bool,
    pub is_recurring: bool,
}

/// How it went.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Outcome {
    Done,
    /// It failed, but nobody cares.
    Discarded(String),
    Retry {
        at: DateTime<Utc>,
        error: String,
    },
    Failed(String),
    /// The worker has to stop. Another one takes the job as if nothing had happened.
    Interrupted,
}

impl Outcome {
    pub fn name(&self) -> &'static str {
        match self {
            Outcome::Done => "done",
            Outcome::Discarded(_) => "discarded",
            Outcome::Retry { .. } => "retry",
            Outcome::Failed(_) => "failed",
            Outcome::Interrupted => "interrupted",
        }
    }
}

/// How many jobs there are.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JobStats {
    /// Waiting for a worker.
    pub ready: u64,
    /// Meant for later, also because an attempt has failed.
    pub scheduled: u64,
    pub running: u64,
    pub failed: u64,
    /// Those that are still kept (`jobs.keep_finished_hours`).
    pub finished: u64,
}

impl Display for JobStats {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let JobStats { ready, scheduled, running, failed, finished } = self;
        write!(f, "ready:     {ready}\nscheduled: {scheduled}\nrunning:   {running}\nfailed:    {failed}\nfinished:  {finished}")
    }
}

/// A job that isn't tried again on its own.
#[derive(Debug, Clone, PartialEq)]
pub struct FailedJob {
    pub id: i64,
    pub name: String,
    pub queue: String,
    /// The job as JSON.
    pub arguments: String,
    pub attempts: u32,
    /// What went wrong the last time.
    pub error: String,
    pub failed_at: DateTime<Utc>,
}

/// A job that was enqueued in a test.
#[derive(Debug, Clone, PartialEq)]
pub struct EnqueuedJob {
    pub name: String,
    pub queue: String,
    pub priority: i32,
    pub args: serde_json::Value,
    /// When it's meant to run, if not at once.
    pub run_at: Option<DateTime<Utc>>,
}

impl EnqueuedJob {
    pub(super) fn new(job: NewJob, now: DateTime<Utc>) -> Self {
        let NewJob { name, queue, priority, arguments, run_at, .. } = job;
        let args = serde_json::from_str(&arguments).unwrap_or_default();
        EnqueuedJob { name, queue, priority, args, run_at: Some(run_at).filter(|at| *at > now) }
    }

    pub(super) fn to_job<J: DeserializeOwned>(&self) -> Result<J> {
        Ok(serde_json::from_value(self.args.clone())?)
    }
}

/// The queues that a worker looks after, the most important first: `["urgent", "mail*", "*"]`.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Queues(pub Vec<String>);

impl Queues {
    /// The position of the first name that fits. None if this queue is up to other workers.
    pub fn rank(&self, queue: &str) -> Option<usize> {
        if self.0.is_empty() {
            return Some(0);
        }
        self.0.iter().position(|name| name.strip_suffix('*').map_or(name == queue, |prefix| queue.starts_with(prefix)))
    }
}

/// Where the jobs of an app wait.
#[derive(Clone)]
pub(super) enum Store {
    Memory(Arc<Memory>),
    Database(Database),
}

impl Store {
    /// Up to `limit` jobs that are due, and whether there may be more.
    pub async fn claim(&self, worker: &str, queues: &Queues, limit: usize) -> Result<(Vec<Claimed>, bool)> {
        match self {
            Store::Memory(memory) => Ok((memory.claim(queues, limit), false)),
            Store::Database(database) => database.claim(worker, queues, limit).await,
        }
    }

    pub async fn finish(&self, worker: &str, job: &Claimed, outcome: Outcome, progress: Option<String>) -> Result<()> {
        match self {
            Store::Memory(memory) => {
                memory.finish(job.id, outcome, progress);
                Ok(())
            }
            Store::Database(database) => database.finish(worker, job, outcome, progress).await,
        }
    }

    pub async fn stats(&self) -> Result<JobStats> {
        match self {
            Store::Memory(memory) => Ok(memory.stats()),
            Store::Database(database) => database.stats().await,
        }
    }

    /// The newest first.
    pub async fn failed(&self) -> Result<Vec<FailedJob>> {
        match self {
            Store::Memory(memory) => Ok(memory.failed()),
            Store::Database(database) => database.failed().await,
        }
    }

    /// Try failed jobs again, or forget them.
    pub async fn resolve_failed(&self, id: Option<i64>, again: bool) -> Result<u64> {
        let count = match self {
            Store::Memory(memory) => memory.resolve_failed(id, again),
            Store::Database(database) => database.resolve_failed(id, again).await?,
        };
        match id {
            Some(id) if count == 0 => Err(Error::RecordNotFound(format!("failed job with 'id'={id}"))),
            _ => Ok(count),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queues_by_importance() {
        let queues = Queues(["urgent", "mail*", "low"].map(String::from).to_vec());
        let ranks = ["urgent", "mailers", "mail", "low", "lower"].map(|queue| queues.rank(queue));
        assert_eq!(ranks, [Some(0), Some(1), Some(1), Some(2), None]);
        assert_eq!(Queues(vec!["a".into(), "*".into()]).rank("b"), Some(1));
        assert_eq!(Queues::default().rank("b"), Some(0));
    }
}
