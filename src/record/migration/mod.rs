//! Schema migrations: changes to the tables of the database, written once for all databases and
//! undone automatically where possible.

mod apply;
mod column;
mod definition;
mod migrator;
mod schema;
mod table;

pub use column::{ColumnDef, ColumnDefault, ColumnType, OnDelete, Reference};
pub use migrator::{MigrationStatus, Migrator};
pub use schema::Schema;
pub use table::{CheckDef, ForeignKeyDef, IndexDef, TableBuilder, index_name};

/// A schema migration. Implement either `change`, which is also run backwards to undo it, or `up`
/// and `down`. The module it's in begins with its version, which is the time when it was written:
///
/// ```
/// mod m20260101120000_create_posts {
///     use noolara::prelude::*;
///
///     pub struct CreatePosts;
///
///     impl Migration for CreatePosts {
///         fn change(&self, s: &mut Schema) {
///             s.create_table("posts", |t| {
///                 t.string("title").not_null();
///                 t.text("body");
///                 t.boolean("published").not_null().default(false);
///                 t.references("user").not_null();
///                 t.timestamps();
///             });
///         }
///     }
/// }
/// # use noolara::prelude::*;
/// assert_eq!(m20260101120000_create_posts::CreatePosts.version(), "20260101120000");
/// ```
pub trait Migration: Send + Sync {
    /// Says in which order migrations run: `"20260101120000"` for one in a module such as
    /// `m20260101120000_create_posts`.
    fn version(&self) -> &'static str {
        version_in(std::any::type_name::<Self>())
    }

    /// The name of the type.
    fn name(&self) -> &'static str {
        name_in(std::any::type_name::<Self>())
    }

    fn change(&self, _schema: &mut Schema) {}

    fn up(&self, schema: &mut Schema) {
        self.change(schema);
    }

    fn down(&self, schema: &mut Schema) {
        schema.revert(|s| self.change(s));
    }

    /// Whether to run in a transaction, so that nothing is changed if a part of it fails. Say
    /// `false` for what doesn't work there, such as building an index concurrently
    /// (`disable_ddl_transaction!`).
    fn transactional(&self) -> bool {
        true
    }
}

/// The digits in the name of the innermost module that begins with some:
/// `blog::db::migrate::m20260101120000_create_posts::CreatePosts`.
fn version_in(path: &'static str) -> &'static str {
    let digits = |module: &'static str| {
        let version = module.strip_prefix('m').unwrap_or(module).trim_start_matches('_');
        &version[..version.find(|c: char| !c.is_ascii_digit()).unwrap_or(version.len())]
    };
    path.rsplit("::").skip(1).map(digits).find(|version| !version.is_empty()).unwrap_or_default()
}

