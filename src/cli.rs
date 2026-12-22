//! The application command line (`bin/rails`): `cargo run -- <command>`.

use crate::app::{App, Application};
use crate::config::{Config, Credentials, LogConfig};
use crate::error::{Error, Result};
use crate::record::Db;
use crate::record::db::{Dialect, redact_url, sqlite_path};
use crate::support::current;
use std::io::Write;

const HELP: &str = "\
Usage: cargo run -- <command> [options]

  server, s [-p PORT] [-b HOST]   Start the web server (default command)
  routes [-g PATTERN]             List all routes
  db:create                       Create the database
  db:drop                         Drop the database
  db:migrate [VERSION=x]          Run pending migrations
  db:rollback [STEP=n]            Revert the last migration(s)
  db:migrate:status               Show migration status
  db:seed                         Load seed data
  db:setup                        db:create + db:migrate + db:seed
  db:prepare                      db:create (if needed) + db:migrate
  db:reset                        db:drop + db:setup
  jobs:work [--queues a,b*] [--workers n]
                                  Do the jobs that wait in the database
  jobs:stats                      Show how many jobs there are
  jobs:failed                     List failed jobs
  jobs:retry [ID]                 Try all failed jobs again, or one of them
  jobs:discard [ID]               Forget all failed jobs, or one of them
  jobs:clear                      Remove finished jobs from the database
  storage:purge_unattached [--older-than HOURS]
                                  Delete files that no record needs (after 48 hours)
  credentials:show                Print decrypted credentials
  credentials:edit                Edit credentials with $EDITOR
  secret                          Generate a secret key base
  generate, g <generator> ...     Run a generator (see `noolara help generate`)
  about                           Framework and environment information
";

fn env_arg(args: &[String], key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    args.iter().find_map(|a| a.strip_prefix(&prefix).map(String::from)).or_else(|| std::env::var(key).ok())
}

fn flag(args: &[String], short: &str, long: &str) -> Option<String> {
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == short || a == long {
            return it.next().cloned();
        }
        if let Some(v) = a.strip_prefix(&format!("{long}=")) {
            return Some(v.to_string());
        }
    }
    None
}

fn init_logging(settings: &LogConfig) {
    let mut filter = settings.level.clone();
    if matches!(filter.as_str(), "info" | "debug" | "trace") {
        // What goes on inside of the libraries is rarely of interest.
        filter.push_str(",actix_server=warn,actix_http=info,actix_web=info,mio=info,hyper=info,sqlx=warn");
    }
    let shows_id = settings.request_id;
    let _ = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(filter))
        .format(move |line, record| {
            let style = line.default_level_style(record.level());
            write!(line, "[{style}{:<5}{style:#}] ", record.level())?;
            if let Some(id) = current::id().filter(|_| shows_id) {
                write!(line, "[{id}] ")?;
            }
            writeln!(line, "{}", record.args())
        })
        .try_init();
}

/// Run a command against an application.
pub async fn run(application: Application, args: Vec<String>) -> Result<()> {
    init_logging(&application.config().log);
    let command = args.first().cloned().unwrap_or_else(|| "server".into());
    let rest: Vec<String> = args.iter().skip(1).cloned().collect();
    match command.as_str() {
        "help" | "-h" | "--help" => {
            if rest.first().map(|s| s == "generate").unwrap_or(false) {
                println!("{}", crate::generators::HELP);
            } else {
                println!("{HELP}");
            }
            Ok(())
        }
        "secret" => {
            println!("{}", crate::security::generate_secret());
            Ok(())
        }
        "credentials:show" => {
            let c = application.config();
            match Credentials::new(&c.root, c.env).read_plaintext()? {
                Some(text) => println!("{text}"),
                None => println!("No credentials file (config/credentials.toml.enc). Run credentials:edit to create one."),
            }
            Ok(())
        }
        "credentials:edit" => edit_credentials(application.config()),
        "generate" | "g" => crate::generators::generate(&application.config().root, &rest),
        "db:create" => db_create(application.config()).await,
        "db:drop" => db_drop(application.config()).await,
        "db:reset" => {
            db_drop(application.config()).await?;
            db_create(application.config()).await?;
            let app = application.build().await?;
            migrate(&app, None).await?;
            app.seed().await
        }
        "db:setup" => {
            db_create(application.config()).await?;
            let app = application.build().await?;
            migrate(&app, None).await?;
            app.seed().await
        }
        "db:prepare" => {
            db_create(application.config()).await?;
            let app = application.build().await?;
            migrate(&app, None).await.map(|_| ())
        }
        _ => {
            let application = with_options(application, &command, &rest)?;
            let app = application.build().await?;
            let outcome = run_app_command(&app, &command, &rest).await;
            // Jobs in memory would get lost.
            app.jobs().stop().await;
            outcome
        }
    }
}

