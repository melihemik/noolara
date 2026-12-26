//! Applications with several databases, and those with replicas.

mod support;

use noolara::config::{Config, DatabaseConfig, Environment, SessionStore};
use noolara::prelude::*;
use noolara::record::db::{Dialect, PoolOptions};
use noolara::record::{Migrator, Query};
use noolara::testing::TestClient;
use noolara::{cable, jobs};
use std::time::Instant;
use tempfile::TempDir;

#[derive(Model, Debug, Clone, Default, Serialize)]
struct Dog {
    id: Id,
    name: String,
}
impl Model for Dog {}

struct CreateDogs;
impl Migration for CreateDogs {
    fn version(&self) -> &'static str {
        "20260101000000"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table("dogs", |t| {
            t.string("name").not_null();
        });
    }
}

#[derive(Model, Debug, Clone, Default, Serialize)]
struct Owner {
    id: Id,
    name: String,
}
impl Model for Owner {}

struct CreateOwners;
impl Migration for CreateOwners {
    fn version(&self) -> &'static str {
        "20260102000000"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table("owners", |t| {
            t.string("name").not_null();
        });
    }
}

/// Has files, which are always in the main database.
#[derive(Model, Debug, Clone, Default, Serialize)]
struct Cat {
    id: Id,
    name: String,
    photo: HasOneAttached,
    #[has_many_attached(dependent = "purge")]
    papers: HasManyAttached,
}
impl Model for Cat {}

struct CreateCats;
impl Migration for CreateCats {
    fn version(&self) -> &'static str {
        "20260103000000"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table("cats", |t| {
            t.string("name").not_null();
        });
    }
}

/// Has a text, which is in the main database, too, and can be in the texts of others.
#[derive(Model, Debug, Clone, Default, Serialize)]
struct Bird {
    id: Id,
    name: String,
    #[validates(presence)]
    song: HasRichText,
}
impl Model for Bird {}
impl Embeddable for Bird {
    fn plain_text(&self) -> String {
        self.name.clone()
    }
}

struct CreateBirds;
impl Migration for CreateBirds {
    fn version(&self) -> &'static str {
        "20260104000000"
    }
    fn change(&self, s: &mut Schema) {
        s.create_table("birds", |t| {
            t.string("name").not_null();
        });
    }
}

fn dog(name: &str) -> Dog {
    Dog { name: name.into(), ..Default::default() }
}

/// The URL of a new, empty database: a file, or one on the server.
async fn place(dir: &TempDir, name: &str) -> String {
    if !support::is_server() {
        return format!("sqlite://{}/{name}.sqlite3", dir.path().display());
    }
    let db = support::database(&format!("databases_{name}")).await;
    db.close().await;
    db.url().to_string()
}

/// A database with one dog.
async fn kennel(url: &str, name: &str) -> Result<Db> {
    let db = Db::connect(url).await?;
    Migrator::new(&db, &[Box::new(CreateDogs)]).migrate().await?;
    Dog::create(&db, dog(name)).await?;
    Ok(db)
}

async fn names(db: &Db) -> Result<String> {
    Ok(Dog::query().order("id").pluck::<String>(db, "name").await?.join(", "))
}

fn text(c: Context, text: String) -> Result<Response> {
    drop(c);
    Ok(Response::text(text))
}

