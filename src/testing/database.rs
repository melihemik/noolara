//! A database for each test.

use super::Fixtures;
use crate::app::{App, Application};
use crate::config::Config;
use crate::error::{Error, Result};
use crate::record::db::{Db, Dialect, PoolOptions, numbered};
use crate::security::password;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub(super) async fn prepare(mut application: Application) -> Result<(App, Arc<Fixtures>, Option<Place>)> {
    let config = application.config();
    if config.env.is_test() {
        password::set_min_cost(true);
        if !application.has_database() && is_on_server(&config.database.url) {
            let (db, fixtures, place) = on_server(&application).await?;
            application = application.configure(|config| config.database.url = db.url().to_string());
            let app = application.database(db).build().await?;
            return Ok((app, fixtures, Some(place)));
        }
    }
    let app = application.build().await?;
    let fixtures = match app.database() {
        Some(db) => {
            app.migrate().await?;
            load_fixtures(app.config(), db).await?
        }
        None => Arc::default(),
    };
    Ok((app, fixtures, None))
}

async fn load_fixtures(config: &Config, db: &Db) -> Result<Arc<Fixtures>> {
    let dir = config.path("tests/fixtures");
    if !config.env.is_test() || !dir.is_dir() {
        return Ok(Arc::default());
    }
    Fixtures::load(db, dir).await.map(Arc::new)
}

fn is_on_server(url: &str) -> bool {
    Dialect::from_url(url).is_ok_and(|dialect| dialect != Dialect::Sqlite)
}

/// The databases that tests of this process use right now, and those that are ready to be used.
#[derive(Default)]
struct Places {
    taken: HashSet<String>,
    ready: HashMap<(String, PathBuf), Arc<Fixtures>>,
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
async fn on_server(application: &Application) -> Result<(Db, Arc<Fixtures>, Place)> {
    let config = application.config();
    let url = &config.database.url;
    for number in 1.. {
        let url = numbered(url, number);
        let Some(place) = Place::take(&url) else { continue };
        let key = (url.clone(), config.root.clone());
        let ready = places(|places| places.ready.get(&key).cloned());
        if ready.is_none() {
            let hint = "each test has a database for itself; if the user must not create any, run one test after the other with \
                        `cargo test -- --test-threads=1`";
            let refused = |e| if number == 1 { e } else { Error::Config(format!("{e} ({hint})")) };
            Db::create_database(&url).await.map_err(refused)?;
        }
        let options = PoolOptions { max_connections: 1, ..config.database.pool_options() };
        let db = Db::connect_with(&url, options).await?.with_query_logging(config.database.log_queries);
        let db = db.for_rehearsals().await?;
        // If this process has used it before, its last user is about to go.
        let patience = if ready.is_some() { Duration::from_secs(5) } else { Duration::ZERO };
        if !lock(&db, patience).await? {
            continue;
        }
        let fixtures = match ready {
            Some(fixtures) => fixtures,
            None => {
                let db = Db::connect_with(&url, PoolOptions { max_connections: 2, ..config.database.pool_options() }).await?;
                application.migrator(&db).migrate().await?;
                let fixtures = load_fixtures(config, &db).await?;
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
