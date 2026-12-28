//! The file with the schema, `src/db/schema.rs`: it says how the tables look after the last
//! migration, and new databases are made from it.

use super::describe::describe;
use super::migrator::{Changes, Migrator, engine_of, order};
use super::schema::Op;
use super::source::file;
use super::{Migration, Schema};
use crate::error::{Error, Result};
use crate::record::db::Dialect;
use std::collections::BTreeMap;
use std::time::Instant;

/// What a database looks like, as Rust code.
pub(crate) struct SchemaFile {
    pub code: String,
    /// What the code doesn't describe: `the policy ...`.
    pub missing: Vec<String>,
    /// Migrations that the database has seen, and this program hasn't.
    pub unknown: Vec<String>,
}

impl<'a> Migrator<'a> {
    /// Make new databases from this schema, which is what the file `src/db/schema.rs` of an
    /// application defines, instead of running all migrations that it contains.
    pub fn with_schema(mut self, define: impl FnOnce(&mut Schema)) -> Self {
        let mut schema = Schema::new();
        define(&mut schema);
        self.schema = Some(schema);
        self
    }

    /// The same with one that is defined already; `None` stands for no schema.
    pub(crate) fn with_schema_of(mut self, schema: Option<&Schema>) -> Self {
        self.schema = schema.cloned();
        self
    }

    /// The migrations of the framework, whether or not they are among the others. Its tables aren't
    /// in the schema, because they come with new versions of it.
    pub(crate) fn with_framework(mut self, migrations: Vec<&'a dyn Migration>) -> Self {
        self.framework = migrations;
        self
    }

    fn is_of_framework(&self, version: &str) -> bool {
        self.framework.iter().any(|migration| migration.version() == version)
    }

    /// The versions that the schema stands for, if there is anything in it: the one of the
    /// application, unless it has no migrations, and those of its engines.
    fn schema(&self) -> Option<(&Schema, Vec<&str>, Dialect)> {
        let schema = self.schema.as_ref()?;
        let (version, dialect) = schema.version.as_ref()?;
        let versions = [version].into_iter().chain(&schema.engines).filter(|version| !order(version).1.is_empty());
        let versions: Vec<&str> = versions.map(String::as_str).collect();
        (!versions.is_empty()).then_some((schema, versions, *dialect))
    }

    /// Whether there is a migration with this version.
    fn has(&self, version: &str) -> bool {
        self.migrations.iter().any(|migration| migration.version() == version)
    }

    /// Whether to begin with the schema: in a database that hasn't seen any migration yet.
    pub(super) async fn begins_with_schema(&self) -> Result<bool> {
        let Some((schema, versions, dialect)) = self.schema() else { return Ok(false) };
        // The schema still has the tables of an engine that is gone, and that's all right.
        let missing = versions.iter().find(|version| engine_of(version).is_none() && !self.has(version));
        let applied = self.applied_versions().await?;
        if versions.iter().any(|version| applied.contains(*version)) {
            return Ok(false);
        }
        if let Some(other) = applied.iter().filter(|version| !self.is_of_framework(version)).max_by(|a, b| order(a).cmp(&order(b))) {
            let Some(version) = missing else { return Ok(false) };
            let message = format!(
                "the schema has version {version}, but there is no such migration, and the last one that the database has seen is {other}. \
                 If it isn't missing by mistake, write the schema again: db:schema:dump"
            );
            return Err(Error::Migration(message));
        }
        // Migrations know what to do in another kind of database, as long as they are there.
        if missing.is_none() && dialect != self.db.dialect() {
            return Ok(false);
        }
        let tables = self.db.tables().await?;
        Ok(!schema.tables().any(|table| tables.iter().any(|other| other == table)))
    }