fn routes(r: &mut Router) {
    r.get("/dogs", async |c: Context| {
        let all = names(c.db()?).await?;
        text(c, all)
    });
    r.get("/session", async |c: Context| {
        let session = format!("{:?}", c.session_get::<i64>("_changed_at"));
        text(c, session)
    });
    r.get("/primary", async |c: Context| {
        let all = names(&c.db()?.on_primary()).await?;
        text(c, all)
    });
    r.get("/transaction", async |c: Context| {
        let all = c.db()?.transaction(async |db| names(&db).await).await?;
        text(c, all)
    });
    r.get("/visit", async |c: Context| {
        let before = names(c.db()?).await?;
        Dog::create(c.db()?, dog("Visitor")).await?;
        let after = names(c.db()?).await?;
        text(c, format!("{before} / {after}"))
    });
    r.get("/error", async |c: Context| {
        c.db()?.fetch_all("SELECT nothing FROM dogs", &[]).await?;
        text(c, String::new())
    });
    r.post("/dogs", async |c: Context| {
        let before = names(c.db()?).await?;
        Dog::create(c.db()?, dog(&c.params().fetch::<String>("name")?)).await?;
        text(c, before)
    });
    r.post("/nothing", async |c: Context| {
        let all = names(c.db()?).await?;
        text(c, all)
    });
}

/// An application whose requests ask copies that have other dogs.
async fn with_replicas(primary: Db, copies: &[String], change: impl FnOnce(&mut Config)) -> Result<TestClient> {
    let mut config = Config::defaults(Environment::Test);
    change(&mut config);
    let options = PoolOptions { max_connections: 2, ..Default::default() };
    let application = Application::with_config(config).database(primary.with_replicas(copies, &options)?).routes(routes);
    TestClient::build(application).await
}

#[tokio::test]
async fn replicas_answer_questions() -> Result<()> {
    let dir = TempDir::new()?;
    let copy = place(&dir, "answers_copy").await;
    kennel(&copy, "Copy").await?.close().await;
    for (name, store) in [("answers", SessionStore::Cookie), ("answers_too", SessionStore::Database)] {
        let db = kennel(&place(&dir, name).await, "Rex").await?;
        let client = with_replicas(db.clone(), std::slice::from_ref(&copy), |config| config.session.store = store).await?;
        let body = async |client: &TestClient, path: &str| client.get(path).await.assert_ok().body;

        // Requests that only read, and nobody else.
        assert_eq!(body(&client, "/dogs").await, "Copy");
        assert_eq!(client.head("/dogs").await.assert_ok().body, "");
        assert_eq!(body(&client, "/primary").await, "Rex");
        assert_eq!(body(&client, "/transaction").await, "Rex");
        assert_eq!(client.post_form("/nothing", &[]).await.assert_ok().body, "Rex");
        assert_eq!(names(client.db()).await?, "Rex");
        assert_eq!(names(&client.db().on_replica()).await?, "Copy");
        assert!(client.cookie(&client.app().config().session.key).is_none(), "there is nothing to remember yet");
        let error = client.get("/error").await.body;
        assert!(error.contains("SELECT nothing FROM dogs"), "{error}");
        assert_eq!(body(&client, "/dogs").await, "Copy", "a statement that is wrong doesn't mean that the replica is gone");

        // Whoever changes something wants to see it.
        let other = client.new_session();
        assert_eq!(client.post_form("/dogs", &[("name", "Fido")]).await.assert_ok().body, "Rex");
        assert_eq!(body(&client, "/dogs").await, "Rex, Fido");
        assert_eq!(body(&other, "/dogs").await, "Copy");
        assert_eq!(body(&client, "/session").await, "None", "it's none of the application's business");
        client.travel(1.second());
        assert_eq!(body(&client, "/dogs").await, "Rex, Fido");
        client.travel(1.second());
        assert_eq!(body(&client, "/dogs").await, "Copy");
        assert_eq!(body(&other, "/visit").await, "Copy / Rex, Fido, Visitor");
        assert_eq!(body(&other, "/dogs").await, "Rex, Fido, Visitor");
        client.travel_back();

        // Handles for replicas only read, and in a transaction there is only one database.
        let replica = client.db().on_replica();
        for error in [
            Dog::create(&replica, dog("Nobody")).await.err(),
            Dog::query().delete_all(&replica).await.err(),
            replica.execute_batch("DROP TABLE dogs").await.err(),
            db.on_replica().execute("DELETE FROM dogs", &[]).await.err(),
        ] {
            let error = error.expect("nothing changes").to_string();
            assert!(error.contains("a handle from `on_replica` can't change anything"), "{error}");
        }
        let inside = client.db().transaction(async |tx| Ok((names(&replica).await?, names(&tx.on_replica()).await?))).await?;
        assert_eq!(inside, ("Rex, Fido, Visitor".to_string(), "Rex, Fido, Visitor".to_string()));
        assert_eq!(names(&db.on_replica()).await?, "Rex, Fido, Visitor", "this handle has no replicas");
        db.close().await;
        client.db().close().await;
    }
    Ok(())
}

