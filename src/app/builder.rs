//! Putting an application together.

use super::databases::{AllMigrations, Databases, PRIMARY, migrator};
use super::hosts::AllowedHosts;
use super::{App, AppInner, Assets, Engine, ImportMap, Installed, Middleware, Next, SeedFn};
use crate::cache::{Cache, CacheStore};
use crate::config::Config;
use crate::controller::Context;
use crate::error::{Error, Result};
use crate::http::Response;
use crate::http::network::TrustedProxies;
use crate::i18n::{self, I18n, Translations};
use crate::jobs::{NextJob, Passed, RunningJob};
use crate::mailer::Mail;
use crate::monitoring::{self, ErrorReport, Event, Watchers};
use crate::record::{Db, Migration, Migrator, Schema};
use crate::routing::{Router, is_engine_name};
use crate::security::{KeyGenerator, MessageEncryptor, MessageVerifier};
use crate::support::Sanitizer;
use crate::support::time::Clock;
use crate::view::{Extension, Services, ViewEngine};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::future::Future;
use std::panic::Location;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use tokio::sync::watch;

/// Builder for an [`App`] (`config/application.rb` + `config/routes.rb`).
pub struct Application {
    config: Box<Config>,
    router: Router,
    /// Those that others need come before them. What comes later has the last word, and the
    /// application comes after all engines.
    engines: Vec<(Installed, Additions)>,
    /// Where each of them was made, by its name.
    origins: HashMap<String, &'static Location<'static>>,
    additions: Additions,
    migrations: AllMigrations,
    seeds: Option<SeedFn>,
    middleware: Vec<Middleware>,
    initializers: Vec<Box<dyn FnOnce(&App) + Send>>,
    jobs: crate::jobs::JobRegistry,
    /// What can't work. [`Application::build`] tells.
    problems: Vec<Error>,
    cable: crate::cable::Registry,
    mail: crate::mailer::Hooks,
    mailboxes: crate::mailbox::Registry,
    storage: crate::storage::Registered,
    rich_text: crate::rich_text::Settings,
    caches: HashMap<String, Cache>,
    tasks: Vec<Task>,
    databases: Databases,
    watchers: Watchers,
}

/// Where the application can say something else than an engine.
#[derive(Default)]
struct Additions {
    i18n: Vec<i18n::Setup>,
    helpers: Vec<Extension>,
    state: HashMap<TypeId, Arc<dyn Any + Send + Sync>>,
}

/// A command of the application's own, see [`Application::task`].
#[derive(Clone)]
pub(crate) struct Task {
    pub name: String,
    pub about: String,
    pub run: Arc<dyn Fn(App, Vec<String>) -> crate::routing::BoxFuture<Result<()>> + Send + Sync>,
}

impl Application {
    /// Load the configuration for the current environment (`NOOLARA_ENV`).
    pub fn new() -> Result<Self> {
        Ok(Self::with_config(Config::load()?))
    }

