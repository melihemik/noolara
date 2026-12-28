//! Background jobs (`ActiveJob` and `Solid Queue`): work that visitors don't have to wait for.
//!
//! ```no_run
//! use noolara::prelude::*;
//!
//! #[derive(Serialize, Deserialize)]
//! struct WelcomeJob { user_id: i64 }
//!
//! impl Job for WelcomeJob {
//!     async fn perform(self, app: App) -> noolara::Result<()> {
//!         log::info!("a warm welcome to user {}", self.user_id);
//!         Ok(())
//!     }
//! }
//!
//! async fn create(c: Context) -> noolara::Result<Response> {
//!     WelcomeJob { user_id: 1 }.perform_later().await?;
//!     c.app().jobs().wait(1.days()).priority(10).perform_later(WelcomeJob { user_id: 1 }).await?;
//!     Ok(c.redirect_to("/"))
//! }
//!
//! fn application() -> noolara::Result<Application> {
//!     Ok(Application::new()?.job::<WelcomeJob>().recurring("every monday at 9am", WelcomeJob { user_id: 1 }))
//! }
//! ```
//!
//! Where jobs wait depends on `jobs.adapter` in the settings:
//!
//! - `async`: in the memory of the process, which does them itself. Those that aren't done when
//!   it ends are lost.
//! - `database`: in the table `noolara_jobs`. The web server does them, and so do other processes
//!   that run `cargo run -- jobs:work`.
//! - `inline`: nowhere. `perform_later` does them at once.
//! - `test`: in a list that tests can look at, see [`JobSystem::enqueued`].
//!
//! Jobs that are enqueued in a transaction don't run before it is committed, and not at all if it
//! is rolled back. They run in the language of the request.
//!
//! A job that fails is tried again after some time, which gets longer with each attempt, see
//! [`Job::after_failure`]. If a process vanishes, others do its jobs once more. So it can happen
//! that a job runs twice, and it shouldn't matter. Long ones can go on where they have stopped,
//! see [`Progress`].
//!
//! # Callbacks
//!
//! [`Job::before_enqueue`] and [`Job::after_enqueue`] surround the way into a queue, and
//! [`Job::after_discard`] is for jobs that are given up. What happens before and after the work of
//! one job is best said in `perform`. For what all jobs have in common, as in an `ApplicationJob`,
//! there is [`Application::around_jobs`](crate::app::Application::around_jobs), and
//! [`Application::pass_to_jobs`](crate::app::Application::pass_to_jobs) gives them what the request
//! knew, such as the account that it was for.

mod around;
mod database;
mod enqueue;
mod memory;
mod performance;
mod progress;
mod queue;
mod schedule;
mod worker;

pub(crate) use around::{JobMiddleware, Passed};
pub use around::{NextJob, RunningJob};
pub use database::migrations;
pub use enqueue::Enqueue;
pub use progress::Progress;
pub use queue::{EnqueuedJob, FailedJob, JobStats};
pub(crate) use worker::Recurring;

use crate::app::{App, AppInner};
use crate::config::{Config, JobsConfig};
use crate::error::{Error, Result, catch_panic};
use crate::monitoring::{self, fault};
use crate::record;
use crate::routing::BoxFuture;
use crate::support::time::now;
use crate::support::{current, lock};
use chrono::{DateTime, Duration, Utc};
use database::Database;
use memory::Memory;
use performance::Performance;
use queue::{NewJob, Outcome, Queues, Store};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::any::TypeId;
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, Weak};
use std::time::Instant;
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;
use worker::Worker;