#[tokio::test]
async fn replicas_that_go_away() -> Result<()> {
    let dir = TempDir::new()?;
    let (primary, copy, later) = (place(&dir, "away").await, place(&dir, "away_copy").await, place(&dir, "away_later").await);
    kennel(&copy, "Copy").await?.close().await;
    let missing = match support::is_server() {
        // Nobody listens there.
        true => format!("{}://nobody:secret@127.0.0.1:9/dogs", primary.split(':').next().unwrap_or_default()),
        false => format!("{later}?mode=ro"),
    };
    let db = kennel(&primary, "Rex").await?;

    // Another one takes over.
    let client = with_replicas(db.clone(), &[missing.clone(), copy.clone()], |_| ()).await?;
    for _ in 0..4 {
        assert_eq!(client.get("/dogs").await.assert_ok().body, "Copy");
    }
    if support::is_server() {
        client.travel(1.second());
        let name = copy.rsplit('/').next().unwrap_or_default();
        let force = if db.dialect() == Dialect::Postgres { " WITH (FORCE)" } else { "" };
        db.execute_batch(&format!("DROP DATABASE {name}{force}")).await?;
        for _ in 0..4 {
            assert_eq!(client.get("/dogs").await.assert_ok().body, "Rex");
        }
    }

    // Or the primary database, and only the first question takes a while.
    let client = with_replicas(db.clone(), &[missing], |_| ()).await?;
    assert_eq!(client.get("/dogs").await.assert_ok().body, "Rex");
    let started = Instant::now();
    for _ in 0..5 {
        assert_eq!(client.get("/dogs").await.assert_ok().body, "Rex");
    }
    assert!(started.elapsed().as_millis() < 900, "{:?}", started.elapsed());
    assert_eq!(names(&client.db().on_replica()).await?, "Rex");
    if !support::is_server() {
        kennel(&later, "Late").await?.close().await;
        assert_eq!(client.get("/dogs").await.assert_ok().body, "Rex", "nobody asks for a while");
        client.travel(11.seconds());
        assert_eq!(client.get("/dogs").await.assert_ok().body, "Late");
        assert_eq!(client.get("/dogs").await.assert_ok().body, "Late");
    }

    // A replica that is there, but not for us.
    if support::is_server() {
        let nowhere = format!("{}_that_is_missing", primary);
        let client = with_replicas(db.clone(), &[nowhere], |_| ()).await?;
        assert_eq!(client.get("/dogs").await.assert_ok().body, "Rex");
    }
    let error = db.clone().with_replicas(&["postgres://localhost/a", "mysql://u:secret@localhost/b"], &PoolOptions::default());
    let error = error.expect_err("they are different").to_string();
    assert!(error.contains("can't be a replica of a") && !error.contains("secret"), "{error}");
    db.close().await;
    Ok(())
}

/// Where a test has its databases.
async fn main_place(root: &TempDir, name: &str) -> String {
    if support::is_server() { place(root, name).await } else { "sqlite::memory:".into() }
}

/// An application with owners in the main database, and dogs in another one.
fn with_animals(root: &TempDir, url: &str) -> Application {
    let mut config = Config::defaults(Environment::Test);
    config.root = root.path().into();
    config.database.url = url.into();
    config.databases.insert("animals".into(), DatabaseConfig::default());
    Application::with_config(config).migrations(vec![Box::new(CreateOwners)]).migrations_of("animals", vec![Box::new(CreateDogs)]).routes(
        |r| {
            r.get("/dogs", async |c: Context| {
                let all = names(c.db_of("animals")?).await?;
                text(c, all)
            });
        },
    )
}

