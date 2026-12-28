//! Commands about the database.

use super::args::Args;
use super::in_app;
use crate::app::databases::PRIMARY;
use crate::app::{App, Application};
use crate::config::Config;
use crate::error::{Error, Result};
use crate::record::db::{name_of, redact_url};
use crate::record::{Db, Migrator};

/// The databases that a command is about: the one that `--database` names, or all of them.
fn chosen(config: &Config, args: &Args) -> Result<Vec<String>> {
    let names: Vec<String> = match args.option("--database") {
        Some(name) => vec![name.into()],
        None => config.database_names().map(String::from).collect(),
    };
    for name in &names {
        config.database_of(name)?;
    }
    if names.is_empty() { config.database_of(PRIMARY).map(|_| names) } else { Ok(names) }
}

/// The database that a command is about if it can only be one.
fn one(args: &Args) -> &str {
    args.option("--database").unwrap_or(PRIMARY)
}

/// What the command would destroy is worth more than a mistyped name.
fn check_environment(config: &Config, databases: &[String], command: &str) -> Result<()> {
    if !config.env.is_production() || std::env::var("DISABLE_DATABASE_ENVIRONMENT_CHECK").as_deref() == Ok("1") {
        return Ok(());
    }
    let names = databases.iter().map(|name| Ok(format!("'{}'", name_of(&config.database_of(name)?.url))));
    let names = names.collect::<Result<Vec<_>>>()?;
    Err(Error::msg(format!(
        "{command} would destroy the production database{} {}. If that is what you want, set DISABLE_DATABASE_ENVIRONMENT_CHECK=1",
        if names.len() == 1 { "" } else { "s" },
        names.join(", ")
    )))
}

/// A migrator that says what it does.
fn migrator<'a>(app: &'a App, name: &str) -> Result<Migrator<'a>> {
    let place = if name == PRIMARY { String::new() } else { format!("[{name}] ") };
    Ok(app.migrator_of(name)?.reporting_to(move |line| println!("{place}{line}")))
}

fn say_if_none(done: Vec<String>, nothing: &str) -> Result<()> {
    if done.is_empty() {
        println!("{nothing}");
    }
    Ok(())
}

async fn migrate_all(app: &App, databases: &[String]) -> Result<Vec<String>> {
    let mut done = Vec::new();
    for name in databases {
        done.extend(migrator(app, name)?.migrate().await?);
    }
    update_schemas(app, databases).await;
    Ok(done)
}

/// Write down how the tables look now, where the application wants that.
async fn update_schemas(app: &App, databases: &[String]) {
    for name in databases {
        app.update_schema(name).await.iter().for_each(|line| println!("{line}"));
    }
}

/// Say if a command had nothing to do. Otherwise the tables of the database have changed.
async fn finish(app: &App, database: &str, done: Vec<String>, nothing: &str) -> Result<()> {
    update_schemas(app, &[database.to_string()]).await;
    say_if_none(done, nothing)
}

/// The main database is the one that seeds are for.
async fn seed_if(app: &App, databases: &[String]) -> Result<()> {
    if databases.iter().any(|name| name == PRIMARY) { app.seed().await } else { Ok(()) }
}

pub(super) async fn create(application: Application, args: Args) -> Result<()> {
    for name in chosen(application.config(), &args)? {
        let url = application.config().database_of(&name)?.url;
        match Db::create_database(&url).await? {
            true => println!("Created database '{}'", name_of(&url)),
            false => println!("There is already a database '{}'", name_of(&url)),
        }
    }
    Ok(())
}

pub(super) async fn drop(application: Application, args: Args) -> Result<()> {
    let names = chosen(application.config(), &args)?;
    check_environment(application.config(), &names, "db:drop")?;
    for name in names {
        let url = application.config().database_of(&name)?.url;
        Db::drop_database(&url).await?;
        println!("Dropped database '{}'", name_of(&url));
    }
    Ok(())
}

/// What an application needs before it starts, whatever is there already.
pub(super) async fn prepare(application: Application, args: Args) -> Result<()> {
    let names = chosen(application.config(), &args)?;
    for name in &names {
        let url = application.config().database_of(name)?.url;
        if Db::create_database(&url).await? {
            println!("Created database '{}'", name_of(&url));
        }
    }
    let prepare = async |app: App| {
        let is_new = app.database().is_some() && app.migrator()?.applied_versions().await?.is_empty();
        migrate_all(&app, &names).await?;
        if is_new { seed_if(&app, &names).await } else { Ok(()) }
    };
    in_app(application, prepare).await
}

pub(super) async fn setup(application: Application, args: Args) -> Result<()> {
    let names = chosen(application.config(), &args)?;
    for name in &names {
        Db::create_database(&application.config().database_of(name)?.url).await?;
    }
    let set_up = async |app: App| {
        migrate_all(&app, &names).await?;
        seed_if(&app, &names).await
    };
    in_app(application, set_up).await
}

pub(super) async fn reset(application: Application, args: Args, seeds: bool) -> Result<()> {
    let names = chosen(application.config(), &args)?;
    check_environment(application.config(), &names, if seeds { "db:reset" } else { "db:migrate:reset" })?;
    for name in &names {
        let url = application.config().database_of(name)?.url;
        Db::drop_database(&url).await?;
        Db::create_database(&url).await?;
    }
    let set_up = async |app: App| {
        if seeds {
            migrate_all(&app, &names).await?;
            return seed_if(&app, &names).await;
        }
        // One by one, to see whether they still work.
        for name in &names {
            migrator(&app, name)?.with_schema_of(None).migrate().await?;
        }
        update_schemas(&app, &names).await;
        Ok(())
    };
    in_app(application, set_up).await
}

