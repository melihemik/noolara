//! Changing tables, on every database: see `support::database`.

mod support;

use noolara::prelude::*;
use noolara::record::db::PoolOptions;
use noolara::record::{Deferrable, Dialect, FromRow, Migrator, OnDelete};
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

/// Foreign keys can consist of several columns, as the keys that they refer to.
#[tokio::test]
async fn keys_of_several_columns() {
    let db = support::database("mig_several").await;
    let migrations = steps(&[
        |s| {
            s.create_table("products", |t| {
                t.primary_key_on(&["store_id", "sku"]);
                t.string("sku").limit(20).not_null();
                t.bigint("store_id").not_null();
            });
            s.create_table("reviews", |t| {
                t.bigint("store_id").not_null();
                t.string("product_sku").limit(20);
                t.foreign_key("products").column("store_id,product_sku").primary_key("store_id,sku").on_delete(OnDelete::Cascade);
            });
        },
        |s| {
            let key = s.remove_foreign_key("reviews", "products").column("store_id, product_sku");
            key.primary_key("store_id, sku").on_delete(OnDelete::Cascade);
        },
        |s| {
            s.add_foreign_key("reviews", "products").column("store_id, product_sku").primary_key("store_id, sku").name("of_product");
        },
        |s| {
            s.rename_column("reviews", "product_sku", "sku");
        },
        |s| {
            s.remove_column("reviews", "sku");
        },
    ]);
    let migrator = Migrator::new(&db, &migrations);
    let keys = async || {
        let keys = db.foreign_keys("reviews").await.unwrap();
        keys.into_iter().map(|key| (key.column, key.to_table, key.to_column)).collect::<Vec<_>>()
    };
    let key = |columns: &str| (columns.to_string(), "products".to_string(), "store_id, sku".to_string());
    let add = async |sku: Option<&str>| db.execute("INSERT INTO reviews (store_id, product_sku) VALUES (1, ?)", &[sku.to_value()]).await;

    migrator.migrate_to("1").await.unwrap();
    assert_eq!(db.primary_key("products").await.unwrap(), ["store_id", "sku"]);
    assert_eq!(db.primary_key("reviews").await.unwrap(), ["id"]);
    assert!(db.primary_key("schema_migrations").await.unwrap().len() == 1 && db.primary_key("nothing").await.unwrap().is_empty());
    assert_eq!(keys().await, [key("store_id, product_sku")]);
    db.execute("INSERT INTO products (store_id, sku) VALUES (1, 'A')", &[]).await.unwrap();
    add(Some("A")).await.unwrap();
    add(None).await.unwrap();
    assert!(matches!(add(Some("B")).await, Err(Error::InvalidForeignKey(_))));
    db.execute("DELETE FROM products", &[]).await.unwrap();
    assert_eq!(count(&db, "reviews").await, 1);

    migrator.migrate_to("2").await.unwrap();
    assert!(keys().await.is_empty());
    migrator.redo(1).await.unwrap();
    migrator.rollback(1).await.unwrap();
    assert_eq!(keys().await, [key("store_id, product_sku")]);
    migrator.migrate_to("3").await.unwrap();
    let name = &db.foreign_keys("reviews").await.unwrap()[0].name;
    assert!(name == "of_product" || db.dialect() == Dialect::Sqlite, "{name}");
    assert!(matches!(add(Some("B")).await, Err(Error::InvalidForeignKey(_))));
    migrator.migrate_to("4").await.unwrap();
    assert_eq!(keys().await, [key("store_id, sku")]);
    migrator.migrate().await.unwrap();
    assert!(keys().await.is_empty());
    assert_eq!(count(&db, "reviews").await, 1);

    let wrong = steps(&[|s| {
        s.remove_foreign_key("reviews", "products").column("store_id, sku");
    }]);
    db.execute("DELETE FROM schema_migrations", &[]).await.unwrap();
    let error = Migrator::new(&db, &wrong).migrate().await.unwrap_err().to_string();
    assert!(error.contains("`reviews.store_id, reviews.sku` has no foreign key to `products`"), "{error}");
}