#[tokio::test]
async fn several_databases() -> Result<()> {
    let root = TempDir::new()?;
    for (path, records) in [("owners.yml", "ada:\n  name: Ada"), ("animals/dogs.yml", "rex:\n  name: Rex\nfido:\n  name: Fido")] {
        let path = root.path().join("tests/fixtures").join(path);
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(path, records)?;
    }
    let url = main_place(&root, "main").await;
    let client = TestClient::build(with_animals(&root, &url)).await?;
    let (main, animals) = (client.db(), client.app().db_of("animals")?);
    assert!(main.table_exists("owners").await? && !main.table_exists("dogs").await?);
    assert!(animals.table_exists("dogs").await? && !animals.table_exists("owners").await?);
    assert!(main.table_exists("noolara_jobs").await? && !animals.table_exists("noolara_jobs").await?);
    let rex: Dog = client.fixture("rex").await;
    assert_eq!((rex.name.as_str(), client.fixture::<Owner>("ada").await.name.as_str()), ("Rex", "Ada"));
    assert_eq!(client.fixtures().id::<Dog>("rex")?, rex.id.required()?);
    assert_eq!(client.fixtures().counts(), [("animals/dogs".to_string(), 2), ("owners".to_string(), 1)]);
    let mut dogs = client.get("/dogs").await.assert_ok().body.split(", ").map(String::from).collect::<Vec<_>>();
    dogs.sort();
    assert_eq!(dogs, ["Fido", "Rex"]);

    // Each has transactions of its own.
    let failed: Result<()> = main
        .transaction(async |_| {
            Owner::create(client.db(), Owner { name: "Bob".into(), ..Default::default() }).await?;
            Dog::create(animals, dog("Bello")).await?;
            assert!(main.in_transaction() && !animals.in_transaction());
            let failed: Result<()> = animals
                .transaction(async |animals| {
                    Dog::create(&animals, dog("Nobody")).await?;
                    assert_eq!(Owner::count(main).await?, 2);
                    Err(Error::msg("only the dogs"))
                })
                .await;
            assert!(failed.is_err());
            Err(Error::msg("only the owners"))
        })
        .await;
    assert!(failed.is_err());
    assert_eq!((Owner::count(main).await?, Dog::count(animals).await?), (1, 3));

    // Another test at the same time has others.
    let other = TestClient::build(with_animals(&root, &url)).await?;
    assert_eq!(Dog::count(other.app().db_of("animals")?).await?, 2);

    // Names.
    let app = client.app();
    assert!(app.db_of("primary").is_ok() && app.migrator_of("animals")?.current_version().await?.is_some());
    let problem = |name: &str| app.db_of(name).err().unwrap().to_string();
    assert!(problem("animal").contains("did you mean `animals`?"), "{}", problem("animal"));
    assert!(problem("plants").contains("add [databases.plants] to the settings"));
    assert_eq!(app.migrations().len(), 1);
    Ok(())
}

#[tokio::test]
async fn settings_that_do_not_fit() -> Result<()> {
    let problem = async |change: fn(&mut Config), more: fn(Application) -> Application| {
        let mut config = Config::defaults(Environment::Test);
        change(&mut config);
        more(Application::with_config(config)).build().await.err().unwrap().to_string()
    };
    let missing = "there is no database `cache`";
    assert!(problem(|config| config.cache.database = Some("cache".into()), |app| app).await.contains(missing));
    assert!(problem(|config| config.jobs.database = Some("cache".into()), |app| app).await.contains(missing));
    assert!(problem(|_| (), |app| app.migrations_of("cache", vec![])).await.contains(missing));
    let primary = |config: &mut Config| drop(config.databases.insert("primary".into(), DatabaseConfig::default()));
    assert!(problem(primary, |app| app).await.contains("[databases.primary] needs another name"));
    let nowhere = |config: &mut Config| {
        config.database.url.clear();
        config.databases.insert("animals".into(), DatabaseConfig::default());
    };
    assert!(problem(nowhere, |app| app).await.contains("databases.animals.url is not set"));

    // Only the other one, and one that no setting knows.
    let mut config = Config::defaults(Environment::Test);
    config.database.url.clear();
    let app =
        Application::with_config(config).database_of("animals", Db::memory().await?).migrations_of("animals", vec![Box::new(CreateDogs)]);
    let client = TestClient::build(app).await?;
    assert!(client.app().db().is_err() && client.app().db_of("animals")?.table_exists("dogs").await?);
    Ok(())
}