pub(super) async fn migrate(app: App, args: Args) -> Result<()> {
    let nothing = "There is nothing to migrate.";
    match args.variable("VERSION") {
        Some(version) => finish(&app, one(&args), migrator(&app, one(&args))?.migrate_to(&version).await?, nothing).await,
        None => say_if_none(migrate_all(&app, &chosen(app.config(), &args)?).await?, nothing),
    }
}

pub(super) async fn up(app: App, args: Args) -> Result<()> {
    let done = migrator(&app, one(&args))?.up(&args.version()?).await?;
    finish(&app, one(&args), done, "It has run already.").await
}

pub(super) async fn down(app: App, args: Args) -> Result<()> {
    let done = migrator(&app, one(&args))?.down(&args.version()?).await?;
    finish(&app, one(&args), done, "It hasn't run yet.").await
}

pub(super) async fn redo(app: App, args: Args) -> Result<()> {
    let migrator = migrator(&app, one(&args))?;
    let done = match args.variable("VERSION") {
        Some(version) => {
            migrator.down(&version).await?;
            migrator.up(&version).await?
        }
        None => migrator.redo(args.steps()?).await?,
    };
    finish(&app, one(&args), done, "There is nothing to revert.").await
}

pub(super) async fn rollback(app: App, args: Args) -> Result<()> {
    let done = migrator(&app, one(&args))?.rollback(args.steps()?).await?;
    finish(&app, one(&args), done, "There is nothing to revert.").await
}

pub(super) async fn forward(app: App, args: Args) -> Result<()> {
    let done = migrator(&app, one(&args))?.forward(args.steps()?).await?;
    finish(&app, one(&args), done, "There is nothing to migrate.").await
}

pub(super) async fn dump_schema(app: App, args: Args) -> Result<()> {
    let is_meant = |name: &String| args.option("--database").is_some() || name == PRIMARY || app.is_migrated_by_application(name);
    for name in chosen(app.config(), &args)?.iter().filter(|name| is_meant(name)) {
        let schema = app.read_schema(name).await?;
        let path = schema.path.display();
        println!("{}", if schema.write(app.config())? { format!("Wrote {path}") } else { format!("{path} is up to date") });
        if let Some(version) = schema.file.unknown.last() {
            println!("The database has seen migration {version}, which isn't here. Does it come from another branch?");
        }
        schema.warnings().iter().for_each(|line| println!("{line}"));
        if !app.has_schema(name) {
            let module = schema.path.file_stem().unwrap_or_default().to_string_lossy();
            let database = if name == PRIMARY { "schema(".to_string() } else { format!("schema_of({name:?}, ") };
            println!("To make new databases from it, add `pub mod {module};` to src/db/mod.rs and this to the application:");
            println!("    .{database}db::{module}::define)");
        }
    }
    Ok(())
}

pub(super) async fn load_schema(app: App, args: Args) -> Result<()> {
    let mut names = chosen(app.config(), &args)?;
    if args.option("--database").is_none() {
        names.retain(|name| app.has_schema(name));
    }
    if names.is_empty() {
        return Err(Error::msg("the application has no schema: db:schema:dump writes one and says how to use it"));
    }
    for name in &names {
        migrator(&app, name)?.load_schema().await?;
    }
    Ok(())
}

pub(super) async fn version(app: App, args: Args) -> Result<()> {
    println!("{}", app.migrator_of(one(&args))?.current_version().await?.unwrap_or_else(|| "0".into()));
    Ok(())
}

pub(super) async fn abort_if_pending(app: App) -> Result<()> {
    let pending = app.pending_migrations().await?;
    if pending.is_empty() { Ok(()) } else { Err(Error::PendingMigrations(pending)) }
}

pub(super) async fn status(app: App, args: Args) -> Result<()> {
    for (i, name) in chosen(app.config(), &args)?.iter().enumerate() {
        println!("{}Database: {}\n", if i == 0 { "" } else { "\n" }, redact_url(app.db_of(name)?.url()));
        let all = app.migrator_of(name)?.status().await?;
        // Those of engines are longer: shop.20260101120000.
        let width = all.iter().map(|migration| migration.version.len()).max().unwrap_or(0).max(14);
        println!("Status  {:<width$}  Name", "Version");
        println!("{}", "-".repeat(42 + width));
        for migration in all {
            println!("{:<6}  {:<width$}  {}", if migration.applied { "up" } else { "down" }, migration.version, migration.name);
        }
    }
    Ok(())
}

pub(super) async fn seed(app: App) -> Result<()> {
    if !app.has_seeds() {
        println!("There are no seeds; `Application::seeds` says what they are.");
    }
    app.seed().await
}

async fn empty(app: &App, args: &Args, command: &str) -> Result<()> {
    let names = chosen(app.config(), args)?;
    check_environment(app.config(), &names, command)?;
    for name in &names {
        app.db_of(name)?.truncate_all().await?;
    }
    Ok(())
}

pub(super) async fn truncate_all(app: App, args: Args) -> Result<()> {
    empty(&app, &args, "db:truncate_all").await
}

pub(super) async fn replant(app: App, args: Args) -> Result<()> {
    empty(&app, &args, "db:seed:replant").await?;
    seed(app).await
}

pub(super) async fn load_fixtures(app: App) -> Result<()> {
    check_environment(app.config(), &chosen(app.config(), &Args::default())?, "db:fixtures:load")?;
    let fixtures = match crate::testing::Fixtures::load_all(&app).await {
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
