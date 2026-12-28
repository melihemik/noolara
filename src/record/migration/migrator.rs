//! Applying and reverting migrations.

use super::apply::apply;
use super::schema::Op;
use super::{Migration, Schema};
use crate::error::{Error, Result};
use crate::record::db::{Db, Dialect, FromRow, PoolOptions};
use crate::record::value::Value;
use crate::security::sha256_hex;
use std::collections::BTreeSet;
use std::future::Future;
use std::time::Instant;

/// Status of one migration.
#[derive(Debug, Clone, PartialEq)]
pub struct MigrationStatus {
    pub version: String,
    pub name: String,
    pub applied: bool,
}

/// Applies and reverts migrations, keeping track of them in the table `schema_migrations`.
///
/// Each migration is one transaction, except on MySQL, which can't undo changes to tables. When
/// several processes migrate at the same time, they wait for each other.
pub struct Migrator<'a> {
    pub(crate) db: &'a Db,
    pub(super) migrations: Vec<&'a dyn Migration>,
    /// Those that come from the framework, which aren't necessarily all among the others.
    pub(super) framework: Vec<&'a dyn Migration>,
    pub(super) schema: Option<Schema>,
    report: Option<Box<dyn Fn(&str) + Send + Sync + 'a>>,
}

/// Versions are numbers, however many digits they have. Those of an engine have its name in front,
/// which only counts if the numbers are the same.
pub(super) fn order(version: &str) -> (usize, &str, &str) {
    let (engine, digits) = version.rsplit_once('.').unwrap_or(("", version));
    let digits = digits.trim_start_matches('0');
    (digits.len(), digits, engine)
}

/// The engine that a migration belongs to: `shop` for the version `shop.20260101120000`.
pub(super) fn engine_of(version: &str) -> Option<&str> {
    version.rsplit_once('.').map(|(engine, _)| engine)
}

/// The place of a migration among all others: that of its version, or right after the one that it
/// has to wait for.
type Place<'v> = ((usize, &'v str), bool, (usize, &'v str, &'v str));

fn place<'v>(version: &'v str, after: Option<&'v str>) -> Place<'v> {
    let digits = |version: &'v str| (order(version).0, order(version).1);
    let after = after.map(digits).filter(|after| *after >= digits(version));
    (after.unwrap_or_else(|| digits(version)), after.is_some(), order(version))
}

fn place_of(migration: &dyn Migration) -> Place<'_> {
    place(migration.version(), migration.after())
}

/// What is made at once, and the versions that are applied then, or not any more.
pub(super) struct Changes<'c> {
    pub ops: Vec<Op>,
    pub versions: Vec<&'c str>,
    pub up: bool,
    pub transactional: bool,
    /// Don't tell each of them.
    pub quiet: bool,
}

impl<'a> Migrator<'a> {
    pub fn new(db: &'a Db, migrations: &'a [Box<dyn Migration>]) -> Self {
        Self::from_refs(db, migrations.iter().map(|m| m.as_ref()).collect())
    }

    /// Build a migrator from borrowed migrations (app + framework migrations).
    pub fn from_refs(db: &'a Db, mut migrations: Vec<&'a dyn Migration>) -> Self {
        migrations.sort_by(|a, b| place_of(*a).cmp(&place_of(*b)));
        Migrator { db, migrations, framework: Vec::new(), schema: None, report: None }
    }

