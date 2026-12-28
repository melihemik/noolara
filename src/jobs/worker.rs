//! Doing jobs, several at the same time, until there is a reason to stop.

use super::performance::Performance;
use super::progress::Progress;
use super::queue::{Claimed, NewJob, Outcome, Queues, Store};
use super::schedule::Schedule;
use super::{Job, JobSystem, Retry, RunningJob};
use crate::app::{App, AppInner};
use crate::error::{Error, Result, catch_panic};
use crate::monitoring::fault;
use crate::support::time::now;
use crate::support::{current, secure_random_hex};
use chrono::{DateTime, Utc};
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{interval, sleep, timeout};

/// How often old jobs are removed.
const CLEANING: Duration = Duration::from_secs(600);

/// A job that is enqueued again and again.
#[derive(Clone)]
pub(crate) struct Recurring {
    schedule: Schedule,
    job: NewJob,
}

impl Recurring {
    pub fn new<J: Job>(schedule: &str, job: &J) -> Result<Self> {
        let job = NewJob::from_job(job)?;
        let schedule = Schedule::parse(schedule).map_err(|problem| Error::Config(format!("recurring job {}: {problem}", job.name)))?;
        Ok(Recurring { schedule, job })
    }

    /// The same for all processes, and another one for each time.
    fn at(&self, time: DateTime<Utc>) -> NewJob {
        let digest = crate::security::sha256_hex(format!("{:?} {}", self.schedule, self.job.arguments).as_bytes());
        let occasion = format!("{} {} {}", self.job.name, &digest[..12], time.format("%Y-%m-%dT%H:%M:%SZ"));
        NewJob { run_at: time, occasion: Some(occasion), ..self.job.clone() }
    }
}

/// Settings of a worker. It doesn't keep the app alive.
#[derive(Clone)]
pub(super) struct Worker {
    pub app: Weak<AppInner>,
    pub name: Arc<str>,
    pub queues: Queues,
    /// How many jobs run at the same time.
    pub limit: usize,
    pub poll: Duration,
    /// How long running jobs have when the worker stops.
    pub patience: Duration,
    pub recurring: Arc<[Recurring]>,
    /// There are new jobs.
    pub wake: Arc<Notify>,
    pub stop: watch::Receiver<bool>,
}

/// A task that ends with its owner.
struct Background(JoinHandle<()>);

impl Background {
    fn spawn(work: impl Future<Output = ()> + Send + 'static) -> Self {
        Background(tokio::spawn(work))
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn told_to_stop(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|stop| *stop).await;
}

impl Worker {
    pub fn new_name() -> Arc<str> {
        format!("{}-{}", std::process::id(), secure_random_hex(4)).into()
    }

    /// Work until told to stop.
    pub async fn run(self) {
        let clock = Background::spawn(self.clone().keep_time());
        let (mut running, mut cleaning) = (JoinSet::new(), interval(CLEANING));
        let (mut stop, mut last_problem) = (self.stop.clone(), String::new());
        loop {
            let pause = match self.start_jobs(&mut running).await {
                Ok(pause) => {
                    last_problem.clear();
                    pause
                }
                Err(e) => {
                    // It wouldn't help to say the same over and over again.
                    let problem = e.to_string();
                    if problem != last_problem {
                        fault(App::upgrade(&self.app), "jobs", "Jobs can't be fetched", &e);
                    }
                    last_problem = problem;
                    self.poll.max(Duration::from_secs(5))
                }
            };
            let has_room = running.len() < self.limit;
            tokio::select! {
                _ = told_to_stop(&mut stop) => break,
                Some(_) = running.join_next() => {}
                _ = self.wake.notified(), if has_room => {}
                _ = sleep(pause), if has_room => {}
                _ = cleaning.tick() => self.clean().await,
            }
        }
        drop(clock);
        self.finish(running).await;
    }

    fn store(&self) -> Result<(App, Store)> {
        let app = App::upgrade(&self.app).ok_or_else(|| Error::msg("the app has ended"))?;
        let mut store = app.jobs().store()?;
        if let Store::Database(database) = &mut store {
            database.db = database.db.clone().quiet();
        }
        Ok((app, store))
    }