/// Indexes are read back the way that migrations write them, and found by what they are about.
#[tokio::test]
async fn all_kinds_of_indexes() {
    let db = support::database("mig_indexes").await;
    let migrations = steps(&[
        create_tables,
        |s| {
            s.add_index("posts", &["title", "seen_at DESC"], false);
            s.add_index("posts", &["LOWER(title)"], false).name("by_title");
            s.add_index("posts", &["(views + 1)"], false).name("one_more");
            s.add_index("posts", &["notes(20)"], false).filter("notes <> 'a, (b'").name("notes");
            s.add_index("posts", &["COALESCE(views, 0) DESC", "id"], true).include(&["title"]).name("covering");
            s.only(Dialect::Postgres, |s| {
                s.add_index("posts", &["views DESC NULLS LAST"], true).nulls_not_distinct().name("one_null").filter("id > 5");
                s.add_index("users", &["email text_pattern_ops"], false).name("beginnings").using("btree");
                s.add_index("users", &["to_tsvector('simple', email)"], false).name("words").using("gin");
            });
            s.only(Dialect::MySql, |s| {
                s.add_index("posts", &["title", "notes"], false).name("words").using("fulltext");
            });
        },
        |s| {
            // Somebody else has given it a name.
            s.remove_index("posts", &["lower(title)"]);
            s.remove_index("posts", &["(views + 1)"]).name("one_more");
            s.remove_index("posts", &["title", "seen_at"]);
        },
        |s| {
            s.remove_index("posts", &["title"]);
        },
    ]);
    let migrator = Migrator::new(&db, &migrations);
    migrator.migrate_to("2").await.unwrap();
    let all: Vec<_> = db.indexes("posts").await.unwrap().into_iter().chain(db.indexes("users").await.unwrap()).collect();
    let index = |name: &str| all.iter().find(|index| index.name == name).unwrap_or_else(|| panic!("{name} is not in {all:#?}"));
    let long = index("index_posts_on_title_and_seen_at_desc");
    assert_eq!((long.columns.join(", ").as_str(), long.unique, &long.filter, &long.using), ("title, seen_at DESC", false, &None, &None));
    assert_eq!(index("by_title").columns[0].to_lowercase(), "lower(title)");
    assert!(index("one_more").columns[0].starts_with("(") && index("one_more").columns[0].contains("views"), "{:?}", index("one_more"));
    let covering = index("covering");
    assert!(covering.unique && covering.columns.len() == 2 && covering.columns[0].to_lowercase().starts_with("coalesce("), "{covering:?}");
    assert!(covering.columns[0].ends_with(" DESC") && covering.columns[1] == "id", "{covering:?}");
    assert!(index("index_users_on_email").unique);
    let notes = index("notes");
    match db.dialect() {
        Dialect::MySql => {
            assert_eq!((notes.columns.as_slice(), &notes.filter), (["notes(20)".to_string()].as_slice(), &None));
            assert_eq!((index("words").using.as_deref(), index("words").columns.len()), (Some("fulltext"), 2));
        }
        dialect => {
            assert_eq!(notes.columns, ["notes"]);
            assert!(notes.filter.as_ref().is_some_and(|filter| filter.contains("'a, (b'") && !filter.starts_with('(')), "{notes:?}");
            assert_eq!(covering.include.is_empty(), dialect == Dialect::Sqlite);
        }
    }
    if db.dialect() == Dialect::Postgres {
        let one_null = index("one_null");
        assert_eq!((one_null.columns.join("").as_str(), one_null.nulls_not_distinct), ("views DESC NULLS LAST", true));
        assert_eq!((one_null.filter.as_deref(), &one_null.using), (Some("id > 5"), &None));
        assert_eq!(index("beginnings").columns, ["email text_pattern_ops"]);
        assert_eq!((index("words").using.as_deref(), index("words").columns[0].contains("to_tsvector(")), (Some("gin"), true));
    }

    migrator.migrate_to("3").await.unwrap();
    let left = indexes(&db, "posts").await;
    assert!(
        !left.iter().any(|name| ["by_title", "one_more", "index_posts_on_title_and_seen_at_desc"].contains(&name.as_str())),
        "{left:?}"
    );
    let error = migrator.migrate().await.unwrap_err().to_string();
    assert!(error.contains("`posts` has no index `index_posts_on_title`"), "{error}");
}

