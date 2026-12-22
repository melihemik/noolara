//! Changing tables, on every database: see `support::database`.

mod support;

use noolara::prelude::*;
use noolara::record::db::PoolOptions;
use noolara::record::{Dialect, Migrator, OnDelete};
use noolara::{Error, Result};

type Change = fn(&mut Schema);

/// A migration made of a function.
struct Step {
    version: &'static str,
    change: Change,
    transactional: bool,
}

impl Migration for Step {
    fn version(&self) -> &'static str {
        self.version
    }
    fn name(&self) -> &'static str {
        "Step"
    }
    fn change(&self, s: &mut Schema) {
        (self.change)(s)
    }
    fn transactional(&self) -> bool {
        self.transactional
    }
}

fn steps(changes: &[Change]) -> Vec<Box<dyn Migration>> {
    const VERSIONS: [&str; 12] = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12"];
    let step =
        |(i, change): (usize, &Change)| Box::new(Step { version: VERSIONS[i], change: *change, transactional: true }) as Box<dyn Migration>;
    changes.iter().enumerate().map(step).collect()
}

fn create_tables(s: &mut Schema) {
    s.create_table("users", |t| {
        t.string("email").not_null().unique();
    });
    s.create_table("posts", |t| {
        t.string("title").not_null().default("it's \\ new");
        t.integer("views").index();
        t.text("notes").not_null().default("");
        t.references("user").not_null().on_delete(OnDelete::Cascade);
        t.datetime("seen_at").default_sql("CURRENT_TIMESTAMP");
        t.check_constraint("views >= 0").name("views_positive");
        t.timestamps();
    });
    s.create_table("comments", |t| {
        t.references("post").not_null().on_delete(OnDelete::Cascade);
        t.references("subject").polymorphic();
    });
}

async fn seed(db: &Db) {
    db.execute("INSERT INTO users (email) VALUES ('a@b.c'), ('d@e.f')", &[]).await.unwrap();
    for user in [1, 2, 2] {
        let now = chrono::Utc::now();
        let values = [Value::Int(user), Value::Int(5), now.into(), now.into()];
        db.execute("INSERT INTO posts (user_id, views, created_at, updated_at) VALUES (?, ?, ?, ?)", &values).await.unwrap();
    }
    db.execute("INSERT INTO comments (post_id) VALUES (1), (3)", &[]).await.unwrap();
}

async fn column(db: &Db, name: &str) -> Option<noolara::record::db::ColumnInfo> {
    db.columns("posts").await.unwrap().into_iter().find(|c| c.name == name)
}

async fn indexes(db: &Db, table: &str) -> Vec<String> {
    db.indexes(table).await.unwrap().into_iter().map(|i| i.name).collect()
}

async fn count(db: &Db, table: &str) -> i64 {
    db.scalar(&format!("SELECT COUNT(*) FROM {table}"), &[]).await.unwrap()
}

#[tokio::test]
async fn tables_know_their_columns() {
    let db = support::database("mig_create").await;
    let migrations = steps(&[create_tables]);
    let migrator = Migrator::new(&db, &migrations);
    assert_eq!(migrator.current_version().await.unwrap(), None);
    assert_eq!(migrator.migrate().await.unwrap(), ["1 Step"]);
    assert_eq!(migrator.current_version().await.unwrap().as_deref(), Some("1"));
    seed(&db).await;

    let row = db.fetch_one("SELECT title, notes, seen_at FROM posts WHERE id = 1", &[]).await.unwrap();
    assert_eq!((row.get_as::<String>("title").unwrap().as_str(), row.get_as::<String>("notes").unwrap().as_str()), ("it's \\ new", ""));
    let seen: DateTime<Utc> = row.get_as("seen_at").unwrap();
    assert!((Utc::now() - seen).num_seconds().abs() < 60, "{seen}");

    let title = column(&db, "title").await.unwrap();
    assert!(!title.null && !title.primary_key && title.default.is_some(), "{title:?}");
    assert!(column(&db, "id").await.unwrap().primary_key);
    assert!(column(&db, "views").await.unwrap().null);
    let mut names = indexes(&db, "comments").await;
    names.sort();
    assert_eq!(names, ["index_comments_on_post_id", "index_comments_on_subject_type_and_subject_id"]);
    let index = db.indexes("comments").await.unwrap().into_iter().find(|i| i.name.contains("subject")).unwrap();
    assert_eq!((index.columns, index.unique), (vec!["subject_type".to_string(), "subject_id".into()], false));
    let keys = db.foreign_keys("comments").await.unwrap();
    assert_eq!((keys.len(), keys[0].column.as_str(), keys[0].to_table.as_str(), keys[0].to_column.as_str()), (1, "post_id", "posts", "id"));
    let negative = db.execute("UPDATE posts SET views = -1", &[]).await.unwrap_err();
    assert!(negative.to_string().contains("views_positive"), "{negative}");

    assert_eq!(migrator.rollback(1).await.unwrap(), ["1 Step"]);
    assert_eq!(db.tables().await.unwrap(), ["schema_migrations"]);
}