    async fn clean(&self) {
        if let Ok((app, Store::Database(database))) = self.store()
            && let Err(e) = database.clear_finished(false).await
        {
            fault(Some(app), "jobs", "Finished jobs can't be removed", &e);
        }
    }

    /// Start as many jobs as there is room for. Returns when to look for others.
    async fn start_jobs(&self, running: &mut JoinSet<()>) -> Result<Duration> {
        let (app, store) = self.store()?;
        let mut free = self.limit - running.len().min(self.limit);
        while free > 0 {
            let (jobs, may_be_more) = store.claim(&self.name, &self.queues, free).await?;
            free -= jobs.len();
            for job in jobs {
                running.spawn(perform(app.clone(), store.clone(), self.name.clone(), job, self.stop.clone()));
            }
            if !may_be_more {
                break;
            }
        }
        Ok(match store {
            // Whatever is new wakes the worker up, so there is no need to look for it.
            Store::Memory(memory) => {
                let next = memory.next_due().map(|time| (time - now()).to_std().unwrap_or_default());
                next.unwrap_or(Duration::MAX).clamp(Duration::from_millis(10), Duration::from_secs(60))
            }
            Store::Database(_) => self.poll,
        })
    }

    /// Let running jobs end, and leave the rest to other workers.
    async fn finish(&self, mut running: JoinSet<()>) {
        if !running.is_empty() {
            log::info!("Waiting for {} running jobs", running.len());
        }
        let is_memory = matches!(self.store(), Ok((_, Store::Memory(_))));
        let all = async {
            while running.join_next().await.is_some() {
                // There are no others who could do them.
                if is_memory {
                    let _ = self.start_jobs(&mut running).await;
                }
            }
        };
        if timeout(self.patience, all).await.is_ok() {
            return;
        }
        log::warn!("{} jobs didn't end in time", running.len());
        // It takes until they wait for something, which may be never.
        let _ = timeout(Duration::from_secs(1), running.shutdown()).await;
        if let Ok((app, Store::Database(database))) = self.store()
            && let Err(e) = database.release(&self.name).await
        {
            fault(Some(app), "jobs", "Jobs can't be left to others before a few minutes have passed", &e);
        }
    }

