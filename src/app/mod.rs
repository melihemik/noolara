//! The application: configuration, services and what happens to a request.
//!
//! ```no_run
//! use noolara::prelude::*;
//!
//! #[tokio::main]
//! async fn main() -> noolara::Result<()> {
//!     Application::new()?
//!         .routes(|r| {
//!             r.root(|_c: Context| async { Ok(Response::text("Hello from noolara")) });
//!         })
//!         .run()
//!         .await
//! }
//! ```
//!
//! # What happens to a request
//!
//! 1. It's refused if it is for an unknown host (`security.allowed_hosts`), and redirected if it
//!    has to be HTTPS (`security.force_ssl`).
//! 2. Questions of browsers about other sites are answered (`[cors]`), and so are requests for
//!    files in `public/` and assets.
//! 3. The parameters are read, the route is looked up, and the session is read.
//! 4. [`Middleware`], the check against forged requests, the filters of the
//!    controllers and the action run.
//! 5. If something went wrong there is an error page: `app/views/errors/404.html` (in the
//!    layout), `public/404.html` or a built-in one, and JSON for those who want that.
//! 6. The session is written, and headers are added. If the client has the page already it
//!    only gets "304 Not Modified".

mod assets;
pub(crate) mod builder;
mod cors;
pub(crate) mod databases;
mod dispatch;
pub mod engine;
mod errors;
mod files;
mod hosts;
mod importmap;
mod schema;
mod session;
mod static_files;

pub use assets::Assets;
pub use builder::Application;
pub use engine::Engine;
pub(crate) use engine::Installed;
pub use files::Files;
pub(crate) use files::{Content, Root};
pub(crate) use importmap::ImportMap;

use crate::cache::Cache;
use crate::config::Config;
use crate::controller::Context;
use crate::error::{Error, Result};
use crate::http::Response;
use crate::http::network::TrustedProxies;
use crate::i18n::{I18n, Translations};
use crate::monitoring::Watchers;
use crate::record::{Db, Migration, Migrator};
use crate::routing::{BoxFuture, Handler, RouteTable};
use crate::security::{KeyGenerator, MessageEncryptor, MessageVerifier};
use crate::support::current::{self, Region};
use crate::support::time::Clock;
use crate::view::ViewEngine;
use databases::{AllMigrations, Databases, PRIMARY};
use hosts::AllowedHosts;
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use tokio::sync::watch;

/// Middleware: receives the context and the rest of the chain.
///
/// ```no_run
/// # use noolara::prelude::*;
/// # fn f(app: Application) -> Application {
/// app.middleware(|c: Context, next: Next| async move {
///     let mut res = next(c).await?;
///     res.set_header("x-powered-by", "noolara");
///     Ok(res)
/// })
/// # }
/// ```
pub type Middleware = Arc<dyn Fn(Context, Next) -> BoxFuture<Result<Response>> + Send + Sync>;
/// The remainder of the middleware chain.
pub type Next = Handler;

type SeedFn = Arc<dyn Fn(App) -> BoxFuture<Result<()>> + Send + Sync>;

pub(crate) struct AppInner {
    config: Config,
    databases: Databases,
    routes: Arc<RouteTable>,
    views: ViewEngine,
    assets: Arc<Assets>,
    /// The files in `public`.
    public: Root,
    translations: Arc<Translations>,
    cache: Cache,
    /// Counts for rate limits.
    limits: Cache,
    /// Unless they are in cookies.
    sessions: Option<Cache>,
    keys: KeyGenerator,
    cookie_encryptor: MessageEncryptor,
    allowed_hosts: AllowedHosts,
    trusted_proxies: TrustedProxies,
    migrations: AllMigrations,
    /// Whether all migrations are known to have run.
    migrated: AtomicBool,
    /// Those of engines come first.
    seeds: Vec<SeedFn>,
    middleware: Vec<Middleware>,
    extensions: HashMap<TypeId, Arc<dyn Any + Send + Sync>>,
    jobs: crate::jobs::JobSystem,
    mailer: crate::mailer::Mailer,
    cable: crate::cable::Cable,
    storage: crate::storage::Storage,
    mailboxes: crate::mailbox::Mailboxes,
    rich_text: Arc<crate::rich_text::Settings>,
    watchers: Watchers,
    /// Whether the server has been asked to stop.
    ending: watch::Sender<bool>,
    clock: Clock,
}

/// A running application. Cheap to clone.
#[derive(Clone)]
pub struct App(Arc<AppInner>);

impl std::fmt::Debug for App {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("App").field("env", &self.config().env).finish_non_exhaustive()
    }
}