/// A background job. Its fields are what it needs to know, and they are stored as JSON.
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

    /// Jobs with a smaller number are done first (`queue_with_priority`).
    fn priority() -> i32 {
        0
    }

    /// How often to try before giving up.
    fn max_attempts() -> u32 {
        5
    }

    /// What to do when an attempt has failed (`retry_on` and `discard_on`). The first one has the
    /// number 1.
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # use noolara::jobs::Retry;
    /// # #[derive(Serialize, Deserialize)]
    /// # struct ReminderJob { user_id: i64 }
    /// # impl Job for ReminderJob {
    /// # async fn perform(self, app: App) -> noolara::Result<()> { Ok(()) }
    /// fn after_failure(error: &Error, attempt: u32) -> Retry {
    ///     match error {
    ///         // Whoever isn't there anymore needs no reminder.
    ///         Error::RecordNotFound(_) => Retry::Discard,
    ///         _ if attempt < 3 => Retry::In(10.minutes()),
    ///         _ => Retry::Never,
    ///     }
    /// }
    /// # }
    /// ```
    fn after_failure(_error: &Error, attempt: u32) -> Retry {
        if attempt < Self::max_attempts() { Retry::later(attempt) } else { Retry::Never }
    }

    /// Of all jobs of this type that have the same key, only [`Job::concurrency`] run at the same
    /// time, whichever process they are in (`limits_concurrency`). The others wait.
    fn concurrency_key(&self) -> Option<String> {
        None
    }

    fn concurrency() -> u32 {
        1
    }

    fn perform(self, app: App) -> impl Future<Output = Result<()>> + Send;

    /// Before the job goes into a queue (`before_enqueue`). It can still change, and `false` keeps it
    /// out. So does an error, which goes to whoever wanted the job.
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # #[derive(Model, Clone, Default)]
    /// # struct User { id: Id, wants_news: bool }
    /// # impl Model for User {}
    /// # #[derive(Serialize, Deserialize)]
    /// # struct NewsletterJob { user_id: i64 }
    /// # impl Job for NewsletterJob {
    /// # async fn perform(self, app: App) -> noolara::Result<()> { Ok(()) }
    /// async fn before_enqueue(&mut self, app: &App) -> noolara::Result<bool> {
    ///     Ok(User::find(app.db()?, self.user_id).await?.wants_news)
    /// }
    /// # }
    /// ```
    ///
    /// Only jobs that code enqueues are asked, but no [recurring](crate::app::Application::recurring)
    /// ones.
    fn before_enqueue(&mut self, _app: &App) -> impl Future<Output = Result<bool>> + Send {
        async { Ok(true) }
    }

    /// After the job went into a queue (`after_enqueue`), also if that depends on a transaction which
    /// may still be rolled back.
    fn after_enqueue(&self, _app: &App) -> impl Future<Output = Result<()>> + Send {
        async { Ok(()) }
    }

    /// When the job is given up (`after_discard`): the last attempt has failed, or
    /// [`Job::after_failure`] said that it's to be forgotten.
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # #[derive(Model, Clone, Default)]
    /// # struct Import { id: Id, problem: Option<String> }
    /// # impl Model for Import {}
    /// # #[derive(Serialize, Deserialize)]
    /// # struct ImportJob { import_id: i64 }
    /// # impl Job for ImportJob {
    /// # async fn perform(self, app: App) -> noolara::Result<()> { Ok(()) }
    /// async fn after_discard(self, app: App, error: &Error) -> noolara::Result<()> {
    ///     let mut import = Import::find(app.db()?, self.import_id).await?;
    ///     import.problem = Some(error.to_string());
    ///     import.save(app.db()?).await
    /// }
    /// # }
    /// ```
    fn after_discard(self, _app: App, _error: &Error) -> impl Future<Output = Result<()>> + Send {
        async { Ok(()) }
    }

    /// Enqueue the job of the app that is running, see [`App::current`].
    fn perform_later(self) -> impl Future<Output = Result<()>> + Send {
        async move {
            let app = App::current()?;
            app.jobs().perform_later(self).await
        }
    }

    /// The same after some time: `ReminderJob { id }.perform_in(2.days()).await?`.
    fn perform_in(self, wait: Duration) -> impl Future<Output = Result<()>> + Send {
        async move {
            let app = App::current()?;
            app.jobs().perform_in(wait, self).await
        }
    }

    /// The same at a certain time, or at once if that is over.
    fn perform_at(self, at: DateTime<Utc>) -> impl Future<Output = Result<()>> + Send {
        async move {
            let app = App::current()?;
            app.jobs().perform_at(at, self).await
        }
    }
}