/// Everything that SQLite can only do by building a new table.
#[tokio::test]
async fn columns_change_without_losing_rows() {
    let db = support::database("mig_change").await;
    let migrations = steps(&[
        create_tables,
        |s| {
            s.change_column_null("posts", "views", false);
            s.change_column_null("posts", "title", true);
        },
        |s| s.change_column_default("posts", "views", Value::Null, 7),
        |s| {
            s.add_reference("posts", "editor").foreign_key("users");
            s.add_column("posts", "slug", ColumnType::String(None)).unique();
        },
        |s| {
            s.add_check_constraint("posts", "title <> 'spam'");
        },
        |s| s.rename_column("posts", "slug", "permalink"),
    ]);
    let migrator = Migrator::new(&db, &migrations);
    migrator.migrate_to("1").await.unwrap();
    seed(&db).await;
    migrator.migrate_to("6").await.unwrap();

    // The posts and what refers to them are still there.
    assert_eq!((count(&db, "users").await, count(&db, "posts").await, count(&db, "comments").await), (2, 3, 2));
    let views = column(&db, "views").await.unwrap();
    assert!(!views.null && views.default.as_deref().is_some_and(|d| d.contains('7')), "{views:?}");
    assert!(column(&db, "title").await.unwrap().null && column(&db, "title").await.unwrap().default.is_some());
    let names = indexes(&db, "posts").await;
    for name in ["index_posts_on_views", "index_posts_on_editor_id", "index_posts_on_permalink", "index_posts_on_user_id"] {
        assert!(names.iter().any(|n| n == name), "{name} is not in {names:?}");
    }
    assert_eq!(db.foreign_keys("posts").await.unwrap().len(), 2);
    assert!(db.execute("UPDATE posts SET title = 'spam'", &[]).await.is_err());
    assert!(db.execute("UPDATE posts SET editor_id = 99", &[]).await.is_err());
    // New rows get new ids, and foreign keys are checked as before.
    db.execute("DELETE FROM posts WHERE id = 3", &[]).await.unwrap();
    assert_eq!(count(&db, "comments").await, 1);

    assert_eq!(migrator.rollback(5).await.unwrap().len(), 5);
    assert!(column(&db, "views").await.unwrap().null && column(&db, "views").await.unwrap().default.is_none());
    assert!(column(&db, "slug").await.is_none() && column(&db, "editor_id").await.is_none());
    let mut names = indexes(&db, "posts").await;
    names.sort();
    assert_eq!(names, ["index_posts_on_user_id", "index_posts_on_views"]);
    db.execute("UPDATE posts SET title = 'spam'", &[]).await.unwrap();
    let sql = "INSERT INTO posts (user_id, created_at, updated_at) VALUES (99, '2026-01-01 00:00:00', '2026-01-01 00:00:00')";
    assert!(matches!(db.execute(sql, &[]).await, Err(Error::InvalidForeignKey(_))));
    assert_eq!(count(&db, "posts").await, 2);
}

