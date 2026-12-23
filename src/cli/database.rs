//! Commands about the database.

use super::args::Args;
use super::in_app;
use crate::app::{App, Application};
use crate::config::Config;
use crate::error::{Error, Result};
use crate::record::db::{name_of, redact_url};
use crate::record::{Db, Migrator};

/// What the command would destroy is worth more than a mistyped name.
fn check_environment(config: &Config, command: &str) -> Result<()> {
    if !config.env.is_production() || std::env::var("DISABLE_DATABASE_ENVIRONMENT_CHECK").as_deref() == Ok("1") {
        return Ok(());
    }
    let database = name_of(&config.database.url);
    Err(Error::msg(format!(
        "{command} would destroy the production database '{database}'. If that is what you want, set DISABLE_DATABASE_ENVIRONMENT_CHECK=1"
    )))
}

fn url_of(config: &Config) -> Result<&str> {
    match config.database.url.as_str() {
        "" => Err(Error::Config("database.url is not set".into())),
        url => Ok(url),
    }
}

/// A migrator that says what it does.
fn migrator(app: &App) -> Result<Migrator<'_>> {
    Ok(app.migrator()?.reporting_to(|line| println!("{line}")))
}

fn say_if_none(done: Vec<String>, nothing: &str) -> Result<()> {
    if done.is_empty() {
        println!("{nothing}");
    }
    Ok(())
}

pub(super) async fn create(application: Application) -> Result<()> {
    let url = url_of(application.config())?;
    match Db::create_database(url).await? {
        true => println!("Created database '{}'", name_of(url)),
        false => println!("There is already a database '{}'", name_of(url)),
    }
    Ok(())
}

pub(super) async fn drop(application: Application) -> Result<()> {
    let url = url_of(application.config())?;
    check_environment(application.config(), "db:drop")?;
    Db::drop_database(url).await?;
    println!("Dropped database '{}'", name_of(url));
    Ok(())
}

/// What an application needs before it starts, whatever is there already.
pub(super) async fn prepare(application: Application) -> Result<()> {
    let url = url_of(application.config())?;
    if Db::create_database(url).await? {
        println!("Created database '{}'", name_of(url));
    }
    let prepare = async |app: App| {
        let is_new = app.migrator()?.current_version().await?.is_none();
        migrator(&app)?.migrate().await?;
        if is_new { app.seed().await } else { Ok(()) }
    };
    in_app(application, prepare).await
}

pub(super) async fn setup(application: Application) -> Result<()> {
    Db::create_database(url_of(application.config())?).await?;
    let set_up = async |app: App| {
        migrator(&app)?.migrate().await?;
        app.seed().await
    };
    in_app(application, set_up).await
}

pub(super) async fn reset(application: Application, seeds: bool) -> Result<()> {
    let url = url_of(application.config())?;
    check_environment(application.config(), if seeds { "db:reset" } else { "db:migrate:reset" })?;
    Db::drop_database(url).await?;
    Db::create_database(url).await?;
    let set_up = async |app: App| {
        migrator(&app)?.migrate().await?;
        if seeds { app.seed().await } else { Ok(()) }
    };
    in_app(application, set_up).await
}

pub(super) async fn migrate(app: App, args: Args) -> Result<()> {
    let migrator = migrator(&app)?;
    let done = match args.variable("VERSION") {
        Some(version) => migrator.migrate_to(&version).await?,
        None => migrator.migrate().await?,
    };
    say_if_none(done, "There is nothing to migrate.")
}

pub(super) async fn up(app: App, args: Args) -> Result<()> {
    say_if_none(migrator(&app)?.up(&args.version()?).await?, "It has run already.")
}

pub(super) async fn down(app: App, args: Args) -> Result<()> {
    say_if_none(migrator(&app)?.down(&args.version()?).await?, "It hasn't run yet.")
}

pub(super) async fn redo(app: App, args: Args) -> Result<()> {
    let migrator = migrator(&app)?;
    let done = match args.variable("VERSION") {
        Some(version) => {
            migrator.down(&version).await?;
            migrator.up(&version).await?
        }
        None => migrator.redo(args.steps()?).await?,
    };
    say_if_none(done, "There is nothing to revert.")
}

pub(super) async fn rollback(app: App, args: Args) -> Result<()> {
    say_if_none(migrator(&app)?.rollback(args.steps()?).await?, "There is nothing to revert.")
}

pub(super) async fn forward(app: App, args: Args) -> Result<()> {
    say_if_none(migrator(&app)?.forward(args.steps()?).await?, "There is nothing to migrate.")
}

pub(super) async fn version(app: App) -> Result<()> {
    println!("{}", app.migrator()?.current_version().await?.unwrap_or_else(|| "0".into()));
    Ok(())
}

pub(super) async fn abort_if_pending(app: App) -> Result<()> {
    let pending = app.migrator()?.pending().await?;
    match pending.is_empty() {
        true => Ok(()),
        false => Err(Error::PendingMigrations(pending.iter().map(|m| format!("{} {}", m.version(), m.name())).collect())),
    }
}

pub(super) async fn status(app: App) -> Result<()> {
    println!("Database: {}\n", redact_url(app.db()?.url()));
    println!("Status  Version         Name");
    println!("{}", "-".repeat(56));
    for migration in app.migrator()?.status().await? {
        println!("{:<6}  {:<14}  {}", if migration.applied { "up" } else { "down" }, migration.version, migration.name);
    }
    Ok(())
}

pub(super) async fn seed(app: App) -> Result<()> {
    if !app.has_seeds() {
        println!("There are no seeds; `Application::seeds` says what they are.");
    }
    app.seed().await
}

pub(super) async fn truncate_all(app: App) -> Result<()> {
    check_environment(app.config(), "db:truncate_all")?;
    app.db()?.truncate_all().await
}

pub(super) async fn replant(app: App) -> Result<()> {
    check_environment(app.config(), "db:seed:replant")?;
    app.db()?.truncate_all().await?;
    seed(app).await
}

pub(super) async fn load_fixtures(app: App) -> Result<()> {
    let db = app.db()?;
    check_environment(app.config(), "db:fixtures:load")?;
    let fixtures = match crate::testing::Fixtures::load(db, app.config().path("tests/fixtures")).await {
        // What others refer to can't be replaced.
        Err(e) if e.to_string().to_lowercase().contains("foreign key") => {
            return Err(Error::msg(format!(
                "{e}\nIf that is because of rows in other tables, `cargo run -- db:truncate_all` empties all of them"
            )));
        }
        loaded => loaded?,
    };
    fixtures.counts().iter().for_each(|(table, count)| println!("{count:>6}  {table}"));
    Ok(())
}