/// What becomes of a job that has failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retry {
    /// Try it again after this time.
    In(Duration),
    /// Keep it with its error. `cargo run -- jobs:retry` tries it again.
    Never,
    /// Forget it.
    Discard,
}

impl Retry {
    /// After 3 seconds, 18, 83, 258 and so on (`:polynomially_longer`). Jobs that have failed
    /// together aren't tried again at the very same time.
    pub fn later(attempt: u32) -> Retry {
        let seconds = (attempt as f64).powi(4) + 2.0;
        let seconds = seconds * (1.0 + 0.15 * rand::random::<f64>());
        Retry::In(Duration::milliseconds((seconds.min(86_400.0) * 1000.0) as i64))
    }

    fn outcome(self, error: &Error) -> Outcome {
        let error = error.to_string();
        match self {
            Retry::In(wait) => Outcome::Retry { at: now() + wait, error },
            Retry::Never => Outcome::Failed(error),
            Retry::Discard => Outcome::Discarded(error),
        }
    }
}

/// What can be done with a job of which there is only the JSON. It fails if that can't be read.
#[derive(Clone, Copy)]
struct JobType {
    id: TypeId,
    perform: fn(App, &str) -> Result<BoxFuture<Result<()>>>,
    after_failure: fn(&Error, u32) -> Retry,
    after_discard: for<'a> fn(App, &str, &'a Error) -> Result<record::BoxFuture<'a, Result<()>>>,
    max_attempts: u32,
}

impl JobType {
    fn of<J: Job>() -> Self {
        JobType {
            id: TypeId::of::<J>(),
            perform: |app, arguments| {
                let job: J = serde_json::from_str(arguments)?;
                Ok(Box::pin(job.perform(app)))
            },
            after_failure: J::after_failure,
            after_discard: |app, arguments, error| {
                let job: J = serde_json::from_str(arguments)?;
                Ok(Box::pin(job.after_discard(app, error)))
            },
            max_attempts: J::max_attempts(),
        }
    }

    /// Tell the job that nobody is going to try it again.
    async fn give_up(&self, app: &App, name: &str, arguments: &str, error: &Error) {
        let told = match (self.after_discard)(app.clone(), arguments, error) {
            Ok(work) => catch_panic(work).await,
            Err(e) => Err(e),
        };
        if let Err(e) = told {
            fault(Some(app.clone()), "jobs", format!("{name} is given up, and `after_discard` has failed as well"), &e);
        }
    }
}

/// What an application says about its jobs.
pub(crate) struct JobRegistry {
    /// By name.
    types: HashMap<String, JobType>,
    pub recurring: Vec<Recurring>,
    /// The first one is outermost.
    pub around: Vec<JobMiddleware>,
    passed: Vec<Passed>,
}

impl JobRegistry {
    /// With the jobs of the framework. Another process than the one that enqueues them has to know
    /// them as well.
    pub fn new() -> Self {
        let mut registry = JobRegistry { types: HashMap::new(), recurring: Vec::new(), around: Vec::new(), passed: Vec::new() };
        let own = registry
            .register::<crate::mailer::DeliverMailJob>()
            .and_then(|()| crate::storage::register_jobs(&mut registry))
            .and_then(|()| crate::mailbox::jobs::register(&mut registry));
        own.expect("their names are different");
        registry
    }

    pub fn register<J: Job>(&mut self) -> Result<()> {
        register::<J>(&mut self.types)
    }

    /// Give the current value of this type to jobs.
    pub fn pass(&mut self, new: Passed) -> Result<()> {
        match self.passed.iter().find(|passed| passed.name == new.name) {
            Some(known) if known.id == new.id => {}
            Some(_) => return Err(Error::Config(format!("jobs can't get values of two types that are both called {}", new.name))),
            None => self.passed.push(new),
        }
        Ok(())
    }
}