#[tokio::test]
async fn files_of_records_elsewhere() -> Result<()> {
    let root = TempDir::new()?;
    let app = with_animals(&root, &main_place(&root, "files").await)
        .migrations_of("animals", vec![Box::new(CreateCats)])
        .storage_service("local", noolara::storage::Memory::default())
        .routes(|r| {
            r.get("/cat", async |c: Context| c.send_blob(cat(c.db_of("animals")?).await?.photo.required()?).await);
        });
    let client = TestClient::build(app).await?;
    let (main, animals) = (client.db(), client.app().db_of("animals")?);
    let text = |content: &str| Attachable::new(&format!("{content}.txt"), content.to_string());
    async fn cat(db: &Db) -> Result<Cat> {
        Cat::query().includes("photo, papers").first_or_err(db).await
    }
    let content = async || -> Result<Vec<String>> {
        let cat = cat(animals).await?;
        let mut files = vec![String::from_utf8_lossy(&cat.photo.required()?.download().await?).into_owned()];
        for paper in cat.papers.get()? {
            files.push(String::from_utf8_lossy(&paper.download().await?).into_owned());
        }
        Ok(files)
    };
    let count = async |table: &str| Query::<()>::table(table).count(main).await;

    let mut tom = Cat { name: "Tom".into(), photo: text("sitting").into(), ..Default::default() };
    tom.papers.attach(text("passport"));
    tom.save(animals).await?;
    assert_eq!(content().await?, ["sitting", "passport"]);
    assert_eq!(client.get("/cat").await.assert_ok().body, "sitting");
    assert_eq!((count("active_storage_attachments").await?, count("active_storage_blobs").await?), (2, 2));

    // The two databases have no transaction in common, but nothing is lost.
    let undo = Error::msg("no");
    let failed = animals.transaction(async |tx| {
        let mut tom = cat(&tx).await?;
        tom.photo.attach(text("running"));
        tom.papers.clear();
        tom.save(&tx).await?;
        assert_eq!(content().await?[0], "running");
        Err::<(), _>(undo)
    });
    assert!(failed.await.is_err());
    assert_eq!(content().await?, ["sitting", "passport"]);
    let failed = animals.transaction(async |tx| {
        cat(&tx).await?.destroy(&tx).await?;
        Err::<(), _>(Error::msg("no"))
    });
    assert!(failed.await.is_err());
    assert_eq!(content().await?, ["sitting", "passport"]);
    assert_eq!(client.app().jobs().perform_enqueued().await?, 0);

    let mut tom = cat(animals).await?;
    tom.photo.attach(text("sleeping"));
    tom.papers.attach(text("ticket"));
    tom.save(animals).await?;
    assert_eq!(content().await?, ["sleeping", "passport", "ticket"]);
    cat(animals).await?.papers.get()?[0].purge(animals).await?;
    assert_eq!(content().await?, ["sleeping", "ticket"]);
    cat(animals).await?.destroy(animals).await?;
    assert_eq!(client.app().jobs().perform_enqueued().await?, 2);
    assert_eq!(count("active_storage_attachments").await?, 0);
    // What was undone is somewhere, until nobody can want it anymore.
    assert_eq!(noolara::storage::Blob::unattached().pluck::<String>(main, "filename").await?, ["running.txt"]);
    Ok(())
}