    pub fn with_config(config: Config) -> Self {
        Application {
            config: config.into(),
            router: Router::new(),
            engines: Vec::new(),
            origins: HashMap::new(),
            additions: Additions::default(),
            migrations: AllMigrations::new(),
            seeds: None,
            middleware: Vec::new(),
            initializers: Vec::new(),
            jobs: crate::jobs::JobRegistry::new(),
            problems: Vec::new(),
            cable: crate::cable::Registry::new(),
            mail: Default::default(),
            mailboxes: Default::default(),
            storage: Default::default(),
            rich_text: Default::default(),
            caches: HashMap::new(),
            tasks: Vec::new(),
            databases: Databases::default(),
            watchers: Watchers::default(),
        }
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Change configuration in code (`config.x = ...`).
    pub fn configure(mut self, f: impl FnOnce(&mut Config)) -> Self {
        f(&mut self.config);
        self
    }

    /// Draw routes (`config/routes.rb`). The [engines](super::engine) that are
    /// [mounted](Router::mount) there become a part of the application.
    pub fn routes(mut self, f: impl FnOnce(&mut Router)) -> Self {
        self.router.draw(f);
        self.router.take_engines().into_iter().fold(self, Self::install)
    }

    /// Add an [engine](super::engine) that has no routes. Others need a place where they begin, see
    /// [`Router::mount`].
    pub fn engine(mut self, engine: Engine) -> Self {
        if engine.has_routes() {
            let name = engine.name();
            let message = format!("the engine {name} has routes: say where they begin with r.mount(\"/{name}\", {name}::engine())");
            self.problems.push(Error::Config(message));
        }
        self.install(engine)
    }

    fn install(mut self, engine: Engine) -> Self {
        let (engine, migrations, parts) = engine.install();
        let (name, origin) = (&engine.name, engine.origin);
        match self.origins.insert(name.clone(), origin) {
            // It's mounted twice.
            Some(known) if known == origin => return self,
            Some(known) => {
                self.problems.push(Error::Config(format!("there are two engines with the name {name}: from {known} and {origin}")));
            }
            None if !is_engine_name(name) => {
                self.problems.push(Error::Config(format!("an engine can't be called `{name}`: its name has to be like `help_desk`")));
            }
            None => {}
        }
        self.migrations.entry(PRIMARY.into()).or_default().all.extend(migrations);
        // What the application says itself counts more, whether it's said before or after this.
        let own = std::mem::take(&mut self.additions);
        self = parts.into_iter().fold(self, |app, part| part(app));
        let additions = std::mem::replace(&mut self.additions, own);
        self.engines.push((engine, additions));
        self
    }

    /// Register the app's migrations (`db/migrate`).
    pub fn migrations(self, migrations: Vec<Box<dyn Migration>>) -> Self {
        self.migrations_of(PRIMARY, migrations)
    }

    /// Migrations for another database than the main one, by the name that it has in the
    /// settings, see [several databases](crate::record::db#several-databases).
    pub fn migrations_of(mut self, database: &str, migrations: Vec<Box<dyn Migration>>) -> Self {
        self.migrations.entry(database.into()).or_default().all.extend(migrations);
        self
    }

    /// Register the schema that the migrations lead to (`db/schema.rb`). `db:migrate` writes it into
    /// the file `src/db/schema.rs`, and new databases are made from it, which is faster than
    /// running all migrations: see [the guide](crate::record::migration#the-schema).
    ///
    /// ```
    /// # use noolara::prelude::*;
    /// # mod db { pub mod schema { pub fn define(s: &mut noolara::record::Schema) {} } pub mod migrate { pub fn all() -> Vec<Box<dyn noolara::record::Migration>> { vec![] } } }
    /// # fn f(config: Config) -> Application {
    /// Application::with_config(config).migrations(db::migrate::all()).schema(db::schema::define)
    /// # }
    /// ```
    pub fn schema(self, define: impl FnOnce(&mut Schema)) -> Self {
        self.schema_of(PRIMARY, define)
    }

    /// The schema of another database than the main one, which is in a file such as
    /// `src/db/animals_schema.rs`.
    pub fn schema_of(mut self, database: &str, define: impl FnOnce(&mut Schema)) -> Self {
        let mut schema = Schema::new();
        define(&mut schema);
        self.migrations.entry(database.into()).or_default().schema = Some(schema);
        self
    }

    /// `db/seeds.rb`.
    pub fn seeds<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(App) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        self.seeds = Some(Arc::new(move |app| Box::pin(f(app))));
        self
    }

    /// Add a middleware (outermost first). It surrounds all requests that aren't for files, also
    /// those without a route.
    pub fn middleware<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(Context, Next) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Response>> + Send + 'static,
    {
        self.middleware.push(Arc::new(move |c, next| Box::pin(f(c, next))));
        self
    }

    /// Share a value with every request (`c.app().state::<T>()`).
    pub fn manage<T: Any + Send + Sync>(mut self, value: T) -> Self {
        self.additions.state.insert(TypeId::of::<T>(), Arc::new(value));
        self
    }