/// Options that are for this process only and take precedence over the settings.
fn with_options(application: Application, command: &str, rest: &[String]) -> Result<Application> {
    if command != "jobs:work" {
        return Ok(application);
    }
    let queues = flag(rest, "-q", "--queues").map(|names| names.split(',').map(|name| name.trim().to_string()).collect());
    let workers = match flag(rest, "-w", "--workers") {
        Some(count) => Some(count.parse().map_err(|_| Error::Config(format!("--workers: {count:?} is no number")))?),
        None => None,
    };
    Ok(application.configure(|config| {
        config.jobs.queues = queues.unwrap_or(std::mem::take(&mut config.jobs.queues));
        config.jobs.workers = workers.unwrap_or(config.jobs.workers);
    }))
}

/// The id of a failed job, or none for all of them.
fn job_id(rest: &[String]) -> Result<Option<i64>> {
    let id = |text: &String| text.trim_start_matches('#').parse().map_err(|_| Error::Config(format!("{text:?} is not the id of a job")));
    rest.first().map(id).transpose()
}

async fn run_app_command(app: &App, command: &str, rest: &[String]) -> Result<()> {
    match command {
        "server" | "s" => {
            let port = match flag(rest, "-p", "--port") {
                Some(p) => Some(p.parse::<u16>().map_err(|_| Error::Config(format!("invalid port {p}")))?),
                None => None,
            };
            serve_with(app, flag(rest, "-b", "--binding"), port).await
        }
        "routes" => {
            let table = app.routes().describe();
            match flag(rest, "-g", "--grep") {
                Some(pat) => {
                    let mut lines = table.lines();
                    if let Some(header) = lines.next() {
                        println!("{header}");
                    }
                    for l in lines.filter(|l| l.contains(&pat)) {
                        println!("{l}");
                    }
                }
                None => println!("{table}"),
            }
            Ok(())
        }
        "db:migrate" => migrate(app, env_arg(rest, "VERSION")).await.map(|_| ()),
        "db:rollback" => {
            let steps = env_arg(rest, "STEP").and_then(|s| s.parse().ok()).unwrap_or(1);
            for v in app.migrator()?.rollback(steps).await? {
                println!("== {v}: reverted");
            }
            Ok(())
        }
        "db:migrate:status" => {
            println!("\ndatabase: {}\n", redact_url(&app.config().database.url));
            println!(" Status   Migration ID    Migration Name");
            println!("--------------------------------------------------");
            for s in app.migrator()?.status().await? {
                println!("  {:<6}  {:<14}  {}", if s.applied { "up" } else { "down" }, s.version, s.name);
            }
            Ok(())
        }
        "db:seed" => app.seed().await,
        "jobs:work" => app.jobs().work().await,
        "jobs:stats" => {
            println!("{}", app.jobs().stats().await?);
            Ok(())
        }
        "jobs:failed" => {
            for job in app.jobs().failed().await? {
                println!("#{} {} {}", job.id, job.name, job.arguments);
                println!("  failed at {} after {} attempts: {}", job.failed_at.format("%Y-%m-%d %H:%M UTC"), job.attempts, job.error);
            }
            Ok(())
        }
        "jobs:retry" => {
            match job_id(rest)? {
                Some(id) => app.jobs().retry(id).await.map(|_| println!("Job #{id} will be tried again"))?,
                None => println!("Failed jobs that will be tried again: {}", app.jobs().retry_failed().await?),
            }
            Ok(())
        }
        "jobs:discard" => {
            match job_id(rest)? {
                Some(id) => app.jobs().discard(id).await.map(|_| println!("Job #{id} is forgotten"))?,
                None => println!("Failed jobs that are forgotten: {}", app.jobs().discard_failed().await?),
            }
            Ok(())
        }
        "jobs:clear" => {
            println!("Finished jobs that were removed: {}", app.jobs().clear_finished().await?);
            Ok(())
        }
        "storage:purge_unattached" => {
            let hours = flag(rest, "-o", "--older-than").map_or(Ok(48), |hours| hours.parse::<u32>());
            let hours = hours.map_err(|_| Error::msg("--older-than needs a number of hours"))?;
            let db = app.db().ok_or_else(|| Error::Config("files need a database: set database.url".into()))?;
            let purged = app.storage().purge_unattached(db, chrono::Duration::hours(hours.into())).await?;
            println!("Files that were deleted: {purged}");
            Ok(())
        }
        "about" => {
            let c = app.config();
            println!("About your application's environment");
            println!("noolara version          {}", env!("CARGO_PKG_VERSION"));
            println!("Application name         {}", c.app_name);
            println!("Environment              {}", c.env.as_str());
            println!("Application root         {}", c.root.display());
            println!("Database                 {}", if c.database.url.is_empty() { "(none)".into() } else { redact_url(&c.database.url) });
            println!("Job adapter              {:?}", c.jobs.adapter);
            println!("Mail delivery            {:?}", c.mailer.delivery_method);
            println!("Routes                   {}", app.routes().routes().len());
            Ok(())
        }
        other => Err(Error::Config(format!("unknown command `{other}`\n\n{HELP}"))),
    }
}