fn register<J: Job>(types: &mut HashMap<String, JobType>) -> Result<()> {
    let (new, name) = (JobType::of::<J>(), J::job_name());
    match types.get(&name) {
        Some(known) if known.id == new.id => {}
        Some(_) => {
            return Err(Error::Config(format!("there are two job types with the name {name}. Give one of them another `job_name`")));
        }
        None => {
            types.insert(name, new);
        }
    }
    Ok(())
}

/// Where jobs wait, see [the module](self).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Adapter {
    #[default]
    Async,
    #[serde(alias = "db", alias = "solid_queue")]
    Database,
    Inline,
    Test,
}

/// The jobs of an app: `app.jobs()`.
pub struct JobSystem {
    adapter: Mutex<Adapter>,
    settings: JobsConfig,
    types: Mutex<HashMap<String, JobType>>,
    recurring: Arc<[Recurring]>,
    around: Vec<JobMiddleware>,
    passed: Vec<Passed>,
    app: Weak<AppInner>,
    memory: Arc<Memory>,
    worker: Mutex<Option<JoinHandle<()>>>,
    /// Tells the worker about new jobs.
    wake: Arc<Notify>,
    stop: watch::Sender<bool>,
}

impl JobSystem {
    pub(crate) fn new(config: &Config, registry: JobRegistry, app: Weak<AppInner>) -> Self {
        JobSystem {
            adapter: Mutex::new(config.jobs.adapter),
            settings: config.jobs.clone(),
            types: Mutex::new(registry.types),
            recurring: registry.recurring.into(),
            around: registry.around,
            passed: registry.passed,
            app,
            memory: Arc::default(),
            worker: Mutex::new(None),
            wake: Arc::default(),
            stop: watch::Sender::new(false),
        }
    }

    fn app(&self) -> Result<App> {
        App::upgrade(&self.app).ok_or_else(|| Error::msg("the app of these jobs has ended"))
    }

    pub fn adapter(&self) -> Adapter {
        *lock(&self.adapter)
    }

    /// Switch adapters at runtime (e.g. `Inline` in a test).
    pub fn set_adapter(&self, adapter: Adapter) {
        *lock(&self.adapter) = adapter;
    }

    /// The names of all known job types.
    pub fn registered(&self) -> Vec<String> {
        let mut names: Vec<String> = lock(&self.types).keys().cloned().collect();
        names.sort();
        names
    }

    fn job_type(&self, name: &str) -> Result<JobType> {
        let known = lock(&self.types).get(name).copied();
        known.ok_or_else(|| Error::msg(format!("there is no job type {name}. Add it with `Application::job`")))
    }

    fn store(&self) -> Result<Store> {
        if self.adapter() != Adapter::Database {
            return Ok(Store::Memory(self.memory.clone()));
        }
        let app = self.app()?;
        let missing = |_| Error::Config("jobs.adapter = \"database\" needs a database".into());
        let db = app.databases().get(self.settings.database.as_deref()).map_err(missing)?.clone();
        Ok(Store::Database(Database { db, keep_finished: Duration::hours(self.settings.keep_finished_hours.into()) }))
    }

    /// Do a job now, and wait for it. If it fails, this does as well, unless
    /// [`Job::after_failure`] says that it's to be [forgotten](Retry::Discard).
    pub async fn perform_now<J: Job>(&self, job: J) -> Result<()> {
        let (app, name) = (&self.app()?, J::job_name());
        app.ensure_scope(async { Performance::begin(&name, None, J::queue(), 1).of_job(app, job).await }).await
    }

