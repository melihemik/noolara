//! Schema migrations: changes to the tables of the database, written once for all databases and
//! undone automatically where possible.
//!
//! `cargo run -- generate migration AddSlugToPosts slug:string` writes one into `src/db/migrate`.
//! `db:migrate` runs those that wait, and `db:rollback` takes the last one back. In development the
//! pages of the application say so if there are some, and have a button that runs them.
//!
//! # Changes
//!
//! ```
//! mod m20260101120000_create_orders {
//!     use noolara::prelude::*;
//!     use noolara::record::OnDelete;
//!
//!     pub struct CreateOrders;
//!
//!     impl Migration for CreateOrders {
//!         fn change(&self, s: &mut Schema) {
//!             s.create_table("orders", |t| {
//!                 t.string("number").not_null().unique();
//!                 t.decimal("total").precision(10, 2).not_null().default(0);
//!                 t.references("customer").not_null().on_delete(OnDelete::Cascade);
//!                 t.date("due_on").index();
//!                 t.timestamps();
//!                 t.check_constraint("total >= 0");
//!             });
//!             s.create_join_table("orders", "vouchers");
//!             s.add_column("customers", "orders_count", ColumnType::Integer).not_null().default(0);
//!             s.rename_column("customers", "mail", "email");
//!             s.change_column_default("customers", "state", None::<&str>, "new");
//!         }
//!     }
//! }
//! # use noolara::prelude::*;
//! # let mut back = Schema::new();
//! # m20260101120000_create_orders::CreateOrders.down(&mut back);
//! # assert_eq!(back.to_sql(noolara::record::Dialect::Postgres).unwrap().len(), 5);
//! ```
//!
//! [`Schema`] and [`TableBuilder`] have all there is. Their documentation tells about the few changes
//! that can't be undone because something is missing: `remove_column` doesn't say what the column was
//! like, but [`remove_column_with_type`](Schema::remove_column_with_type) does. For SQL there is
//! [`reversible`](Schema::reversible), for changes to the data [`run`](Schema::run), and for one kind
//! of database [`only`](Schema::only).
//!
//! # Types and constraints of PostgreSQL
//!
//! PostgreSQL has enumerations, arrays, extensions and more kinds of constraints than others:
//!
//! ```
//! # use noolara::prelude::*;
//! # use noolara::record::Dialect;
//! # let mut s = Schema::new();
//! s.create_enum("mood", &["calm", "happy", "sad"]);
//! s.create_table("guests", |t| {
//!     t.enumeration("mood", "mood").not_null().default("calm");
//!     t.string("languages").array().not_null().default(json!(["en"]));
//! });
//! s.only(Dialect::Postgres, |s| {
//!     s.enable_extension("btree_gist");
//!     s.create_table("stays", |t| {
//!         t.references("guest").not_null();
//!         t.integer("room").not_null();
//!         t.column("nights", "daterange").not_null();
//!         // Nobody gets a room for a night that somebody else has.
//!         t.exclusion_constraint("room WITH =, nights WITH &&");
//!     });
//!     s.add_index("guests", &["languages"], false).using("gin");
//! });
//! # assert_eq!(s.to_sql(Dialect::Postgres).unwrap().len(), 6);
//! # assert_eq!(s.to_sql(Dialect::MySql).unwrap().len(), 1);
//! ```
//!
//! Where possible, the same migrations also work for the others:
//!
//! | | PostgreSQL | SQLite and MySQL |
//! |---|---|---|
//! | [`t.enumeration("mood", "mood")`](TableBuilder::enumeration) | a type of its own | a text |
//! | [`t.string("languages").array()`](ColumnDef::array) | an array | JSON |
//! | [`t.column("nights", "daterange")`](TableBuilder::column) | any type there is | the types they have themselves |
//! | [`s.enable_extension("citext")`](Schema::enable_extension) | adds it | nothing |
//! | [`t.unique_constraint(&["position"])`](TableBuilder::unique_constraint) | a constraint | a unique index |
//! | [`t.exclusion_constraint("..")`](TableBuilder::exclusion_constraint) | a constraint | an error |
//! | [`.deferrable(..)`](Deferrable) | checked when the transaction ends | only for foreign keys on SQLite, otherwise an error |
//! | [`.validate(false)`](ForeignKeyDef::validate) | checks the rows that are there [later](Schema::validate_foreign_key) | nothing, they are checked at once |
//!
//! The fields for such columns are ordinary [Rust types](super::value#the-types-of-fields).
//!
//! # The schema
//!
//! How the tables look after all migrations is in the file `src/db/schema.rs`, in the same words:
//!
//! ```
//! use noolara::prelude::*;
//! use noolara::record::Dialect;
//!
//! pub fn define(s: &mut Schema) {
//!     s.version("20260101120000", Dialect::Sqlite);
//!
//!     s.create_table("posts", |t| {
//!         t.string("title").not_null();
//!         t.timestamps();
//!     });
//! }
//! ```
//!
//! `db:migrate` and the other commands that change the tables write it in development, so it belongs
//! to the same commit as the migration. `db:schema:dump` writes it at any time, also for an application
//! that has none yet, and says how to register it: with
//! [`Application::schema`](crate::app::Application::schema).
//!
//! New databases are made from it, those of tests too, because that's faster than all migrations.
//! Only the migrations that are newer than the file run after that. So once all databases have seen
//! the old ones, you can delete them: what they did is in the schema.
//!
//! - What migrations write *into* tables isn't in it. Rows that the application can't do without
//!   belong in `src/db/seeds.rs`.
//! - It's about one kind of database. For another one all migrations run, as long as they are there.
//! - The tables of the framework aren't in it, because each version brings its own.
//! - Is something of your database not described, such as a policy of PostgreSQL? Then the file says
//!   so in a comment, and you can add it where the application is built:
//!
//! ```
//! # use noolara::prelude::*;
//! # mod db { pub mod schema { pub fn define(s: &mut noolara::record::Schema) {} } }
//! # fn f(application: Application) -> Application {
//! application.schema(|s| {
//!     db::schema::define(s);
//!     s.execute("ALTER TABLE posts ENABLE ROW LEVEL SECURITY");
//! })
//! # }
//! ```
//!
//! If two branches have changed the file, it doesn't matter which one you take: `db:migrate` writes it
//! again.

mod apply;
mod column;
mod constraint;
mod definition;
mod describe;
mod index;
mod literal;
mod migrator;
mod native;
mod schema;
mod schema_file;
mod source;
mod table;

pub use column::{ColumnDef, ColumnDefault, ColumnType};
pub use constraint::{CheckDef, Deferrable, ExclusionDef, ForeignKeyDef, OnDelete, Reference, UniqueDef};
pub use index::{IndexDef, index_name};
pub use migrator::{MigrationStatus, Migrator};
pub use native::EnumValueDef;
pub use schema::Schema;
pub(crate) use schema_file::SchemaFile;
pub use table::TableBuilder;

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
    /// `m20260101120000_create_posts`. In an application, those of an engine have its name in front:
    /// `"shop.20260101120000"`.
    fn version(&self) -> &str {
        version_in(std::any::type_name::<Self>())
    }

    /// The version of the application after which this comes, see
    /// [`Engine::migrate_after`](crate::app::Engine::migrate_after).
    #[doc(hidden)]
    fn after(&self) -> Option<&str> {
        None
    }

    /// The name of the type.
    fn name(&self) -> &str {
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