async fn serve_with(app: &App, host: Option<String>, port: Option<u16>) -> Result<()> {
    if app.db().is_some() && app.config().env.is_development() {
        let pending = app.migrator()?.pending().await?;
        if !pending.is_empty() {
            log::warn!("{} pending migration(s); run `cargo run -- db:migrate`", pending.len());
        }
    }
    let host = host.unwrap_or_else(|| app.config().server.host.clone());
    let port = port.unwrap_or(app.config().server.port);
    crate::server::serve_on(app.clone(), &host, port).await
}

async fn migrate(app: &App, version: Option<String>) -> Result<Vec<String>> {
    let migrator = app.migrator()?;
    let applied = match version {
        Some(v) => migrator.migrate_to(&v).await?,
        None => migrator.migrate().await?,
    };
    if applied.is_empty() {
        println!("Nothing to migrate.");
    }
    for v in &applied {
        println!("== {v}: migrated");
    }
    Ok(applied)
}

fn database_name(url: &str) -> Option<(String, String)> {
    // scheme://user:pass@host:port/dbname?params -> (server url, dbname)
    let (base, query) = url.split_once('?').map(|(b, q)| (b, Some(q))).unwrap_or((url, None));
    let idx = base.rfind('/')?;
    let name = &base[idx + 1..];
    if name.is_empty() || base[..idx].ends_with('/') {
        return None;
    }
    let mut server = base[..idx].to_string();
    if let Some(q) = query {
        server = format!("{server}/?{q}");
    }
    Some((server, name.to_string()))
}