    async fn push(&self, jobs: Vec<NewJob>) -> Result<()> {
        let (app, wake) = (self.app()?, self.wake.clone());
        for job in &jobs {
            let later = if job.run_at > now() { format!(" for {}", job.run_at.format("%Y-%m-%d %H:%M:%S UTC")) } else { String::new() };
            log::info!("Enqueued {} in the queue {}{later}", job.name, job.queue);
            monitoring::publish_in(
                &app,
                "enqueue.jobs",
                Instant::now(),
                None,
                || json!({ "job": job.name, "queue": job.queue, "priority": job.priority, "run_at": job.run_at }),
            );
        }
        let (store, mut jobs) = (self.store()?, Some(jobs));
        if let Store::Database(database) = &store
            && app.databases().other(self.settings.database.as_deref()).is_none()
        {
            // They belong to the transaction, if there is one.
            database.push(jobs.take().unwrap_or_default()).await?;
        }
        if self.adapter() == Adapter::Async {
            self.start();
        }
        let push = async move {
            match (store, jobs) {
                (Store::Memory(memory), Some(jobs)) => memory.push(jobs),
                (Store::Database(database), Some(jobs)) => database.push(jobs).await?,
                (_, None) => {}
            }
            wake.notify_one();
            Ok(())
        };
        match app.database() {
            Some(db) => db.after_commit(|_| push).await,
            None => push.await,
        }
    }

    // ----- workers ------------------------------------------------------------

    /// Do jobs in the background, unless that goes on already. The web server, `jobs:work` and the
    /// `async` adapter do this on their own.
    pub fn start(&self) {
        let mut worker = lock(&self.worker);
        if worker.as_ref().is_some_and(|worker| !worker.is_finished()) {
            return;
        }
        self.stop.send_replace(false);
        let new = Worker {
            app: self.app.clone(),
            name: Worker::new_name(),
            queues: Queues(self.settings.queues.clone()),
            limit: self.settings.workers.max(1),
            poll: std::time::Duration::from_millis(self.settings.poll_interval_ms.max(10)),
            patience: std::time::Duration::from_secs(self.settings.shutdown_timeout),
            recurring: self.recurring.clone(),
            wake: self.wake.clone(),
            stop: self.stop.subscribe(),
        };
        *worker = Some(tokio::spawn(new.run()));
    }

    /// What the web server has to do for its jobs.
    pub(crate) fn start_in_server(&self) {
        let is_needed = match self.adapter() {
            Adapter::Async => true,
            Adapter::Database => self.settings.in_server && self.store().is_ok(),
            Adapter::Inline | Adapter::Test => false,
        };
        if is_needed {
            self.start();
        }
    }

    /// End what [`JobSystem::start`] has begun: take no more jobs, and give those that are running
    /// some time (`jobs.shutdown_timeout`).
    pub async fn stop(&self) {
        self.stop.send_replace(true);
        let worker = lock(&self.worker).take();
        if let Some(worker) = worker {
            let _ = worker.await;
        }
        let JobStats { ready, scheduled, running, .. } = self.memory.stats();
        let lost = ready + scheduled + running;
        if self.adapter() == Adapter::Async && lost > 0 {
            log::warn!("Unfinished jobs are lost, because jobs.adapter is \"async\": {lost}");
        }
    }

    /// Do jobs until the process is asked to end, by Ctrl-C or SIGTERM (`jobs:work`).
    pub async fn work(&self) -> Result<()> {
        if self.adapter() != Adapter::Database {
            return Err(Error::Config("jobs.adapter must be \"database\". With others, each process does its own jobs".into()));
        }
        self.store()?;
        let queues = if self.settings.queues.is_empty() { "all queues".into() } else { self.settings.queues.join(", ") };
        log::info!("Up to {} jobs at the same time, from {queues}. Use Ctrl-C to stop", self.settings.workers.max(1));
        self.start();
        crate::server::asked_to_end().await;
        tokio::select! {
            _ = self.stop() => {}
            _ = crate::server::asked_to_end() => log::warn!("Stopped at once"),
        }
        Ok(())
    }

    // ----- what became of them --------------------------------------------------

    pub async fn stats(&self) -> Result<JobStats> {
        self.store()?.stats().await
    }

