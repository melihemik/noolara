//! What `noolara::testing` gives to the tests of applications. Runs on every database, see
//! `support::database`.

mod support;

use noolara::config::{Config, Environment};
use noolara::prelude::*;
use noolara::record::{Dialect, Migrator};
use noolara::support::time::now;
use noolara::testing::{Fixtures, TestClient, identify};
use serde_json::json;
use std::path::Path;
use tempfile::TempDir;

#[derive(Model, Debug, Clone, Default, Serialize)]
struct User {
    id: Id,
    #[validates(presence)]
    name: String,
    #[validates(uniqueness)]
    email: String,
    password_digest: String,
    is_admin: bool,
    settings: serde_json::Value,
    born_on: Option<NaiveDate>,
    favorite_id: Option<i64>,
    created_at: Option<DateTime<Utc>>,
    updated_at: Option<DateTime<Utc>>,
}
impl Model for User {}

#[derive(Model, Debug, Clone, Default, Serialize)]
struct Post {
    id: Id,
    title: String,
    price: Option<Decimal>,
    views: i64,
    published_at: Option<DateTime<Utc>>,
    user_id: i64,
    user: BelongsTo<User>,
    #[has_and_belongs_to_many]
    tags: HasMany<Tag>,
    country_code: Option<String>,
}
impl Model for Post {}

#[derive(Model, Debug, Clone, Default, Serialize)]
struct Tag {
    id: Id<Uuid>,
    name: String,
    #[has_and_belongs_to_many]
    posts: HasMany<Post>,
}
impl Model for Tag {}

#[derive(Model, Debug, Clone, Default, Serialize)]
struct Comment {
    id: Id,
    body: String,
    commentable_type: String,
    commentable_id: i64,
}
impl Model for Comment {}

/// Refers to itself.
#[derive(Model, Debug, Clone, Default, Serialize)]
#[model(table = "admin_categories")]
struct Category {
    id: Id,
    name: String,
    parent_id: Option<i64>,
}
impl Model for Category {}

#[derive(Model, Debug, Clone, Default, Serialize)]
struct Country {
    #[model(primary_key)]
    code: Id<String>,
    name: String,
}
impl Model for Country {}

struct CreateTables;
impl Migration for CreateTables {
    fn version(&self) -> &'static str {
        "20260101000000"
    }
    fn name(&self) -> &'static str {
        "CreateTables"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table("users", |t| {
            t.string("name").not_null();
            t.string("email").not_null().unique();
            t.string("password_digest").not_null();
            t.boolean("is_admin").not_null().default(false);
            t.json("settings");
            t.date("born_on");
            t.bigint("favorite_id");
            t.timestamps();
        });
        s.create_table("countries", |t| {
            t.primary_key("code", ColumnType::String(Some(2)));
            t.string("name").not_null();
        });
        s.create_table("posts", |t| {
            t.string("title").not_null();
            t.decimal("price").precision(10, 2);
            t.bigint("views").not_null().default(7);
            t.datetime("published_at");
            t.references("user").not_null().foreign_key("users");
            t.string("country_code").limit(2).foreign_key_to("countries", "code");
        });
        // Users have a favorite post, and posts have a user.
        s.add_foreign_key("users", "posts").column("favorite_id");
        s.create_table("tags", |t| {
            t.id(ColumnType::Uuid);
            t.string("name").not_null();
        });
        s.create_join_table_with("posts", "tags", |t| {
            t.columns[1].of_type(ColumnType::Uuid).foreign_key("tags");
        });
        s.create_table("comments", |t| {
            t.string("body").not_null();
            t.references("commentable").not_null().polymorphic();
        });
        s.create_table("admin_categories", |t| {
            t.string("name").not_null();
            t.references("parent").foreign_key("admin_categories");
        });
    }
}

const USERS: &str = "
DEFAULTS: &DEFAULTS
  password: analytical
  settings: { theme: dark, sizes: [1, 2] }

