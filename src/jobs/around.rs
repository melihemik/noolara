//! What is around all jobs: code of the application, and values of those who have enqueued them.

use super::JobSystem;
use crate::app::App;
use crate::error::{Error, Result};
use crate::routing::BoxFuture;
use crate::support::current;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use std::any::TypeId;
use std::sync::Arc;

/// A job that is about to be done, for
/// [`Application::around_jobs`](crate::app::Application::around_jobs).
#[derive(Debug, Clone)]
pub struct RunningJob {
    pub app: App,
    pub name: String,
    pub queue: String,
    /// Those that aren't in a queue have none.
    pub id: Option<i64>,
    /// The first one has the number 1.
    pub attempt: u32,
    /// The job as JSON.
    pub args: Value,
}

impl RunningJob {
    pub(super) fn new(app: &App, name: &str, queue: &str, id: Option<i64>, attempt: u32, arguments: &str) -> Self {
        let args = serde_json::from_str(arguments).unwrap_or_default();
        RunningJob { app: app.clone(), name: name.into(), queue: queue.into(), id, attempt, args }
    }
}

/// The job itself, with whatever else is around it: `next().await`.
pub type NextJob = Box<dyn FnOnce() -> BoxFuture<Result<()>> + Send>;

pub(crate) type JobMiddleware = Arc<dyn Fn(RunningJob, NextJob) -> BoxFuture<Result<()>> + Send + Sync>;

/// A type whose [current](crate::support::current) value goes along with jobs.
#[derive(Clone, Copy)]
pub(crate) struct Passed {
    pub id: TypeId,
    pub name: &'static str,
    get: fn() -> Option<serde_json::Result<Value>>,
    set: fn(Value) -> serde_json::Result<()>,
}

impl Passed {
    pub fn of<T: Clone + Serialize + DeserializeOwned + Send + 'static>() -> Self {
        let name = std::any::type_name::<T>();
        Passed {
            id: TypeId::of::<T>(),
            name: name.rsplit("::").next().unwrap_or(name),
            get: || current::get::<T>().map(serde_json::to_value),
            set: |value| serde_json::from_value::<T>(value).map(current::set),
        }
    }
}

impl JobSystem {
    /// The work, and everything that is around all jobs.
    pub(super) fn surrounded(&self, job: impl FnOnce() -> RunningJob, work: BoxFuture<Result<()>>) -> BoxFuture<Result<()>> {
        if self.around.is_empty() {
            return work;
        }
        let (job, itself): (_, NextJob) = (job(), Box::new(move || work));
        let all = self.around.iter().rev().fold(itself, |next, around| {
            let (around, job) = (around.clone(), job.clone());
            Box::new(move || around(job, next))
        });
        all()
    }

    /// The current values that go along with a job, as JSON.
    pub(super) fn values_here(&self) -> Result<Option<String>> {
        let mut values = Map::new();
        for passed in &self.passed {
            if let Some(value) = (passed.get)() {
                values.insert(passed.name.into(), value?);
            }
        }
        Ok((!values.is_empty()).then(|| Value::Object(values).to_string()))
    }

    /// Make those that a job has brought along the current ones.
    pub(super) fn set_values(&self, values: Option<&str>) -> Result<()> {
        let Some(values) = values.filter(|_| !self.passed.is_empty()) else { return Ok(()) };
        let mut values: Map<String, Value> = serde_json::from_str(values)?;
        for passed in &self.passed {
            if let Some(value) = values.remove(passed.name) {
                let problem = |e| Error::msg(format!("the current {} that it came with can't be read: {e}", passed.name));
                (passed.set)(value).map_err(problem)?;
            }
        }
        Ok(())
    }
}
