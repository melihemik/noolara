//! Commands about the application itself.

use super::args::Args;
use crate::app::App;
use crate::app::databases::PRIMARY;
use crate::config::Config;
use crate::error::{Error, Result};
use crate::record::Db;
use crate::record::db::{Dialect, redact_url};
use crate::routing::{describe, describe_expanded};
use crate::server::{Place, serve_at, serve_on};
use crate::support::time::{now, zones};
use crate::support::underscore;
use std::path::Path;

pub(super) async fn server(app: App, args: Args) -> Result<()> {
    if app.config().env.is_development() {
        let pending = app.pending_migrations().await?;
        if !pending.is_empty() {
            log::warn!("{} pending migration(s); run `cargo run -- db:migrate`", pending.len());
        }
    }
    if let Some(socket) = super::dev::lent_socket()? {
        return serve_at(app, Place::Lent(socket)).await;
    }
    let settings = &app.config().server;
    let port = args.number("--port")?.unwrap_or(settings.port);
    serve_on(app.clone(), args.option("--binding").unwrap_or(&settings.host), port).await
}

pub(super) async fn routes(app: App, args: Args) -> Result<()> {
    let pattern = args.option("--grep").unwrap_or_default().to_lowercase();
    let controller = args.option("--controller").map(|name| underscore(name).trim_end_matches("_controller").to_string());
    let matches = |route: &&crate::routing::Route| {
        let texts = [route.name.as_deref().unwrap_or_default(), &route.method, &route.path, &route.target()].map(str::to_lowercase);
        texts.iter().any(|text| text.contains(&pattern)) && controller.as_ref().is_none_or(|name| *name == route.controller)
    };
    let routes: Vec<_> = app.routes().routes().iter().filter(matches).collect();
    match routes.is_empty() {
        true => println!("There are no such routes."),
        false if args.has("--expanded") => print!("{}", describe_expanded(&routes)),
        false => print!("{}", describe(&routes)),
    }
    Ok(())
}

pub(super) async fn about(app: App) -> Result<()> {
    let c = app.config();
    let (database, newest) = match app.database() {
        Some(db) => (format!("{}, {}", redact_url(db.url()), server_version(db).await?), app.migrator()?.current_version().await?),
        None => ("none".into(), None),
    };
    let others = app.databases().all().filter(|(name, _)| *name != PRIMARY);
    let others: Vec<String> = others.map(|(name, db)| format!("{name} ({})", redact_url(db.url()))).collect();
    let features = [
        ("sqlite", cfg!(feature = "sqlite")),
        ("postgres", cfg!(feature = "postgres")),
        ("mysql", cfg!(feature = "mysql")),
        ("mongodb", cfg!(feature = "mongodb")),
        ("smtp", cfg!(feature = "smtp")),
        ("s3", cfg!(feature = "s3")),
        ("images", cfg!(feature = "images")),
    ];
    let features: Vec<&str> = features.into_iter().filter(|(_, is_there)| *is_there).map(|(name, _)| name).collect();
    for (name, value) in [
        ("noolara", format!("{} with {}", env!("CARGO_PKG_VERSION"), features.join(", "))),
        ("Application", c.app_name.clone()),
        ("Environment", c.env.to_string()),
        ("Directory", c.root.display().to_string()),
        ("In the program", Some(c.files.in_program()).filter(|count| *count > 0).map(|count| format!("{count} files")).unwrap_or_default()),
        ("Database", database),
        ("Other databases", others.join(", ")),
        ("Last migration", newest.unwrap_or_else(|| "none".into())),
        ("Jobs", format!("{:?}", c.jobs.adapter).to_lowercase()),
        ("Live updates", format!("{:?}", c.cable.adapter).to_lowercase()),
        ("Mail", format!("{:?}", c.mailer.delivery_method).to_lowercase()),
        ("Cache", c.cache.store.clone()),
        ("Files", c.storage.service.clone()),
        ("Routes", app.routes().routes().len().to_string()),
    ] {
        if !value.is_empty() {
            println!("{name:<16} {value}");
        }
    }
    Ok(())
}

async fn server_version(db: &Db) -> Result<String> {
    let (name, sql) = match db.dialect() {
        Dialect::Sqlite => ("SQLite", "SELECT sqlite_version()"),
        Dialect::Postgres => ("PostgreSQL", "SELECT current_setting('server_version')"),
        Dialect::MySql => ("MySQL", "SELECT VERSION()"),
    };
    Ok(format!("{name} {}", db.scalar::<String>(sql, &[]).await?))
}

pub(super) fn generate(config: &Config, args: &Args) -> Result<()> {
    crate::generators::generate(&config.root, &args.all)
}

pub(super) fn destroy(config: &Config, args: &Args) -> Result<()> {
    crate::generators::destroy(&config.root, &args.all)
}

pub(super) fn time_zones(_: &Config, args: &Args) -> Result<()> {
    let wanted = args.plain.first().map(|name| name.to_lowercase().replace('_', " ")).unwrap_or_default();
    let found: Vec<_> = zones().into_iter().filter(|(_, text)| text.to_lowercase().contains(&wanted)).collect();
    if found.is_empty() {
        println!("There are no such time zones.");
    }
    for (zone, text) in found {
        println!("{:<48}{}", text.replace(' ', "_").replacen(")_", ") ", 1), now().with_timezone(&zone).format("%a %H:%M"));
    }
    Ok(())
}

/// Only what noolara has put there: others may keep something in `tmp`, too.
pub(super) fn clear_tmp(config: &Config, _: &Args) -> Result<()> {
    let dirs = ["cache", "mails", "screenshots", "storage"].map(|name| Path::new("tmp").join(name));
    let dirs: Vec<_> = dirs.iter().filter(|dir| config.path(dir).is_dir()).collect();
    for dir in &dirs {
        std::fs::remove_dir_all(config.path(dir))?;
        println!("Deleted {}", dir.display());
    }
    if dirs.is_empty() {
        println!("There is nothing to delete.");
    }
    Ok(())
}

pub(super) async fn clear_cache(app: App) -> Result<()> {
    match app.config().cache.store.as_str() {
        "null" => println!("There is no cache: cache.store is \"null\"."),
        "memory" => println!("The cache is in the memory of the server. It's empty when the server starts again."),
        store => {
            app.cache().clear().await?;
            println!("The cache is empty now ({store}).");
        }
    }
    Ok(())
}

pub(super) async fn purge_unattached(app: App, args: Args) -> Result<()> {
    let hours: u32 = args.number("--older-than")?.unwrap_or(48);
    let purged = app.storage().purge_unattached(app.db()?, chrono::Duration::hours(hours.into())).await;
    println!("Files that were deleted: {}", purged.map_err(|e| Error::msg(format!("not all files could be deleted: {e}")))?);
    Ok(())
}