#[tokio::test]
async fn texts_of_records_elsewhere() -> Result<()> {
    let root = TempDir::new()?;
    for (path, content) in [
        ("tests/fixtures/animals/birds.yml", "robin:\n  name: Robin"),
        ("tests/fixtures/action_text/rich_texts.yml", "song:\n  record: robin (Bird)\n  name: song\n  body: <p>Twiddle</p>"),
        ("app/views/birds/_bird.html", "<i>{{ bird.name }}</i>"),
    ] {
        let path = root.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(path, content)?;
    }
    let app = with_animals(&root, &main_place(&root, "texts").await)
        .migrations_of("animals", vec![Box::new(CreateBirds)])
        .embeds_of::<Bird>("animals");
    let client = TestClient::build(app).await?;
    let (main, animals) = (client.db(), client.app().db_of("animals")?);
    let count = async || Query::<()>::table("action_text_rich_texts").count(main).await;
    let robin: Bird = client.fixture("robin").await;
    assert_eq!(robin.song(animals).await?.source(), "<p>Twiddle</p>");

    let mut wren = Bird { name: "Wren".into(), ..Default::default() };
    assert!(matches!(wren.save(animals).await, Err(Error::RecordInvalid(_))));
    wren.song.set(format!("<p>like {}</p>", robin.attachment_html()?));
    wren.save(animals).await?;
    let song = async || Bird::query().includes("song").find(animals, wren.id.required()?).await?.song.get()?.render();
    assert_eq!((song().await?.as_str(), count().await?), ("<p>like <i>Robin</i></p>", 2));

    // Nothing is written if the record isn't.
    let failed = animals.transaction(async |tx| {
        let mut wren = Bird::query().includes("song").find(&tx, wren.id.required()?).await?;
        wren.song.set("silence");
        wren.save(&tx).await?;
        Bird::create(&tx, Bird { name: "Owl".into(), song: "hoo".into(), ..Default::default() }).await?;
        Err::<(), _>(Error::msg("no"))
    });
    assert!(failed.await.is_err());
    assert_eq!((song().await?.as_str(), count().await?, Bird::count(animals).await?), ("<p>like <i>Robin</i></p>", 2, 2));

    robin.destroy(animals).await?;
    assert_eq!((song().await?.as_str(), count().await?), ("<p>like ☒</p>", 1));
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct AdoptJob(String);

impl Job for AdoptJob {
    async fn perform(self, app: App) -> Result<()> {
        Dog::create(app.db_of("animals")?, dog(&self.0)).await?;
        Ok(())
    }
}

/// The framework's tables can be elsewhere, so that the main database has less to do.
#[tokio::test]
async fn databases_of_the_framework() -> Result<()> {
    let root = TempDir::new()?;
    let app = with_animals(&root, &main_place(&root, "framework").await).job::<AdoptJob>().configure(|config| {
        for name in ["queue", "messages", "cache"] {
            config.databases.insert(name.into(), DatabaseConfig::default());
        }
        (config.jobs.adapter, config.jobs.database) = (jobs::Adapter::Database, Some("queue".into()));
        (config.cable.adapter, config.cable.database) = (cable::Adapter::Database, Some("messages".into()));
        (config.cache.store, config.cache.database) = ("database".into(), Some("cache".into()));
    });
    let client = TestClient::build(app).await?;
    let app = client.app();
    let tables = async |name: &str| -> Result<Vec<String>> {
        Ok(app.db_of(name)?.tables().await?.into_iter().filter(|table| table != "schema_migrations").collect())
    };
    assert_eq!(tables("queue").await?, ["noolara_jobs"]);
    assert_eq!(tables("messages").await?, ["noolara_cable_messages"]);
    assert_eq!(tables("cache").await?, ["noolara_cache_entries", "noolara_sessions"]);
    let count = async |db: &str, table: &str| Query::<()>::table(table).count(app.db_of(db)?).await;

    // Others see jobs and messages when the transaction is over, and never if it fails.
    for succeeds in [false, true] {
        let done = client.db().transaction(async |_| {
            app.jobs().perform_later(AdoptJob("Bello".into())).await?;
            app.cable().broadcast("dogs", "Bello is here").await?;
            assert_eq!((count("queue", "noolara_jobs").await?, count("messages", "noolara_cable_messages").await?), (0, 0));
            if succeeds { Ok(()) } else { Err(Error::msg("not now")) }
        });
        assert_eq!(done.await.is_ok(), succeeds);
    }
    assert_eq!((count("queue", "noolara_jobs").await?, count("messages", "noolara_cable_messages").await?), (1, 1));
    assert_eq!((count("primary", "noolara_jobs").await?, count("primary", "noolara_cable_messages").await?), (0, 0));
    assert_eq!(app.jobs().stats().await?.ready, 1);
    app.jobs().start();
    while app.jobs().stats().await?.finished == 0 {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    app.jobs().stop().await;
    assert_eq!(names(app.db_of("animals")?).await?, "Bello");

    app.cache().write("weather", "rain", None).await;
    assert_eq!((count("cache", "noolara_cache_entries").await?, count("primary", "noolara_cache_entries").await?), (1, 0));
    assert_eq!(app.cache().read::<String>("weather").await.as_deref(), Some("rain"));
    Ok(())
}

/// `{ name }`, as version 0.2 has stored it.
#[derive(Serialize, Deserialize)]
struct RenameJob {
    name: String,
}

impl Job for RenameJob {
    async fn perform(self, app: App) -> Result<()> {
        Cat::query().update_all(app.db()?, &[("name", self.name.into())]).await?;
        Ok(())
    }
}

/// The framework's tables of version 0.2, where times were texts, become those of today. That
/// version couldn't make them on MySQL.
#[tokio::test]
async fn a_database_of_version_0_2() -> Result<()> {
    let root = TempDir::new()?;
    let url = place(&root, "old").await;
    let number = match Dialect::from_url(&url)? {
        Dialect::Sqlite => "INTEGER PRIMARY KEY AUTOINCREMENT",
        Dialect::Postgres => "BIGSERIAL PRIMARY KEY",
        Dialect::MySql => return Ok(()),
    };
    let db = Db::connect(&url).await?;
    db.execute_batch(&include_str!("support/version_0_2.sql").replace("%number%", number)).await?;
    std::fs::create_dir_all(root.path().join("storage/68/c9"))?;
    std::fs::write(root.path().join("storage/68/c9/68c9baac740462c07fb74b0bc2f4"), "hello from 0.2")?;

    let mut config = Config::defaults(Environment::Test);
    (config.root, config.storage.root) = (root.path().to_path_buf(), "storage".into());
    config.jobs.adapter = jobs::Adapter::Database;
    let app = Application::with_config(config).database(db).migrations(vec![Box::new(CreateCats)]).job::<RenameJob>().build().await?;
    assert_eq!(app.migrate().await?[0], "00000000000003 ExtendNoolaraJobs");

    let db = app.db()?;
    let tom = Cat::query().includes("photo").sole(db).await?;
    let photo = tom.photo.get()?.expect("the file from before");
    assert_eq!((photo.filename.as_str(), photo.created_at.timestamp()), ("note.txt", 1798319883));
    let used = async {
        let content = photo.download().await?;
        photo.purge(db).await.map(|()| content)
    };
    assert_eq!(app.scope(used).await?, "hello from 0.2");
    assert_eq!(app.jobs().stats().await?.ready, 1);
    assert_eq!(app.jobs().work_off().await?, 1);
    assert_eq!((Cat::query().sole(db).await?.name.as_str(), app.jobs().stats().await?.finished), ("Rex", 1));
    Ok(())
}
