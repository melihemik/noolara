//! A database for each test.

use super::Fixtures;
use super::fixtures::Tables;
use crate::app::databases::PRIMARY;
use crate::app::{App, Application};
use crate::config::DatabaseConfig;
use crate::error::{Error, Result};
use crate::record::Migrator;
use crate::record::db::{Db, Dialect, PoolOptions, name_of, numbered};
use crate::security::password;
use crate::support::lock;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub(super) async fn prepare(mut application: Application) -> Result<(App, Fixtures, Vec<Place>)> {
    let (mut fixtures, mut places) = (Fixtures::default(), Vec::new());
    if !application.config().env.is_test() {
        let app = application.build().await?;
        app.migrate().await?;
        return Ok((app, fixtures, places));
    }
    password::set_min_cost(true);
    let names = application.config().database_names().filter(|name| !application.has_database(name));
    let mut are_ready = Vec::new();
    for name in names.map(String::from).collect::<Vec<_>>() {
        let settings = application.config().database_of(&name)?;
        if is_on_server(&settings.url) {
            let (db, tables, place) = on_server(&application, &name, &settings).await?;
            application = application.configure(|config| match name.as_str() {
                PRIMARY => config.database.url = db.url().to_string(),
                _ => drop(config.databases.insert(name.clone(), DatabaseConfig { url: db.url().to_string(), ..settings })),
            });
            application = application.database_of(&name, db);
            fixtures.insert(&name, tables);
            places.push(place);
            are_ready.push(name);
        }
    }
    let app = application.build().await?;
    for (name, db) in app.databases().all() {
        if !are_ready.iter().any(|ready| ready == name) {
            app.migrator_of(name)?.migrate().await?;
            fixtures.insert(name, Fixtures::load_for(app.config(), name, db).await?);
        }
    }
    Ok((app, fixtures, places))
}

fn is_on_server(url: &str) -> bool {
    Dialect::from_url(url).is_ok_and(|dialect| dialect != Dialect::Sqlite)
}

/// The databases that tests of this process use right now, and those that are ready to be used.
#[derive(Default)]
struct Places {
    taken: HashSet<String>,
    ready: HashMap<(String, PathBuf), Arc<Tables>>,
}

static PLACES: Mutex<Option<Places>> = Mutex::new(None);

/// Give access to all places, for as long as nobody waits for anything.
fn places<T>(f: impl FnOnce(&mut Places) -> T) -> T {
    f(lock(&PLACES).get_or_insert_default())
}

/// A database that belongs to one test for as long as this is around.
pub(super) struct Place(String);

impl Place {
    fn take(url: &str) -> Option<Place> {
        places(|places| places.taken.insert(url.to_string())).then(|| Place(url.to_string()))
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        places(|places| places.taken.remove(&self.0));
    }
}

/// `blog_test`, or `blog_test_2` if another test is using that one, or `blog_test_3`...: with all
/// tables and fixtures, and what the test does with them is never committed.
async fn on_server(application: &Application, name: &str, settings: &DatabaseConfig) -> Result<(Db, Arc<Tables>, Place)> {
    for number in 1.. {
        let url = numbered(&settings.url, number);
        let Some(place) = Place::take(&url) else { continue };
        let hint = "each test has a database for itself; if the user must not create any, run one test after the other with \
                    `cargo test -- --test-threads=1`";
        let refused = |e| if number == 1 { e } else { Error::Config(format!("{e} ({hint})")) };
        if let Some((db, tables)) = occupy(application, name, settings, &url, refused).await? {
            return Ok((db, tables, place));
        }
    }
    unreachable!("there are enough numbers")
}