ada:
  <<: *DEFAULTS
  name: Ada Lovelace
  email: $LABEL@example.com
  is_admin: true
  born_on: 1815-12-10
  favorite: second

bob:
  <<: *DEFAULTS
  id: 3
  name: 1234
  email: bob@example.com
  created_at: {{ ago(weeks=1, days=2) }}
";
const POSTS: &str = "
{# The templates of the files can do more than YAML. #}
first:
  title: On engines
  user: ada
  price: 19.90
  tags: math, history
  country_code: tr
  published_at: 2026-05-06 12:30
second:
  title: 'On numbers: a note'
  user: bob
  views: 0
  tags: [math]
{% for i in range(3) %}
more_{{ i }}:
  title: Number {{ i }}
  user_id: {{ id('ada') }}
{% endfor %}
";

fn write(root: &TempDir, files: &[(&str, &str)]) {
    for (name, text) in files {
        let path = root.path().join("tests/fixtures").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
}

fn site() -> TempDir {
    let root = tempfile::tempdir().unwrap();
    let categories = "root:\n  name: All\nleaf:\n  name: Books\n  parent: branch\nbranch:\n  name: Media\n  parent: root\n";
    write(
        &root,
        &[
            ("users.yml", USERS),
            ("posts.yml", POSTS),
            ("tags.yaml", "math:\n  name: $LABEL\nhistory:\n  name: $LABEL\n"),
            ("comments.yml", "one:\n  body: Yes\n  commentable: first (Post)\n"),
            ("countries.yml", "tr:\n  name: T\u{fc}rkiye\n"),
            ("admin/categories.yml", categories),
            ("empty.txt", "no fixtures: {"),
            ("files/data.yml", "- 1"),
        ],
    );
    root
}

async fn application(root: &Path, url: &str) -> Application {
    let mut config = Config::defaults(Environment::Test);
    config.root = root.to_path_buf();
    config.database.url = url.to_string();
    let migrations: Vec<Box<dyn Migration>> = vec![Box::new(CreateTables)];
    Application::with_config(config).migrations(migrations).routes(|r| {
        r.post("/posts", |c: Context| async move {
            let title = c.params().get_str("title").unwrap_or_default();
            let post = Post { title, user_id: identify("ada"), ..Default::default() };
            let post = Post::create(c.db()?, post).await?;
            c.json(&json!({ "id": post.id, "count": Post::count(c.db()?).await? }))
        });
    })
}

/// The URL of a new database.
async fn database(test: &str) -> String {
    let db = support::database(test).await;
    db.close().await;
    db.url().to_string()
}

#[tokio::test]
async fn fixtures_are_there_from_the_start() {
    let (root, url) = (site(), database("t_fixtures").await);
    let client = TestClient::build(application(root.path(), &url).await).await.unwrap();
    let db = client.db();
    let counts = client.fixtures().counts();
    let counts: Vec<(&str, usize)> = counts.iter().map(|(table, count)| (table.as_str(), *count)).filter(|(_, count)| *count > 0).collect();
    assert_eq!(counts, [("admin_categories", 3), ("comments", 1), ("countries", 1), ("posts", 5), ("tags", 2), ("users", 2)]);

    let (ada, bob): (User, User) = (client.fixture("ada").await, client.fixture("bob").await);
    assert_eq!((ada.id.unwrap(), bob.id.unwrap()), (identify("ada"), 3));
    assert_eq!((ada.email.as_str(), bob.name.as_str()), ("ada@example.com", "1234"));
    assert!(ada.is_admin && !bob.is_admin && ada.authenticate("analytical"));
    assert_eq!(ada.settings, json!({ "theme": "dark", "sizes": [1, 2] }));
    assert_eq!(ada.born_on, NaiveDate::from_ymd_opt(1815, 12, 10));
    assert!(now() - ada.created_at.unwrap() < 1.minutes() && (now() - bob.created_at.unwrap()).num_days() == 9);
    assert_eq!(ada.favorite_id, Some(identify("second")));

    let mut first: Post = client.fixture("first").await;
    assert_eq!((first.price, first.views), ("19.90".parse().ok(), 7));
    assert_eq!(first.published_at.unwrap().to_rfc3339(), "2026-05-06T12:30:00+00:00");
    first.load(db, "user, tags").await.unwrap();
    assert_eq!((first.user.required().unwrap().name.as_str(), first.tags.get().unwrap().len()), ("Ada Lovelace", 2));
    let second: Post = client.fixture("second").await;
    assert_eq!((second.title.as_str(), second.views, second.published_at), ("On numbers: a note", 0, None));
    assert_eq!(second.tags().pluck::<String>(db, "name").await.unwrap(), ["math"]);
    assert_eq!(client.fixture::<Post>("more_2").await.title, "Number 2");
    let country: Country = client.fixture("tr").await;
    assert_eq!((country.code.as_deref(), first.country_code.as_deref()), (Some("tr"), Some("tr")));
    let comment: Comment = client.fixture("one").await;
    assert_eq!((comment.commentable_type.as_str(), comment.commentable_id), ("Post", first.id.unwrap()));
    let (leaf, branch): (Category, Category) = (client.fixture("leaf").await, client.fixture("branch").await);
    assert_eq!((leaf.parent_id, branch.parent_id), (*branch.id, client.fixtures().id::<Category>("root").ok()));

    // New records get other keys.
    let user = User { name: "Eve".into(), email: "eve@example.com".into(), ..Default::default() };
    assert!(![3, identify("ada")].contains(&User::create(db, user).await.unwrap().id.unwrap()));
    // Again: what is there is replaced.
    let fixtures = Fixtures::load(db, root.path().join("tests/fixtures")).await.unwrap();
    assert_eq!((User::count(db).await.unwrap(), Post::count(db).await.unwrap()), (2, 5));
    assert_eq!(fixtures.id::<User>("bob").unwrap(), 3);
}

#[tokio::test]
async fn mistakes_in_fixtures() {
    let db = support::database("t_mistakes").await;
    let migrations: Vec<Box<dyn Migration>> = vec![Box::new(CreateTables)];
    noolara::record::Migrator::new(&db, &migrations).migrate().await.unwrap();
    let problem = async |files: &[(&str, &str)]| {
        let root = tempfile::tempdir().unwrap();
        write(&root, files);
        let dir = root.path().join("tests/fixtures");
        let error = Fixtures::load(&db, &dir).await.unwrap_err().to_string();
        error.replace(&format!("{}/", dir.display()), "")
    };
    assert_eq!(problem(&[("pots.yml", "a:\n")]).await, "pots.yml: there is no table `pots`");
    assert_eq!(
        problem(&[("tags.yml", "a:\n  nmae: x")]).await,
        "tags.yml: the table `tags` has no column for \"nmae\"; did you mean \"name\"?"
    );
    assert_eq!(
        problem(&[("users.yml", "ada:\n  name: Ada\nbob:\n"), ("posts.yml", "a:\n  user: eve")]).await,
        "posts.yml: \"user\" of \"a\": users.yml has no \"eve\", only ada, bob"
    );
    let wrong_type = problem(&[("posts.yml", "a:\n  views: many")]).await;
    assert!(wrong_type.starts_with("posts.yml: \"views\" of \"a\": "), "{wrong_type}");
    assert_eq!(problem(&[("tags.yml", "- a")]).await, "tags.yml: expected a label for each record, and its fields below it");
    assert_eq!(problem(&[("tags.yml", "a: b")]).await, "tags.yml: expected the fields of \"a\" below it");
    let missing = problem(&[("comments.yml", "a:\n  body: x")]).await;
    assert!(missing.starts_with("comments.yml: ") && missing.contains("commentable"), "{missing}");
    let twice = problem(&[("tags.yml", "a:\n  name: x\na:\n  name: y")]).await;
    assert!(twice.contains("duplicate entry"), "{twice}");
    let template = problem(&[("tags.yml", "a:\n  name: {{ nothing }}")]).await;
    assert!(template.contains("tags.yml:2"), "{template}");
    assert_eq!(Tag::count(&db).await.unwrap(), 0);
}

#[tokio::test]
async fn tests_have_the_database_for_themselves() {
    let (root, url) = (site(), database("t_own").await);
    let test = async |name: &str| {
        let client = TestClient::build(application(root.path(), &url).await).await.unwrap();
        for i in 1..=3 {
            let answer: serde_json::Value = client.post_form("/posts", &[("title", name)]).await.assert_ok().json();
            assert_eq!(answer["count"], 5 + i);
        }
        let db = client.db();
        assert_eq!(Post::where_eq("title", name).count(db).await.unwrap(), 3);
        // Nothing here is part of a transaction, so mistakes have no consequences.
        assert!(!db.in_transaction());
        assert!(db.execute("INSERT INTO nowhere (id) VALUES (1)", &[]).await.is_err());
        let taken = User { name: "Ada".into(), email: "ada@example.com".into(), ..Default::default() };
        assert!(taken.clone().save(db).await.is_err());
        assert!(taken.clone().save_without_validation(db).await.is_err());
        let failed: noolara::Result<()> = db
            .transaction(|db| async move {
                Comment::unscoped().delete_all(&db).await?;
                Err(Error::msg("undo"))
            })
            .await;
        assert_eq!(failed.unwrap_err().to_string(), "undo");
        assert_eq!(Comment::count(db).await.unwrap(), 1);
        client.fixture::<Post>("first").await.destroy(db).await.unwrap();
        assert_eq!(client.new_session().post_form("/posts", &[("title", "x")]).await.json::<serde_json::Value>()["count"], 8);
    };
    tokio::join!(test("a"), test("b"), test("c"));
    test("d").await;

    if support::is_server() {
        let build = async || TestClient::build(application(root.path(), &url).await).await.unwrap();
        let (one, two) = (build().await, build().await);
        assert_eq!((one.db().url(), two.db().url().to_string()), (url.as_str(), format!("{url}_2")));
        assert_eq!(two.app().config().database.url, two.db().url());
        // The next one waits until the last one is really gone, and nothing is left of that.
        two.post_form("/posts", &[("title", "x")]).await.assert_ok();
        drop(one);
        let started = std::time::Instant::now();
        let three = build().await;
        assert_eq!((three.db().url(), Post::count(three.db()).await.unwrap()), (url.as_str(), 5));
        assert!(started.elapsed().as_secs() < 3);
        // Other processes look for another one too.
        let other = Db::connect(&url).await.unwrap();
        assert_eq!(Post::count(&other).await.unwrap(), 5);
        other.close().await;
    }
}

/// A table with these columns, however often somebody changes their mind about it.
struct CreateBooks(&'static str, &'static [&'static str]);
impl Migration for CreateBooks {
    fn version(&self) -> &'static str {
        self.0
    }
    fn name(&self) -> &'static str {
        "CreateBooks"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table("books", |t| {
            for column in self.1 {
                t.string(column);
            }
        });
    }
}

struct AddRating;
impl Migration for AddRating {
    fn version(&self) -> &'static str {
        "9"
    }
    fn name(&self) -> &'static str {
        "AddRating"
    }
    fn change(&self, s: &mut Schema) {
        s.add_column("books", "rating", ColumnType::Integer);
    }
}