fn name_in(path: &'static str) -> &'static str {
    let path = path.split('<').next().unwrap_or(path);
    path.rsplit("::").next().unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::db::{Db, Dialect};

    mod m20260101000003_add_slug_to_posts {
        use crate::record::{ColumnType, Migration, Schema};

        pub struct AddSlugToPosts;

        impl Migration for AddSlugToPosts {
            fn change(&self, s: &mut Schema) {
                s.add_column("posts", "slug", ColumnType::String(None));
            }
        }
    }

    #[tokio::test]
    async fn versions_come_from_modules() {
        let last = m20260101000003_add_slug_to_posts::AddSlugToPosts;
        assert_eq!((last.version(), last.name()), ("20260101000003", "AddSlugToPosts"));
        assert_eq!(version_in("blog::m1::_20260101000003_add::Add"), "20260101000003");
        assert_eq!((version_in("blog::migrations::Add"), name_in("blog::Add<blog::Post>")), ("", "Add"));

        let db = Db::memory().await.unwrap();
        let migrations: Vec<Box<dyn Migration>> = vec![Box::new(last), Box::new(AddViews), Box::new(CreatePosts)];
        assert_eq!(Migrator::new(&db, &migrations).migrate().await.unwrap()[2], "20260101000003 AddSlugToPosts");

        struct Unversioned;
        impl Migration for Unversioned {}
        let migrations: Vec<Box<dyn Migration>> = vec![Box::new(Unversioned)];
        let error = Migrator::new(&db, &migrations).migrate().await.unwrap_err().to_string();
        assert!(error.contains("Unversioned has no version"), "{error}");
    }

    struct CreatePosts;
    impl Migration for CreatePosts {
        fn version(&self) -> &'static str {
            "20260101000001"
        }
        fn name(&self) -> &'static str {
            "CreatePosts"
        }
        fn change(&self, s: &mut Schema) {
            s.create_table("users", |t| {
                t.string("email").not_null().unique();
            });
            s.create_table("posts", |t| {
                t.string("title").not_null();
                t.boolean("published").default(false);
                t.references("user").on_delete(OnDelete::Cascade);
                t.timestamps();
            });
        }
    }

    struct AddViews;
    impl Migration for AddViews {
        fn version(&self) -> &'static str {
            "20260101000002"
        }
        fn name(&self) -> &'static str {
            "AddViews"
        }
        fn change(&self, s: &mut Schema) {
            s.add_column("posts", "views", ColumnType::Integer).default(0).not_null();
            s.add_index("posts", &["title"], false);
        }
    }

    #[test]
    fn ddl() {
        let mut s = Schema::new();
        CreatePosts.change(&mut s);
        let sql = s.to_sql(Dialect::Postgres).unwrap();
        assert!(sql[2].contains("\"user_id\" BIGINT"), "{}", sql[2]);
        assert!(sql[2].contains("FOREIGN KEY (\"user_id\") REFERENCES \"users\"(\"id\") ON DELETE CASCADE"));
        assert!(sql.iter().any(|s| s == "CREATE INDEX \"index_posts_on_user_id\" ON \"posts\" (\"user_id\")"));
        let mut down = Schema::new();
        CreatePosts.down(&mut down);
        assert_eq!(down.to_sql(Dialect::Postgres).unwrap(), vec!["DROP TABLE \"posts\"", "DROP TABLE \"users\""]);
        let mut s = Schema::new();
        s.execute("SELECT 1");
        let mut d = Schema::new();
        d.revert(|x| x.execute("SELECT 1"));
        assert!(d.to_sql(Dialect::Sqlite).is_err());
    }

    #[test]
    fn long_index_names_are_shortened() {
        assert_eq!(index_name("posts", &["user_id", "slug"]), "index_posts_on_user_id_and_slug");
        let name = index_name("active_storage_attachments", &["record_type", "record_id", "name"]);
        assert!(name.starts_with("idx_on_record_type_record_id_name_") && name.len() <= 62, "{name}");
        assert_ne!(name, index_name("active_storage_attachment2", &["record_type", "record_id", "name"]));
    }

    #[tokio::test]
    async fn migrate_and_rollback() {
        let db = Db::memory().await.unwrap();
        let migrations: Vec<Box<dyn Migration>> = vec![Box::new(AddViews), Box::new(CreatePosts)];
        let m = Migrator::new(&db, &migrations);
        assert_eq!(m.pending().await.unwrap().len(), 2);
        let done = m.migrate().await.unwrap();
        assert_eq!(done, vec!["20260101000001 CreatePosts", "20260101000002 AddViews"]);
        db.execute("INSERT INTO users (email) VALUES ('a@b.c')", &[]).await.unwrap();
        db.execute("INSERT INTO posts (title, user_id, created_at, updated_at) VALUES ('x', 1, 'n', 'n')", &[]).await.unwrap();
        assert_eq!(db.scalar::<i64>("SELECT views FROM posts", &[]).await.unwrap(), 0);
        assert!(m.migrate().await.unwrap().is_empty());
        assert_eq!(m.rollback(1).await.unwrap(), vec!["20260101000002 AddViews"]);
        assert!(m.status().await.unwrap()[0].applied);
        assert!(!m.status().await.unwrap()[1].applied);
        m.rollback(1).await.unwrap();
        assert!(!db.table_exists("posts").await.unwrap());
        m.migrate_to("20260101000001").await.unwrap();
        assert!(db.table_exists("posts").await.unwrap());
    }
}