/// Indexes go where their columns go, also those with expressions and conditions.
#[tokio::test]
async fn indexes_follow_their_columns() {
    let db = support::database("mig_follow").await;
    let migrations = steps(&[
        create_tables,
        |s| {
            s.add_index("posts", &["views DESC", "title"], false);
            // MySQL refuses to rename columns that are in expressions.
            for dialect in [Dialect::Sqlite, Dialect::Postgres] {
                s.only(dialect, |s| {
                    s.add_index("posts", &["LOWER(title)", "id DESC"], false);
                    s.add_index("posts", &["user_id"], false).filter("(views) > 3").name("popular");
                });
            }
        },
        |s| {
            s.rename_column("posts", "title", "headline");
            s.rename_table("posts", "articles");
        },
    ]);
    let migrator = Migrator::new(&db, &migrations);
    migrator.migrate().await.unwrap();
    let names = indexes(&db, "articles").await;
    assert!(names.contains(&"index_articles_on_views_desc_and_headline".to_string()), "{names:?}");
    if db.dialect() == Dialect::MySql {
        return migrator.rollback(3).await.map(|_| ()).unwrap();
    }
    assert!(names.contains(&"index_articles_on_lower_headline_and_id_desc".to_string()), "{names:?}");
    migrator.rollback(1).await.unwrap();

    // Without the column there is nothing left of what was about it.
    let migrations = steps(&[
        create_tables,
        |_| {},
        |s| {
            s.change_column_null("posts", "notes", true);
            s.remove_column("posts", "views");
        },
    ]);
    Migrator::new(&db, &migrations).migrate().await.unwrap();
    let mut names = indexes(&db, "posts").await;
    names.sort();
    assert_eq!(names, ["index_posts_on_lower_title_and_id_desc", "index_posts_on_user_id"]);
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

/// Enumerations are types on PostgreSQL. The others have texts, and nothing to do for most of this.
#[tokio::test]
async fn enumerations() {
    let db = support::database("mig_enums").await;
    let migrations = steps(&[
        |s| {
            s.create_enum("mood", &["sad", "it's ok"]);
            s.create_table("people", |t| {
                t.enumeration("mood", "mood").not_null().default("it's ok").index();
                t.enumeration("moods", "mood").array().not_null().default(json!(["sad"]));
            });
        },
        |s| {
            s.up_only(|s| {
                s.add_enum_value("mood", "happy");
                s.add_enum_value("mood", "angry").before("sad");
                s.add_enum_value("mood", "fine").after("it's ok");
            });
            s.rename_enum("mood", "feeling");
        },
        |s| s.rename_enum_value("feeling", "it's ok", "ok"),
        |s| {
            s.add_enum_value("feeling", "bored");
        },
        |s| {
            s.drop_table("people");
            s.drop_enum("feeling", &[]);
        },
    ]);
    let migrator = Migrator::new(&db, &migrations);
    let is_postgres = db.dialect() == Dialect::Postgres;
    let row = "SELECT mood, moods FROM people";
    migrator.migrate_to("1").await.unwrap();
    let values = if db.dialect() == Dialect::MySql { "() VALUES ()" } else { "DEFAULT VALUES" };
    db.execute(&format!("INSERT INTO people {values}"), &[]).await.unwrap();
    assert_eq!(<(String, Vec<String>)>::from_row(db.fetch_one(row, &[]).await.unwrap()).unwrap(), ("it's ok".into(), vec!["sad".into()]));
    let wrong = db.execute("UPDATE people SET mood = 'happy'", &[]).await;
    assert_eq!(wrong.is_err(), is_postgres, "{wrong:?}");

    migrator.migrate_to("3").await.unwrap();
    if is_postgres {
        let values: Vec<String> = db.scalar("SELECT enum_range(NULL::feeling)", &[]).await.unwrap();
        assert_eq!(values, ["angry", "sad", "ok", "fine", "happy"]);
        assert_eq!(db.scalar::<String>("SELECT mood FROM people", &[]).await.unwrap(), "ok");
    }
    db.execute("UPDATE people SET mood = ?, moods = ?", &["happy".into(), json!(["fine", "sad"]).into()]).await.unwrap();
    assert_eq!(count(&db, "people WHERE mood > 'fine'").await, 1);

    migrator.migrate_to("4").await.unwrap();
    let undone = migrator.rollback(1).await.map_err(|error| error.to_string());
    match undone {
        Ok(_) => assert!(!is_postgres),
        Err(error) => {
            assert!(is_postgres && error.contains("PostgreSQL can't take `bored` out of `feeling`"), "{error}");
            migrator.migrate().await.unwrap();
            let left: i64 = db.scalar("SELECT COUNT(*) FROM pg_type WHERE typname IN ('mood', 'feeling')", &[]).await.unwrap();
            assert_eq!(left, 0);
        }
    }
}

/// Lists are arrays on PostgreSQL, and JSON elsewhere.
#[tokio::test]
async fn columns_become_lists() {
    let db = support::database("mig_lists").await;
    let migrations = steps(&[
        |s| {
            s.create_table("words", |t| {
                t.string("first").not_null();
                t.string("others").limit(20).array();
                t.decimal("sizes").precision(5, 1).array().not_null().default(json!([[1.5, 2], [3, 4]]));
            });
        },
        |s| {
            s.add_column("words", "days", ColumnType::Date).array().default(json!(["2026-12-28"]));
            s.change_column_default("words", "others", Value::Null, json!(["a \"b\"", "c, d", null]));
            s.only(Dialect::Postgres, |s| {
                s.enable_extension("citext");
                s.change_column("words", "first", ColumnType::Text).array().using("string_to_array(first, ' ')");
                s.add_column("words", "loud", "citext");
                s.disable_extension("hstore");
            });
        },
        |s| s.only(Dialect::Postgres, |s| s.disable_extension("citext")),
    ]);
    let migrator = Migrator::new(&db, &migrations);
    migrator.migrate_to("1").await.unwrap();
    db.execute("INSERT INTO words (first) VALUES ('one two')", &[]).await.unwrap();
    migrator.migrate_to("2").await.unwrap();
    db.execute("INSERT INTO words (first) VALUES (?)", &[json!(["x y"]).into()]).await.unwrap();
    let rows = db.fetch_all("SELECT * FROM words ORDER BY id", &[]).await.unwrap();
    let value = |row: usize, column: &str| rows[row].get_as::<serde_json::Value>(column).unwrap();
    assert_eq!((value(0, "others"), value(0, "days")), (json!(null), json!(["2026-12-28"])));
    assert_eq!(value(1, "others"), json!(["a \"b\"", "c, d", null]));
    if db.dialect() == Dialect::Postgres {
        assert_eq!((value(0, "first"), value(1, "first")), (json!(["one", "two"]), json!(["x y"])));
        assert_eq!(value(1, "sizes"), json!([["1.5", "2.0"], ["3.0", "4.0"]]));
        let types: Vec<String> = db.columns("words").await.unwrap().into_iter().map(|column| column.sql_type).collect();
        assert_eq!(types[1..5], ["text[]", "character varying(20)[]", "numeric(5,1)[]", "date[]"]);
        let error = migrator.migrate().await.unwrap_err().to_string();
        assert!(error.contains("cannot drop extension citext because other objects depend on it"), "{error}");
    } else {
        assert_eq!(value(1, "sizes"), json!([[1.5, 2], [3, 4]]));
    }
}

/// Rows that refer to each other, and rows that swap their numbers, can only be right in the end.
#[tokio::test]
async fn constraints_that_wait() {
    async fn team(db: &Db, id: i64, captain: i64) -> Result<()> {
        db.transaction(|tx| async move {
            tx.execute("INSERT INTO teams (id, captain_id) VALUES (?, ?)", &[id.into(), captain.into()]).await?;
            tx.execute("INSERT INTO players (id, team_id, number) VALUES (?, ?, 7)", &[id.into(), id.into()]).await.map(|_| ())
        })
        .await
    }
    let db = support::database("mig_deferred").await;
    let migrations = steps(&[
        |s| {
            s.create_table("teams", |t| {
                t.bigint("captain_id").not_null();
            });
            s.create_table("players", |t| {
                t.references("team").not_null().deferrable(Deferrable::Immediate);
                t.integer("number").not_null();
            });
            s.add_foreign_key("teams", "players").column("captain_id").deferrable(Deferrable::Deferred);
        },
        |s| {
            s.only(Dialect::Postgres, |s| {
                s.add_unique_constraint("players", &["number"]).deferrable(Deferrable::Deferred);
            });
        },
        |s| {
            s.only(Dialect::Postgres, |s| {
                s.remove_unique_constraint("players", &["number"]).deferrable(Deferrable::Deferred);
            });
        },
    ]);
    let migrator = Migrator::new(&db, &migrations);
    if db.dialect() == Dialect::MySql {
        let error = migrator.migrate().await.unwrap_err().to_string();
        return assert!(error.contains("MySQL checks foreign keys at once: fk_players_team_id can't be deferrable"), "{error}");
    }
    migrator.migrate_to("1").await.unwrap();
    team(&db, 1, 1).await.unwrap();
    let is_missing = |result: Result<()>| matches!(result, Err(Error::InvalidForeignKey(_)));
    assert!(is_missing(team(&db, 2, 9).await), "there is no such captain");
    // This can't be committed, but it's no different.
    let rehearsed = db.rehearse(async {
        assert!(is_missing(team(&db, 2, 9).await));
        team(&db, 3, 1).await?;
        db.scalar::<i64>("SELECT COUNT(*) FROM teams", &[]).await
    });
    assert_eq!(rehearsed.await.unwrap(), 2);
    assert_eq!((count(&db, "teams").await, count(&db, "players").await), (1, 1));
    let too_early = "INSERT INTO players (id, team_id, number) VALUES (2, 2, 8)";
    let at_once = db
        .transaction(|tx| async move {
            tx.execute(too_early, &[]).await?;
            Err::<(), _>(Error::msg("not reached"))
        })
        .await;
    assert!(is_missing(at_once));

    if db.dialect() == Dialect::Postgres {
        migrator.migrate_to("2").await.unwrap();
        db.execute("INSERT INTO players (id, team_id, number) VALUES (2, 1, 8)", &[]).await.unwrap();
        let swap = |last: i64| {
            db.transaction(move |tx| async move {
                tx.execute("UPDATE players SET number = 8 WHERE id = 1", &[]).await?;
                tx.execute("UPDATE players SET number = ? WHERE id = 2", &[last.into()]).await
            })
        };
        assert!(matches!(swap(8).await, Err(Error::RecordNotUnique(_))));
        swap(7).await.unwrap();
        let index: &[Change] = &[
            |_| {},
            |_| {},
            |s| {
                s.remove_index("players", &["number"]).name("unique_players_on_number");
            },
        ];
        let error = Migrator::new(&db, &steps(index)).migrate().await.unwrap_err().to_string();
        assert!(error.contains("the index `unique_players_on_number` belongs to a constraint of `players`"), "{error}");
        migrator.migrate().await.unwrap();
        swap(8).await.unwrap();
        assert!(migrator.rollback(1).await.is_err());
    }
}

/// Bookings of the same room can't overlap, unless they are canceled.
#[tokio::test]
async fn rows_that_exclude_each_other() {
    let db = support::database("mig_exclusion").await;
    if db.dialect() != Dialect::Postgres {
        let migrations = steps(&[|s| {
            s.add_exclusion_constraint("bookings", "room WITH =");
        }]);
        let error = Migrator::new(&db, &migrations).migrate().await.unwrap_err().to_string();
        let expected = "only PostgreSQL has exclusion constraints: put it into `s.only(Dialect::Postgres, ..)`";
        return assert!(error.contains(expected), "{error}");
    }
    let migrations = steps(&[
        |s| {
            s.enable_extension("btree_gist");
            s.create_table("bookings", |t| {
                t.integer("room").not_null();
                t.column("during", "daterange").not_null();
                t.boolean("canceled").not_null().default(false);
            });
            s.add_exclusion_constraint("bookings", "room WITH =, during WITH &&").filter("NOT canceled");
        },
        |s| {
            s.remove_exclusion_constraint("bookings", "room WITH =, during WITH &&").filter("NOT canceled");
        },
    ]);
    let migrator = Migrator::new(&db, &migrations);
    migrator.migrate_to("1").await.unwrap();
    let book = async |room: i64, during: &str| {
        db.execute("INSERT INTO bookings (room, during) VALUES (?, ?)", &[room.into(), during.into()]).await
    };
    book(1, "[2026-12-28,2026-12-31)").await.unwrap();
    book(1, "[2026-12-31,2027-01-02)").await.unwrap();
    book(2, "[2026-12-28,2026-12-31)").await.unwrap();
    let error = book(1, "[2026-12-30,2027-01-01)").await.unwrap_err();
    assert!(matches!(error, Error::ExclusionViolation(_)) && error.status() == 409, "{error}");
    db.execute("UPDATE bookings SET canceled = ? WHERE room = 1", &[true.into()]).await.unwrap();
    book(1, "[2026-12-30,2027-01-01)").await.unwrap();
    migrator.migrate().await.unwrap();
    book(1, "[2026-12-30,2027-01-01)").await.unwrap();
}

/// Large tables on PostgreSQL get a constraint at once, and the rows are looked at later.
#[tokio::test]
async fn rows_that_are_checked_later() {
    let db = support::database("mig_validate").await;
    let migrations = steps(&[
        create_tables,
        |s| {
            s.add_column("posts", "editor_id", ColumnType::BigInt).default(99);
            s.add_foreign_key("posts", "users").column("editor_id").validate(false);
            s.add_check_constraint("posts", "views > 5").name("popular").validate(false);
        },
        |s| {
            s.validate_foreign_key("posts", "users").column("editor_id");
            s.validate_check_constraint("posts", "views > 5").name("popular");
        },
    ]);
    let migrator = Migrator::new(&db, &migrations);
    migrator.migrate_to("1").await.unwrap();
    seed(&db).await;
    let added = migrator.migrate_to("2").await;
    if db.dialect() != Dialect::Postgres {
        return assert!(added.is_err(), "the others always look at the rows");
    }
    added.unwrap();
    let error = migrator.migrate().await.unwrap_err().to_string();
    assert!(error.contains("fk_posts_editor_id"), "{error}");
    assert!(matches!(db.execute("UPDATE posts SET views = 5, editor_id = 1", &[]).await, Err(Error::CheckViolation(_))));
    db.execute("UPDATE posts SET views = 6, editor_id = 1", &[]).await.unwrap();
    migrator.migrate().await.unwrap();
    let waiting: i64 = db.scalar("SELECT COUNT(*) FROM pg_constraint WHERE NOT convalidated", &[]).await.unwrap();
    assert_eq!(waiting, 0);
    migrator.rollback(2).await.unwrap();
    assert!(column(&db, "editor_id").await.is_none());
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
