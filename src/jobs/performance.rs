//! What those who watch the app hear about a job.

use super::{Job, JobType, Retry, RunningJob};
use crate::app::App;
use crate::error::{Error, Result};
use crate::monitoring::{self, milliseconds};
use crate::routing::BoxFuture;
use crate::support::current::{self, Statistics};
use serde_json::json;
use std::time::Instant;

pub(super) struct Performance<'a> {
    job: &'a str,
    /// Those that never were in a queue have none.
    id: Option<i64>,
    queue: &'a str,
    attempt: u32,
    started: Instant,
    before: Statistics,
}

impl<'a> Performance<'a> {
    pub fn begin(job: &'a str, id: Option<i64>, queue: &'a str, attempt: u32) -> Self {
        Performance { job, id, queue, attempt, started: Instant::now(), before: current::statistics() }
    }

    /// Whatever happens from now on is a part of it.
    pub fn is_context(self) -> Self {
        let about = [("job", self.job.into()), ("job_id", self.id.into()), ("queue", self.queue.into()), ("attempt", self.attempt.into())];
        about.into_iter().for_each(|(key, value)| current::add_context(key, value));
        self
    }

    pub fn end(self, app: &App, outcome: &str, error: Option<&Error>) {
        let Performance { job, id, queue, attempt, started, before } = self;
        monitoring::publish_in(app, "perform.jobs", started, error, || {
            let done = current::statistics();
            json!({
                "job": job,
                "id": id,
                "queue": queue,
                "attempt": attempt,
                "outcome": outcome,
                "queries": done.queries - before.queries,
                "query_time": milliseconds(done.query_time - before.query_time),
            })
        });
    }

    /// Do a job that isn't in a queue.
    pub async fn of_job<J: Job>(self, app: &App, job: J) -> Result<()> {
        // For whoever wants to know more about it. The job itself doesn't need it here.
        let arguments = serde_json::to_string(&job).unwrap_or_default();
        self.of(app, &JobType::of::<J>(), &arguments, Box::pin(job.perform(app.clone()))).await
    }

    /// The same if there is only the JSON. It's no failure if it's to be forgotten after its error.
    pub async fn of(self, app: &App, known: &JobType, arguments: &str, work: BoxFuture<Result<()>>) -> Result<()> {
        let running = || RunningJob::new(app, self.job, self.queue, self.id, self.attempt, arguments);
        let done = app.jobs().surrounded(running, work).await;
        let retry = done.as_ref().err().map(|error| (error, (known.after_failure)(error, self.attempt)));
        if let Some((error, Retry::Never | Retry::Discard)) = retry {
            known.give_up(app, self.job, arguments, error).await;
        }
        if let Some((error, Retry::Discard)) = retry {
            log::warn!("{} is given up: {error}", self.job);
            self.end(app, "discarded", Some(error));
            return Ok(());
        }
        self.end(app, if done.is_ok() { "done" } else { "failed" }, done.as_ref().err());
        done
    }
}