/// The database with this URL, unless another process is using it.
async fn occupy(
    application: &Application,
    name: &str,
    settings: &DatabaseConfig,
    url: &str,
    refused: impl Fn(Error) -> Error,
) -> Result<Option<(Db, Arc<Tables>)>> {
    let config = application.config();
    let connect = async || {
        let options = PoolOptions { max_connections: 1, ..settings.pool_options() };
        let db = Db::connect_with(url, options).await?.with_query_logging(settings.log_queries);
        db.with_query_tags(&config.app_name, &settings.query_tags).for_rehearsals().await
    };
    let key = (url.to_string(), config.root.clone());
    let (tables, is_known) = places(|places| (places.ready.get(&key).cloned(), places.ready.keys().any(|(known, _)| known == url)));
    // If this process has used it before, its last user is about to go.
    let patience = if is_known { Duration::from_secs(5) } else { Duration::ZERO };
    if let Some(tables) = tables {
        let db = connect().await?;
        return Ok(lock_database(&db, patience).await?.then_some((db, tables)));
    }
    let mut may_replace = true;
    loop {
        Db::create_database(url).await.map_err(&refused)?;
        let db = connect().await?;
        if !lock_database(&db, patience).await? {
            return Ok(None);
        }
        let setup = Db::connect_with(url, PoolOptions { max_connections: 2, ..settings.pool_options() }).await?;
        if make_tables(&application.migrator_of(name, &setup), may_replace).await? {
            let tables = Fixtures::load_for(config, name, &setup).await?;
            setup.close().await;
            places(|places| places.ready.insert(key, tables.clone()));
            return Ok(Some((db, tables)));
        }
        setup.close().await;
        remove(url, db).await;
        may_replace = false;
    }
}

/// The comment on the table `schema_migrations` of databases that were made here, and then what of.
/// They can be replaced without asking, unlike one that somebody has made in another way.
const MADE_FOR_TESTS: &str = "made for tests of ";

/// Make all tables. `false` stands for a database that was made for tests of other migrations, or
/// not to the end, so that a new one would be better.
async fn make_tables(migrator: &Migrator<'_>, may_refuse: bool) -> Result<bool> {
    let db = migrator.db;
    let (before, now) = (mark_of(db).await?, format!("{MADE_FOR_TESTS}{}", migrator.fingerprint()));
    if before == now {
        return Ok(true);
    }
    let is_outdated = before.starts_with(MADE_FOR_TESTS);
    if is_outdated && may_refuse {
        return Ok(false);
    }
    let is_new = db.tables().await?.is_empty();
    if is_new {
        migrator.create_table().await?;
        mark(db, MADE_FOR_TESTS).await?;
    }
    if let Err(e) = migrator.migrate().await {
        let is_different = is_outdated || migrator.has_unknown_versions().await?;
        let advice = "was made of other migrations. If you drop it, the tests make a new one.";
        return Err(if is_different { Error::Migration(format!("{e}\nThe database {} {advice}", name_of(db.url()))) } else { e });
    }
    if is_new {
        mark(db, &now).await?;
    }
    Ok(true)
}

async fn mark_of(db: &Db) -> Result<String> {
    let sql = match db.dialect() {
        Dialect::MySql => {
            "SELECT table_comment FROM information_schema.tables WHERE table_schema = DATABASE() AND table_name = 'schema_migrations'"
        }
        _ => "SELECT obj_description(to_regclass('schema_migrations'), 'pg_class')",
    };
    Ok(db.scalar::<Option<String>>(sql, &[]).await?.unwrap_or_default())
}

async fn mark(db: &Db, text: &str) -> Result<()> {
    db.execute_batch(&match db.dialect() {
        Dialect::MySql => format!("ALTER TABLE schema_migrations COMMENT = '{text}'"),
        _ => format!("COMMENT ON TABLE schema_migrations IS '{text}'"),
    })
    .await
}

/// Remove a database that only this process uses. If the server doesn't allow it, it stays.
async fn remove(url: &str, db: Db) {
    let result = if db.dialect() == Dialect::MySql {
        // It doesn't care about others who use it, so the lock has to stay until the end.
        let result = Db::drop_database(url).await;
        db.close_rehearsals().await;
        result
    } else {
        // It refuses if there are others, but our own connection would also be one.
        db.close_rehearsals().await;
        Db::drop_database(url).await
    };
    places(|places| places.ready.retain(|(other, _), _| other != url));
    if let Err(e) = result {
        log::warn!("the database {} was made of other migrations, but can't be replaced: {e}", name_of(url));
    }
}

/// Other processes run tests as well. The lock is gone with the connection.
async fn lock_database(db: &Db, patience: Duration) -> Result<bool> {
    let sql = match db.dialect() {
        Dialect::MySql => "SELECT GET_LOCK(CONCAT('noolara_test_', MD5(DATABASE())), 0)",
        _ => "SELECT pg_try_advisory_xact_lock(7957690919485794)",
    };
    let started = Instant::now();
    loop {
        if db.scalar::<Option<bool>>(sql, &[]).await? == Some(true) {
            return Ok(true);
        }
        if started.elapsed() >= patience {
            return Ok(false);
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
