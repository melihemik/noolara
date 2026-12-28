//! Putting jobs into a queue.

use super::performance::Performance;
use super::queue::NewJob;
use super::{Adapter, Job, JobSystem};
use crate::app::App;
use crate::error::Result;
use crate::record::boxed;
use crate::support::time::now;
use crate::support::{current, lock};
use chrono::{DateTime, Duration, Utc};

/// Options for jobs that are about to be enqueued (`WelcomeJob.set(wait: 5.minutes, queue: :low)`).
///
/// ```no_run
/// # use noolara::prelude::*;
/// # #[derive(Serialize, Deserialize)]
/// # struct ReminderJob { user_id: i64 }
/// # impl Job for ReminderJob { async fn perform(self, _: App) -> noolara::Result<()> { Ok(()) } }
/// # async fn f(app: App) -> noolara::Result<()> {
/// app.jobs().wait(5.minutes()).perform_later(ReminderJob { user_id: 1 }).await?;
/// app.jobs().queue("low").priority(20).perform_all_later((1..100).map(|user_id| ReminderJob { user_id })).await?;
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct Enqueue<'a> {
    jobs: &'a JobSystem,
    run_at: Option<DateTime<Utc>>,
    queue: Option<String>,
    priority: Option<i32>,
}

impl JobSystem {
    fn set(&self) -> Enqueue<'_> {
        Enqueue { jobs: self, run_at: None, queue: None, priority: None }
    }

    /// Not before this time has passed.
    pub fn wait(&self, time: Duration) -> Enqueue<'_> {
        self.set().wait(time)
    }

    /// Not before this time.
    pub fn wait_until(&self, time: DateTime<Utc>) -> Enqueue<'_> {
        self.set().wait_until(time)
    }

    /// In another queue than [`Job::queue`].
    pub fn queue(&self, name: &str) -> Enqueue<'_> {
        self.set().queue(name)
    }

    /// With another priority than [`Job::priority`].
    pub fn priority(&self, priority: i32) -> Enqueue<'_> {
        self.set().priority(priority)
    }

    /// Do a job in the background.
    pub async fn perform_later<J: Job>(&self, job: J) -> Result<()> {
        self.set().perform_later(job).await
    }

    /// Enqueue many jobs with few statements, or those that [`Job::before_enqueue`] doesn't keep out.
    pub async fn perform_all_later<J: Job>(&self, jobs: impl IntoIterator<Item = J>) -> Result<()> {
        self.set().perform_all_later(jobs).await
    }

    /// `set(wait: 5.minutes).perform_later`.
    pub async fn perform_in<J: Job>(&self, wait: Duration, job: J) -> Result<()> {
        self.wait(wait).perform_later(job).await
    }

    /// `set(wait_until: time).perform_later`.
    pub async fn perform_at<J: Job>(&self, at: DateTime<Utc>, job: J) -> Result<()> {
        self.wait_until(at).perform_later(job).await
    }
}

impl Enqueue<'_> {
    pub fn wait(self, time: Duration) -> Self {
        self.wait_until(now() + time)
    }

    pub fn wait_until(mut self, time: DateTime<Utc>) -> Self {
        self.run_at = Some(time);
        self
    }

    pub fn queue(mut self, name: &str) -> Self {
        self.queue = Some(name.to_string());
        self
    }

    pub fn priority(mut self, priority: i32) -> Self {
        self.priority = Some(priority);
        self
    }

    pub async fn perform_later<J: Job>(self, job: J) -> Result<()> {
        self.perform_all_later([job]).await
    }

    pub async fn perform_all_later<J: Job>(self, jobs: impl IntoIterator<Item = J>) -> Result<()> {
        let (app, jobs) = (self.jobs.app()?, jobs.into_iter().collect::<Vec<J>>());
        let mut wanted = Vec::with_capacity(jobs.len());
        for mut job in jobs {
            if job.before_enqueue(&app).await? {
                wanted.push(job);
            }
        }
        if self.jobs.adapter() == Adapter::Inline {
            for job in wanted {
                job.after_enqueue(&app).await?;
                self.perform_inline(&app, job).await?;
            }
            return Ok(());
        }
        super::register::<J>(&mut lock(&self.jobs.types))?;
        let values = self.jobs.values_here()?;
        let new = |job: &J| {
            let mut new = NewJob::from_job(job)?;
            new.run_at = self.run_at.unwrap_or(new.run_at);
            new.queue = self.queue.clone().unwrap_or(new.queue);
            new.priority = self.priority.unwrap_or(new.priority);
            new.values = values.clone();
            Ok(new)
        };
        let new = wanted.iter().map(new).collect::<Result<Vec<NewJob>>>()?;
        if !new.is_empty() {
            boxed(self.jobs.push(new)).await?;
        }
        for job in &wanted {
            job.after_enqueue(&app).await?;
        }
        Ok(())
    }

    /// Within a transaction, wait for its end like the other adapters.
    async fn perform_inline<J: Job>(&self, app: &App, job: J) -> Result<()> {
        let (region, values) = (current::region(), self.jobs.values_here()?);
        let (name, queue) = (J::job_name(), self.queue.clone().unwrap_or_else(|| J::queue().into()));
        let work = {
            let app = app.clone();
            boxed(async move {
                let work = async {
                    app.jobs().set_values(values.as_deref())?;
                    Performance::begin(&name, None, &queue, 1).is_context().of_job(&app, job).await
                };
                app.scope_for(current::id(), Some(region), work).await
            })
        };
        match app.database() {
            Some(db) => db.after_commit(|_| work).await,
            None => work.await,
        }
    }
}