async fn db_create(config: &Config) -> Result<()> {
    let url = &config.database.url;
    if url.is_empty() {
        return Err(Error::Config("database.url is not set".into()));
    }
    match Dialect::from_url(url)? {
        Dialect::Sqlite => {
            let db = Db::connect(url).await?;
            db.close().await;
            println!("Created database '{}'", sqlite_path(url).map(|p| p.display().to_string()).unwrap_or_else(|| url.clone()));
        }
        d => {
            let (server, name) = database_name(url).ok_or_else(|| Error::Config("cannot find the database name in the URL".into()))?;
            let admin_url = if d == Dialect::Postgres { format!("{}/postgres", server.trim_end_matches('/')) } else { server };
            let db = Db::connect(&admin_url).await?;
            let sql = format!("CREATE DATABASE {}", d.quote(&name));
            match db.execute(&sql, &[]).await {
                Ok(_) => println!("Created database '{name}'"),
                Err(e) if e.to_string().contains("exists") => println!("Database '{name}' already exists"),
                Err(e) => return Err(e),
            }
            db.close().await;
        }
    }
    Ok(())
}

async fn db_drop(config: &Config) -> Result<()> {
    if config.env.is_production() && std::env::var("DISABLE_DATABASE_ENVIRONMENT_CHECK").as_deref() != Ok("1") {
        return Err(Error::Config("refusing to drop the production database (set DISABLE_DATABASE_ENVIRONMENT_CHECK=1)".into()));
    }
    let url = &config.database.url;
    match Dialect::from_url(url)? {
        Dialect::Sqlite => {
            if let Some(path) = sqlite_path(url) {
                for suffix in ["", "-wal", "-shm", "-journal"] {
                    let p = std::path::PathBuf::from(format!("{}{suffix}", path.display()));
                    if p.exists() {
                        std::fs::remove_file(&p)?;
                    }
                }
                println!("Dropped database '{}'", path.display());
            }
        }
        d => {
            let (server, name) = database_name(url).ok_or_else(|| Error::Config("cannot find the database name in the URL".into()))?;
            let admin_url = if d == Dialect::Postgres { format!("{}/postgres", server.trim_end_matches('/')) } else { server };
            let db = Db::connect(&admin_url).await?;
            db.execute(&format!("DROP DATABASE IF EXISTS {}", d.quote(&name)), &[]).await?;
            db.close().await;
            println!("Dropped database '{name}'");
        }
    }
    Ok(())
}

fn edit_credentials(config: &Config) -> Result<()> {
    let creds = Credentials::new(&config.root, config.env);
    let current = creds.read_plaintext()?.unwrap_or_else(|| {
        format!(
            "# Encrypted with config/master.key (keep it out of version control).\nsecret_key_base = \"{}\"\n\n# [aws]\n# access_key_id = \"...\"\n",
            crate::security::generate_secret()
        )
    });
    let dir = tempfile_dir()?;
    let path = dir.join("credentials.toml");
    std::fs::write(&path, &current)?;
    let editor = std::env::var("VISUAL").or_else(|_| std::env::var("EDITOR")).unwrap_or_else(|_| "vi".into());
    let status =
        std::process::Command::new(&editor).arg(&path).status().map_err(|e| Error::Config(format!("cannot start {editor}: {e}")))?;
    let edited = std::fs::read_to_string(&path)?;
    let _ = std::fs::remove_file(&path);
    if !status.success() {
        return Err(Error::Config(format!("{editor} exited with {status}")));
    }
    creds.write_plaintext(&edited)?;
    println!("File encrypted and saved.");
    Ok(())
}

fn tempfile_dir() -> Result<std::path::PathBuf> {
    let dir = std::env::temp_dir().join(format!("noolara-credentials-{}", crate::support::secure_random_hex(8)));
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn database_names() {
        assert_eq!(
            database_name("postgres://u:p@localhost:5432/blog_dev"),
            Some(("postgres://u:p@localhost:5432".into(), "blog_dev".into()))
        );
        assert_eq!(
            database_name("mysql://root@localhost/app?ssl-mode=disabled"),
            Some(("mysql://root@localhost/?ssl-mode=disabled".into(), "app".into()))
        );
        assert_eq!(database_name("postgres://localhost/"), None);
    }
}