    /// Tell this function what happens, line by line, instead of the log.
    ///
    /// ```no_run
    /// # async fn f(app: noolara::app::App) -> noolara::Result<()> {
    /// app.migrator()?.reporting_to(|line| println!("{line}")).migrate().await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn reporting_to(mut self, report: impl Fn(&str) + Send + Sync + 'a) -> Self {
        self.report = Some(Box::new(report));
        self
    }

    pub(super) fn report(&self, line: &str) {
        match &self.report {
            Some(report) => report(line),
            None => log::info!("{line}"),
        }
    }

    /// Versions already applied.
    pub async fn applied_versions(&self) -> Result<BTreeSet<String>> {
        if !self.db.table_exists("schema_migrations").await? {
            return Ok(BTreeSet::new());
        }
        let rows = self.db.fetch_all("SELECT version FROM schema_migrations", &[]).await?;
        rows.into_iter().map(String::from_row).collect()
    }

    /// Whether the database has seen migrations that aren't among these.
    pub(crate) async fn has_unknown_versions(&self) -> Result<bool> {
        Ok(self.applied_versions().await?.iter().any(|version| self.migrations.iter().all(|m| m.version() != version)))
    }

    /// A digest of all that the migrations and the schema say. A database that was made of others
    /// may look different.
    pub(crate) fn fingerprint(&self) -> String {
        let up = |migration: &&dyn Migration| {
            let mut schema = Schema::new();
            migration.up(&mut schema);
            format!("{} {schema:?}\n", migration.version())
        };
        sha256_hex(self.migrations.iter().map(up).collect::<String>() + &format!("{:?}", self.schema))
    }

    /// The newest version applied (`db:version`), not counting those of engines.
    pub async fn current_version(&self) -> Result<Option<String>> {
        let own = self.applied_versions().await?.into_iter().filter(|version| engine_of(version).is_none());
        Ok(own.max_by(|a, b| order(a).cmp(&order(b))))
    }

    /// Migrations not yet applied.
    pub async fn pending(&self) -> Result<Vec<&'a dyn Migration>> {
        self.check()?;
        let applied = self.applied_versions().await?;
        Ok(self.migrations.iter().copied().filter(|m| !applied.contains(m.version())).collect())
    }

    /// Up/down status of every known migration, and of versions in the database that belong to
    /// none of them.
    pub async fn status(&self) -> Result<Vec<MigrationStatus>> {
        let applied = self.applied_versions().await?;
        let status =
            |version: &str, name: &str| MigrationStatus { version: version.into(), name: name.into(), applied: applied.contains(version) };
        let known = self.migrations.iter().map(|m| (place_of(*m), status(m.version(), m.name())));
        let unknown = applied.iter().filter(|version| self.migrations.iter().all(|m| m.version() != *version));
        let unknown = unknown.map(|version| (place(version, None), status(version, "********** NO MIGRATION **********")));
        let mut all: Vec<_> = known.chain(unknown).collect();
        all.sort_by_key(|(place, _)| *place);
        Ok(all.into_iter().map(|(_, status)| status).collect())
    }

    /// Apply all pending migrations; returns the names applied. A database that hasn't seen any of
    /// them is made from the [schema](Migrator::with_schema), if there is one.
    pub async fn migrate(&self) -> Result<Vec<String>> {
        if !self.begins_with_schema().await? && self.pending().await?.is_empty() {
            return Ok(Vec::new());
        }
        self.exclusively(async {
            let mut done = if self.begins_with_schema().await? { self.make_schema().await? } else { Vec::new() };
            done.extend(self.run_all(self.pending().await?, true).await?);
            Ok(done)
        })
        .await
    }

    /// Whether there is anything for [`Migrator::migrate`] to do, in words.
    pub(crate) async fn waiting(&self) -> Result<Vec<String>> {
        let pending = self.pending().await?;
        let mut waiting: Vec<String> = pending.iter().map(|migration| format!("{} {}", migration.version(), migration.name())).collect();
        if waiting.is_empty() && self.begins_with_schema().await? {
            waiting.push("the tables of the schema".into());
        }
        Ok(waiting)
    }

    /// Apply or revert migrations so the schema is at `version`; `0` reverts all of them. With the
    /// name of an [engine](crate::app::engine) only its migrations count: `shop.0` reverts these.
    pub async fn migrate_to(&self, version: &str) -> Result<Vec<String>> {
        let engine = engine_of(version);
        let meant = self.migrations.iter().copied().filter(|m| engine.is_none() || engine_of(m.version()) == engine);
        let meant: Vec<_> = meant.collect();
        let last = match order(version).1.is_empty() {
            false => Some(place_of(self.find(version)?)),
            true => None,
        };
        if let Some(engine) = engine.filter(|_| meant.is_empty()) {
            return Err(Error::Migration(format!("there are no migrations of an engine {engine}")));
        }
        self.check()?;
        self.exclusively(async {
            let applied = self.applied_versions().await?;
            let is_applied = |m: &&dyn Migration| applied.contains(m.version());
            let (older, newer): (Vec<_>, Vec<_>) = meant.into_iter().partition(|m| last.is_some_and(|last| place_of(*m) <= last));
            let mut done = self.run_all(newer.into_iter().rev().filter(is_applied).collect(), false).await?;
            done.iter_mut().for_each(|name| name.insert_str(0, "reverted "));
            done.extend(self.run_all(older.into_iter().filter(|m| !is_applied(m)).collect(), true).await?);
            Ok(done)
        })
        .await
    }

    /// Revert the last `steps` applied migrations.
    pub async fn rollback(&self, steps: usize) -> Result<Vec<String>> {
        self.check()?;
        self.exclusively(async { self.run_all(self.last_applied(steps).await?, false).await }).await
    }

    /// Apply the next `steps` migrations (`db:forward`).
    pub async fn forward(&self, steps: usize) -> Result<Vec<String>> {
        self.exclusively(async { self.run_all(self.pending().await?.into_iter().take(steps).collect(), true).await }).await
    }

    /// Apply this migration, whatever becomes of the others (`db:migrate:up`).
    pub async fn up(&self, version: &str) -> Result<Vec<String>> {
        self.run_one(version, true).await
    }

    /// Revert this migration, also if it isn't the last one (`db:migrate:down`).
    pub async fn down(&self, version: &str) -> Result<Vec<String>> {
        self.run_one(version, false).await
    }

    async fn run_one(&self, version: &str, up: bool) -> Result<Vec<String>> {
        self.check()?;
        let migration = self.find(version)?;
        let is_applied = self.applied_versions().await?.contains(version);
        self.exclusively(async { self.run_all(Vec::from_iter((is_applied != up).then_some(migration)), up).await }).await
    }

    fn find(&self, version: &str) -> Result<&'a dyn Migration> {
        let found = self.migrations.iter().copied().find(|m| m.version() == version);
        found.ok_or_else(|| Error::Migration(format!("there is no migration with version {version}")))
    }

    /// Revert the last `steps` applied migrations and apply them again (`db:migrate:redo`).
    pub async fn redo(&self, steps: usize) -> Result<Vec<String>> {
        self.check()?;
        self.exclusively(async {
            let mut last = self.last_applied(steps).await?;
            self.run_all(last.clone(), false).await?;
            last.reverse();
            self.run_all(last, true).await
        })
        .await
    }

    /// Newest first.
    async fn last_applied(&self, steps: usize) -> Result<Vec<&'a dyn Migration>> {
        let applied = self.applied_versions().await?;
        Ok(self.migrations.iter().rev().copied().filter(|m| applied.contains(m.version())).take(steps).collect())
    }

    /// Two migrations with one version would count as one.
    fn check(&self) -> Result<()> {
        if let Some(migration) = self.migrations.iter().find(|m| m.version().is_empty()) {
            let name = migration.name();
            let module = format!("m{}_{}", chrono::Utc::now().format("%Y%m%d%H%M%S"), crate::support::underscore(name));
            return Err(Error::Migration(format!("{name} has no version: put it into a module that begins with one, such as {module}")));
        }
        match self.migrations.windows(2).find(|pair| pair[0].version() == pair[1].version()) {
            Some([a, b]) => {
                Err(Error::Migration(format!("{} and {} have the same version {}; change one of them", a.name(), b.name(), a.version())))
            }
            _ => Ok(()),
        }
    }

    /// Let only one process migrate the database at a time.
    pub(super) async fn exclusively<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
        let work = Box::pin(work);
        let lock = match self.db.dialect() {
            // Every migration locks the whole database anyway.
            Dialect::Sqlite => {
                self.create_table().await?;
                return work.await;
            }
            Dialect::Postgres => "SELECT CAST(pg_advisory_xact_lock(7957690919485793) AS TEXT)",
            Dialect::MySql => "SELECT GET_LOCK(CONCAT('noolara_', MD5(DATABASE())), 3600)",
        };
        // A connection of its own holds the lock, whatever the migrations do on the others.
        let guard = Db::connect_with(self.db.url(), PoolOptions { max_connections: 1, ..Default::default() }).await?;
        let result = guard
            .transaction(|tx| async move {
                tx.fetch_all(lock, &[]).await?;
                self.create_table().await?;
                work.await
            })
            .await;
        guard.close().await;
        result
    }

    pub(crate) async fn create_table(&self) -> Result<()> {
        if self.db.table_exists("schema_migrations").await? {
            return Ok(());
        }
        let sql = "CREATE TABLE IF NOT EXISTS schema_migrations (version VARCHAR(255) NOT NULL PRIMARY KEY)";
        self.db.execute(sql, &[]).await.map(|_| ())
    }

    pub(super) async fn run_all(&self, migrations: Vec<&'a dyn Migration>, up: bool) -> Result<Vec<String>> {
        let mut done = Vec::new();
        for migration in migrations {
            let name = format!("{} {}", migration.version(), migration.name());
            self.report(&format!("== {name}: {}", if up { "migrating" } else { "reverting" }));
            let started = Instant::now();
            match self.run(migration, up).await {
                Ok(true) => {
                    let (what, seconds) = (if up { "migrated" } else { "reverted" }, started.elapsed().as_secs_f64());
                    self.report(&format!("== {name}: {what} ({seconds:.4}s)"));
                    done.push(name);
                }
                // Another process was faster.
                Ok(false) => {}
                Err(e) => return Err(self.failed(&name, e)),
            }
        }
        Ok(done)
    }

    pub(super) fn failed(&self, name: &str, error: Error) -> Error {
        let reason = match error {
            Error::Migration(reason) => reason,
            other => other.to_string(),
        };
        let partly = self.db.dialect() == Dialect::MySql;
        let hint = if partly { "\nMySQL can't undo changes to tables: what came before this may be done already" } else { "" };
        Error::Migration(format!("{name}: {reason}{hint}"))
    }

    async fn run(&self, migration: &dyn Migration, up: bool) -> Result<bool> {
        let mut schema = Schema::new();
        if up {
            migration.up(&mut schema)
        } else {
            migration.down(&mut schema)
        }
        let (ops, versions) = (schema.ops, vec![migration.version()]);
        self.make(Changes { ops, versions, up, transactional: migration.transactional(), quiet: false }).await
    }

    /// Make changes, unless another process was faster.
    pub(super) async fn make(&self, changes: Changes<'_>) -> Result<bool> {
        let Changes { ops, versions, up, transactional, quiet } = changes;
        let ops = Op::for_dialect(ops, self.db.dialect());
        // Changes that can't be made at all are better found before anything is done.
        for op in &ops {
            if let Op::Impossible(_) = op {
                op.statements(self.db.dialect())?;
            }
        }
        let rebuilds = self.db.dialect() == Dialect::Sqlite && ops.iter().any(Op::rebuilds);
        let versions: Vec<[Value; 1]> = versions.into_iter().map(|version| [version.into()]).collect();
        let body = |db: Db| {
            let (ops, versions) = (&ops, &versions);
            Box::pin(async move {
                let applied = db.scalar::<i64>("SELECT COUNT(*) FROM schema_migrations WHERE version = ?", &versions[0]).await? > 0;
                if applied == up {
                    return Ok(false);
                }
                for op in ops {
                    let started = Instant::now();
                    apply(&db, op).await?;
                    if !quiet {
                        self.report(&format!("   {op} ({:.4}s)", started.elapsed().as_secs_f64()));
                    }
                }
                if rebuilds {
                    check_foreign_keys(&db).await?;
                }
                let note = if up {
                    "INSERT INTO schema_migrations (version) VALUES (?)"
                } else {
                    "DELETE FROM schema_migrations WHERE version = ?"
                };
                for version in versions {
                    db.execute(note, version).await?;
                }
                Ok(true)
            })
        };
        if rebuilds && !self.db.in_transaction() {
            return self.db.without_foreign_keys(|db| async move { db.transaction(body).await }).await;
        }
        if transactional && self.db.dialect().supports_ddl_transactions() {
            self.db.transaction(body).await
        } else {
            body(self.db.clone()).await
        }
    }
}

async fn check_foreign_keys(db: &Db) -> Result<()> {
    let violations = db.fetch_all("SELECT DISTINCT \"table\", parent FROM pragma_foreign_key_check", &[]).await?;
    match violations.into_iter().next().map(<(String, String)>::from_row).transpose()? {
        Some((table, parent)) => Err(Error::Migration(format!("rows of `{table}` refer to rows that `{parent}` doesn't have"))),
        None => Ok(()),
    }
}