    /// Enqueue recurring jobs when it's time.
    async fn keep_time(mut self) {
        let Some(zone) = App::upgrade(&self.app).map(|app| app.config().time_zone) else { return };
        let mut next: Vec<Option<DateTime<Utc>>> = self.recurring.iter().map(|recurring| recurring.schedule.after(now(), zone)).collect();
        while let Some(soonest) = next.iter().flatten().min() {
            // Not longer, because the clock may be changed.
            let wait = (*soonest - now()).to_std().unwrap_or_default().min(Duration::from_secs(60));
            tokio::select! {
                _ = told_to_stop(&mut self.stop) => return,
                _ = sleep(wait) => {}
            }
            let Some(app) = App::upgrade(&self.app) else { return };
            for (recurring, next) in self.recurring.iter().zip(&mut next) {
                let Some(time) = next.filter(|time| *time <= now()) else { continue };
                *next = recurring.schedule.after(now(), zone);
                if let Err(e) = app.jobs().push(vec![recurring.at(time)]).await {
                    fault(Some(app.clone()), "jobs", format!("The recurring job {} can't be enqueued", recurring.job.name), &e);
                }
            }
        }
    }
}

/// Do a job, and write down how it went.
async fn perform(app: App, store: Store, worker: Arc<str>, job: Claimed, stop: watch::Receiver<bool>) {
    let _heartbeat = match store.clone() {
        Store::Memory(_) => None,
        // Apart from the job, which may keep its thread busy.
        Store::Database(database) => Some(Background::spawn(database.keep(worker.clone(), job.id))),
    };
    let label = format!("{} #{}", job.name, job.id);
    let progress = Progress::new(store.clone(), worker.clone(), job.id, job.attempt, job.progress.as_deref(), stop);
    let work = async {
        current::set(progress.clone());
        let performance = Performance::begin(&job.name, Some(job.id), &job.queue, job.attempt).is_context();
        let started = Instant::now();
        log::info!("Performing {label}{}", if job.attempt > 1 { format!(", attempt {}", job.attempt) } else { String::new() });
        let (outcome, error) = attempt(&app, &job, &progress).await;
        match &outcome {
            Outcome::Done => log::info!("Performed {label} in {}", current::summary(started.elapsed())),
            Outcome::Discarded(error) => log::warn!("{label} is given up: {error}"),
            Outcome::Retry { at, error } => {
                log::warn!("{label} failed: {error}\nIt will be tried again at {}", at.format("%Y-%m-%d %H:%M:%S UTC"))
            }
            Outcome::Failed(error) => log::error!("{label} failed for good after {}: {error}", attempts(job.attempt)),
            Outcome::Interrupted => log::info!("{label} is interrupted and will go on later"),
        }
        if let (Outcome::Failed(_), Some(error)) = (&outcome, &error) {
            app.report(error, "jobs");
        }
        performance.end(&app, outcome.name(), error.as_ref());
        outcome
    };
    let outcome = app.scope_for(Some(label.as_str().into()), job.region.clone(), work).await;
    let kept = progress.to_json().filter(|_| !matches!(outcome, Outcome::Done | Outcome::Discarded(_)));
    // If the database is away for a moment, a job that is done would be done again.
    let mut pause = Duration::from_millis(100);
    while let Err(e) = store.finish(&worker, &job, outcome.clone(), kept.clone()).await {
        if pause > Duration::from_secs(5) {
            return fault(Some(app), "jobs", format!("The outcome of {label} can't be saved, so it will run again"), &e);
        }
        sleep(pause).await;
        pause *= 3;
    }
}

fn attempts(count: u32) -> String {
    if count == 1 { "1 attempt".into() } else { format!("{count} attempts") }
}

/// How it went, and what went wrong.
async fn attempt(app: &App, job: &Claimed, progress: &Progress) -> (Outcome, Option<Error>) {
    let failed = |error: Error| (Outcome::Failed(error.to_string()), Some(error));
    let known = match app.jobs().job_type(&job.name) {
        Ok(known) => known,
        Err(e) => return failed(e),
    };
    let work = match (known.perform)(app.clone(), &job.arguments) {
        Ok(work) => work,
        Err(e) => return failed(Error::msg(format!("its arguments can't be read: {e}"))),
    };
    let work = async {
        if job.was_lost && job.attempt > known.max_attempts {
            return failed(Error::msg("the process that ran it has vanished every time"));
        }
        if let Err(e) = app.jobs().set_values(job.values.as_deref()) {
            return failed(e);
        }
        let running = || RunningJob::new(app, &job.name, &job.queue, Some(job.id), job.attempt, &job.arguments);
        match catch_panic(async { app.jobs().surrounded(running, work).await }).await {
            Ok(()) => (Outcome::Done, None),
            Err(_) if progress.is_interrupted() => (Outcome::Interrupted, None),
            Err(error) => {
                let retry = catch_unwind(AssertUnwindSafe(|| (known.after_failure)(&error, job.attempt)));
                (retry.unwrap_or(Retry::Never).outcome(&error), Some(error))
            }
        }
    };
    let (outcome, error) = work.await;
    if let (Outcome::Failed(_) | Outcome::Discarded(_), Some(error)) = (&outcome, &error) {
        known.give_up(app, &job.name, &job.arguments, error).await;
    }
    (outcome, error)
}

impl JobSystem {
    /// Do all jobs that are due, one after the other, and those that they enqueue. Returns how
    /// many there were. For tests and scripts.
    pub async fn work_off(&self) -> Result<usize> {
        let (app, store, worker, queues) = (self.app()?, self.store()?, Worker::new_name(), Queues(self.settings.queues.clone()));
        let ((_, never), mut count) = (watch::channel(false), 0);
        loop {
            let (jobs, may_be_more) = store.claim(&worker, &queues, 1).await?;
            if jobs.is_empty() && !may_be_more {
                return Ok(count);
            }
            for job in jobs {
                perform(app.clone(), store.clone(), worker.clone(), job, never.clone()).await;
                count += 1;
            }
        }
    }
}
