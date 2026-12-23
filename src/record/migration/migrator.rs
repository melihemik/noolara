//! Applying and reverting migrations.

use super::apply::apply;
use super::schema::Op;
use super::{Migration, Schema};
use crate::error::{Error, Result};
use crate::record::db::{Db, Dialect, FromRow, PoolOptions};
use crate::record::value::Value;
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
    db: &'a Db,
    migrations: Vec<&'a dyn Migration>,
    report: Option<Box<dyn Fn(&str) + Send + Sync + 'a>>,
}

/// Versions are numbers, however many digits they have.
fn order(version: &str) -> (usize, &str) {
    let digits = version.trim_start_matches('0');
    (digits.len(), digits)
}

impl<'a> Migrator<'a> {
    pub fn new(db: &'a Db, migrations: &'a [Box<dyn Migration>]) -> Self {
        Self::from_refs(db, migrations.iter().map(|m| m.as_ref()).collect())
    }

    /// Build a migrator from borrowed migrations (app + framework migrations).
    pub fn from_refs(db: &'a Db, mut migrations: Vec<&'a dyn Migration>) -> Self {
        migrations.sort_by(|a, b| order(a.version()).cmp(&order(b.version())));
        Migrator { db, migrations, report: None }
    }

    /// Tell this function what happens, line by line, instead of the log.
    ///
    /// ```no_run
    /// # async fn f(app: noolara::App) -> noolara::Result<()> {
    /// app.migrator()?.reporting_to(|line| println!("{line}")).migrate().await?;
    /// # Ok(())
    /// # }
    /// ```
    pub fn reporting_to(mut self, report: impl Fn(&str) + Send + Sync + 'a) -> Self {
        self.report = Some(Box::new(report));
        self
    }

    fn report(&self, line: &str) {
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

    /// The newest version applied (`db:version`).
    pub async fn current_version(&self) -> Result<Option<String>> {
        Ok(self.applied_versions().await?.into_iter().max_by(|a, b| order(a).cmp(&order(b))))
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
        let known = self.migrations.iter().map(|m| MigrationStatus {
            version: m.version().into(),
            name: m.name().into(),
            applied: applied.contains(m.version()),
        });
        let mut status: Vec<MigrationStatus> = known.collect();
        for version in &applied {
            if !self.migrations.iter().any(|m| m.version() == version) {
                status.push(MigrationStatus { version: version.clone(), name: "********** NO MIGRATION **********".into(), applied: true });
            }
        }
        status.sort_by(|a, b| order(&a.version).cmp(&order(&b.version)));
        Ok(status)
    }

    /// Apply all pending migrations; returns the names applied.
    pub async fn migrate(&self) -> Result<Vec<String>> {
        if self.pending().await?.is_empty() {
            return Ok(Vec::new());
        }
        self.exclusively(async { self.run_all(self.pending().await?, true).await }).await
    }

    /// Apply or revert migrations so the schema is at `version`; `0` reverts all of them.
    pub async fn migrate_to(&self, version: &str) -> Result<Vec<String>> {
        if !order(version).1.is_empty() {
            self.find(version)?;
        }
        self.check()?;
        self.exclusively(async {
            let applied = self.applied_versions().await?;
            let is_applied = |m: &&dyn Migration| applied.contains(m.version());
            let (older, newer): (Vec<_>, Vec<_>) = self.migrations.iter().copied().partition(|m| order(m.version()) <= order(version));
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
    async fn exclusively<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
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

    async fn create_table(&self) -> Result<()> {
        if self.db.table_exists("schema_migrations").await? {
            return Ok(());
        }
        let sql = "CREATE TABLE IF NOT EXISTS schema_migrations (version VARCHAR(255) NOT NULL PRIMARY KEY)";
        self.db.execute(sql, &[]).await.map(|_| ())
    }

    async fn run_all(&self, migrations: Vec<&'a dyn Migration>, up: bool) -> Result<Vec<String>> {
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
                Err(e) => {
                    let reason = match e {
                        Error::Migration(reason) => reason,
                        other => other.to_string(),
                    };
                    let partly = self.db.dialect() == Dialect::MySql;
                    let hint = if partly { "\nMySQL can't undo changes to tables: what came before this may be done already" } else { "" };
                    return Err(Error::Migration(format!("{name}: {reason}{hint}")));
                }
            }
        }
        Ok(done)
    }

    /// Run one migration, unless another process was faster.
    async fn run(&self, migration: &dyn Migration, up: bool) -> Result<bool> {
        let mut schema = Schema::new();
        if up {
            migration.up(&mut schema)
        } else {
            migration.down(&mut schema)
        }
        let ops = Op::for_dialect(schema.ops, self.db.dialect());
        // Changes that can't be made at all are better found before anything is done.
        for op in &ops {
            if let Op::Irreversible(_) = op {
                op.statements(self.db.dialect())?;
            }
        }
        let rebuilds = self.db.dialect() == Dialect::Sqlite && ops.iter().any(Op::rebuilds);
        let version: [Value; 1] = [migration.version().into()];
        let body = |db: Db| {
            let (ops, version) = (&ops, &version);
            Box::pin(async move {
                let applied = db.scalar::<i64>("SELECT COUNT(*) FROM schema_migrations WHERE version = ?", version).await? > 0;
                if applied == up {
                    return Ok(false);
                }
                for op in ops {
                    let started = Instant::now();
                    apply(&db, op).await?;
                    self.report(&format!("   {op} ({:.4}s)", started.elapsed().as_secs_f64()));
                }
                if rebuilds {
                    check_foreign_keys(&db).await?;
                }
                if up {
                    db.execute("INSERT INTO schema_migrations (version) VALUES (?)", version).await?;
                } else {
                    db.execute("DELETE FROM schema_migrations WHERE version = ?", version).await?;
                }
                Ok(true)
            })
        };
        if rebuilds && !self.db.in_transaction() {
            return without_foreign_keys(self.db, |db| async move { db.transaction(body).await }).await;
        }
        if migration.transactional() && self.db.dialect().supports_ddl_transactions() {
            self.db.transaction(body).await
        } else {
            body(self.db.clone()).await
        }
    }
}

/// Run `work` with a SQLite connection that doesn't check foreign keys. That can't be turned off
/// inside a transaction.
async fn without_foreign_keys<T, Fut: Future<Output = Result<T>>>(db: &Db, work: impl FnOnce(Db) -> Fut) -> Result<T> {
    if crate::record::db::sqlite_path(db.url()).is_some() {
        let options = PoolOptions { max_connections: 1, foreign_keys: false, ..Default::default() };
        let unchecked = Db::connect_with(db.url(), options).await?;
        let result = work(unchecked.clone()).await;
        unchecked.close().await;
        return result;
    }
    // A database in memory lives in its only connection.
    db.execute_batch("PRAGMA foreign_keys = OFF").await?;
    let result = work(db.clone()).await;
    db.execute_batch("PRAGMA foreign_keys = ON").await?;
    result
}

async fn check_foreign_keys(db: &Db) -> Result<()> {
    let violations = db.fetch_all("SELECT DISTINCT \"table\", parent FROM pragma_foreign_key_check", &[]).await?;
    match violations.into_iter().next().map(<(String, String)>::from_row).transpose()? {
        Some((table, parent)) => Err(Error::Migration(format!("rows of `{table}` refer to rows that `{parent}` doesn't have"))),
        None => Ok(()),
    }
}
