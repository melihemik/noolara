//! What those who watch the app hear about a job.

use super::{AfterFailure, Retry};
use crate::app::App;
use crate::error::{Error, Result};
use crate::monitoring::{self, milliseconds};
use crate::support::current::{self, Statistics};
use serde_json::json;
use std::future::Future;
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

    /// Do a job that isn't in a queue. It's no failure if it's to be forgotten after its error.
    pub async fn of(self, app: &App, after_failure: AfterFailure, work: impl Future<Output = Result<()>>) -> Result<()> {
        match work.await {
            Err(error) if after_failure(&error, 1) == Retry::Discard => {
                log::warn!("{} is given up: {error}", self.job);
                self.end(app, "discarded", Some(&error));
                Ok(())
            }
            done => {
                self.end(app, if done.is_ok() { "done" } else { "failed" }, done.as_ref().err());
                done
            }
        }
    }
}