    /// Run code once the app is built (`config/initializers`).
    pub fn initializer(mut self, f: impl FnOnce(&App) + Send + 'static) -> Self {
        self.initializers.push(Box::new(f));
        self
    }

    /// Add translations in code. The closure runs again when a file in `config/locales` has changed
    /// and `views.reload` is on, as it is in development.
    pub fn i18n(mut self, f: impl Fn(&mut I18n) + Send + Sync + 'static) -> Self {
        self.additions.i18n.push(Box::new(f));
        self
    }

    /// Add functions and filters of your own to templates (`app/helpers`).
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # fn f(app: Application) -> Application {
    /// app.helpers(|env| {
    ///     // {{ reading_time(post.body) }}, and {{ post.body | reading_time }}
    ///     fn reading_time(text: &str) -> String {
    ///         format!("{} min", text.split_whitespace().count().div_ceil(200))
    ///     }
    ///     env.add_function("reading_time", reading_time);
    ///     env.add_filter("reading_time", reading_time);
    /// })
    /// # }
    /// ```
    ///
    /// The closure runs again whenever templates are reloaded.
    pub fn helpers(mut self, f: impl Fn(&mut minijinja::Environment<'static>) + Send + Sync + 'static) -> Self {
        self.additions.helpers.push(Arc::new(f));
        self
    }

    /// Register a background job type (needed by the `database` adapter and `jobs:work`).
    pub fn job<J: crate::jobs::Job>(mut self) -> Self {
        self.problems.extend(self.jobs.register::<J>().err());
        self
    }

    /// Enqueue a job again and again (`config/recurring.yml`).
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # #[derive(Serialize, Deserialize)]
    /// # struct CleanupJob { days: u32 }
    /// # impl Job for CleanupJob { async fn perform(self, _: App) -> noolara::Result<()> { Ok(()) } }
    /// # fn f(app: Application) -> Application {
    /// app.recurring("every day at 5am", CleanupJob { days: 30 })
    ///     .recurring("every monday and thursday at 9:30, 17:00", CleanupJob { days: 1 })
    ///     .recurring("every 10 minutes", CleanupJob { days: 7 })
    ///     .recurring("30 2 1 * *", CleanupJob { days: 365 }) // as in a crontab
    /// # }
    /// ```
    ///
    /// Times are those of the setting `time_zone`, or of a [zone](crate::support::time) at the
    /// end: `"every day at 5am in Asia/Tokyo"`. It's up to the process that does the jobs, and if
    /// there are several, each time only counts once.
    pub fn recurring<J: crate::jobs::Job>(mut self, schedule: &str, job: J) -> Self {
        match crate::jobs::Recurring::new(schedule, &job) {
            Ok(job) => self.jobs.recurring.push(job),
            Err(problem) => self.problems.push(problem),
        }
        self.job::<J>()
    }

    /// Surround every job, also those of the framework, with code (`around_perform` in an
    /// `ApplicationJob`). The first one is outermost.
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # fn f(app: Application) -> Application {
    /// app.around_jobs(|job, next| async move {
    ///     let started = std::time::Instant::now();
    ///     let result = next().await;
    ///     log::info!("attempt {} of {} took {:?}", job.attempt, job.name, started.elapsed());
    ///     result
    /// })
    /// # }
    /// ```
    ///
    /// With an error the attempt has failed. If `next` isn't called, the job counts as done.
    #[doc(alias = "around_perform")]
    pub fn around_jobs<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(RunningJob, NextJob) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        self.jobs.around.push(Arc::new(move |job, next| Box::pin(f(job, next))));
        self
    }

