//! Creating and dropping whole databases.

use super::{Db, Dialect, PoolOptions, sqlite_path};
use crate::error::{Error, Result};
use std::future::Future;

/// The server and the name in `scheme://user:password@host:port/name?options`.
fn split(url: &str) -> Option<(String, String)> {
    let (base, options) = url.split_once('?').map_or((url, None), |(base, options)| (base, Some(options)));
    let (server, name) = base.rsplit_once('/')?;
    if name.is_empty() || server.ends_with('/') {
        return None;
    }
    let server = options.map_or(server.to_string(), |options| format!("{server}/?{options}"));
    Some((server, name.to_string()))
}

/// Do something with a server, as a database can't be used to create itself.
async fn on_server(url: &str, sql: impl FnOnce(&str) -> String) -> Result<()> {
    let dialect = Dialect::from_url(url)?;
    let (server, name) = split(url).ok_or_else(|| Error::Config("database.url has no name for the database".into()))?;
    let server = match (dialect, server.split_once("/?")) {
        (Dialect::Postgres, Some((server, options))) => format!("{server}/postgres?{options}"),
        (Dialect::Postgres, None) => format!("{server}/postgres"),
        _ => server,
    };
    let db = Db::connect(&server).await?;
    let result = db.execute(&sql(&dialect.quote_ident(&name)), &[]).await;
    db.close().await;
    result.map(|_| ())
}

impl Db {
    /// Remove the rows of all tables, but remember which migrations have run (`db:truncate_all`).
    pub(crate) async fn truncate_all(&self) -> Result<()> {
        let dialect = self.dialect();
        let tables = self.tables().await?.into_iter().filter(|table| table != "schema_migrations");
        let tables: Vec<String> = tables.map(|table| dialect.quote_ident(&table)).collect();
        if tables.is_empty() {
            return Ok(());
        }
        match dialect {
            Dialect::Postgres => self.execute_batch(&format!("TRUNCATE {} RESTART IDENTITY CASCADE", tables.join(", "))).await,
            Dialect::MySql => {
                // The setting belongs to a connection, which nobody else should get afterwards.
                let db = Db::connect_with(self.url(), PoolOptions { max_connections: 1, ..Default::default() }).await?;
                let statements: Vec<String> = tables.iter().map(|table| format!("TRUNCATE TABLE {table}")).collect();
                let result = db.execute_batch(&format!("SET FOREIGN_KEY_CHECKS = 0; {}", statements.join("; "))).await;
                db.close().await;
                result
            }
            Dialect::Sqlite => {
                // Indexes for full text searches can only forget rows that are still there.
                let first = self.texts("SELECT name FROM pragma_table_list WHERE schema = 'main' AND type = 'virtual'").await?;
                let first: Vec<String> = first.iter().map(|table| dialect.quote_ident(table)).collect();
                let others = tables.iter().filter(|table| !first.contains(table));
                let mut statements: Vec<String> = first.iter().chain(others).map(|table| format!("DELETE FROM {table}")).collect();
                if self.scalar::<i64>("SELECT COUNT(*) FROM sqlite_master WHERE name = 'sqlite_sequence'", &[]).await? > 0 {
                    statements.push("DELETE FROM sqlite_sequence".into());
                }
                let sql = statements.join("; ");
                self.without_foreign_keys(async |db| db.transaction(async |db| db.execute_batch(&sql).await).await).await
            }
        }
    }

    /// Run `work` with a SQLite connection that doesn't check foreign keys. That can't be turned
    /// off inside a transaction.
    pub(crate) async fn without_foreign_keys<T, Fut: Future<Output = Result<T>>>(&self, work: impl FnOnce(Db) -> Fut) -> Result<T> {
        if sqlite_path(self.url()).is_some() {
            let options = PoolOptions { max_connections: 1, foreign_keys: false, ..Default::default() };
            let unchecked = Db::connect_with(self.url(), options).await?;
            let result = work(unchecked.clone()).await;
            unchecked.close().await;
            return result;
        }
        // A database in memory lives in its only connection.
        self.execute_batch("PRAGMA foreign_keys = OFF").await?;
        let result = work(self.clone()).await;
        self.execute_batch("PRAGMA foreign_keys = ON").await?;
        result
    }