    /// Jobs that aren't tried again on their own, the newest first.
    pub async fn failed(&self) -> Result<Vec<FailedJob>> {
        self.store()?.failed().await
    }

    /// Try a failed job again.
    pub async fn retry(&self, id: i64) -> Result<()> {
        self.store()?.resolve_failed(Some(id), true).await?;
        self.wake.notify_one();
        Ok(())
    }

    /// Try all failed jobs again. Returns how many there were.
    pub async fn retry_failed(&self) -> Result<u64> {
        let count = self.store()?.resolve_failed(None, true).await?;
        self.wake.notify_one();
        Ok(count)
    }

    /// Forget a failed job.
    pub async fn discard(&self, id: i64) -> Result<()> {
        self.store()?.resolve_failed(Some(id), false).await.map(|_| ())
    }

    /// Forget all failed jobs. Returns how many there were.
    pub async fn discard_failed(&self) -> Result<u64> {
        self.store()?.resolve_failed(None, false).await
    }

    /// Remove finished jobs from the database now, instead of after `jobs.keep_finished_hours`.
    pub async fn clear_finished(&self) -> Result<u64> {
        match self.store()? {
            Store::Database(database) => database.clear_finished(true).await,
            Store::Memory(_) => Ok(0),
        }
    }

    // ----- tests ------------------------------------------------------------------

    /// Jobs that wait in the `test` adapter (`enqueued_jobs`).
    pub fn enqueued(&self) -> Vec<EnqueuedJob> {
        self.memory.waiting().into_iter().map(|job| EnqueuedJob::new(job, now())).collect()
    }

    /// Those of one type.
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # #[derive(Serialize, Deserialize, Debug, PartialEq)]
    /// # struct WelcomeJob { user_id: i64 }
    /// # impl Job for WelcomeJob { async fn perform(self, _: App) -> noolara::Result<()> { Ok(()) } }
    /// # fn f(app: App) {
    /// assert_eq!(app.jobs().enqueued_of::<WelcomeJob>(), [WelcomeJob { user_id: 1 }]);
    /// # }
    /// ```
    pub fn enqueued_of<J: Job>(&self) -> Vec<J> {
        let jobs = self.enqueued().into_iter().filter(|job| job.name == J::job_name());
        jobs.map(|job| job.to_job().unwrap_or_else(|e| panic!("the arguments of {} can't be read: {e}", job.name))).collect()
    }

    pub fn clear_enqueued(&self) {
        self.memory.clear();
    }

    /// `perform_enqueued_jobs`: do every job that waits in the `test` adapter, also those that are
    /// meant for later. Stops at the first that fails and isn't to be [forgotten](Retry::Discard) then.
    pub async fn perform_enqueued(&self) -> Result<usize> {
        let app = &self.app()?;
        let count = self.memory.waiting().len();
        for _ in 0..count {
            let Some(job) = self.memory.take_first() else { break };
            let known = self.job_type(&job.name)?;
            let work = (known.perform)(app.clone(), &job.arguments)?;
            let work = async {
                self.set_values(job.values.as_deref())?;
                Performance::begin(&job.name, None, &job.queue, 1).is_context().of(app, &known, &job.arguments, work).await
            };
            app.scope_for(None, job.region.clone(), work).await?;
        }
        Ok(count)
    }
}

impl NewJob {
    fn from_job<J: Job>(job: &J) -> Result<Self> {
        let limited = |text: String| match text.len() {
            0..=200 => text,
            _ => format!("{} {}", J::job_name(), crate::security::sha256_hex(text.as_bytes())),
        };
        let limit = job.concurrency_key().map(|key| (limited(format!("{} {key}", J::job_name())), J::concurrency().max(1)));
        Ok(NewJob {
            name: J::job_name(),
            queue: J::queue().into(),
            priority: J::priority(),
            arguments: serde_json::to_string(job)?,
            run_at: now(),
            region: current::app().map(|_| current::region()),
            values: None,
            limit,
            occasion: None,
        })
    }
}
