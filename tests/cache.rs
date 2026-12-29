//! The cache in all of its stores, and what is built upon it: sessions and rate limits.

mod support;

use noolara::cable;
use noolara::cache::{Cache, CacheStore, Count, DatabaseStore, Expiry, FileStore, MemoryStore};
use noolara::config::{Config, Environment, SessionStore};
use noolara::prelude::*;
use noolara::record::Query;
use noolara::testing::TestClient;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tempfile::TempDir;

const MB: u64 = 1024 * 1024;

fn config(change: impl FnOnce(&mut Config)) -> Config {
    let mut config = Config::defaults(Environment::Test);
    change(&mut config);
    config
}

async fn until(is_true: impl AsyncFn() -> bool) {
    for _ in 0..2000 {
        if is_true().await {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("waited in vain");
}

async fn rows(db: &Db, table: &str) -> i64 {
    Query::<()>::table(table).count(db).await.unwrap()
}

/// What goes for every store.
async fn works(cache: &Cache, client: &TestClient) -> Result<()> {
    assert_eq!(cache.read::<String>("name").await, None);
    cache.write("name", "Ada's \"cache\"\n🦀", None).await;
    assert_eq!(cache.read::<String>("name").await.as_deref(), Some("Ada's \"cache\"\n🦀"));
    assert!(cache.exists("name").await && !cache.exists("Name").await, "keys that differ in their case are different");
    assert_eq!(cache.read::<i64>("name").await, None, "that's something else");
    cache.write("name", "Grace", None).await;
    assert_eq!(cache.read::<String>("name").await.as_deref(), Some("Grace"));
    assert!(cache.delete("name").await && !cache.delete("name").await);
    assert!(!cache.exists("name").await);

    // Time passes.
    cache.write("short", &1, 10.minutes()).await;
    cache.write("long", &2, 1.hour()).await;
    cache.write("forever", &3, None).await;
    let numbers = async || cache.read_multi::<i64>(&["short", "missing", "long", "forever", "short"]).await;
    client.travel(9.minutes());
    assert_eq!(numbers().await, [Some(1), None, Some(2), Some(3), Some(1)]);
    client.travel(1.minutes());
    assert_eq!(numbers().await, [None, None, Some(2), Some(3), None]);
    assert!(!cache.delete("short").await, "there was nothing any more");
    cache.write("short", &4, 1.minutes()).await;
    assert_eq!(numbers().await[0], Some(4));

    // Only what is missing is made.
    let made = AtomicUsize::new(0);
    let length = async |word: &str| {
        made.fetch_add(1, Ordering::Relaxed);
        if word.is_empty() { Err(Error::msg("no word")) } else { Ok(word.len()) }
    };
    let fetch =
        async |words: &[&'static str]| cache.fetch_multi(words.to_vec(), |word| format!("length of {word}"), 1.hour(), length).await;
    assert_eq!(cache.fetch("length of Ada", 1.hour(), || length("Ada")).await?, 3);
    assert_eq!(fetch(&["Ada", "Grace", "Alan"]).await?, [3, 5, 4]);
    assert_eq!(made.load(Ordering::Relaxed), 3);
    assert_eq!(fetch(&["Alan", "Ada"]).await?, [4, 3]);
    assert!(fetch(&["", "Edsger"]).await.is_err());
    assert_eq!(made.load(Ordering::Relaxed), 4);
    client.travel(1.hour());
    assert_eq!(fetch(&["Alan"]).await?, [4]);
    assert_eq!(made.load(Ordering::Relaxed), 5);
    assert_eq!(fetch(&[]).await?, [0usize; 0]);

    // Whoever comes first makes the new one, the others get the old one in the meantime.
    let expiry = Expiry::after(10.minutes()).stale_for(1.minutes());
    let counter = AtomicUsize::new(0);
    let next = async || Ok(counter.fetch_add(1, Ordering::Relaxed));
    let fetch = async || cache.fetch("stale", expiry, next).await;
    assert_eq!((fetch().await?, fetch().await?), (0, 0));
    client.travel(10.minutes() + 1.second());
    let slow = cache.fetch("stale", expiry, async || {
        assert_eq!(fetch().await?, 0);
        next().await
    });
    assert_eq!(slow.await?, 1);
    assert_eq!((fetch().await?, cache.read::<usize>("stale").await), (1, Some(1)));
    client.travel(11.minutes());
    assert_eq!(cache.read::<usize>("stale").await, None);
    assert_eq!(fetch().await?, 2);

    // Numbers.
    assert_eq!(cache.increment("visits", 1, 1.hour()).await?, 1);
    assert_eq!(cache.increment("visits", 5, None).await?, 6);
    client.travel(30.minutes());
    assert_eq!(cache.decrement("visits", 7, 1.hour()).await?, -1);
    assert_eq!(cache.read::<i64>("visits").await, Some(-1));
    client.travel(30.minutes());
    assert_eq!(cache.increment("visits", 2, None).await?, 2, "it began anew an hour after it began");
    client.travel(365.days());
    assert_eq!(cache.increment("visits", 2, None).await?, 4);
    cache.write("text", "abc", None).await;
    assert_eq!(cache.increment("text", 2, None).await?, 2);
    cache.write("number", &41, 1.hour()).await;
    assert_eq!(cache.increment("number", 1, None).await?, 42);

    // Several at once, more than a statement takes, and large ones.
    let many: Vec<(String, usize)> = (0..2500).map(|i| (format!("number {i}"), i)).collect();
    cache.write_multi(many.iter().map(|(key, i)| (key, i)), 1.hour()).await;
    let keys: Vec<&str> = many.iter().map(|(key, _)| key.as_str()).collect();
    assert_eq!(cache.read_multi::<usize>(&keys).await, (0..2500).map(Some).collect::<Vec<_>>());
    assert_eq!(cache.delete_multi(&keys[..2400]).await, 2400);
    let large = "x".repeat(3 * MB as usize);
    cache.write_multi([("large 1", large.as_str()), ("large 2", large.as_str()), ("large 1", "small")], None).await;
    let sizes = cache.read_multi::<String>(&["large 1", "large 2"]).await.into_iter().map(|text| text.unwrap().len());
    assert_eq!(sizes.collect::<Vec<_>>(), [5, large.len()]);

    // Names of others, however long.
    let (long, longer) = ("k".repeat(5000), "k".repeat(5001));
    let (ada, grace) = (cache.with_namespace("ada"), cache.with_namespace("grace").with_namespace("x"));
    ada.write(&long, &1, None).await;
    grace.write(&long, &2, None).await;
    let read = async |cache: &Cache, key: &str| cache.read::<i64>(key).await;
    assert_eq!((read(&ada, &long).await, read(&grace, &long).await, read(&ada, &longer).await), (Some(1), Some(2), None));
    assert_eq!(read(cache, &long).await, None);

    cache.clear().await?;
    assert_eq!(cache.read_multi::<serde_json::Value>(&["forever", "number", "number 2450", "large 1"]).await, [None, None, None, None]);
    Ok(())
}

async fn client(test: &str) -> TestClient {
    TestClient::build(Application::with_config(config(|_| {})).database(support::database(test).await)).await.unwrap()
}

#[tokio::test]
async fn in_memory() -> Result<()> {
    let client = client("cache_memory").await;
    works(&Cache::memory(), &client).await
}

#[tokio::test]
async fn in_files() -> Result<()> {
    let client = client("cache_files").await;
    let dir = TempDir::new()?;
    works(&Cache::new(FileStore::new(dir.path().join("cache"), 64 * MB)), &client).await?;

    // Other things in the directory stay, whatever they look like.
    let keep = ["de/index.html", "ab/README.md", "notes.txt"].map(|name| dir.path().join("cache").join(name));
    for file in &keep {
        std::fs::create_dir_all(file.parent().unwrap())?;
        std::fs::write(file, "important")?;
    }
    let store = FileStore::new(dir.path().join("cache"), 100_000);
    let cache = Cache::new(FileStore::new(dir.path().join("cache"), 64 * MB));
    cache.write("forever", "x", None).await;
    // The cleaning that comes with the first entry.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    cache.write_multi((0..50).map(|i| (format!("expires {i}"), "x")), 1.minutes()).await;
    client.travel(1.minutes());
    assert_eq!(store.cleanup().await?, 50);
    assert_eq!(cache.read::<String>("forever").await.as_deref(), Some("x"));

    // The oldest ones make room.
    for i in 0..12 {
        cache.write(&format!("large {i}"), &"x".repeat(10_000), None).await;
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    store.cleanup().await?;
    let keys: Vec<String> = (0..12).map(|i| format!("large {i}")).collect();
    let left = async || cache.read_multi::<String>(&keys).await.into_iter().map(|text| text.is_some() as i32).collect::<Vec<_>>();
    assert_eq!(left().await, [0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1]);
    // Without anybody asking for it, too.
    let small = Cache::new(store.clone());
    small
        .write_multi(
            (0..12).map(|i| (format!("more {i}"), "x".repeat(10_000))).collect::<Vec<_>>().iter().map(|(key, text)| (key, text)),
            None,
        )
        .await;
    until(async || left().await.iter().sum::<i32>() == 0).await;

    // What can't be read is as good as nothing.
    let files: Vec<_> = std::fs::read_dir(dir.path().join("cache"))?.flatten().filter(|dir| dir.path().is_dir()).collect();
    for file in files.iter().flat_map(|dir| std::fs::read_dir(dir.path()).unwrap().flatten()).filter(|file| !keep.contains(&file.path())) {
        std::fs::write(file.path(), "x")?;
    }
    assert_eq!(cache.read::<String>("more 11").await, None);
    assert_eq!(cache.increment("more 11", 1, None).await?, 1);
    store.cleanup().await?;
    cache.clear().await?;
    assert!(keep.iter().all(|file| file.exists()));
    Ok(())
}

#[tokio::test]
async fn in_the_database() -> Result<()> {
    let client = client("cache_database").await;
    let db = client.db();
    works(&Cache::new(DatabaseStore::new(db, 64 * MB)), &client).await?;
    assert_eq!(rows(db, "noolara_cache_entries").await, 0);

    let store = DatabaseStore::new(db, 100_000);
    let cache = Cache::new(DatabaseStore::new(db, 64 * MB));
    cache.write("forever", "x", None).await;
    // The cleaning that comes with the first entry.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    cache.write_multi((0..50).map(|i| (format!("expires {i}"), "x")), 1.minutes()).await;
    client.travel(1.minutes());
    assert_eq!(store.cleanup().await?, 50);
    assert_eq!(rows(db, "noolara_cache_entries").await, 1);
    for i in 0..12 {
        client.travel(1.second());
        cache.write(&format!("large {i}"), &"x".repeat(9_848), None).await;
    }
    store.cleanup().await?;
    let left: Vec<i64> = Query::<()>::table("noolara_cache_entries").order("created_at").pluck(db, "byte_size").await?;
    assert_eq!(left, [10_000; 8]);
    let small = Cache::new(store.clone());
    small.write("large 11", &"x".repeat(100_000), None).await;
    assert_eq!(small.read::<String>("large 11").await, None, "there will never be enough room");
    assert_eq!(rows(db, "noolara_cache_entries").await, 7);
    // Without anybody asking for it, too.
    for i in 0..12 {
        small.write(&format!("more {i}"), &"x".repeat(9_848), None).await;
    }
    until(async || rows(db, "noolara_cache_entries").await <= 10).await;

    // What belongs to a transaction ends with it.
    let failed: Result<()> = db
        .transaction(|_| async {
            cache.write("inside", "x", None).await;
            assert!(cache.exists("inside").await);
            assert_eq!(cache.increment("count", 1, None).await?, 1);
            Err(Error::msg("undo it"))
        })
        .await;
    assert!(failed.is_err() && !cache.exists("inside").await && !cache.exists("count").await);

    // And the cache doesn't end it, even if it doesn't work.
    db.execute("DROP TABLE noolara_cache_entries", &[]).await?;
    let sessions = db.transaction(|tx| async move {
        assert_eq!(cache.fetch("made", None, async || Ok(1)).await?, 1);
        cache.write("made", &1, None).await;
        assert!(!cache.exists("made").await && !cache.delete("made").await);
        assert!(cache.increment("made", 1, None).await.is_err() && cache.clear().await.is_err());
        Ok(rows(&tx, "noolara_sessions").await)
    });
    assert_eq!(sessions.await?, 0);
    Ok(())
}

/// Several servers write and count at the same time, and each of them deletes what is old.
#[tokio::test]
async fn cleaning_gets_in_nobodys_way() -> Result<()> {
    let client = client("cache_cleaning").await;
    let workers = (0..4).map(|worker| {
        let store = DatabaseStore::new(client.db(), 20_000);
        async move {
            for n in 0..50 {
                // The same few entries, of which some are old already.
                let entry = (format!("{}", (n + worker) % 3), "x".repeat(200));
                store.write(vec![entry], Some(chrono::Duration::milliseconds(n % 5 * 1000))).await?;
                store.increment("visits", 1, Some(chrono::Duration::hours(1))).await?;
                store.cleanup().await?;
            }
            Ok(())
        }
    });
    futures_util::future::join_all(workers).await.into_iter().collect()
}

/// Nothing gets lost when many count at the same time, also with two stores in the same place as in
/// two processes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn counting_together() -> Result<()> {
    let client = client("cache_counting").await;
    let dir = TempDir::new()?;
    let memory = Cache::memory();
    let file = || Cache::new(FileStore::new(dir.path(), MB));
    let database = || Cache::new(DatabaseStore::new(client.db(), MB));
    for caches in [[memory.clone(), memory], [file(), file()], [database(), database()]] {
        let tasks = (0..8).map(|i| {
            let cache = caches[i % 2].clone();
            tokio::spawn(async move {
                let mut numbers = Vec::new();
                for _ in 0..25 {
                    numbers.push(cache.increment("count", 1, 1.hour()).await.unwrap());
                }
                numbers
            })
        });
        let mut numbers = Vec::new();
        for task in tasks.collect::<Vec<_>>() {
            numbers.extend(task.await.unwrap());
        }
        numbers.sort_unstable();
        assert_eq!(numbers, (1..=200).collect::<Vec<_>>());
    }
    Ok(())
}

/// A store of one's own, which can fail.
#[derive(Clone, Default)]
struct Unreliable {
    store: Arc<MemoryStore>,
    is_broken: Arc<AtomicBool>,
}

impl Unreliable {
    fn break_down(&self, is_broken: bool) {
        self.is_broken.store(is_broken, Ordering::Relaxed);
    }

    fn store(&self) -> Result<&MemoryStore> {
        if self.is_broken.load(Ordering::Relaxed) { Err(Error::msg("the cache is away")) } else { Ok(&self.store) }
    }
}

impl CacheStore for Unreliable {
    async fn read(&self, keys: &[String]) -> Result<Vec<Option<String>>> {
        self.store()?.read(keys).await
    }
    async fn write(&self, entries: Vec<(String, String)>, expires_in: Option<chrono::Duration>) -> Result<()> {
        self.store()?.write(entries, expires_in).await
    }
    async fn delete(&self, keys: &[String]) -> Result<u64> {
        self.store()?.delete(keys).await
    }
    async fn increment(&self, key: &str, by: i64, expires_in: Option<chrono::Duration>) -> Result<Count> {
        self.store()?.increment(key, by, expires_in).await
    }
    async fn clear(&self) -> Result<()> {
        self.store()?.clear().await
    }
}

/// An app where people log in, and that greets them.
fn application(config: Config) -> Application {
    Application::with_config(config).cable_connection::<Visitor>().routes(|r| {
        r.get("/", |c: Context| async move {
            let user = c.session_get::<String>("user").unwrap_or_else(|| "nobody".into());
            let flash = c.flash_messages();
            let notice = flash.get("notice").and_then(|text| text.as_str()).unwrap_or_default();
            Ok(Response::text(format!("{user} {notice}").trim().to_string()))
        });
        r.post("/login", |c: Context| async move {
            c.reset_session();
            c.session_set("user", c.param("user"));
            Ok(c.redirect_to("/").notice("Hello!"))
        });
        r.post("/logout", |c: Context| async move {
            c.reset_session();
            Ok(Response::no_content())
        });
        r.post("/remember", |c: Context| async move {
            c.session_set("text", c.param("text"));
            Ok(Response::no_content())
        });
        r.get("/text", |c: Context| async move { Ok(Response::text(c.session_get::<String>("text").unwrap_or_default())) });
        r.get("/limited", |c: Context| async move {
            c.rate_limit(2, 1.minutes()).await?;
            Ok(Response::text("ok"))
        });
    })
}

struct Visitor(String);

impl cable::Connection for Visitor {
    async fn connect(c: &Context) -> Result<Self> {
        c.session_get("user").map(Visitor).ok_or(Error::Unauthorized)
    }
    fn identifier(&self) -> String {
        self.0.clone()
    }
}

const COOKIE: &str = "_app_session";

fn sessions_in(store: SessionStore) -> Config {
    config(|config| {
        config.session.key = COOKIE.into();
        config.session.store = store;
        config.security.csrf_protection = false;
    })
}

async fn login(client: &TestClient, user: &str) {
    client.post_form("/login", &[("user", user)]).await.assert_redirected_to("/");
}

async fn greeting(client: &TestClient) -> String {
    client.get("/").await.assert_ok().body.clone()
}

#[tokio::test]
async fn sessions_in_a_store() -> Result<()> {
    let of_cache = application(sessions_in(SessionStore::Cache)).database(support::database("cache_session").await);
    let of_database = application(sessions_in(SessionStore::Database)).database(support::database("cache_sessions").await);
    for app in [of_cache, of_database] {
        let client = TestClient::build(app).await?;
        assert_eq!(greeting(&client).await, "nobody");
        assert_eq!(client.cookie(COOKIE), None, "there is no session without anything in it");
        login(&client, "Ada").await;
        assert_eq!([greeting(&client).await, greeting(&client).await], ["Ada Hello!", "Ada"]);
        assert!(client.try_cable().await.is_ok());

        // There is room for more than in a cookie, which stays the same.
        let cookie = client.cookie(COOKIE).unwrap();
        let text = "long ".repeat(10_000);
        client.post_form("/remember", &[("text", &text)]).await.assert_status(204);
        assert_eq!(client.get("/text").await.body, text);
        assert_eq!(client.cookie(COOKIE).as_ref(), Some(&cookie));
        assert!(cookie.len() < 300, "{cookie}");

        // Another session, and the old one ends for all who have a copy of the cookie.
        let copy = client.new_session();
        copy.set_cookie(COOKIE, &cookie);
        assert_eq!(greeting(&copy).await, "Ada");
        login(&client, "Grace").await;
        assert_eq!(greeting(&client).await, "Grace Hello!");
        assert_ne!(client.cookie(COOKIE).as_ref(), Some(&cookie));
        assert_eq!((greeting(&copy).await.as_str(), copy.cookie(COOKIE)), ("nobody", None));
        let cookie = client.cookie(COOKIE).unwrap();
        client.post_form("/logout", &[]).await.assert_status(204);
        assert_eq!(client.cookie(COOKIE), None);
        client.set_cookie(COOKIE, &cookie);
        assert_eq!(greeting(&client).await, "nobody");
        assert!(client.try_cable().await.is_err());

        // It ends when it isn't used any more.
        login(&client, "Alan").await;
        greeting(&client).await;
        for _ in 0..3 {
            client.travel(20.days());
            assert_eq!(greeting(&client).await, "Alan");
        }
        client.travel(31.days());
        assert_eq!(greeting(&client).await, "nobody");
    }
    Ok(())
}

#[tokio::test]
async fn sessions_that_end_at_some_time() -> Result<()> {
    let mut config = sessions_in(SessionStore::Database);
    config.session.max_age = Some(3600);
    let client = TestClient::build(application(config).database(support::database("cache_session_age").await)).await?;
    login(&client, "Ada").await;
    greeting(&client).await;
    let cookie = client.cookie(COOKIE);
    client.travel(3.minutes());
    assert_eq!((greeting(&client).await.as_str(), client.cookie(COOKIE)), ("Ada", cookie.clone()));
    for _ in 0..3 {
        client.travel(50.minutes());
        assert_eq!(greeting(&client).await, "Ada");
    }
    assert_ne!(client.cookie(COOKIE), cookie);
    assert_eq!(rows(client.db(), "noolara_sessions").await, 1);
    client.travel(61.minutes());
    assert_eq!((greeting(&client).await.as_str(), client.cookie(COOKIE)), ("nobody", None));
    Ok(())
}

/// The setting can change without anybody having to log in again.
#[tokio::test]
async fn sessions_move_into_the_store() -> Result<()> {
    let db = support::database("cache_session_move").await;
    let before = TestClient::build(application(sessions_in(SessionStore::Cookie)).database(db.clone())).await?;
    login(&before, "Ada").await;
    let after = TestClient::build(application(sessions_in(SessionStore::Database)).database(db.clone())).await?;
    after.set_cookie(COOKIE, &before.cookie(COOKIE).unwrap());
    assert_eq!([greeting(&after).await, greeting(&after).await], ["Ada Hello!", "Ada"]);
    assert_ne!(after.cookie(COOKIE), before.cookie(COOKIE));

    let keys: Vec<(String, String)> = Query::<()>::table("noolara_sessions").pluck(&db, "key_hash, value").await?;
    assert_eq!(keys.len(), 1);
    assert!(keys[0].1.contains(r#""user":"Ada""#), "{keys:?}");

    // Back in cookies there is nothing for a key.
    before.set_cookie(COOKIE, &after.cookie(COOKIE).unwrap());
    assert_eq!((greeting(&before).await.as_str(), before.cookie(COOKIE)), ("nobody", None));
    Ok(())
}

/// Nobody has to log in again because the cache was away for a moment.
#[tokio::test]
async fn a_store_that_fails() -> Result<()> {
    let store = Unreliable::default();
    let app = || {
        let mut config = sessions_in(SessionStore::Cache);
        config.cache.store = "own".into();
        application(config).cache_store("own", store.clone())
    };
    let client = TestClient::build(app()).await?;
    login(&client, "Ada").await;
    greeting(&client).await;
    let cookie = client.cookie(COOKIE);
    client.get("/limited").await.assert_ok();

    store.break_down(true);
    client.get("/").await.assert_status(500).assert_contains("the cache is away");
    assert!(client.try_cable().await.is_err());
    assert_eq!(client.cookie(COOKIE), cookie);
    let stranger = client.new_session();
    for _ in 0..5 {
        stranger.get("/limited").await.assert_ok();
    }
    let cache = client.app().cache();
    assert_eq!(cache.fetch("made", None, async || Ok(1)).await?, 1);
    assert!(cache.read::<i64>("made").await.is_none() && !cache.delete("made").await);
    assert!(cache.increment("made", 1, None).await.is_err() && cache.clear().await.is_err());

    store.break_down(false);
    assert_eq!(greeting(&client).await, "Ada");
    client.get("/limited").await.assert_ok();
    client.get("/limited").await.assert_status(429).assert_header("retry-after", "60");

    // Another server with the same store.
    let other = TestClient::build(app()).await?;
    other.get("/limited").await.assert_status(429);
    other.set_cookie(COOKIE, &cookie.unwrap());
    assert_eq!(greeting(&other).await, "Ada");
    Ok(())
}

#[tokio::test]
async fn settings() -> Result<()> {
    let dir = TempDir::new()?;
    let build = |store: &str, change: fn(&mut Config)| {
        let mut config = config(change);
        config.root = dir.path().to_path_buf();
        config.cache.store = store.into();
        application(config)
    };
    let problem = async |app: Application| app.build().await.map(|_| ()).unwrap_err().to_string();
    assert!(problem(build("redis", |_| {})).await.contains("cache.store: there is no \"redis\""));
    let without_database = |config: &mut Config| {
        config.database.url.clear();
        config.session.store = SessionStore::Database;
    };
    assert!(problem(build("database", without_database)).await.contains("cache.store = \"database\" needs a database"));
    assert!(problem(build("null", without_database)).await.contains("session.store = \"database\" needs a database"));

    let client = TestClient::build(build("file", |_| {})).await?;
    client.app().cache().write("name", "Ada", None).await;
    assert!(Path::new(&dir.path().join("tmp/cache")).is_dir());
    for _ in 0..2 {
        client.get("/limited").await.assert_ok();
    }
    let other = TestClient::build(build("file", |_| {})).await?;
    other.get("/limited").await.assert_status(429);
    assert_eq!(other.app().cache().read::<String>("name").await.as_deref(), Some("Ada"));

    // Without a cache there are limits nevertheless.
    let client = TestClient::build(build("null", |_| {})).await?;
    let cache = client.app().cache();
    cache.write("name", "Ada", None).await;
    assert_eq!((cache.read::<String>("name").await, cache.increment("n", 3, None).await?), (None, 3));
    for _ in 0..2 {
        client.get("/limited").await.assert_ok();
    }
    client.get("/limited").await.assert_status(429);
    Ok(())
}