#[tokio::test]
async fn references_keys_and_types_change() {
    let db = support::database("mig_keys").await;
    let migrations = steps(&[
        create_tables,
        |s| {
            s.remove_foreign_key("comments", "posts").on_delete(OnDelete::Cascade);
        },
        |s| {
            s.change_column("posts", "title", ColumnType::Text).not_null().default("none");
            s.change_column("posts", "views", ColumnType::BigInt);
        },
        |s| {
            s.remove_reference("posts", "user").not_null();
        },
    ]);
    let migrator = Migrator::new(&db, &migrations);
    migrator.migrate_to("1").await.unwrap();
    seed(&db).await;
    migrator.migrate_to("2").await.unwrap();
    assert!(db.foreign_keys("comments").await.unwrap().is_empty());
    db.execute("DELETE FROM posts WHERE id = 1", &[]).await.unwrap();
    assert_eq!(count(&db, "comments").await, 2, "nothing cascades any more");
    let error = migrator.rollback(1).await.unwrap_err();
    assert!(matches!(&error, Error::Migration(m) if m.starts_with("2 Step: ")), "{error}");
    db.execute("DELETE FROM comments WHERE post_id = 1", &[]).await.unwrap();
    migrator.rollback(1).await.unwrap();
    db.execute("DELETE FROM posts WHERE id = 3", &[]).await.unwrap();
    assert_eq!(count(&db, "comments").await, 0, "and now it does again");

    migrator.migrate_to("3").await.unwrap();
    let title = column(&db, "title").await.unwrap();
    assert!(title.sql_type.to_lowercase().contains("text") && !title.null, "{title:?}");
    let views = column(&db, "views").await.unwrap();
    assert!(views.sql_type.to_lowercase().contains("bigint") && views.null, "{views:?}");
    assert_eq!(db.scalar::<String>("SELECT title FROM posts WHERE id = 2", &[]).await.unwrap(), "it's \\ new");
    assert!(indexes(&db, "posts").await.contains(&"index_posts_on_views".to_string()));
    let error = migrator.rollback(1).await.unwrap_err().to_string();
    assert!(error.contains("change_column doesn't know what `posts.views` was before"), "{error}");

    db.execute("DELETE FROM posts", &[]).await.unwrap();
    migrator.migrate().await.unwrap();
    assert!(column(&db, "user_id").await.is_none() && db.foreign_keys("posts").await.unwrap().is_empty());
    migrator.redo(1).await.unwrap();
    migrator.rollback(1).await.unwrap();
    assert!(!column(&db, "user_id").await.unwrap().null);
    assert_eq!(db.foreign_keys("posts").await.unwrap()[0].to_table, "users");
}

#[derive(Model, Debug, Clone, Default)]
pub struct Topic {
    pub id: Id,
    pub name: String,
    pub slug: Option<String>,
}
impl Model for Topic {}

#[tokio::test]
async fn data_and_dialects() {
    let db = support::database("mig_data").await;
    let migrations = steps(&[
        |s| {
            s.create_table("subjects", |t| {
                t.string("name").not_null();
                t.references("parent").foreign_key("subjects");
            });
        },
        |s| {
            s.rename_table("subjects", "topics");
            s.add_index("topics", &["LOWER(name)"], true);
            s.add_index("topics", &["name DESC", "id"], false).filter("name <> ''").using("btree");
            s.rename_index("topics", "index_topics_on_lower_name", "one_name");
        },
        |s| {
            s.add_column("topics", "slug", ColumnType::String(None));
            s.up_only(|s| {
                s.run(|db| async move {
                    for mut topic in Topic::all(&db).await? {
                        let slug = topic.name.parameterize();
                        topic.update_column(&db, "slug", slug).await?;
                    }
                    Ok(())
                });
            });
            s.only(Dialect::Postgres, |s| s.reversible("CREATE VIEW postgres AS SELECT 1 AS one", "DROP VIEW postgres"));
            s.only(Dialect::Sqlite, |s| s.reversible("CREATE VIEW names AS SELECT name FROM topics", "DROP VIEW names"));
            s.change_column_null("topics", "slug", false);
        },
    ]);
    let migrator = Migrator::new(&db, &migrations);
    migrator.migrate_to("1").await.unwrap();
    db.execute("INSERT INTO subjects (name) VALUES ('Rust & Rails'), ('SQL')", &[]).await.unwrap();
    db.execute("UPDATE subjects SET parent_id = 1 WHERE id = 2", &[]).await.unwrap();
    // Statements that were prepared before the table changed keep working.
    let before = db.fetch_all("SELECT * FROM subjects ORDER BY id", &[]).await.unwrap();
    assert_eq!(before[0].values().len(), 3);
    migrator.migrate_to("2").await.unwrap();
    assert!(indexes(&db, "topics").await.contains(&"index_topics_on_parent_id".to_string()));
    assert!(matches!(db.execute("INSERT INTO topics (name) VALUES ('sql')", &[]).await, Err(Error::RecordNotUnique(_))));
    let old = db.fetch_all("SELECT * FROM topics ORDER BY id", &[]).await.unwrap();
    assert_eq!(old[0].values().len(), 3);

    migrator.migrate().await.unwrap();
    let topics = Topic::query().order("id").all(&db).await.unwrap();
    assert_eq!(topics[0].slug.as_deref(), Some("rust-rails"));
    let new = db.fetch_all("SELECT * FROM topics ORDER BY id", &[]).await.unwrap();
    assert_eq!(new[1].values().len(), 4);
    assert_eq!(new[1].get_as::<i64>("parent_id").unwrap(), 1);
    if db.dialect() == Dialect::Sqlite {
        assert_eq!(count(&db, "names").await, 2);
    }
    migrator.rollback(3).await.unwrap();
    assert_eq!(db.tables().await.unwrap(), ["schema_migrations"]);
}