    /// Let jobs know the [current](crate::support::current) value of this type, as it is where they
    /// are enqueued. For example the account that a request is for:
    ///
    /// ```no_run
    /// use noolara::prelude::*;
    /// use noolara::support::current;
    ///
    /// /// `before_action` says `current::set(Account { id })`.
    /// #[derive(Clone, Serialize, Deserialize)]
    /// struct Account { id: i64 }
    ///
    /// #[derive(Serialize, Deserialize)]
    /// struct InvoicesJob;
    ///
    /// impl Job for InvoicesJob {
    ///     async fn perform(self, app: App) -> noolara::Result<()> {
    ///         let account = current::get::<Account>().ok_or(Error::Forbidden)?;
    ///         log::info!("the invoices of account {}", account.id);
    ///         Ok(())
    ///     }
    /// }
    ///
    /// fn application() -> noolara::Result<Application> {
    ///     Ok(Application::new()?.pass_to_jobs::<Account>().job::<InvoicesJob>())
    /// }
    /// ```
    ///
    /// Jobs pass it on to those that they enqueue themselves. It's stored with each of them, and one
    /// whose value can't be read anymore fails.
    pub fn pass_to_jobs<T: Clone + Serialize + DeserializeOwned + Send + 'static>(mut self) -> Self {
        self.problems.extend(self.jobs.pass(Passed::of::<T>()).err());
        self
    }

    /// Change mails before they are delivered (`register_interceptor`), or hold them back with
    /// `None`. On a server for tests, for example:
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # fn f(app: Application) -> Application {
    /// app.intercept_mail(|mail| Some(Mail { to: vec!["team@example.com".into()], cc: vec![], bcc: vec![], ..mail }))
    /// # }
    /// ```
    pub fn intercept_mail(mut self, f: impl Fn(Mail) -> Option<Mail> + Send + Sync + 'static) -> Self {
        self.mail.interceptors.push(Box::new(f));
        self
    }

    /// Hear about mails that were delivered (`register_observer`).
    pub fn observe_mail(mut self, f: impl Fn(&Mail) + Send + Sync + 'static) -> Self {
        self.mail.observers.push(Box::new(f));
        self
    }

    /// Deliver mails yourself, for example with the API of a service. That's what
    /// `mailer.delivery_method = "custom"` does.
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # async fn post_to_service(message: String) -> noolara::Result<()> { Ok(()) }
    /// # fn f(app: Application) -> Application {
    /// app.deliver_mail_with(|mail| async move { post_to_service(mail.to_rfc822()?).await })
    /// # }
    /// ```
    ///
    /// [`Error::Undeliverable`] means that there is no use in trying again.
    pub fn deliver_mail_with<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(Mail) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        self.mail.delivery = Some(Arc::new(move |mail| Box::pin(f(mail))));
        self
    }

    /// Show what a mail looks like at `/noolara/mailers`. What the function saves in the database
    /// is undone. See [previews](crate::mailer#previews).
    pub fn mail_preview<F, Fut>(mut self, name: &str, f: F) -> Self
    where
        F: Fn(App) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Mail>> + Send + 'static,
    {
        self.mail.previews.push(crate::mailer::preview::Preview::new(name, f));
        self
    }

    /// Give the mails for which the [rule](crate::mailbox#which-mail-goes-where) is right to a
    /// [`Mailbox`](crate::mailbox::Mailbox), unless one before it gets them:
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # struct RepliesMailbox;
    /// # impl Mailbox for RepliesMailbox { async fn process(_: IncomingMail) -> Result<()> { Ok(()) } }
    /// # struct SupportMailbox;
    /// # impl Mailbox for SupportMailbox { async fn process(_: IncomingMail) -> Result<()> { Ok(()) } }
    /// # fn f(app: Application) -> Application {
    /// app.mailbox::<RepliesMailbox>("reply+:token@example.com")
    ///     .mailbox::<SupportMailbox>(["support@example.com", "help@example.com"])
    /// # }
    /// ```
    pub fn mailbox<M: crate::mailbox::Mailbox>(mut self, rule: impl Into<crate::mailbox::Rule>) -> Self {
        self.problems.extend(self.mailboxes.add::<M>(rule.into()).err());
        self
    }

    /// Let pages subscribe to a [channel](crate::cable).
    pub fn channel<C: crate::cable::Channel>(mut self) -> Self {
        self.problems.extend(self.cable.channel::<C>().err());
        self
    }

    /// Find out who opens a WebSocket before they can subscribe to channels, see
    /// [`Connection`](crate::cable::Connection).
    pub fn cable_connection<C: crate::cable::Connection>(mut self) -> Self {
        self.cable.connection::<C>();
        self
    }

    /// Add a place for files, which `storage.service` or a field can name, see
    /// [`Service`](crate::storage::Service). Takes the place of the one with this name in the
    /// configuration, for example in tests:
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # fn f(app: Application) -> Application {
    /// app.storage_service("amazon", noolara::storage::Memory::default())
    /// # }
    /// ```
    pub fn storage_service(mut self, name: &str, service: impl crate::storage::Service) -> Self {
        self.storage.service(name, service);
        self
    }

    /// Make images that stand for other kinds of files, see [`Previewer`](crate::storage::Previewer).
    /// It's asked before those of noolara.
    pub fn previewer(mut self, previewer: impl crate::storage::Previewer) -> Self {
        self.storage.previewer(previewer);
        self
    }

    /// Find out more about new files, see [`Analyzer`](crate::storage::Analyzer). It's asked before
    /// those of noolara, and only one of them looks at a file.
    pub fn analyzer(mut self, analyzer: impl crate::storage::Analyzer) -> Self {
        self.storage.analyzer(analyzer);
        self
    }

    /// Let [texts](crate::rich_text) have records of this model in them, see
    /// [`Embeddable`](crate::rich_text::Embeddable).
    pub fn embeds<M: crate::rich_text::Embeddable>(mut self) -> Self {
        self.rich_text.embed::<M>(None);
        self
    }

    /// The same for a model in [another database](crate::record::db#several-databases) than the
    /// main one: `app.embeds_of::<Dog>("animals")`
    pub fn embeds_of<M: crate::rich_text::Embeddable>(mut self, database: &str) -> Self {
        self.rich_text.embed::<M>(Some(database));
        self
    }

    /// Change what pages show of [texts](crate::rich_text) that visitors have written. Everything
    /// else is left out.
    ///
    /// ```
    /// # use noolara::prelude::*;
    /// # fn f(app: Application) -> Application {
    /// app.sanitize_rich_text(|allowed| {
    ///     allowed.tags.extend(["table", "tr", "td"].map(String::from));
    ///     allowed.attributes.retain(|name| name != "class");
    /// })
    /// # }
    /// ```
    pub fn sanitize_rich_text(mut self, change: impl FnOnce(&mut Sanitizer)) -> Self {
        change(&mut self.rich_text.sanitizer);
        self
    }

    /// Add a store for the [cache](crate::cache), which `cache.store` can name:
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # use noolara::cache::MemoryStore;
    /// # fn f(app: Application) -> Application {
    /// app.cache_store("small", MemoryStore::new(1024 * 1024))
    /// # }
    /// ```
    pub fn cache_store(mut self, name: &str, store: impl CacheStore) -> Self {
        self.caches.insert(name.into(), Cache::new(store));
        self
    }

    /// Hear about what happens in the app (`ActiveSupport::Notifications.subscribe`): requests,
    /// statements for the database, jobs, mails and more. See [events](crate::monitoring#events).
    ///
    /// ```
    /// # use noolara::prelude::*;
    /// # fn f(app: Application) -> Application {
    /// app.subscribe("process_action.controller", |event| {
    ///     let (path, status) = (&event.payload["path"], &event.payload["status"]);
    ///     println!("{path} {status} {:?}", event.duration);
    /// })
    /// # }
    /// ```
    pub fn subscribe(mut self, names: &str, f: impl Fn(&Event) + Send + Sync + 'static) -> Self {
        self.problems.extend(monitoring::check(names).err());
        self.watchers.subscribe(names, Box::new(f));
        self
    }

    /// Hear about [errors](crate::monitoring#errors) (`Rails.error.subscribe`), for example to tell
    /// a service about them.
    pub fn on_error(self, f: impl Fn(&ErrorReport) + Send + Sync + 'static) -> Self {
        self.watchers.on_error(Box::new(f));
        self
    }

    /// Let a function add to the application, so that every part of it can say what it needs.
    ///
    /// ```
    /// # use noolara::prelude::*;
    /// mod jobs {
    ///     use noolara::prelude::*;
    ///
    /// #   #[derive(Serialize, Deserialize)] struct ReportJob;
    /// #   impl Job for ReportJob { async fn perform(self, _: App) -> Result<()> { Ok(()) } }
    ///     pub fn register(app: Application) -> Application {
    ///         app.job::<ReportJob>()
    ///     }
    /// }
    ///
    /// # fn f(config: Config) -> Application {
    /// Application::with_config(config).include(jobs::register)
    /// # }
    /// ```
    pub fn include(self, part: impl FnOnce(Self) -> Self) -> Self {
        part(self)
    }

    /// Add a command: `cargo run -- reports:send weekly` for the task `reports:send`. What comes
    /// after its name are the arguments.
    ///
    /// ```
    /// # use noolara::prelude::*;
    /// # fn f(app: Application) -> Application {
    /// app.task("users:forget", "Delete those who haven't been here for DAYS", async |app: App, args: Vec<String>| {
    ///     let days: i64 = args.first().and_then(|days| days.parse().ok()).unwrap_or(365);
    ///     let forgotten = app.db()?.execute("DELETE FROM users WHERE seen_at < ?", &[days.days().ago().into()]).await?;
    ///     println!("{} users are forgotten", forgotten.rows_affected);
    ///     Ok(())
    /// })
    /// # }
    /// ```
    pub fn task<F, Fut>(mut self, name: &str, about: &str, run: F) -> Self
    where
        F: Fn(App, Vec<String>) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        let run = Arc::new(move |app, args| Box::pin(run(app, args)) as crate::routing::BoxFuture<Result<()>>);
        self.tasks.push(Task { name: name.to_string(), about: about.to_string(), run });
        self
    }

    /// The tasks of the application, for the list of commands.
    pub(crate) fn tasks(&self) -> &[Task] {
        &self.tasks
    }

    /// Use an existing database handle instead of connecting to `database.url`.
    pub fn database(self, db: Db) -> Self {
        self.database_of(PRIMARY, db)
    }

    /// Use an existing handle for [another database](crate::record::db#several-databases) than
    /// the main one. It doesn't have to be in the settings.
    pub fn database_of(mut self, name: &str, db: Db) -> Self {
        self.databases.insert(name, db);
        self
    }

    /// Whether there is one of this name that doesn't come from the settings.
    pub(crate) fn has_database(&self, name: &str) -> bool {
        self.databases.has(name)
    }

    /// The migrations of a database, for one that isn't the one of the app.
    pub(crate) fn migrator_of<'a>(&'a self, name: &str, db: &'a Db) -> Migrator<'a> {
        migrator(&self.config, name, db, &self.migrations)
    }

    /// Connect services and compile routes.
    pub async fn build(self) -> Result<App> {
        let config = self.config;
        for warning in &config.warnings {
            log::warn!("{warning}");
        }
        if let Some(problem) = self.problems.into_iter().next() {
            return Err(problem);
        }
        config.validate()?;
        let allowed_hosts = AllowedHosts::parse(&config.security.allowed_hosts)?;
        let trusted_proxies = TrustedProxies::parse(&config.server.trusted_proxies)?;
        let routes = Arc::new(self.router.build()?);
        if config.env.is_test() {
            crate::security::password::set_min_cost(true);
        }
        if config.security.expose_detailed_errors {
            super::errors::watch_panics();
        }

        let databases = self.databases.connect(&config).await?;
        // Those that the settings speak of have to be there.
        let users = [&config.jobs.database, &config.cable.database, &config.cache.database];
        let users = users.into_iter().flatten().chain(self.rich_text.databases());
        for name in users.chain(self.migrations.keys().filter(|name| *name != PRIMARY)) {
            databases.get(Some(name))?;
        }
        if config.cable.adapter == crate::cable::Adapter::Database && databases.get(config.cable.database.as_deref()).is_err() {
            return Err(Error::Config("cable.adapter = \"database\" needs a database: set database.url".into()));
        }

        let (engines, of_engines): (Vec<Installed>, Vec<Additions>) = self.engines.into_iter().unzip();
        let (mut texts, mut helpers, mut state) = (Vec::new(), Vec::new(), HashMap::new());
        let locales = engines.iter().map(|engine| engine.files.root("config/locales"));
        let locales = locales.chain([config.files_in("config/locales")]);
        for (files, added) in locales.zip(of_engines.into_iter().chain([self.additions])) {
            texts.push((files, added.i18n));
            helpers.extend(added.helpers);
            state.extend(added.state);
        }
        let translations = Arc::new(Translations::new(&config, texts)?);
        let assets = Arc::new(Assets::new(&config, &engines));
        let cache = Cache::configured(&config, databases.get(config.cache.database.as_deref()).ok(), &self.caches)?;
        let kept = cache.or_memory();
        let sessions = super::session::open_store(config.session.store, &kept, databases.primary())?;
        let keys = KeyGenerator::new(&config.secret_key_base);
        let rich_text = Arc::new(self.rich_text);
        let services = Services {
            routes: routes.clone(),
            translations: translations.clone(),
            assets: assets.clone(),
            import_map: ImportMap::new(&config, &engines)?,
            engines: engines.clone(),
            fragments: cache.fragments(),
            stream_signer: MessageVerifier::new(keys.generate_key("turbo-stream")),
            cable_path: config.cable.path.clone(),
            mark_errors: config.views.field_with_errors,
            strict_loading: config.views.strict_loading,
            rich_text: rich_text.clone(),
            extensions: helpers,
        };

        let mailer = crate::mailer::Mailer::new(&config, self.mail)?;
        let storage = crate::storage::Storage::new(&config, self.storage)?;
        let mut jobs = self.jobs;
        if !self.mailboxes.is_empty() || config.mailbox.ingress.is_some() {
            if databases.primary().is_none() {
                return Err(Error::Config("mailboxes need a database: set database.url".into()));
            }
            if !config.mailbox.service.is_empty() {
                storage.service(&config.mailbox.service)?;
            }
            jobs.recurring.push(crate::jobs::Recurring::new("every day at 4:40am", &crate::mailbox::IncinerationJob {})?);
        }
        let views = ViewEngine::new(&config, services);
        views.check_mounts(&routes)?;

        // The parts that need the whole app get to know it before it's complete.
        let app = App(Arc::new_cyclic(|app| AppInner {
            routes,
            views,
            assets,
            public: config.files_in("public"),
            translations,
            cache,
            limits: kept.with_namespace("rate-limit"),
            sessions,
            cookie_encryptor: MessageEncryptor::new(keys.generate_key("authenticated encrypted cookie")),
            keys,
            allowed_hosts,
            trusted_proxies,
            migrations: self.migrations,
            migrated: AtomicBool::new(false),
            seeds: engines.into_iter().flat_map(|engine| engine.seeds).chain(self.seeds).collect(),
            middleware: self.middleware,
            extensions: state,
            jobs: crate::jobs::JobSystem::new(&config, jobs, app.clone()),
            mailer: mailer.of_app(app.clone()),
            cable: crate::cable::Cable::new(&config, self.cable, app.clone()),
            storage: storage.of_app(app.clone()),
            mailboxes: crate::mailbox::Mailboxes::new(&config, self.mailboxes, app.clone()),
            rich_text,
            watchers: self.watchers,
            ending: watch::channel(false).0,
            clock: Clock::default(),
            databases,
            config: *config,
        }));
        let encryption = app.config().encryption.keys()?;
        for (name, db) in app.databases().all() {
            db.set_app(app.downgrade(), name);
            if let Some(encryption) = encryption.clone() {
                db.encrypt_with(encryption);
            }
        }
        for initializer in self.initializers {
            initializer(&app);
        }
        Ok(app)
    }

    /// Build the app and run the command-line interface (`server`, `db:migrate`, `routes`, ...).
    pub async fn run(self) -> Result<()> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        crate::cli::run(self, args).await
    }
}