    /// Create the database that a URL names (`db:create`). Tells whether there was none.
    pub async fn create_database(url: &str) -> Result<bool> {
        let dialect = Dialect::from_url(url)?;
        if dialect == Dialect::Sqlite {
            let is_new = sqlite_path(url).is_some_and(|path| !path.exists());
            Db::connect(url).await?.close().await;
            return Ok(is_new);
        }
        let options = if dialect == Dialect::MySql { " CHARACTER SET utf8mb4" } else { "" };
        match on_server(url, |name| format!("CREATE DATABASE {name}{options}")).await {
            Ok(()) => Ok(true),
            // Its own code for that is 42P04. Two at the same time get another one.
            Err(e) if e.to_string().contains("exists") => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Remove the database that a URL names, with all that is in it (`db:drop`).
    pub async fn drop_database(url: &str) -> Result<()> {
        if Dialect::from_url(url)? != Dialect::Sqlite {
            return on_server(url, |name| format!("DROP DATABASE IF EXISTS {name}")).await;
        }
        let Some(path) = sqlite_path(url) else { return Ok(()) };
        for suffix in ["", "-wal", "-shm", "-journal"] {
            match std::fs::remove_file(format!("{}{suffix}", path.display())) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        Ok(())
    }
}

/// The database next to this one that has a number: `blog_test_2`. The first has none.
pub(crate) fn numbered(url: &str, number: usize) -> String {
    let (base, options) = url.split_at(url.find('?').unwrap_or(url.len()));
    if number == 1 { url.to_string() } else { format!("{base}_{number}{options}") }
}

/// The database next to this one for something else: `blog_production_animals`.
pub(crate) fn sibling(url: &str, name: &str) -> String {
    if url.is_empty() || super::is_sqlite_memory(url) {
        return url.to_string();
    }
    let (base, options) = url.split_at(url.find('?').unwrap_or(url.len()));
    let file = base.rfind('/').map_or(0, |slash| slash + 1);
    let extension = base[file..].rfind('.').filter(|_| url.starts_with("sqlite")).map_or(base.len(), |dot| file + dot);
    format!("{}_{name}{}{options}", &base[..extension], &base[extension..])
}

/// What a URL calls the database: a name on a server, or a file.
pub(crate) fn name_of(url: &str) -> String {
    let path = sqlite_path(url).map(|path| path.display().to_string());
    path.or_else(|| split(url).filter(|_| !url.starts_with("sqlite")).map(|(_, name)| name)).unwrap_or_else(|| super::redact_url(url))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn emptying_tables() {
        let db = Db::memory().await.unwrap();
        db.execute_batch(
            "CREATE TABLE schema_migrations (version TEXT); INSERT INTO schema_migrations VALUES ('1');
             CREATE TABLE posts (id INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT);
             CREATE VIRTUAL TABLE words USING fts5(title, content='posts', content_rowid='id');
             CREATE TRIGGER posts_words AFTER INSERT ON posts BEGIN INSERT INTO words (rowid, title) VALUES (new.id, new.title); END;
             INSERT INTO posts (title) VALUES ('one'), ('two')",
        )
        .await
        .unwrap();
        let found = async |word: &str| {
            let sql = "SELECT rowid FROM words WHERE words MATCH ?";
            db.fetch_all(sql, &[word.into()]).await.unwrap().into_iter().map(|row| row.first().unwrap().to_string()).collect::<Vec<_>>()
        };
        assert_eq!(db.tables().await.unwrap(), ["posts", "schema_migrations", "words"], "and not where the words are kept");
        assert_eq!(found("two").await, ["2"]);
        db.truncate_all().await.unwrap();
        db.execute("INSERT INTO posts (title) VALUES ('new')", &[]).await.unwrap();
        assert_eq!((found("one").await, found("two").await, found("new").await), (vec![], vec![], vec!["1".to_string()]));
        assert_eq!(db.scalar::<i64>("SELECT COUNT(*) FROM schema_migrations", &[]).await.unwrap(), 1);
    }

    #[test]
    fn names() {
        let parts = |url| split(url).map(|(server, name)| format!("{server} {name}"));
        assert_eq!(parts("postgres://u:p@localhost:5432/blog_dev").as_deref(), Some("postgres://u:p@localhost:5432 blog_dev"));
        assert_eq!(parts("mysql://root@localhost/app?ssl-mode=disabled").as_deref(), Some("mysql://root@localhost/?ssl-mode=disabled app"));
        assert_eq!(parts("postgres://localhost/"), None);
        assert_eq!(name_of("postgres://u:p@localhost:5432/blog_dev?x=y"), "blog_dev");
        assert_eq!(name_of("sqlite://db/blog.sqlite3?mode=rwc"), "db/blog.sqlite3");
        assert_eq!(name_of("sqlite::memory:"), "sqlite::memory:");
        assert_eq!(numbered("mysql://root@localhost/app?ssl-mode=disabled", 12), "mysql://root@localhost/app_12?ssl-mode=disabled");
        assert_eq!(numbered("postgres://localhost/blog_test", 1), "postgres://localhost/blog_test");
        assert_eq!(sibling("mysql://root@db.example.com/blog?ssl-mode=disabled", "cache"), {
            "mysql://root@db.example.com/blog_cache?ssl-mode=disabled"
        });
        assert_eq!(sibling("sqlite://db/v1.0/dev.sqlite3?mode=rwc", "animals"), "sqlite://db/v1.0/dev_animals.sqlite3?mode=rwc");
        assert_eq!(sibling("sqlite:dev.sqlite3", "animals"), "sqlite:dev_animals.sqlite3");
        assert_eq!(sibling("sqlite://db.d/dev", "animals"), "sqlite://db.d/dev_animals");
        assert_eq!(sibling("sqlite::memory:", "animals"), "sqlite::memory:");
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a/b.sqlite3");
        let url = format!("sqlite://{}", path.display());
        assert!(Db::create_database(&url).await.unwrap() && path.exists());
        assert!(!Db::create_database(&url).await.unwrap());
        Db::drop_database(&url).await.unwrap();
        assert!(!path.exists());
        Db::drop_database(&url).await.unwrap();
    }
}