impl App {
    pub(crate) fn downgrade(&self) -> std::sync::Weak<AppInner> {
        Arc::downgrade(&self.0)
    }

    pub(crate) fn upgrade(weak: &std::sync::Weak<AppInner>) -> Option<App> {
        weak.upgrade().map(App)
    }

    pub fn config(&self) -> &Config {
        &self.0.config
    }

    /// The database, or an error if the app has none.
    pub fn db(&self) -> Result<&Db> {
        self.0.databases.get(None)
    }

    /// The database, if the app has one.
    pub fn database(&self) -> Option<&Db> {
        self.0.databases.primary()
    }

    /// Another database than the main one, by the name that it has in the settings, see
    /// [several databases](crate::record::db#several-databases).
    pub fn db_of(&self, name: &str) -> Result<&Db> {
        self.0.databases.get(Some(name))
    }

    pub(crate) fn databases(&self) -> &Databases {
        &self.0.databases
    }

    pub fn routes(&self) -> &RouteTable {
        &self.0.routes
    }

    pub fn views(&self) -> &ViewEngine {
        &self.0.views
    }

    pub fn assets(&self) -> &Assets {
        &self.0.assets
    }

    fn public(&self) -> &Root {
        &self.0.public
    }

    /// The [translations](crate::i18n) as they are now.
    pub fn i18n(&self) -> Arc<I18n> {
        self.0.translations.get()
    }

    /// The [cache](crate::cache).
    pub fn cache(&self) -> &Cache {
        &self.0.cache
    }

    pub(crate) fn limits(&self) -> &Cache {
        &self.0.limits
    }

    fn sessions(&self) -> Option<&Cache> {
        self.0.sessions.as_ref()
    }

    pub fn jobs(&self) -> &crate::jobs::JobSystem {
        &self.0.jobs
    }

    pub fn mailer(&self) -> &crate::mailer::Mailer {
        &self.0.mailer
    }

    pub fn cable(&self) -> &crate::cable::Cable {
        &self.0.cable
    }

    pub fn storage(&self) -> &crate::storage::Storage {
        &self.0.storage
    }

    /// Where [incoming mails](crate::mailbox) are taken.
    pub fn mailboxes(&self) -> &crate::mailbox::Mailboxes {
        &self.0.mailboxes
    }

    pub(crate) fn rich_text(&self) -> &Arc<crate::rich_text::Settings> {
        &self.0.rich_text
    }

    pub fn migrations(&self) -> &[Box<dyn Migration>] {
        self.0.migrations.get(PRIMARY).map_or(&[], |migrations| migrations.all.as_slice())
    }

    pub(crate) fn watchers(&self) -> &Watchers {
        &self.0.watchers
    }

    pub(crate) fn trusted_proxies(&self) -> &TrustedProxies {
        &self.0.trusted_proxies
    }

    /// `Rails.application.message_verifier(purpose)`.
    pub fn message_verifier(&self, purpose: &str) -> MessageVerifier {
        MessageVerifier::new(self.0.keys.generate_key(purpose))
    }

    /// The encryptor for the encrypted cookie of this name. What it encrypts is of no use in
    /// another cookie.
    pub fn cookie_encryptor(&self, name: &str) -> MessageEncryptor {
        self.0.cookie_encryptor.for_purpose(&format!("cookie.{name}"))
    }

    /// Host authorization (`config.hosts`): empty `allowed_hosts` allows every host.
    pub fn is_host_allowed(&self, host: &str) -> bool {
        self.0.allowed_hosts.allows(host)
    }

    /// Whether another site may use this one, see `security.trusted_origins`.
    pub fn trusts_origin(&self, origin: &str) -> bool {
        cors::is_listed(origin, self.config().security.trusted_origins.iter().map(String::as_str))
    }

    /// A value registered with [`Application::manage`].
    pub fn state<T: Any + Send + Sync>(&self) -> Option<&T> {
        self.0.extensions.get(&TypeId::of::<T>()).and_then(|b| b.downcast_ref::<T>())
    }

    /// Completes when the server is asked to stop. Responses and tasks that would go on for ever
    /// should end then, because the server waits for them.
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # async fn look_around() {}
    /// # fn f(app: App) {
    /// tokio::spawn(async move {
    ///     tokio::select! {
    ///         _ = app.ending() => log::info!("bye"),
    ///         _ = look_around() => {}
    ///     }
    /// });
    /// # }
    /// ```
    pub fn ending(&self) -> impl Future<Output = ()> + Send + use<> {
        let mut ending = self.0.ending.subscribe();
        async move {
            let _ = ending.wait_for(|ending| *ending).await;
        }
    }

