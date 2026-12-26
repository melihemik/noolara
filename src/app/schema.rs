//! The files that say how the tables look: `src/db/schema.rs`, see
//! [the guide](crate::record::migration#the-schema).

use super::App;
use super::databases::PRIMARY;
use crate::config::Config;
use crate::error::Result;
use crate::record::migration::SchemaFile;
use std::path::PathBuf;

/// Where the schema of a database is, from the root of the application.
fn file_of(database: &str) -> PathBuf {
    let name = if database == PRIMARY { "schema.rs".to_string() } else { format!("{database}_schema.rs") };
    ["src", "db", &name].iter().collect()
}

/// A schema that was read from a database, and the file that is for it.
pub(crate) struct Schema {
    pub file: SchemaFile,
    /// From the root of the application.
    pub path: PathBuf,
}

impl Schema {
    /// Write the file, unless it says the same already.
    pub fn write(&self, config: &Config) -> Result<bool> {
        let path = config.root.join(&self.path);
        if std::fs::read_to_string(&path).is_ok_and(|before| before == self.file.code) {
            return Ok(false);
        }
        std::fs::write(&path, &self.file.code)?;
        Ok(true)
    }

    /// What someone should know who relies on it.
    pub fn warnings(&self) -> Vec<String> {
        let path = self.path.display();
        let missing = self.file.missing.iter().map(|missing| {
            format!("{path} doesn't describe {missing}. Add it where the application is built: .schema(|s| {{ ...; s.execute(\"...\") }})")
        });
        missing.collect()
    }
}

impl App {
    /// Whether the application makes new databases from a schema.
    pub(crate) fn has_schema(&self, database: &str) -> bool {
        self.0.migrations.get(database).is_some_and(|migrations| migrations.schema.is_some())
    }

    /// The names of the databases for which the application has migrations or a schema.
    pub(crate) fn is_migrated_by_application(&self, database: &str) -> bool {
        self.0.migrations.get(database).is_some_and(|migrations| !migrations.is_empty())
    }

    /// What the tables of a database look like right now.
    pub(crate) async fn read_schema(&self, database: &str) -> Result<Schema> {
        Ok(Schema { file: self.migrator_of(database)?.schema_file().await?, path: file_of(database) })
    }

    /// Keep the files up to date after migrations have run in development. Returns what there is to
    /// say about that: a schema that can't be written is no reason for migrations to fail.
    pub(crate) async fn update_schema(&self, database: &str) -> Vec<String> {
        let path = file_of(database);
        let config = self.config();
        if !config.env.is_development() || !self.has_schema(database) || !config.root.join(&path).is_file() {
            return Vec::new();
        }
        let path = path.display();
        let schema = match self.read_schema(database).await {
            Ok(schema) => schema,
            Err(e) => return vec![format!("{path} stays as it is: {e}")],
        };
        if let Some(version) = schema.file.unknown.last() {
            return vec![format!(
                "{path} stays as it is: the database has seen migration {version}, which isn't here. If it comes from another branch, \
                 db:reset makes a new database; db:schema:dump writes the schema in any case"
            )];
        }
        match schema.write(config) {
            Ok(true) => [format!("Wrote {path}")].into_iter().chain(schema.warnings()).collect(),
            Ok(false) => Vec::new(),
            Err(e) => vec![format!("{path} can't be written: {e}")],
        }
    }
}
