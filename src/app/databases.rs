//! The databases of an application: the main one, and others that have names.

use crate::config::Config;
use crate::error::{Error, Result};
use crate::record::{Db, Migration, Migrator, Schema};
use crate::support::similar;
use chrono::Duration;
use std::collections::BTreeMap;

/// What the main one is called where there has to be a name.
pub(crate) const PRIMARY: &str = "primary";

/// How an application makes the tables of a database.
#[derive(Default)]
pub(crate) struct Migrations {
    pub all: Vec<Box<dyn Migration>>,
    /// What they lead to, for new databases.
    pub schema: Option<Schema>,
}

impl Migrations {
    pub fn is_empty(&self) -> bool {
        self.all.is_empty() && self.schema.is_none()
    }
}

/// Those of all databases, by their names.
pub(crate) type AllMigrations = BTreeMap<String, Migrations>;

#[derive(Default)]
pub(crate) struct Databases {
    primary: Option<Db>,
    others: BTreeMap<String, Db>,
    /// For how long after a change replicas may not know about it, if there are any.
    replica_delay: Option<Duration>,
}

impl Databases {
    pub fn insert(&mut self, name: &str, db: Db) {
        match name {
            PRIMARY => self.primary = Some(db),
            _ => drop(self.others.insert(name.into(), db)),
        }
    }

    pub fn has(&self, name: &str) -> bool {
        self.find(name).is_some()
    }

    pub fn primary(&self) -> Option<&Db> {
        self.primary.as_ref()
    }

    fn find(&self, name: &str) -> Option<&Db> {
        if name == PRIMARY { self.primary() } else { self.others.get(name) }
    }

    /// The primary one if no name is given.
    pub fn get(&self, name: Option<&str>) -> Result<&Db> {
        let Some(name) = name.filter(|name| *name != PRIMARY) else {
            return self.primary().ok_or_else(|| Error::Config("there is no database: set database.url".into()));
        };
        self.find(name).ok_or_else(|| {
            let hint = similar(name, self.others.keys());
            let hint = hint.map_or(format!("add [databases.{name}] to the settings"), |known| format!("did you mean `{known}`?"));
            Error::Config(format!("there is no database `{name}`; {hint}"))
        })
    }

    /// The one that a setting such as `jobs.database` names, if it isn't the primary one.
    pub fn other(&self, name: Option<&str>) -> Option<&Db> {
        self.others.get(name?)
    }

    /// All of them with their names, the primary one first.
    pub fn all(&self) -> impl Iterator<Item = (&str, &Db)> {
        let others = self.others.iter().map(|(name, db)| (name.as_str(), db));
        self.primary().map(|db| (PRIMARY, db)).into_iter().chain(others)
    }

    /// Connect to those in the settings that aren't there yet.
    pub async fn connect(mut self, config: &Config) -> Result<Databases> {
        for name in config.database_names() {
            if !self.has(name) {
                let settings = config.database_of(name)?;
                let options = settings.pool_options();
                let db = Db::connect_with(&settings.url, options.clone()).await?;
                let db = db.with_replicas(&settings.replicas, &options)?.with_query_logging(settings.log_queries);
                self.insert(name, db.with_query_tags(&config.app_name, &settings.query_tags));
            }
        }
        let with_replicas = self.all().filter(|(_, db)| db.has_replicas());
        let delay = |name| config.database_of(name).map_or(config.database.replica_delay, |settings| settings.replica_delay);
        let longest = with_replicas.map(|(name, _)| delay(name)).reduce(f64::max);
        self.replica_delay = longest.map(|seconds| Duration::milliseconds((seconds * 1000.0) as i64));
        Ok(self)
    }

    pub fn replica_delay(&self) -> Option<Duration> {
        self.replica_delay
    }

    /// Close all connections. A file of SQLite then has everything in it that was written, and
    /// not only the one with the latest changes next to it.
    pub async fn close(&self) {
        let closed = futures_util::future::join_all(self.all().map(|(_, db)| db.close()));
        // Something in the background may still use one, and ends with the program.
        let _ = tokio::time::timeout(std::time::Duration::from_secs(3), closed).await;
    }
}

/// A migrator for the database of this name, with the migrations of the application and those of
/// the framework that it needs.
pub(crate) fn migrator<'a>(config: &Config, name: &str, db: &'a Db, own: &'a AllMigrations) -> Migrator<'a> {
    let of_framework = [
        (None, crate::storage::migrations()),
        (None, crate::rich_text::migrations()),
        (None, crate::mailbox::migrations()),
        (config.jobs.database.as_deref(), crate::jobs::migrations()),
        (config.cable.database.as_deref(), crate::cable::migrations()),
        (config.cache.database.as_deref(), crate::cache::migrations()),
    ];
    let needed = of_framework.iter().filter(|(used_by, _)| name == PRIMARY || *used_by == Some(name));
    let own = own.get(name);
    let all = own.into_iter().flat_map(|own| &own.all).map(|migration| migration.as_ref());
    let all = all.chain(needed.flat_map(|(_, migrations)| migrations.iter().copied())).collect();
    // There may be more of them, from times with other settings.
    let of_framework = of_framework.iter().flat_map(|(_, migrations)| migrations.iter().copied()).collect();
    Migrator::from_refs(db, all).with_framework(of_framework).with_schema_of(own.and_then(|own| own.schema.as_ref()))
}