    pub(crate) fn end(&self) {
        self.0.ending.send_replace(true);
    }

    pub(crate) fn has_seeds(&self) -> bool {
        !self.0.seeds.is_empty()
    }

    /// Run `db/seeds`, after those of [engines](engine).
    pub async fn seed(&self) -> Result<()> {
        for seeds in &self.0.seeds {
            self.scope(seeds(self.clone())).await?;
        }
        Ok(())
    }

    /// The app that the running request, job or seed belongs to. That way models can use it, for
    /// example to send mail in an `after_commit`.
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # async fn f() -> noolara::Result<()> {
    /// App::current()?.cable().broadcast("news", "Something has happened").await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// In tests it's the app of the last [`TestClient`](crate::testing::TestClient). Fails
    /// elsewhere, as in scripts and tasks started with `tokio::spawn`. Those have to be run with
    /// [`App::scope`].
    pub fn current() -> Result<App> {
        current::app()
            .or_else(current::app_of_test)
            .ok_or_else(|| Error::msg("this doesn't run in a request, a job or `app.scope`, so there is no current app"))
    }

    /// The current app, or else the one that uses this database.
    pub(crate) fn of(db: &Db) -> Result<App> {
        let missing = || Error::msg("this needs an app: build one with this database, or use `app.scope`");
        current::app().or_else(|| db.app()).or_else(current::app_of_test).ok_or_else(missing)
    }

    /// Run something with the application's translations, [`App::current`] and room for values in
    /// [`current`], as requests and jobs do. What is started by a request still belongs to it for
    /// the log and for those who [watch](crate::monitoring) the app.
    ///
    /// ```no_run
    /// # use noolara::prelude::*;
    /// # async fn count_words(app: App) {}
    /// # fn f(app: App) {
    /// tokio::spawn(app.scope(count_words(app.clone())));
    /// # }
    /// ```
    pub fn scope<F: Future>(&self, future: F) -> impl Future<Output = F::Output> + use<F> {
        current::scope_with(current::Surroundings { id: current::id(), context: current::context(), ..self.surroundings() }, future)
    }

    /// The same if there is no current app yet. What belongs to a request or a job stays there.
    pub(crate) async fn ensure_scope<T>(&self, work: impl Future<Output = T>) -> T {
        match current::app() {
            Some(_) => work.await,
            None => self.scope(work).await,
        }
    }

    pub(crate) fn scope_for<F: Future>(
        &self,
        id: Option<Arc<str>>,
        region: Option<Region>,
        future: F,
    ) -> impl Future<Output = F::Output> + use<F> {
        let surroundings = self.surroundings();
        let region = region.unwrap_or(surroundings.region);
        current::scope_with(current::Surroundings { region, id, ..surroundings }, future)
    }

    /// What requests and jobs start with.
    pub(crate) fn surroundings(&self) -> current::Surroundings {
        // If there is a mistake in one of the files, `respond` shows it.
        self.0.translations.refresh().ok();
        current::Surroundings { app: Some(self.clone()), i18n: self.i18n(), region: self.region(), ..Default::default() }
    }

    /// The language and time zone of those who haven't chosen any.
    pub(crate) fn region(&self) -> Region {
        Region { locale: self.i18n().default_locale().to_string(), zone: self.config().time_zone }
    }

    /// What time it is, which tests can change.
    pub(crate) fn clock(&self) -> &Clock {
        &self.0.clock
    }

    /// A migrator over the app's migrations plus the framework's own tables
    /// (jobs, Action Cable, Active Storage).
    pub fn migrator(&self) -> Result<Migrator<'_>> {
        self.migrator_of(PRIMARY)
    }

    /// The same for another database than the main one, see [`App::db_of`].
    pub fn migrator_of(&self, database: &str) -> Result<Migrator<'_>> {
        Ok(databases::migrator(self.config(), database, self.db_of(database)?, &self.0.migrations))
    }

    /// Apply pending migrations in all databases; returns the applied versions.
    pub async fn migrate(&self) -> Result<Vec<String>> {
        let mut applied = Vec::new();
        for (name, _) in self.databases().all() {
            applied.extend(self.migrator_of(name)?.migrate().await?);
        }
        Ok(applied)
    }

    /// The migrations that have yet to run, in any database.
    pub(crate) async fn pending_migrations(&self) -> Result<Vec<String>> {
        let mut all = Vec::new();
        for (name, _) in self.databases().all() {
            let of = if name == PRIMARY { String::new() } else { format!(" ({name})") };
            all.extend(self.migrator_of(name)?.waiting().await?.into_iter().map(|waiting| waiting + &of));
        }
        Ok(all)
    }
}