/// What a process that runs tests makes of a database: the columns of the table `books`.
async fn books_in(url: &str, migrations: Vec<Box<dyn Migration>>) -> noolara::Result<String> {
    // The directory is a new one, so nothing is known about the database.
    let root = tempfile::tempdir().unwrap();
    let mut config = Config::defaults(Environment::Test);
    (config.root, config.database.url) = (root.path().to_path_buf(), url.to_string());
    let client = TestClient::build(Application::with_config(config).migrations(migrations)).await?;
    assert_eq!(client.db().url(), url);
    let columns = client.db().columns("books").await?;
    Ok(columns.into_iter().map(|column| column.name).collect::<Vec<_>>().join(" "))
}

/// On a server, the databases for tests stay, but the migrations don't always say the same.
#[tokio::test]
async fn databases_of_other_migrations() {
    if !support::is_server() {
        return;
    }
    let url = database("t_outdated").await;
    let books = |version, columns| -> Vec<Box<dyn Migration>> { vec![Box::new(CreateBooks(version, columns))] };
    let leave_note = async || {
        let db = Db::connect(&url).await.unwrap();
        db.execute_batch("CREATE TABLE notes (id INT)").await.unwrap();
        db.close().await;
    };
    let has_note = async || {
        let db = Db::connect(&url).await.unwrap();
        let is_there = db.table_exists("notes").await.unwrap();
        db.close().await;
        is_there
    };
    assert_eq!(books_in(&url, books("1", &["title"])).await.unwrap(), "id title");
    leave_note().await;
    assert_eq!(books_in(&url, books("1", &["title"])).await.unwrap(), "id title");
    assert!(has_note().await);
    // Somebody has changed a migration instead of adding one, or has gone to another branch.
    assert_eq!(books_in(&url, books("1", &["title", "isbn"])).await.unwrap(), "id title isbn");
    assert!(!has_note().await);
    assert_eq!(books_in(&url, books("2", &["name"])).await.unwrap(), "id name");
    // Somebody has stopped the tests before the tables were complete.
    let db = Db::connect(&url).await.unwrap();
    let comment = match db.dialect() {
        Dialect::MySql => "ALTER TABLE schema_migrations COMMENT = 'made for tests of '",
        _ => "COMMENT ON TABLE schema_migrations IS 'made for tests of '",
    };
    db.execute_batch(&format!("DELETE FROM schema_migrations; {comment}")).await.unwrap();
    db.close().await;
    assert_eq!(books_in(&url, books("2", &["name"])).await.unwrap(), "id name");

    // What was made in another way belongs to somebody, so nothing is removed there.
    let url = database("t_outdated").await;
    let db = Db::connect(&url).await.unwrap();
    Migrator::new(&db, &books("1", &["title"])).migrate().await.unwrap();
    db.execute("INSERT INTO books (title) VALUES ('Mine')", &[]).await.unwrap();
    let mut more = books("1", &["title"]);
    more.push(Box::new(AddRating));
    assert_eq!(books_in(&url, more).await.unwrap(), "id title rating");
    assert_eq!(books_in(&url, books("1", &["title", "isbn"])).await.unwrap(), "id title rating");
    let error = books_in(&url, books("2", &["title"])).await.unwrap_err().to_string();
    let advice = "The database noolara_test_t_outdated was made of other migrations. If you drop it, the tests make a new one.";
    assert!(error.contains("already exists") && error.ends_with(advice), "{error}");
    assert_eq!(db.scalar::<i64>("SELECT COUNT(*) FROM books WHERE title = 'Mine'", &[]).await.unwrap(), 1);
}

#[tokio::test]
async fn requests_at_the_same_time() {
    let (root, url) = (site(), database("t_parallel").await);
    let client = TestClient::build(application(root.path(), &url).await).await.unwrap();
    let send = async |title: &'static str| client.post_form("/posts", &[("title", title)]).await.assert_ok().status;
    let work = async {
        let nested = client.db().transaction(|db| async move {
            let before = Post::count(&db).await?;
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            assert_eq!(Post::count(&db).await?, before);
            Err::<(), _>(Error::msg("undo"))
        });
        assert!(nested.await.is_err());
    };
    tokio::join!(send("a"), work, send("b"), send("c"), send("d"));
    assert_eq!(Post::count(client.db()).await.unwrap(), 9);
}
