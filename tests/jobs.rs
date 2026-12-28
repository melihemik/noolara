//! Background jobs, on every database and in memory.

mod support;

use noolara::config::{Config, Environment, JobsConfig};
use noolara::jobs::{Adapter, JobStats, Progress, Retry};
use noolara::prelude::*;
use noolara::record::Query;
use noolara::support::current;
use noolara::support::time::now;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::{sleep, timeout};

/// What the jobs of a test have done.
#[derive(Default)]
struct Diary {
    lines: Mutex<Vec<String>>,
    running: AtomicU32,
    most_running: AtomicU32,
    /// Jobs that wait go on.
    is_open: AtomicBool,
}

impl Diary {
    fn of(app: &App) -> &Arc<Diary> {
        app.state::<Arc<Diary>>().unwrap()
    }

    fn write(&self, line: impl Into<String>) {
        self.lines.lock().unwrap().push(line.into());
    }

    fn read(&self) -> Vec<String> {
        std::mem::take(&mut *self.lines.lock().unwrap())
    }

    async fn wait_for_lines(&self, count: usize) -> Vec<String> {
        let all = async {
            while self.lines.lock().unwrap().len() < count {
                sleep(Duration::from_millis(5)).await;
            }
        };
        let is_done = timeout(Duration::from_secs(20), all).await.is_ok();
        let lines = self.read();
        assert!(is_done, "only {lines:?} instead of {count} lines");
        lines
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
struct Note(String);

fn note(text: &str) -> Note {
    Note(text.into())
}

impl Job for Note {
    async fn perform(self, app: App) -> noolara::Result<()> {
        Diary::of(&app).write(self.0);
        Ok(())
    }
}

/// Fails until this attempt.
#[derive(Serialize, Deserialize)]
struct Flaky {
    until: u32,
}

impl Job for Flaky {
    fn max_attempts() -> u32 {
        3
    }
    async fn perform(self, app: App) -> noolara::Result<()> {
        let attempt = Progress::current().attempt();
        Diary::of(&app).write(format!("attempt {attempt}"));
        if attempt < self.until { Err(Error::msg(format!("mistake {attempt}"))) } else { Ok(()) }
    }
}

/// Fails in different ways.
#[derive(Serialize, Deserialize)]
struct Broken(String);

impl Job for Broken {
    fn after_failure(error: &Error, _attempt: u32) -> Retry {
        match error {
            Error::RecordNotFound(_) => Retry::Discard,
            Error::Panicked(_) => Retry::In(1.hours()),
            Error::Config(_) => panic!("again"),
            _ => Retry::Never,
        }
    }
    async fn perform(self, _app: App) -> noolara::Result<()> {
        match self.0.as_str() {
            "gone" => Err(Error::RecordNotFound("User".into())),
            "panic" => panic!("oh no"),
            "config" => Err(Error::Config("nonsense".into())),
            other => Err(Error::msg(other.to_string())),
        }
    }
}

/// Takes a moment, and at most two of the same account run at the same time.
#[derive(Serialize, Deserialize)]
struct Report {
    account: u32,
}

impl Job for Report {
    fn concurrency_key(&self) -> Option<String> {
        Some(self.account.to_string())
    }
    fn concurrency() -> u32 {
        2
    }
    async fn perform(self, app: App) -> noolara::Result<()> {
        let diary = Diary::of(&app);
        let running = diary.running.fetch_add(1, SeqCst) + 1;
        diary.most_running.fetch_max(running, SeqCst);
        sleep(Duration::from_millis(30)).await;
        diary.running.fetch_sub(1, SeqCst);
        diary.write("report");
        Ok(())
    }
}

/// Has two steps, and stays at the third row until the diary is open.
#[derive(Serialize, Deserialize)]
struct Import;

impl Job for Import {
    async fn perform(self, app: App) -> noolara::Result<()> {
        let (diary, progress) = (Diary::of(&app), Progress::current());
        if progress.step("prepare").await? {
            diary.write("prepare");
        }
        if progress.step("import").await? {
            for row in progress.cursor::<u32>().unwrap_or(0) + 1..=5 {
                while row == 3 && !diary.is_open.load(SeqCst) {
                    sleep(Duration::from_millis(5)).await;
                    progress.advance(row - 1).await?;
                }
                diary.write(format!("row {row}"));
                progress.advance(row).await?;
            }
        }
        Ok(())
    }
}

/// Never ends on its own.
#[derive(Serialize, Deserialize)]
struct Endless;

impl Job for Endless {
    async fn perform(self, app: App) -> noolara::Result<()> {
        Diary::of(&app).write("endless");
        std::future::pending().await
    }
}

/// Writes down whatever happens to it.
#[derive(Serialize, Deserialize)]
struct Careful(String);

fn careful(text: &str) -> Careful {
    Careful(text.into())
}

impl Careful {
    fn note(&self, app: &App, what: &str) {
        Diary::of(app).write(format!("{what} {}", self.0));
    }
}

impl Job for Careful {
    fn after_failure(error: &Error, attempt: u32) -> Retry {
        match error {
            Error::RecordNotFound(_) => Retry::Discard,
            _ if attempt < 2 => Retry::In(chrono::Duration::zero()),
            _ => Retry::Never,
        }
    }
    async fn before_enqueue(&mut self, app: &App) -> noolara::Result<bool> {
        self.note(app, "before");
        match self.0.as_str() {
            "refused" => return Err(Error::Forbidden),
            "unwanted" => return Ok(false),
            _ => self.0.push('!'),
        }
        Ok(true)
    }
    async fn after_enqueue(&self, app: &App) -> noolara::Result<()> {
        self.note(app, "after");
        Ok(())
    }
    async fn perform(self, app: App) -> noolara::Result<()> {
        self.note(&app, "perform");
        match self.0.as_str() {
            "gone!" => Err(Error::RecordNotFound("User".into())),
            "broken!" | "worse!" => Err(Error::msg("oh no")),
            _ => Ok(()),
        }
    }
    async fn after_discard(self, app: App, error: &Error) -> noolara::Result<()> {
        sleep(Duration::ZERO).await;
        self.note(&app, &format!("{error}:"));
        if self.0 == "worse!" { Err(Error::msg("even worse")) } else { Ok(()) }
    }
}

/// For whom something is done.
#[derive(Serialize, Deserialize, Clone)]
struct Account {
    id: u32,
}

/// Tells for whom it is, and enqueues others.
#[derive(Serialize, Deserialize)]
struct Invoices {
    more: u32,
}

impl Job for Invoices {
    async fn perform(self, app: App) -> noolara::Result<()> {
        let account = current::get::<Account>().map(|account| account.id);
        Diary::of(&app).write(format!("{account:?}"));
        if self.more == 0 { Ok(()) } else { Invoices { more: self.more - 1 }.perform_later().await }
    }
}

fn application(db: Option<&Db>, jobs: JobsConfig) -> Application {
    let mut config = Config::defaults(Environment::Test);
    (config.jobs, config.database.url) = (jobs, String::new());
    let app = Application::with_config(config);
    let app = app.job::<Note>().job::<Flaky>().job::<Broken>().job::<Report>().job::<Import>().job::<Endless>().job::<Careful>();
    match db {
        Some(db) => app.database(db.clone()),
        None => app,
    }
}

fn settings(adapter: Adapter) -> JobsConfig {
    JobsConfig { adapter, poll_interval_ms: 20, shutdown_timeout: 1, ..Default::default() }
}

async fn start(application: Application) -> (App, Arc<Diary>) {
    let diary = Arc::new(Diary::default());
    let app = application.manage(diary.clone()).build().await.unwrap();
    if app.database().is_some() {
        app.migrate().await.unwrap();
    }
    (app, diary)
}

/// An app with a database of its own.
async fn app(test: &str) -> (App, Arc<Diary>) {
    let db = support::database(&format!("jobs_{test}")).await;
    start(application(Some(&db), settings(Adapter::Database))).await
}

fn rows() -> Query<()> {
    Query::table("noolara_jobs")
}

/// Let time pass.
async fn skip(app: &App, time: chrono::Duration) {
    let db = app.db().unwrap();
    for (id, run_at, locked_at) in rows().pluck::<(i64, DateTime<Utc>, Option<DateTime<Utc>>)>(db, "id, run_at, locked_at").await.unwrap() {
        let locked_at = locked_at.map(|at| at - time);
        rows().where_eq("id", id).update_all(db, &[("run_at", (run_at - time).into()), ("locked_at", locked_at.into())]).await.unwrap();
    }
}

#[tokio::test]
async fn jobs_wait_for_a_worker() {
    let (app, diary) = app("wait").await;
    let jobs = app.jobs();
    jobs.perform_later(note("one")).await.unwrap();
    jobs.wait(5.minutes()).perform_later(note("later")).await.unwrap();
    jobs.queue("low").priority(3).perform_all_later((2..5).map(|n| note(&n.to_string()))).await.unwrap();
    assert_eq!(jobs.stats().await.unwrap(), JobStats { ready: 4, scheduled: 1, ..Default::default() });
    assert_eq!(rows().where_eq("queue", "low").where_eq("priority", 3).count(app.db().unwrap()).await.unwrap(), 3);

    assert_eq!(jobs.work_off().await.unwrap(), 4);
    assert_eq!(diary.read(), ["one", "2", "3", "4"]);
    skip(&app, 5.minutes()).await;
    assert_eq!(jobs.work_off().await.unwrap(), 1);
    assert_eq!(diary.read(), ["later"]);
    assert_eq!(jobs.stats().await.unwrap(), JobStats { finished: 5, ..Default::default() });
    assert_eq!(jobs.clear_finished().await.unwrap(), 5);
    assert_eq!(jobs.stats().await.unwrap(), JobStats::default());

    // More than fit into one statement.
    jobs.perform_all_later((0..3000).map(|n| note(&n.to_string()))).await.unwrap();
    assert_eq!(jobs.stats().await.unwrap().ready, 3000);
    jobs.perform_all_later(Vec::<Note>::new()).await.unwrap();
}

#[tokio::test]
async fn jobs_belong_to_the_transaction() {
    let (app, diary) = app("transaction").await;
    let (db, jobs) = (app.db().unwrap(), app.jobs());
    let failed: noolara::Result<()> = db
        .transaction(|_| async {
            jobs.perform_later(note("rolled back")).await?;
            assert_eq!(jobs.stats().await?.ready, 1);
            Err(Error::msg("rolled back"))
        })
        .await;
    assert!(failed.is_err());
    assert_eq!(jobs.stats().await.unwrap(), JobStats::default());

    for adapter in [Adapter::Test, Adapter::Inline, Adapter::Async] {
        jobs.set_adapter(adapter);
        let rolled_back: noolara::Result<()> = db
            .transaction(|_| async {
                jobs.perform_later(note("rolled back")).await?;
                Err(Error::msg("rolled back"))
            })
            .await;
        assert!(rolled_back.is_err());
        let committed = db.transaction(|_| async {
            jobs.perform_later(note("committed")).await?;
            assert!(jobs.enqueued().is_empty() && diary.read().is_empty(), "{adapter:?} did it before the end");
            Ok(())
        });
        committed.await.unwrap();
        jobs.perform_enqueued().await.unwrap();
        assert_eq!(diary.wait_for_lines(1).await, ["committed"], "{adapter:?}");
    }
    jobs.stop().await;
}

#[tokio::test]
async fn failures() {
    let (app, diary) = app("failures").await;
    let (db, jobs) = (app.db().unwrap(), app.jobs());
    jobs.perform_later(Flaky { until: 3 }).await.unwrap();
    assert_eq!(jobs.work_off().await.unwrap(), 1);
    let (attempts, error, run_at): (i64, String, DateTime<Utc>) = rows().pluck(db, "attempts, last_error, run_at").await.unwrap().remove(0);
    assert_eq!((attempts, error.as_str()), (1, "mistake 1"));
    assert!((2500..4000).contains(&(run_at - now()).num_milliseconds()), "{run_at} is not in about three seconds");
    assert_eq!(jobs.stats().await.unwrap(), JobStats { scheduled: 1, ..Default::default() });
    for _ in 0..2 {
        skip(&app, 1.hours()).await;
        assert_eq!(jobs.work_off().await.unwrap(), 1);
    }
    assert_eq!(diary.read(), ["attempt 1", "attempt 2", "attempt 3"]);
    assert_eq!(jobs.stats().await.unwrap(), JobStats { finished: 1, ..Default::default() });
    jobs.clear_finished().await.unwrap();

    // One that never works is kept.
    jobs.perform_later(Flaky { until: 9 }).await.unwrap();
    for _ in 0..4 {
        jobs.work_off().await.unwrap();
        skip(&app, 1.hours()).await;
    }
    assert_eq!(diary.read(), ["attempt 1", "attempt 2", "attempt 3"]);
    let failed = jobs.failed().await.unwrap();
    assert_eq!((failed.len(), failed[0].name.as_str(), failed[0].attempts, failed[0].error.as_str()), (1, "Flaky", 3, "mistake 3"));
    assert_eq!(failed[0].arguments, r#"{"until":9}"#);
    jobs.retry(failed[0].id).await.unwrap();
    assert!(matches!(jobs.retry(failed[0].id).await, Err(Error::RecordNotFound(_))));
    assert_eq!(jobs.work_off().await.unwrap(), 1);
    assert_eq!(diary.read(), ["attempt 1"]);
    rows().delete_all(db).await.unwrap();

    // What becomes of a job is up to the job.
    jobs.perform_all_later(["gone", "panic", "other", "config"].map(|kind| Broken(kind.into()))).await.unwrap();
    assert_eq!(jobs.work_off().await.unwrap(), 4);
    assert_eq!(jobs.stats().await.unwrap(), JobStats { scheduled: 1, failed: 2, finished: 1, ..Default::default() });
    let errors: Vec<String> = jobs.failed().await.unwrap().into_iter().map(|job| job.error).collect();
    assert_eq!(errors, ["Configuration error: nonsense", "other"]);
    let waiting: String = rows().where_gt("run_at", now()).pluck(db, "last_error").await.unwrap().remove(0);
    assert!(waiting.contains("oh no"), "{waiting}");
    assert_eq!(jobs.discard_failed().await.unwrap(), 2);
    assert_eq!(jobs.stats().await.unwrap().failed, 0);
}

#[tokio::test]
async fn jobs_that_cannot_be_read() {
    let (app, diary) = app("unreadable").await;
    let (db, jobs) = (app.db().unwrap(), app.jobs());
    jobs.perform_all_later(["a", "b", "c"].map(note)).await.unwrap();
    rows().where_eq("arguments", r#""a""#).update_all(db, &[("job_class", "Renamed".into())]).await.unwrap();
    rows().where_eq("arguments", r#""b""#).update_all(db, &[("arguments", "{}".into())]).await.unwrap();
    assert_eq!(jobs.work_off().await.unwrap(), 3);
    assert_eq!(diary.read(), ["c"]);
    let mut errors: Vec<String> = jobs.failed().await.unwrap().into_iter().map(|job| job.error).collect();
    errors.sort();
    assert_eq!(errors.len(), 2);
    assert!(errors[0].starts_with("its arguments can't be read: "), "{}", errors[0]);
    assert_eq!(errors[1], "there is no job type Renamed. Add it with `Application::job`");
}

#[tokio::test]
async fn important_jobs_come_first() {
    let db = support::database("jobs_order").await;
    let queues = ["urgent", "mail*", "default"].map(String::from).to_vec();
    let (app, diary) = start(application(Some(&db), JobsConfig { queues, ..settings(Adapter::Database) })).await;
    let jobs = app.jobs();
    for (queue, priority) in [("default", 5), ("default", -1), ("mailers", 0), ("urgent", 9), ("others", 0), ("mail", 1)] {
        jobs.queue(queue).priority(priority).perform_later(note(&format!("{queue} {priority}"))).await.unwrap();
    }
    assert_eq!(jobs.work_off().await.unwrap(), 5);
    assert_eq!(diary.read(), ["urgent 9", "mailers 0", "mail 1", "default -1", "default 5"]);
    assert_eq!(jobs.stats().await.unwrap().ready, 1, "nobody looks after the others");
}

#[tokio::test]
async fn workers_share_the_jobs() {
    let db = support::database("jobs_share").await;
    let (first, diary) = start(application(Some(&db), JobsConfig { workers: 4, ..settings(Adapter::Database) })).await;
    let second = application(Some(&db), JobsConfig { workers: 4, ..settings(Adapter::Database) }).manage(diary.clone());
    let second = second.build().await.unwrap();
    first.jobs().perform_all_later((0..60).map(|n| note(&format!("{n:02}")))).await.unwrap();
    first.jobs().perform_all_later((0..8).map(|_| Report { account: 1 })).await.unwrap();
    first.jobs().start();
    second.jobs().start();
    let mut lines = diary.wait_for_lines(68).await;
    lines.sort();
    let all: Vec<String> = (0..60).map(|n| format!("{n:02}")).chain((0..8).map(|_| "report".into())).collect();
    assert_eq!(lines, all, "each one has run once");
    assert_eq!(diary.most_running.load(SeqCst), 2, "no more reports than allowed, wherever they run");

    // Those that are enqueued now don't have to wait for long.
    second.jobs().perform_later(note("new")).await.unwrap();
    assert_eq!(diary.wait_for_lines(1).await, ["new"]);
    first.jobs().stop().await;
    second.jobs().stop().await;
    assert_eq!(first.jobs().stats().await.unwrap(), JobStats { finished: 69, ..Default::default() });
    first.jobs().perform_later(note("nobody is there")).await.unwrap();
    sleep(Duration::from_millis(60)).await;
    assert_eq!(first.jobs().stats().await.unwrap().ready, 1);
}

#[tokio::test]
async fn lost_jobs() {
    let (app, diary) = app("lost").await;
    let (db, jobs) = (app.db().unwrap(), app.jobs());
    jobs.perform_later(Report { account: 1 }).await.unwrap();
    jobs.perform_later(Flaky { until: 1 }).await.unwrap();
    // Somebody has taken them, and vanished.
    let taken = [("locked_at", now().into()), ("locked_by", "1-gone".into()), ("attempts", 1.into())];
    rows().update_all(db, &taken).await.unwrap();
    rows().where_eq("job_class", "Report").update_all(db, &[("slot", "Report 1 1".into())]).await.unwrap();
    assert_eq!(jobs.work_off().await.unwrap(), 0);
    skip(&app, 4.minutes()).await;
    assert_eq!(jobs.work_off().await.unwrap(), 0);
    skip(&app, 2.minutes()).await;
    assert_eq!(jobs.work_off().await.unwrap(), 2);
    assert_eq!(diary.read(), ["report", "attempt 2"]);
    assert_eq!(jobs.stats().await.unwrap(), JobStats { finished: 2, ..Default::default() });

    // Perhaps it's the job that makes them vanish.
    jobs.perform_later(Flaky { until: 1 }).await.unwrap();
    rows().where_null("finished_at").update_all(db, &[taken[0].clone(), taken[1].clone(), ("attempts", 3.into())]).await.unwrap();
    skip(&app, 6.minutes()).await;
    assert_eq!(jobs.work_off().await.unwrap(), 1);
    assert_eq!(diary.read(), [""; 0]);
    assert_eq!(jobs.failed().await.unwrap()[0].error, "the process that ran it has vanished every time");
}

#[tokio::test]
async fn long_jobs_go_on_elsewhere() {
    let (app, diary) = app("progress").await;
    let jobs = app.jobs();
    jobs.perform_later(Import).await.unwrap();
    jobs.start();
    assert_eq!(diary.wait_for_lines(3).await, ["prepare", "row 1", "row 2"]);
    jobs.stop().await;
    assert_eq!(jobs.stats().await.unwrap(), JobStats { ready: 1, ..Default::default() });
    let (attempts, progress): (i64, String) = rows().pluck(app.db().unwrap(), "attempts, progress").await.unwrap().remove(0);
    assert_eq!((attempts, progress.as_str()), (0, r#"{"done":["prepare"],"step":"import","cursor":2}"#));

    diary.is_open.store(true, SeqCst);
    assert_eq!(jobs.work_off().await.unwrap(), 1);
    assert_eq!(diary.read(), ["row 3", "row 4", "row 5"]);
    let progress: Option<String> = rows().pluck(app.db().unwrap(), "progress").await.unwrap().remove(0);
    assert_eq!(progress, None);

    // Without a queue there is nothing to go on from.
    jobs.perform_now(Import).await.unwrap();
    assert_eq!(diary.read().len(), 6);
}

#[tokio::test]
async fn jobs_that_do_not_end_are_left_to_others() {
    let (app, diary) = app("endless").await;
    let jobs = app.jobs();
    jobs.perform_later(Endless).await.unwrap();
    jobs.start();
    assert_eq!(diary.wait_for_lines(1).await, ["endless"]);
    assert_eq!(jobs.stats().await.unwrap().running, 1);
    jobs.stop().await;
    assert_eq!(jobs.stats().await.unwrap(), JobStats { ready: 1, ..Default::default() });
    assert_eq!(rows().pluck::<i64>(app.db().unwrap(), "attempts").await.unwrap(), [0]);
}

#[tokio::test]
async fn recurring_jobs_are_enqueued_once() {
    let db = support::database("jobs_recurring").await;
    let recurring = || {
        let settings = JobsConfig { keep_finished_hours: 0, ..settings(Adapter::Database) };
        application(Some(&db), settings).recurring("every second", note("tick")).recurring("every day at 5am", note("morning"))
    };
    let (first, diary) = start(recurring()).await;
    let second = recurring().manage(diary.clone()).build().await.unwrap();
    first.jobs().start();
    second.jobs().start();
    let started = now();
    assert_eq!(diary.wait_for_lines(3).await, ["tick"; 3]);
    let elapsed = (now() - started).num_milliseconds();
    assert!((1900..6000).contains(&elapsed), "three seconds began within {elapsed} ms");
    first.jobs().stop().await;
    second.jobs().stop().await;
    let mut occasions: Vec<String> = rows().where_eq("arguments", r#""tick""#).pluck(&db, "occasion").await.unwrap();
    let count = occasions.len();
    occasions.dedup();
    assert_eq!((occasions.len(), diary.read().len() + 3), (count, count), "{occasions:?}");
    assert!(occasions[0].starts_with("Note ") && occasions[0].ends_with('Z'), "{occasions:?}");

    // Others are removed at once.
    first.jobs().perform_later(note("x")).await.unwrap();
    first.jobs().work_off().await.unwrap();
    assert_eq!(rows().where_eq("arguments", r#""x""#).count(&db).await.unwrap(), 0);
}

/// Tells what it finds around it.
#[derive(Serialize, Deserialize)]
struct Curious;

impl Job for Curious {
    async fn perform(self, app: App) -> noolara::Result<()> {
        let id = current::id().unwrap_or_default().to_string();
        let id = id.split_once('#').map_or(id.as_str(), |(name, _)| name);
        App::current()?;
        Diary::of(&app).write(format!("{} {}", noolara::i18n::locale(), id.trim()));
        note("from a job").perform_later().await
    }
}

#[tokio::test]
async fn surroundings() {
    let db = support::database("jobs_surroundings").await;
    let mut config = Config::defaults(Environment::Test);
    (config.jobs, config.database.url) = (settings(Adapter::Database), String::new());
    config.i18n.available_locales = vec!["en".into(), "tr".into()];
    let (app, diary) = start(Application::with_config(config).database(db)).await;
    assert!(Curious.perform_later().await.unwrap_err().to_string().contains("there is no current app"));
    app.scope(noolara::i18n::with_locale("tr", async { Curious.perform_later().await })).await.unwrap();
    assert_eq!(app.jobs().work_off().await.unwrap(), 2);
    assert_eq!(diary.read(), ["tr Curious", "from a job"]);
    app.jobs().perform_now(Curious).await.unwrap();
    assert_eq!(diary.read(), ["en "]);
    app.jobs().work_off().await.unwrap();

    let tomorrow = 1.day().from_now();
    app.scope(async {
        note("in time").perform_at(tomorrow).await.unwrap();
        note("over").perform_at(1.day().ago()).await.unwrap();
        note("in an hour").perform_in(1.hour()).await.unwrap();
    })
    .await;
    assert_eq!(app.jobs().stats().await.unwrap(), JobStats { ready: 1, scheduled: 2, finished: 3, ..Default::default() });
}

#[tokio::test]
async fn callbacks() {
    let (db, errors) = (support::database("jobs_callbacks").await, Arc::new(Mutex::new(Vec::new())));
    let seen = errors.clone();
    let application = application(Some(&db), settings(Adapter::Database));
    let (app, diary) = start(application.on_error(move |report| seen.lock().unwrap().push(report.error.to_string()))).await;
    let jobs = app.jobs();
    jobs.perform_all_later(["fine", "unwanted"].map(careful)).await.unwrap();
    assert!(matches!(jobs.perform_later(careful("refused")).await, Err(Error::Forbidden)));
    assert_eq!(diary.read(), ["before fine", "before unwanted", "after fine!", "before refused"]);
    assert_eq!(jobs.work_off().await.unwrap(), 1);
    assert_eq!(diary.read(), ["perform fine!"]);

    // They hear of it when nobody is going to try them again.
    jobs.perform_all_later(["gone", "broken", "worse"].map(careful)).await.unwrap();
    diary.read();
    assert_eq!(jobs.work_off().await.unwrap(), 5);
    let mut lines = diary.read();
    lines.sort();
    let twice = ["perform broken!", "perform broken!", "perform gone!", "perform worse!", "perform worse!"];
    assert_eq!(lines, [&["Couldn't find User: gone!", "oh no: broken!", "oh no: worse!"][..], &twice].concat());
    assert_eq!(jobs.stats().await.unwrap(), JobStats { finished: 2, failed: 2, ..Default::default() });
    let mut reported = std::mem::take(&mut *errors.lock().unwrap());
    reported.sort();
    assert_eq!(reported, ["even worse", "oh no", "oh no"]);

    jobs.perform_later(careful("lost")).await.unwrap();
    let taken = [("locked_at", now().into()), ("locked_by", "1-gone".into()), ("attempts", 5.into())];
    rows().where_null("finished_at").where_null("failed_at").update_all(&db, &taken).await.unwrap();
    skip(&app, 6.minutes()).await;
    assert_eq!(jobs.work_off().await.unwrap(), 1);
    assert_eq!(diary.read(), ["before lost", "after lost!", "the process that ran it has vanished every time: lost!"]);

    // The same without a worker.
    for adapter in [Adapter::Inline, Adapter::Test] {
        jobs.set_adapter(adapter);
        jobs.perform_all_later(["gone", "unwanted"].map(careful)).await.unwrap();
        jobs.perform_enqueued().await.unwrap();
        let mut lines = diary.read();
        lines.sort();
        assert_eq!(lines, ["Couldn't find User: gone!", "after gone!", "before gone", "before unwanted", "perform gone!"], "{adapter:?}");
    }
    jobs.perform_now(careful("gone!")).await.unwrap();
    assert_eq!(diary.read(), ["perform gone!", "Couldn't find User: gone!"]);
    // Whoever does one at once decides about another attempt.
    assert_eq!(jobs.perform_now(careful("broken!")).await.unwrap_err().to_string(), "oh no");
    assert_eq!(diary.read(), ["perform broken!"]);
}

#[tokio::test]
async fn code_around_all_jobs() {
    let db = support::database("jobs_around").await;
    let application = application(Some(&db), settings(Adapter::Database));
    let application = application.around_jobs(|job, next| async move {
        let diary = Diary::of(&job.app).clone();
        let origin = if job.id.is_some() { "from" } else { "as if from" };
        diary.write(format!("attempt {} of {} {} {origin} {}", job.attempt, job.name, job.args, job.queue));
        let result = next().await;
        diary.write(result.as_ref().map_or_else(Error::to_string, |()| "done".into()));
        result
    });
    let application = application.around_jobs(|job, next| async move {
        match job.args.as_str() {
            Some("skipped") => Ok(()),
            Some("harmless") => next().await.or(Ok(())),
            Some("in between") => panic!("oh no"),
            _ => next().await,
        }
    });
    let (app, diary) = start(application).await;
    let jobs = app.jobs();
    jobs.queue("low").perform_later(note("fine")).await.unwrap();
    assert_eq!(jobs.work_off().await.unwrap(), 1);
    assert_eq!(diary.read(), ["attempt 1 of Note \"fine\" from low", "fine", "done"]);
    jobs.perform_later(note("skipped")).await.unwrap();
    assert_eq!(jobs.work_off().await.unwrap(), 1);
    assert_eq!(diary.read(), ["attempt 1 of Note \"skipped\" from default", "done"]);
    jobs.perform_all_later(["harmless", "other"].map(|kind| Broken(kind.into()))).await.unwrap();
    assert_eq!(jobs.work_off().await.unwrap(), 2);
    let started = |kind: &str| format!("attempt 1 of Broken \"{kind}\" from default");
    assert_eq!(diary.read(), [started("harmless"), "done".into(), started("other"), "other".into()]);
    assert_eq!(jobs.stats().await.unwrap(), JobStats { finished: 3, failed: 1, ..Default::default() });
    jobs.perform_later(note("in between")).await.unwrap();
    assert_eq!(jobs.work_off().await.unwrap(), 1);
    assert_eq!(jobs.stats().await.unwrap(), JobStats { finished: 3, failed: 1, scheduled: 1, ..Default::default() });
    diary.read();

    jobs.perform_now(note("now")).await.unwrap();
    jobs.set_adapter(Adapter::Inline);
    jobs.queue("low").perform_later(note("at once")).await.unwrap();
    jobs.set_adapter(Adapter::Test);
    jobs.perform_later(note("in a test")).await.unwrap();
    jobs.perform_enqueued().await.unwrap();
    let performed = |text: &str, queue: &str| [format!("attempt 1 of Note {text:?} as if from {queue}"), text.into(), "done".into()];
    assert_eq!(diary.read(), [performed("now", "default"), performed("at once", "low"), performed("in a test", "default")].concat());
}

#[tokio::test]
async fn jobs_know_what_the_request_knew() {
    let db = support::database("jobs_values").await;
    let (app, diary) = start(application(Some(&db), settings(Adapter::Database)).job::<Invoices>().pass_to_jobs::<Account>()).await;
    let jobs = app.jobs();
    for adapter in [Adapter::Database, Adapter::Async, Adapter::Test, Adapter::Inline] {
        jobs.set_adapter(adapter);
        let enqueue = async |id: Option<u32>| {
            let request = async {
                id.into_iter().for_each(|id| current::set(Account { id }));
                Invoices { more: 1 }.perform_later().await.unwrap();
            };
            app.scope(request).await;
            match adapter {
                Adapter::Database => assert_eq!(jobs.work_off().await.unwrap(), 2),
                Adapter::Test => while jobs.perform_enqueued().await.unwrap() > 0 {},
                Adapter::Async | Adapter::Inline => {}
            }
            diary.wait_for_lines(2).await
        };
        assert_eq!(enqueue(Some(7)).await, ["Some(7)"; 2], "{adapter:?}");
        assert_eq!(enqueue(None).await, ["None"; 2], "{adapter:?}");
    }
    jobs.stop().await;

    // Better not at all than for somebody else.
    jobs.set_adapter(Adapter::Database);
    Invoices { more: 0 }.perform_later().await.unwrap_err();
    jobs.perform_later(Invoices { more: 0 }).await.unwrap();
    let values = [("current_values", r#"{"Account":{"name":"x"},"Unknown":1}"#.into())];
    rows().where_null("finished_at").update_all(&db, &values).await.unwrap();
    assert_eq!(jobs.work_off().await.unwrap(), 1);
    assert_eq!(diary.read(), [""; 0]);
    let error = jobs.failed().await.unwrap().remove(0).error;
    assert!(error.starts_with("the current Account that it came with can't be read: missing field"), "{error}");
}

#[tokio::test]
async fn jobs_in_memory() {
    let (app, diary) = start(application(None, settings(Adapter::Async))).await;
    let jobs = app.jobs();
    jobs.perform_all_later((0..6).map(|_| Report { account: 7 })).await.unwrap();
    jobs.perform_later(Broken("other".into())).await.unwrap();
    jobs.perform_later(Broken("panic".into())).await.unwrap();
    jobs.wait(chrono::Duration::milliseconds(80)).perform_later(note("later")).await.unwrap();
    assert_eq!(diary.wait_for_lines(7).await.len(), 7);
    assert_eq!(diary.most_running.load(SeqCst), 2);
    assert_eq!(jobs.stats().await.unwrap(), JobStats { scheduled: 1, failed: 1, finished: 7, ..Default::default() });
    let failed = jobs.failed().await.unwrap();
    assert_eq!((failed[0].error.as_str(), failed[0].attempts), ("other", 1));
    assert_eq!(jobs.retry_failed().await.unwrap(), 1);
    jobs.stop().await;

    // What is ready is still done before the process ends.
    jobs.perform_all_later((0..20).map(|n| note(&n.to_string()))).await.unwrap();
    jobs.stop().await;
    assert_eq!(diary.read().len(), 20);
}

#[tokio::test]
async fn tests_look_at_jobs_or_do_them() {
    let (app, diary) = start(application(None, settings(Adapter::Test))).await;
    let jobs = app.jobs();
    jobs.queue("low").perform_later(note("one")).await.unwrap();
    jobs.wait(1.days()).perform_later(note("two")).await.unwrap();
    jobs.perform_later(Flaky { until: 2 }).await.unwrap();
    jobs.perform_later(note("three")).await.unwrap();
    assert_eq!(jobs.enqueued_of::<Note>(), ["one", "two", "three"].map(note));
    let enqueued = jobs.enqueued();
    assert_eq!((enqueued[0].name.as_str(), enqueued[0].queue.as_str(), enqueued[0].run_at), ("Note", "low", None));
    assert!((enqueued[1].run_at.unwrap() - now()).num_hours() >= 23);
    assert_eq!(enqueued[2].args, serde_json::json!({ "until": 2 }));

    assert_eq!(jobs.perform_enqueued().await.unwrap_err().to_string(), "mistake 1");
    assert_eq!(diary.read(), ["one", "two", "attempt 1"]);
    assert_eq!(jobs.perform_enqueued().await.unwrap(), 1, "the others are still there");
    assert_eq!(diary.read(), ["three"]);
    // One that is to be forgotten when it fails is no failure.
    jobs.perform_later(Broken("gone".into())).await.unwrap();
    jobs.perform_later(Broken("other".into())).await.unwrap();
    assert_eq!(jobs.perform_enqueued().await.unwrap_err().to_string(), "other");
    assert!(jobs.enqueued().is_empty());
    jobs.perform_now(Broken("gone".into())).await.unwrap();
    assert_eq!(jobs.perform_now(Broken("other".into())).await.unwrap_err().to_string(), "other");
    jobs.perform_later(note("four")).await.unwrap();
    jobs.clear_enqueued();
    assert!(jobs.enqueued().is_empty());

    jobs.set_adapter(Adapter::Inline);
    jobs.perform_later(note("at once")).await.unwrap();
    assert_eq!(diary.read(), ["at once"]);
    jobs.perform_later(Broken("gone".into())).await.unwrap();
    assert_eq!(jobs.perform_later(Flaky { until: 2 }).await.unwrap_err().to_string(), "mistake 1");
}

#[tokio::test]
async fn mistakes_in_the_configuration() {
    mod elsewhere {
        use super::*;
        #[derive(Serialize, Deserialize, Clone)]
        pub struct Account;
        #[derive(Serialize, Deserialize)]
        pub struct Note;
        impl Job for Note {
            async fn perform(self, _app: App) -> noolara::Result<()> {
                Ok(())
            }
        }
    }
    let problem = async |app: Application| app.build().await.expect_err("a mistake").to_string();
    let test = || application(None, settings(Adapter::Test));
    let twice = problem(test().job::<elsewhere::Note>()).await;
    assert_eq!(twice, "Configuration error: there are two job types with the name Note. Give one of them another `job_name`");
    let twice = problem(test().pass_to_jobs::<Account>().pass_to_jobs::<Account>().pass_to_jobs::<elsewhere::Account>()).await;
    assert_eq!(twice, "Configuration error: jobs can't get values of two types that are both called Account");
    let schedule = problem(test().recurring("now and then", note(""))).await;
    assert!(schedule.starts_with("Configuration error: recurring job Note: \"now and then\" is no schedule: "), "{schedule}");

    let app = application(None, settings(Adapter::Database)).build().await.unwrap();
    let error = app.jobs().perform_later(note("")).await.unwrap_err().to_string();
    assert_eq!(error, "Configuration error: jobs.adapter = \"database\" needs a database");
    let app = test().build().await.unwrap();
    assert!(app.jobs().perform_later(elsewhere::Note).await.is_err());
    assert!(app.jobs().work().await.is_err());
}