    /// Make the tables that the schema describes (`db:schema:load`). That's an error if some of
    /// them are there already.
    pub async fn load_schema(&self) -> Result<Vec<String>> {
        let Some((schema, versions, _)) = self.schema() else {
            return Err(Error::Migration("there is no schema yet: db:migrate and db:schema:dump write it".into()));
        };
        let applied = self.applied_versions().await?;
        let tables = self.db.tables().await?;
        let table = schema.tables().find(|table| tables.iter().any(|other| other == table));
        let applied = applied.iter().find(|version| !self.is_of_framework(version));
        let found = table.map(|table| format!("the table `{table}`")).or(applied.map(|version| format!("migration {version}")));
        if let Some(found) = found {
            return Err(Error::Migration(format!("the database isn't empty: there is {found} already. db:reset begins with a new one")));
        }
        log::debug!("loading the schema with version {}", versions[0]);
        self.exclusively(self.make_schema()).await
    }

    /// Make what the schema describes, and note down that all migrations in it are done.
    pub(super) async fn make_schema(&self) -> Result<Vec<String>> {
        let Some((schema, mut versions, _)) = self.schema() else { return Ok(Vec::new()) };
        let pending = self.pending().await?.into_iter().filter(|migration| self.is_of_framework(migration.version()));
        let mut done = self.run_all(pending.collect(), true).await?;

        let name = format!("{} schema", versions[0]);
        self.report(&format!("== {name}: loading"));
        let started = Instant::now();
        // The older ones, each compared with the last one of the application or of the same engine.
        let is_contained = |other: &&str| {
            let last = versions.iter().find(|version| engine_of(version) == engine_of(other));
            !self.is_of_framework(other) && last.is_some_and(|last| order(other) < order(last))
        };
        let contained: Vec<&str> = self.migrations.iter().map(|migration| migration.version()).filter(is_contained).collect();
        versions.extend(contained);
        let mut ops = schema.ops.clone();
        if self.db.dialect() == Dialect::Postgres {
            // Functions may speak of tables that come after them.
            ops.insert(0, Op::Execute("SET LOCAL check_function_bodies = off".into(), None));
        }
        let changes = Changes { ops, versions, up: true, transactional: true, quiet: true };
        if self.make(changes).await.map_err(|e| self.failed(&name, e))? {
            self.report(&format!("== {name}: loaded ({:.4}s)", started.elapsed().as_secs_f64()));
            done.push(name);
        }
        Ok(done)
    }

    /// The tables of the application as Rust code, for the file `src/db/schema.rs`
    /// (`db:schema:dump`).
    pub async fn dump_schema(&self) -> Result<String> {
        Ok(self.schema_file().await?.code)
    }

    pub(crate) async fn schema_file(&self) -> Result<SchemaFile> {
        let mut applied: Vec<String> =
            self.applied_versions().await?.into_iter().filter(|version| !self.is_of_framework(version)).collect();
        applied.sort_by(|a, b| order(a).cmp(&order(b)));
        // The last ones of the application and of each engine.
        let last: BTreeMap<Option<&str>, &str> = applied.iter().map(|version| (engine_of(version), version.as_str())).collect();
        let is_gap = |migration: &&&dyn Migration| {
            let own = migration.version();
            let is_older = last.get(&engine_of(own)).is_some_and(|last| order(own) < order(last));
            is_older && !self.is_of_framework(own) && !applied.iter().any(|version| version == own)
        };
        if let Some(gap) = self.migrations.iter().find(is_gap) {
            let (gap, name) = (gap.version(), gap.name());
            return Err(Error::Migration(format!(
                "migration {gap} {name} hasn't run, but later ones have; a schema contains all up to one"
            )));
        }
        let description = describe(self.db, &self.framework).await?;
        let versions: Vec<&str> = last.into_values().collect();
        let code = file(&versions, self.db.dialect(), &description.ops, &description.missing)?;
        // Those that are gone are in the schema that there is.
        let before = self.schema().map_or(Vec::new(), |(_, versions, _)| versions);
        let is_new = |version: &str| {
            let before = before.iter().find(|before| engine_of(before) == engine_of(version));
            before.is_none_or(|before| order(version) > order(before))
        };
        let unknown = applied.iter().filter(|version| is_new(version) && !self.has(version)).cloned().collect();
        Ok(SchemaFile { code, missing: description.missing, unknown })
    }
}
