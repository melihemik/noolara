//! A database for each test.

use super::Fixtures;
use super::fixtures::Tables;
use crate::app::databases::PRIMARY;
use crate::app::{App, Application};
use crate::config::DatabaseConfig;
use crate::error::{Error, Result};
use crate::record::db::{Db, Dialect, PoolOptions, numbered};
use crate::security::password;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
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
    let mut places: MutexGuard<Option<Places>> = PLACES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    f(places.get_or_insert_default())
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
    let config = application.config();
    for number in 1.. {
        let url = numbered(&settings.url, number);
        let Some(place) = Place::take(&url) else { continue };
        let key = (url.clone(), config.root.clone());
        let ready = places(|places| places.ready.get(&key).cloned());
        if ready.is_none() {
            let hint = "each test has a database for itself; if the user must not create any, run one test after the other with \
                        `cargo test -- --test-threads=1`";
            let refused = |e| if number == 1 { e } else { Error::Config(format!("{e} ({hint})")) };
            Db::create_database(&url).await.map_err(refused)?;
        }
        let options = PoolOptions { max_connections: 1, ..settings.pool_options() };
        let db = Db::connect_with(&url, options).await?.with_query_logging(settings.log_queries);
        let db = db.for_rehearsals().await?;
        // If this process has used it before, its last user is about to go.
        let patience = if ready.is_some() { Duration::from_secs(5) } else { Duration::ZERO };
        if !lock(&db, patience).await? {
            continue;
        }
        let fixtures = match ready {
            Some(fixtures) => fixtures,
            None => {
                let db = Db::connect_with(&url, PoolOptions { max_connections: 2, ..settings.pool_options() }).await?;
                application.migrator_of(name, &db).migrate().await?;
                let fixtures = Fixtures::load_for(config, name, &db).await?;
                db.close().await;
                places(|places| places.ready.insert(key, fixtures.clone()));
                fixtures
            }
        };
        return Ok((db, fixtures, place));
    }
    unreachable!("there are enough numbers")
}

/// Other processes run tests as well. The lock is gone with the connection.
async fn lock(db: &Db, patience: Duration) -> Result<bool> {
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