#[tokio::test]
async fn processes_wait_for_each_other() {
    let db = support::database("mig_lock").await;
    let slow: &[Change] = &[|s| {
        s.create_table("once", |t| {
            t.string("name");
        });
        s.run(|db| async move {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            db.execute("INSERT INTO once (name) VALUES ('x')", &[]).await.map(|_| ())
        });
    }];
    let migrations = steps(slow);
    let migrator = Migrator::new(&db, &migrations);
    let (a, b) = tokio::join!(migrator.migrate(), migrator.migrate());
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!((a.len() + b.len(), count(&db, "once").await), (1, 1), "{a:?} {b:?}");
}

#[tokio::test]
async fn mistakes_are_reported() {
    let db = support::database("mig_errors").await;
    let twice: Vec<Box<dyn Migration>> = steps(&[create_tables]).into_iter().chain(steps(&[create_tables])).collect();
    let error = Migrator::new(&db, &twice).migrate().await.unwrap_err().to_string();
    assert!(error.contains("have the same version 1"), "{error}");

    let migrations = steps(&[
        |s| {
            s.create_table("a", |_| {});
        },
        |s| {
            s.create_table("b", |_| {});
            s.execute("INSERT INTO nowhere VALUES (1)");
        },
        |s| s.drop_table("a"),
    ]);
    let migrator = Migrator::new(&db, &migrations);
    let error = migrator.migrate().await.unwrap_err().to_string();
    assert!(error.contains("2 Step: ") && error.contains("nowhere"), "{error}");
    // MySQL can't undo the table; the others do.
    assert_eq!(db.table_exists("b").await.unwrap(), db.dialect() == Dialect::MySql);
    assert_eq!(migrator.applied_versions().await.unwrap().len(), 1);
    assert!(migrator.migrate_to("77").await.is_err());

    db.execute("INSERT INTO schema_migrations (version) VALUES ('3'), ('10'), ('9')", &[]).await.unwrap();
    assert!(migrator.rollback(1).await.unwrap_err().to_string().contains("drop_table doesn't know how `a` looked"));
    let status = migrator.status().await.unwrap();
    let status: Vec<(&str, bool)> = status.iter().map(|s| (s.version.as_str(), s.applied)).collect();
    assert_eq!(status, [("1", true), ("2", false), ("3", true), ("9", true), ("10", true)]);
}

/// SQLite in a file rebuilds tables on a connection of its own.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_files() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::connect_with(&format!("sqlite://{}/app.sqlite3", dir.path().display()), PoolOptions::default()).await.unwrap();
    let migrations = steps(&[create_tables, |s| s.change_column_null("posts", "views", false)]);
    let migrator = Migrator::new(&db, &migrations);
    migrator.migrate_to("1").await.unwrap();
    seed(&db).await;
    migrator.migrate().await.unwrap();
    assert_eq!((count(&db, "posts").await, count(&db, "comments").await), (3, 2));
    db.execute("DELETE FROM users WHERE id = 2", &[]).await.unwrap();
    assert_eq!((count(&db, "posts").await, count(&db, "comments").await), (1, 1), "foreign keys work as before");
    let inside: Result<Vec<String>> = db
        .transaction(|tx| async move { Migrator::new(&tx, &steps(&[|s| s.remove_column("posts", "views")])).migrate_to("0").await })
        .await;
    assert!(inside.is_err());
}

/// Building an index without a transaction, as large tables on PostgreSQL need it.
#[tokio::test]
async fn without_a_transaction() {
    let db = support::database("mig_concurrent").await;
    let mut migrations = steps(&[create_tables]);
    let index: Change = |s| {
        s.add_index("posts", &["title"], false).concurrently();
    };
    migrations.push(Box::new(Step { version: "2", change: index, transactional: false }));
    let migrator = Migrator::new(&db, &migrations);
    migrator.migrate().await.unwrap();
    assert!(indexes(&db, "posts").await.contains(&"index_posts_on_title".to_string()));
    migrator.rollback(1).await.unwrap();
    assert!(!indexes(&db, "posts").await.contains(&"index_posts_on_title".to_string()));
}
